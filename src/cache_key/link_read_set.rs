//! Native links keyed by the files they read (KACH-84).
//!
//! The host probe names the libc of the machine kache runs on. A native
//! Linux link through a driver can read another one: a wrapper linker adds
//! `--sysroot` and `-L` arguments rustc never sees, and a `libc.so` linker
//! script can name any file. Where the probe cannot pin the libc at all, the
//! link reports what it read instead. A miss runs the link with a linker
//! dependency file and keeps a digest of every file it read with the entry;
//! a hit restores only while every one of those files still has its digest.

use crate::args::RustcArgs;
use crate::invocation::InvocationEnv;
use anyhow::{Context, Result, bail};
use kache_store::link_read_set::LinkReadInput;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The host libc signature a key folds when the link's read set stands for
/// it. A probed signature is a version number, so the two cannot meet.
pub(crate) const LIBC_SIGNATURE: &str = "link-read-set";

/// Whether this link can report what it read: rustc runs a C compiler driver
/// as its linker, which forwards `-Xlinker` arguments, and no link argument
/// already asks for a dependency file of its own.
pub(crate) fn admits(args: &RustcArgs) -> bool {
    let names_dependency_file = args.codegen_opts.iter().any(|(key, value)| {
        matches!(key.as_str(), "link-arg" | "link-args")
            && value
                .as_deref()
                .is_some_and(|value| value.contains("dependency-file"))
    });
    !names_dependency_file && links_through_driver(args)
}

/// rustc's linker flavor for a Linux target (`LinkerFlavor::infer_linker_hints`):
/// a C compiler driver unless `-C linker-flavor` or the linker's file stem
/// names a bare linker.
fn links_through_driver(args: &RustcArgs) -> bool {
    if let Some(flavor) = args.get_codegen_opt("linker-flavor") {
        return matches!(flavor, "gcc" | "gnu-cc" | "gnu-lld-cc");
    }
    let linker = args.get_codegen_opt("linker").unwrap_or("cc");
    let Some(stem) = Path::new(linker).file_stem().and_then(|stem| stem.to_str()) else {
        return false;
    };
    let stem = stem
        .split_once('-')
        .and_then(|(name, version)| version.chars().all(char::is_numeric).then_some(name))
        .unwrap_or(stem);
    let bare_linker = matches!(
        stem,
        "wasm-ld" | "ld.lld" | "lld" | "rust-lld" | "lld-link" | "ld" | "link" | "llvm-bitcode-linker"
    ) || stem.ends_with("-wasm-ld")
        || stem.ends_with("-ld");
    !bare_linker
}

/// The rustc arguments that make the link write what it read to `path`.
/// `-Xlinker` passes the path whole, where `-Wl,` would split it at a comma.
pub(crate) fn dependency_file_args(path: &Path) -> Result<[String; 2]> {
    let path = path
        .to_str()
        .context("the link dependency file path is not UTF-8")?;
    Ok([
        "-Clink-arg=-Xlinker".to_string(),
        format!("-Clink-arg=--dependency-file={path}"),
    ])
}

/// The prerequisites of the first rule of a linker dependency file, in the
/// Make syntax lld, GNU ld and mold write: `\ ` and `\#` escape, `$$` is
/// `$`, and a backslash before a newline continues the rule.
pub(crate) fn parse_dependency_file(text: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut chars = text.chars().peekable();
    let end_word = |word: &mut String, words: &mut Vec<String>| {
        if !word.is_empty() {
            words.push(std::mem::take(word));
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut run = 1;
                while chars.next_if_eq(&'\\').is_some() {
                    run += 1;
                }
                match chars.peek() {
                    Some(' ') => {
                        word.extend(std::iter::repeat_n('\\', run / 2));
                        if run % 2 == 1 {
                            chars.next();
                            word.push(' ');
                        }
                    }
                    Some('#') => {
                        chars.next();
                        word.extend(std::iter::repeat_n('\\', run - 1));
                        word.push('#');
                    }
                    Some('\n') => {
                        chars.next();
                        word.extend(std::iter::repeat_n('\\', run - 1));
                        end_word(&mut word, &mut words);
                    }
                    Some('\r') => {
                        chars.next();
                        chars.next_if_eq(&'\n');
                        word.extend(std::iter::repeat_n('\\', run - 1));
                        end_word(&mut word, &mut words);
                    }
                    _ => word.extend(std::iter::repeat_n('\\', run)),
                }
            }
            '$' if chars.next_if_eq(&'$').is_some() => word.push('$'),
            ' ' | '\t' | '\r' => end_word(&mut word, &mut words),
            '\n' => break,
            c => word.push(c),
        }
    }
    end_word(&mut word, &mut words);
    let Some(target) = words.iter().position(|word| word.ends_with(':')) else {
        bail!("the link dependency file has no rule");
    };
    let prerequisites = words.split_off(target + 1);
    if prerequisites.is_empty() {
        bail!("the link dependency file lists no input");
    }
    Ok(prerequisites)
}

/// What a link's dependency file names that the key already answers for,
/// or that the compile deletes.
pub(crate) struct ReadScope {
    cwd: PathBuf,
    /// rustc's output directory, where it puts the objects and the
    /// temporary directory it links and then deletes, and the invocation's
    /// temporary directory, which older releases used.
    transient_dirs: Vec<PathBuf>,
    /// The toolchain sysroot, whose files the rustc identity stands for.
    sysroot: Option<PathBuf>,
    /// `-L dependency=` and `-L crate=` directories, and `--extern` files:
    /// crates, which the key identifies.
    crate_dirs: Vec<PathBuf>,
    crate_files: Vec<PathBuf>,
}

impl ReadScope {
    /// Every path is compared resolved: [`canonical_prefix`] of the
    /// invocation's spelling.
    pub(crate) fn of(args: &RustcArgs, env: &InvocationEnv) -> Result<Self> {
        let cwd = env
            .cwd()
            .filter(|cwd| cwd.is_absolute())
            .context("the link has no absolute working directory")?
            .to_path_buf();
        let resolved = |path: &Path| canonical_prefix(&cwd.join(path));
        let out_dir = args
            .out_dir
            .clone()
            .or_else(|| args.output.as_deref().and_then(Path::parent).map(Path::to_path_buf))
            .unwrap_or_default();
        let transient_dirs = vec![resolved(&out_dir), resolved(env.temp_dir())];
        let crate_dirs = args
            .link_search
            .iter()
            .filter_map(|spec| {
                spec.strip_prefix("dependency=")
                    .or_else(|| spec.strip_prefix("crate="))
            })
            .map(|dir| resolved(Path::new(dir)))
            .collect();
        let crate_files = args
            .externs
            .iter()
            .filter_map(|dep| dep.path.as_deref())
            .map(resolved)
            .collect();
        Ok(Self {
            sysroot: super::get_rustc_sysroot_for(args, env).map(|root| resolved(&root)),
            cwd,
            transient_dirs,
            crate_dirs,
            crate_files,
        })
    }

    fn covered_by_key(&self, canonical: &Path) -> bool {
        self.sysroot
            .as_deref()
            .is_some_and(|root| canonical.starts_with(root))
            || self.crate_files.iter().any(|file| file == canonical)
            || canonical
                .parent()
                .is_some_and(|parent| self.crate_dirs.iter().any(|dir| dir == parent))
    }
}

/// `path` with its longest existing prefix resolved, so a file that is gone
/// still compares by the directory it was in.
fn canonical_prefix(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut prefix = path;
    loop {
        if let Ok(canonical) = std::fs::canonicalize(prefix) {
            return rest.iter().rev().fold(canonical, |path, part| path.join(part));
        }
        match (prefix.parent(), prefix.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                prefix = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The inputs a link read that its key does not already cover, each with
/// its digest, as the dependency file spelled them. Relative paths stay
/// relative to the working directory, as the linker read them.
///
/// A listed file the link deleted is one of rustc's own objects when it was
/// in a transient directory; anywhere else, the read set is not known.
pub(crate) fn record(
    listed: &[String],
    scope: &ReadScope,
    hash: impl Fn(&Path) -> Result<String>,
) -> Result<Vec<LinkReadInput>> {
    let mut seen = HashSet::new();
    let mut inputs = Vec::new();
    for spelled in listed {
        if !seen.insert(spelled.as_str()) {
            continue;
        }
        let path = scope.cwd.join(spelled);
        let canonical = canonical_prefix(&path);
        if !path.exists() {
            if scope
                .transient_dirs
                .iter()
                .any(|dir| canonical.starts_with(dir))
            {
                continue;
            }
            bail!("the link read {spelled}, which no longer exists");
        }
        if scope.covered_by_key(&canonical) {
            continue;
        }
        let digest = hash(Path::new(spelled))
            .with_context(|| format!("hashing {spelled}, which the link read"))?;
        inputs.push(LinkReadInput {
            path: spelled.clone(),
            digest,
        });
    }
    Ok(inputs)
}

/// Why `inputs` no longer describe what the link would read, or `None`
/// when every one still has its digest.
pub(crate) fn first_change(
    inputs: &[LinkReadInput],
    hash: impl Fn(&Path) -> Result<String>,
) -> Option<String> {
    for input in inputs {
        match hash(Path::new(&input.path)) {
            Ok(digest) if digest == input.digest => {}
            Ok(_) => return Some(format!("{} changed", input.path)),
            Err(error) => return Some(format!("{}: {error:#}", input.path)),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rustc(extra: &[&str]) -> RustcArgs {
        let mut argv = vec!["rustc", "--crate-name", "linked", "--crate-type", "bin", "main.rs"];
        argv.extend_from_slice(extra);
        RustcArgs::parse(&argv.iter().map(|arg| arg.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn only_a_driver_link_without_its_own_dependency_file_is_admitted() {
        for admitted in [
            &[][..],
            &["-Clinker=/opt/chromium-build/scripts/rust-host-linker"],
            &["-Clinker=clang-18"],
            &["-Clinker=x86_64-linux-gnu-gcc"],
            &["-Clinker=ld", "-Clinker-flavor=gnu-cc"],
        ] {
            assert!(admits(&rustc(admitted)), "{admitted:?} links through a driver");
        }
        for refused in [
            &["-Clinker=ld.lld"][..],
            &["-Clinker=rust-lld"],
            &["-Clinker=/usr/bin/x86_64-linux-gnu-ld"],
            &["-Clinker=ld"],
            &["-Clinker-flavor=ld.lld"],
            &["-Clink-arg=-Wl,--dependency-file=own.d"],
            &["-Clink-args=-Xlinker --dependency-file=own.d"],
        ] {
            assert!(!admits(&rustc(refused)), "{refused:?} must not be admitted");
        }
    }

    #[test]
    fn the_dependency_file_path_is_passed_whole() {
        let args = dependency_file_args(Path::new("/tmp/a,b c/link.d")).unwrap();
        assert_eq!(
            args,
            [
                "-Clink-arg=-Xlinker".to_string(),
                "-Clink-arg=--dependency-file=/tmp/a,b c/link.d".to_string(),
            ]
        );
    }

    #[test]
    fn dependency_files_parse_as_each_linker_writes_them() {
        let lld = "out/bin: \\\n /usr/lib/Scrt1.o \\\n obj/with\\ space.o \\\n obj/hash\\#.o \\\n obj/dollar$$.o\n\n/usr/lib/Scrt1.o:\n";
        assert_eq!(
            parse_dependency_file(lld).unwrap(),
            ["/usr/lib/Scrt1.o", "obj/with space.o", "obj/hash#.o", "obj/dollar$.o"]
        );
        let gnu = "out/bin: \\\n  /sysroot/lib/libc.so \\\n  /sysroot/lib/libc.so \\\n  /sysroot/lib/libfoo_real.so\n\n/sysroot/lib/libc.so:\n";
        assert_eq!(
            parse_dependency_file(gnu).unwrap(),
            ["/sysroot/lib/libc.so", "/sysroot/lib/libc.so", "/sysroot/lib/libfoo_real.so"]
        );
        let mold = "out/bin: /a.o /b.so rel.o\n\n/a.o:\n\n/b.so:\n";
        assert_eq!(parse_dependency_file(mold).unwrap(), ["/a.o", "/b.so", "rel.o"]);
        let backslashes = "t: a\\\\\\ b c\\\\ d\n";
        assert_eq!(parse_dependency_file(backslashes).unwrap(), ["a\\ b", "c\\", "d"]);
    }

    #[test]
    fn an_empty_or_ruleless_dependency_file_is_refused() {
        for text in ["", "\n", "out/bin:\n", "out/bin: \\\n\n", "no rule here\n"] {
            assert!(parse_dependency_file(text).is_err(), "{text:?}");
        }
    }

    #[cfg(unix)]
    fn scope_in(root: &Path, args: &RustcArgs) -> ReadScope {
        let env = InvocationEnv::from_parts(
            std::iter::empty::<(&str, std::ffi::OsString)>(),
            Some(root.to_path_buf()),
            None,
            root.join("tmp"),
        );
        ReadScope::of(args, &env).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_read_set_keeps_what_the_key_does_not_cover_as_it_was_spelled() {
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        for dir in ["out", "deps", "sysroot/lib", "native", "tmp"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in ["deps/libdep.rlib", "sysroot/lib/libstd.rlib", "native/libc.so", "native/extern.rlib"] {
            std::fs::write(root.join(file), file).unwrap();
        }
        std::os::unix::fs::symlink(root.join("native/libc.so"), root.join("sysroot/lib/libc.so")).unwrap();
        let args = rustc(&[
            "-o",
            "out/linked",
            "-L",
            "dependency=deps",
            "--extern",
            &format!("ext={}", root.join("native/extern.rlib").display()),
            "--sysroot",
            &root.join("sysroot").display().to_string(),
        ]);
        let scope = scope_in(&root, &args);
        let listed: Vec<String> = [
            "out/rustcAbC123/symbols.o",
            "out/linked.linked.0.rcgu.o",
            "tmp/rustcOld/list",
            "deps/libdep.rlib",
            &root.join("sysroot/lib/libstd.rlib").display().to_string(),
            &root.join("sysroot/lib/libc.so").display().to_string(),
            &root.join("native/extern.rlib").display().to_string(),
            "native/libc.so",
            "native/libc.so",
        ]
        .iter()
        .map(|path| path.to_string())
        .collect();
        let hashed = std::cell::RefCell::new(Vec::new());
        let inputs = record(&listed, &scope, |path| {
            hashed.borrow_mut().push(path.to_path_buf());
            Ok(format!("digest of {}", path.display()))
        })
        .unwrap();
        let paths: Vec<&str> = inputs.iter().map(|input| input.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                root.join("sysroot/lib/libc.so").display().to_string().as_str(),
                "native/libc.so",
            ],
            "a sysroot symlink to a file outside it is a read the toolchain does not pin"
        );
        assert_eq!(hashed.borrow().len(), 2);

        let gone = vec!["native/vanished.so".to_string()];
        assert!(record(&gone, &scope, |_| Ok(String::new())).is_err());
    }

    #[test]
    fn a_read_set_holds_until_a_file_changes_or_goes() {
        let inputs = vec![
            LinkReadInput { path: "/a".into(), digest: "1".into() },
            LinkReadInput { path: "/b".into(), digest: "2".into() },
        ];
        let digests = |a: &'static str, b: Option<&'static str>| {
            move |path: &Path| match (path.to_str(), b) {
                (Some("/a"), _) => Ok(a.to_string()),
                (Some("/b"), Some(b)) => Ok(b.to_string()),
                _ => bail!("not found"),
            }
        };
        assert_eq!(first_change(&inputs, digests("1", Some("2"))), None);
        assert_eq!(first_change(&inputs, digests("1", Some("3"))), Some("/b changed".to_string()));
        assert!(first_change(&inputs, digests("1", None)).unwrap().starts_with("/b: "));
        assert_eq!(first_change(&inputs, digests("0", Some("2"))), Some("/a changed".to_string()));
    }
}
