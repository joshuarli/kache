//! The order in which a compiler searches for headers, from `cc -E -v`.
//!
//! A header that appears in one directory can hide the header a unit read from
//! another. The directories built into the compiler follow from its version,
//! the language, the target, the sysroot and the environment, and a
//! configuration file, `CCC_OVERRIDE_OPTIONS` or `COMPILER_PATH` puts some
//! between those that the build names. So the compiler is asked, once per probe
//! record, with the unit's own flags.
//!
//! The directories that the build names are left out of the question, or every
//! list of them would need a probe. An empty directory stands for all that one
//! flag or variable names, and shows where they are searched.

use crate::invocation::{CompilerCommand, InvocationEnv};
use super::config_files::{ConfigInputs, config_file_flags};
use deser::{Deserialize, Serialize};
use std::path::Path;

/// The flags to ask with, and what to preprocess.
pub(crate) struct IncludeProbe {
    /// The unit's preprocessor arguments, without its source and without the
    /// directories it names itself.
    pub args: Vec<String>,
    /// The source's extension, which selects the language as it does for the
    /// unit: `g++` reads a `.c` file as C++.
    pub extension: String,
}

/// The flags and variables that name directories of the build's own, in the
/// order that is usual. The caller knows the directories. A compile reads one
/// of the last four variables, which follows from its language.
const NAMED_BY_THE_BUILD: [&str; 9] = [
    "-iquote", "-I", "CPATH", "-isystem", "C_INCLUDE_PATH", "CPLUS_INCLUDE_PATH", "OBJC_INCLUDE_PATH",
    "OBJCPLUS_INCLUDE_PATH", "-idirafter",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IncludeOrder {
    pub searched: Vec<Searched>,
    /// `<name>` starts here; the ones before are for `"name"` alone.
    pub angled: usize,
    /// Where the names behind the list led when it was printed, `None` for one
    /// that did not exist: a directory the compiler left out for that reason
    /// joins the search when it appears. GCC prints its own directories by
    /// their real path, so a link among them shows only here.
    places: Vec<(String, Option<String>)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Searched {
    /// A directory, as the compiler spells it.
    Dir(String),
    /// Searched for `Name/Header.h` in `Name.framework`, never for a plain
    /// path.
    Framework(String),
    /// All that this flag or variable names.
    Named(String),
}

/// The usual order, for a compiler that did not say.
impl Default for IncludeOrder {
    fn default() -> Self {
        let searched = NAMED_BY_THE_BUILD.map(|name| Searched::Named(name.to_string())).to_vec();
        Self { searched, angled: 1, places: Vec::new() }
    }
}

impl IncludeOrder {
    /// `None` when the compiler cannot be run this way or does not print the
    /// list; the caller must then not rely on one.
    pub(super) fn ask(compiler: &str, probe: &IncludeProbe, env: &InvocationEnv, config: Option<&ConfigInputs>) -> Option<Self> {
        let dir = tempfile::tempdir_in(env.temp_dir()).ok()?;
        let source = dir.path().join("probe").with_extension(&probe.extension);
        std::fs::write(&source, "").ok()?;
        let conventional = places(conventional_names(&probe.args, None, env)?, env)?;
        if config.is_some_and(|inputs| !inputs.is_current()) { return None; }
        let config_places = places(config_names(config)?, env)?;
        let mut command = CompilerCommand::new(env, compiler).ok()?;
        for name in NAMED_BY_THE_BUILD {
            let mark = dir.path().join(name);
            std::fs::create_dir(&mark).ok()?;
            if name.starts_with('-') {
                command.arg(name).arg(&mark);
            } else {
                command.env(name, &mark);
            }
        }
        let output = command
            .env("LC_ALL", "C")
            .args(&probe.args)
            .arg("-v")
            .arg(&source)
            .output()
            .ok()?;
        if !output.status.success() {
            log::debug!("{compiler} -E -v exited {}; no include search list", output.status);
            return None;
        }
        let stderr = std::str::from_utf8(&output.stderr).ok()?;
        if ConfigInputs::from_driver_output(&stderr).ok()?.as_ref() != config
            || config.is_some_and(|inputs| !inputs.is_current())
            || places(config_names(config)?, env)? != config_places
        {
            return None;
        }
        let Some(Printed { searched, angled, absent, repeated }) = parse(&stderr, dir.path()) else {
            log::debug!("{compiler} -E -v printed no include search list");
            return None;
        };
        // Changed while the compiler looked: which one it saw is unknown.
        if places(conventional_names(&probe.args, None, env)?, env)? != conventional {
            return None;
        }
        // What the compiler called missing was missing, whatever is there now.
        let mut places = places(conventional_names(&probe.args, multiarch(&stderr).as_deref(), env)?, env)?;
        places.extend(config_places);
        places.extend(absent.into_iter().map(|name| (name, None)));
        // A link to a directory that is listed is searched once either of the
        // two leads elsewhere.
        for name in repeated {
            let repeated = place(&name, env)?;
            let mut same = Vec::new();
            for dir in &searched {
                if let Searched::Dir(listed) | Searched::Framework(listed) = dir {
                    let target = place(listed, env)?;
                    if target == repeated {
                        same.push((listed.clone(), target));
                    }
                }
            }
            if repeated.is_none() || same.is_empty() {
                return None;
            }
            places.extend(same);
            places.push((name, repeated));
        }
        Some(Self { searched, angled, places })
    }

    /// Whether the compiler would still print the same list. A relative name
    /// is under the invocation's directory, which the record is keyed by.
    pub(super) fn is_current(&self, env: &InvocationEnv) -> bool {
        self.places.iter().all(|(name, then)| place(name, env).as_ref() == Some(then))
    }
}

fn config_names(config: Option<&ConfigInputs>) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for file in config.into_iter().flat_map(ConfigInputs::files) {
        let flags = config_file_flags(Path::new(file)).ok()?;
        let mut args = flags.iter();
        while let Some(arg) = args.next() {
            if ["-iframeworkwithsysroot", "-iwithsysroot", "-iwithprefix", "-iprefix", "-Wp,"]
                .iter().any(|flag| arg.starts_with(flag)) { return None; }
            let flags = ["-stdlib++-isystem", "-cxx-isystem", "-iframework", "-idirafter", "-isystem-after", "-isystem", "-iquote", "-I", "-F"];
            if matches!(arg.as_str(), "-Xclang" | "-Xpreprocessor") {
                let forwarded = args.next()?;
                if flags.iter().any(|flag| forwarded.starts_with(flag)) { return None; }
                continue;
            }
            let Some(flag) = flags.into_iter().find(|flag| arg.starts_with(flag)) else { continue };
            let suffix = &arg[flag.len()..];
            let value = if suffix.is_empty() { args.next()?.as_str() } else { suffix };
            if value.starts_with('@') { return None; }
            let base = Path::new(file).parent()?.to_str()?;
            let value = value.replace("<CFGDIR>", base);
            if value.starts_with('=') || value.starts_with("$SYSROOT") { return None; }
            names.push(value);
        }
    }
    Some(names)
}

fn places(names: Vec<String>, env: &InvocationEnv) -> Option<Vec<(String, Option<String>)>> {
    names
        .into_iter()
        .map(|name| {
            let place = place(&name, env)?;
            Some((name, place))
        })
        .collect()
}

fn place(name: &str, env: &InvocationEnv) -> Option<Option<String>> {
    let Some(path) = env.resolve(Path::new(name)).and_then(|path| path.canonicalize().ok()) else {
        return Some(None);
    };
    Some(Some(path.to_str()?.to_owned()))
}

/// The names GCC and Clang build their list from on a system that follows the
/// usual layout, below the sysroot the arguments give, and the ones GCC looks
/// for beside the programs in `COMPILER_PATH`.
fn conventional_names(args: &[String], multiarch: Option<&str>, env: &InvocationEnv) -> Option<Vec<String>> {
    let mut sysroot = "";
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--sysroot" || arg == "-isysroot" {
            sysroot = rest.next().map_or("", String::as_str);
        } else if let Some(value) = arg.strip_prefix("--sysroot=") {
            sysroot = value;
        }
    }
    let sysroot = sysroot.trim_end_matches('/');
    let mut names = Vec::new();
    for dir in ["/usr/local/include", "/usr/include", "/include"] {
        names.push(format!("{sysroot}{dir}"));
        names.extend(multiarch.map(|triple| format!("{sysroot}{dir}/{triple}")));
    }
    for beside in env.var_os("COMPILER_PATH").iter().flat_map(std::env::split_paths) {
        for dir in ["include", "include-fixed"] {
            names.push(beside.join(dir).to_str()?.to_owned());
        }
    }
    Some(names)
}

/// The Debian-style directory name of the target. GCC prints it. Clang leaves
/// a directory out without a word when it is missing, so the name comes from
/// the target it prints, without the vendor.
fn multiarch(stderr: &str) -> Option<String> {
    if let Some((_, rest)) = stderr.split_once(" -imultiarch ") {
        return rest.split_whitespace().next().map(str::to_string);
    }
    let triple = stderr.lines().find_map(|line| line.strip_prefix("Target: "))?;
    let parts = triple.trim().split('-').collect::<Vec<_>>();
    match parts[..] {
        [arch, _vendor, system, environment] => Some(format!("{arch}-{system}-{environment}")),
        _ => None,
    }
}

/// What `-v` says of the search.
#[derive(Debug, PartialEq, Eq)]
struct Printed {
    searched: Vec<Searched>,
    /// How many of them come before the ones for `<name>`.
    angled: usize,
    /// Left out because they do not exist.
    absent: Vec<String>,
    /// Left out because the list has them under another name.
    repeated: Vec<String>,
}

/// `marks` holds the directories that stand for others. `None` without a
/// complete list, or when one is missing that every compile searches.
fn parse(stderr: &str, marks: &Path) -> Option<Printed> {
    let mut searched = Vec::new();
    let mut angled = None;
    let mut absent = Vec::new();
    let mut repeated = Vec::new();
    let mut listing = false;
    for line in stderr.lines() {
        let ignored = |why: &str| line.strip_prefix(why)?.strip_prefix(" directory \"")?.strip_suffix('"');
        if let Some(name) = ignored("ignoring nonexistent") {
            absent.push(name.to_string());
        } else if let Some(name) = ignored("ignoring duplicate") {
            repeated.push(name.to_string());
        } else if line.starts_with("#include ") && line.ends_with(" search starts here:") {
            listing = true;
            if line.starts_with("#include <") {
                angled = Some(searched.len());
            }
        } else if line.starts_with("End of search list.") {
            let marked = |name: &&str| searched.contains(&Searched::Named(name.to_string()));
            let all = NAMED_BY_THE_BUILD.iter().filter(|name| !name.ends_with("_INCLUDE_PATH")).all(marked);
            return angled.filter(|_| all).map(|angled| Printed { searched, angled, absent, repeated });
        } else if listing
            && let Some(name) = line.strip_prefix(' ')
        {
            searched.push(if let Some(name) = name.strip_suffix(" (framework directory)") {
                Searched::Framework(name.to_string())
            } else if let Ok(name) = Path::new(name).strip_prefix(marks) {
                Searched::Named(name.to_string_lossy().into_owned())
            } else {
                Searched::Dir(name.to_string())
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn non_utf8_symlink_targets_cannot_be_mistaken_for_missing_directories() {
        use std::os::unix::ffi::OsStrExt;
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join(std::ffi::OsStr::from_bytes(b"target\xff"));
        std::fs::create_dir(&target).unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let env = InvocationEnv::capture();
        assert_eq!(place(link.to_str().unwrap(), &env), None);
        assert_eq!(place(root.path().join("missing").to_str().unwrap(), &env), Some(None));
    }

    const GCC: &str = "\
 /usr/libexec/gcc/x86_64-linux-gnu/13/cc1 -E -quiet -v -imultiarch x86_64-linux-gnu /dev/null
ignoring nonexistent directory \"/usr/local/include/x86_64-linux-gnu\"
ignoring duplicate directory \"/usr/include/x86_64-linux-gnu\"
#include \"...\" search starts here:
 /tmp/marks/-iquote
#include <...> search starts here:
 /tmp/marks/-I
 /tmp/marks/CPATH
 /opt/tools/include
 /tmp/marks/-isystem
 /tmp/marks/C_INCLUDE_PATH
 /usr/lib/gcc/x86_64-linux-gnu/13/include
 /usr/include
 /tmp/marks/-idirafter
End of search list.
";
    const APPLE: &str = "\
Apple clang version 17.0.0
Target: arm64-apple-darwin25.0.0
#include \"...\" search starts here:
 /etc/quoted
 /tmp/marks/-iquote
#include <...> search starts here:
 /tmp/marks/-I
 /tmp/marks/CPATH
 /tmp/marks/-isystem
 /tmp/marks/CPLUS_INCLUDE_PATH
 /Library/Developer/CommandLineTools/SDKs/MacOSX.sdk/usr/include
 /Library/Developer/CommandLineTools/SDKs/MacOSX.sdk/System/Library/Frameworks (framework directory)
 /tmp/marks/-idirafter
End of search list.
";

    fn parsed(stderr: &str) -> Option<Printed> {
        parse(stderr, Path::new("/tmp/marks"))
    }

    #[test]
    fn the_list_keeps_its_order_and_names_what_was_missing() {
        let dir = |path: &str| Searched::Dir(path.to_string());
        let named = |name: &str| Searched::Named(name.to_string());
        let Printed { searched, angled, absent, repeated } = parsed(GCC).unwrap();
        assert_eq!(
            searched,
            [
                named("-iquote"),
                named("-I"),
                named("CPATH"),
                dir("/opt/tools/include"),
                named("-isystem"),
                named("C_INCLUDE_PATH"),
                dir("/usr/lib/gcc/x86_64-linux-gnu/13/include"),
                dir("/usr/include"),
                named("-idirafter"),
            ]
        );
        assert_eq!(angled, 1);
        assert_eq!(absent, ["/usr/local/include/x86_64-linux-gnu"]);
        assert_eq!(repeated, ["/usr/include/x86_64-linux-gnu"]);
        let Printed { searched, angled, absent, repeated } = parsed(APPLE).unwrap();
        let sdk = "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk";
        assert_eq!(
            searched,
            [
                dir("/etc/quoted"),
                named("-iquote"),
                named("-I"),
                named("CPATH"),
                named("-isystem"),
                named("CPLUS_INCLUDE_PATH"),
                dir(&format!("{sdk}/usr/include")),
                Searched::Framework(format!("{sdk}/System/Library/Frameworks")),
                named("-idirafter"),
            ]
        );
        assert_eq!(angled, 2);
        assert!(absent.is_empty() && repeated.is_empty());
    }

    #[test]
    fn a_list_without_its_end_or_one_of_the_marks_is_none() {
        assert_eq!(parsed(""), None);
        assert_eq!(parsed("End of search list.\n"), None);
        assert_eq!(parsed(&GCC[..GCC.find("End of").unwrap()]), None);
        for name in ["-iquote", "-I", "CPATH", "-isystem", "-idirafter"] {
            assert_eq!(parsed(&GCC.replace(&format!(" /tmp/marks/{name}\n"), "")), None, "{name}");
        }
        assert!(parsed(&GCC.replace(" /tmp/marks/C_INCLUDE_PATH\n", "")).is_some());
    }

    #[test]
    fn the_target_directory_comes_from_either_compiler() {
        assert_eq!(multiarch(GCC).as_deref(), Some("x86_64-linux-gnu"));
        let clang = "clang version 18\nTarget: aarch64-unknown-linux-musl\n";
        assert_eq!(multiarch(clang).as_deref(), Some("aarch64-linux-musl"));
        assert_eq!(multiarch(APPLE), None);
    }

    #[cfg(unix)]
    #[test]
    fn clang_config_symlink_changes_invalidate_the_search() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let first = root.join("first");
        let second = root.join("second");
        let link = root.join("link");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::fs::write(first.join("value.h"), "first\n").unwrap();
        std::fs::write(second.join("value.h"), "second\n").unwrap();
        std::os::unix::fs::symlink(&first, &link).unwrap();
        let config = root.join("flags.cfg");
        std::fs::write(&config, format!("-I {}\n-isystem {}\n", link.display(), first.display())).unwrap();
        let env = InvocationEnv::capture();
        if env.resolve_program(Path::new("clang")).is_none() {
            eprintln!("skipping: clang unavailable");
            return;
        }
        let arg = format!("--config={}", config.display());
        let probe = IncludeProbe { args: vec!["-E".into(), arg.clone()], extension: "c".into() };
        let source = root.join("unit.c");
        std::fs::write(&source, "#include <value.h>\n").unwrap();
        let output = || std::process::Command::new("clang").arg(&arg).arg("-E").arg(&source).output().unwrap();
        let first_output = output();
        assert!(first_output.status.success());
        assert!(String::from_utf8_lossy(&first_output.stdout).contains("first"));
        let dry = std::process::Command::new("clang").arg("-###").arg(&arg).arg("-c").arg(&source).output().unwrap();
        let inputs = ConfigInputs::from_driver_output(&String::from_utf8_lossy(&dry.stderr)).unwrap();
        let order = IncludeOrder::ask("clang", &probe, &env, inputs.as_ref()).unwrap();
        assert!(order.is_current(&env));
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&second, &link).unwrap();
        let second_output = output();
        assert!(second_output.status.success());
        assert!(String::from_utf8_lossy(&second_output.stdout).contains("second"));
        assert!(!order.is_current(&env));
        std::fs::write(&config, "-DCHANGED\n").unwrap();
        assert!(IncludeOrder::ask("clang", &probe, &env, inputs.as_ref()).is_none());
    }

    #[test]
    fn config_include_names_and_unsupported_flags() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("flags.cfg");
        std::fs::write(&config, "-I first\n-isystemsecond\n-iquote <CFGDIR>/quoted\n").unwrap();
        let output = format!("Configuration file: {}\n", config.display());
        let inputs = ConfigInputs::from_driver_output(&output).unwrap().unwrap();
        assert_eq!(config_names(Some(&inputs)).unwrap(), ["first", "second", &format!("{}/quoted", root.path().display())]);
        for flag in ["-Xclang -Ihidden", "-Wp,-Ihidden", "-I=hidden", "-iwithsysroot hidden", "-I @includes"] {
            std::fs::write(&config, flag).unwrap();
            let inputs = ConfigInputs::from_driver_output(&output).unwrap().unwrap();
            assert!(config_names(Some(&inputs)).is_none(), "{flag}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn config_changed_during_include_probe_is_rejected() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("flags.cfg");
        std::fs::write(&config, "-I first\n").unwrap();
        let output = format!("Configuration file: {}\n", config.display());
        let inputs = ConfigInputs::from_driver_output(&output).unwrap().unwrap();
        let driver = root.path().join("driver");
        std::fs::write(&driver, "#!/bin/sh\nif [ \"$MUTATE\" = yes ]; then printf '%s\\n' '-I second' > \"$CONFIG\"; fi\nprintf 'Configuration file: %s\\n#include <...> search starts here:\\n' \"$CONFIG\" >&2\nfor arg do if [ -d \"$arg\" ]; then printf ' %s\\n' \"$arg\" >&2; fi; done\nprintf ' %s\\nEnd of search list.\\n' \"$CPATH\" >&2\n").unwrap();
        std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = |mutation| InvocationEnv::from_parts(
            [("CONFIG", config.as_os_str()), ("MUTATE", std::ffi::OsStr::new(mutation))],
            Some(root.path().into()), None, root.path().into(),
        );
        let probe = IncludeProbe { args: vec!["-E".into()], extension: "c".into() };
        assert!(IncludeOrder::ask(driver.to_str().unwrap(), &probe, &env("no"), Some(&inputs)).is_some());
        assert!(IncludeOrder::ask(driver.to_str().unwrap(), &probe, &env("yes"), Some(&inputs)).is_none());
        assert!(!inputs.is_current());
    }

    /// Ask the installed compilers under a sysroot of the test's own.
    #[cfg(unix)]
    #[test]
    fn a_compilers_list_follows_its_flags_and_expires_when_a_place_changes() {
        for compiler in ["gcc", "clang"] {
            let env = InvocationEnv::capture();
            let root = tempfile::tempdir().unwrap();
            let root = root.path().canonicalize().unwrap();
            for dir in ["usr/include", "usr/local", "other"] {
                std::fs::create_dir_all(root.join(dir)).unwrap();
            }
            let ask = |flags: &[&str], extension: &str| {
                let mut args = vec!["-E".to_string(), format!("--sysroot={}", root.display())];
                args.extend(flags.iter().map(ToString::to_string));
                let probe = IncludeProbe { args, extension: extension.to_string() };
                let dry = std::process::Command::new(compiler).arg("-###").args(&probe.args).arg("-x").arg(extension).arg("/dev/null").output().ok()?;
                let inputs = ConfigInputs::from_driver_output(&String::from_utf8_lossy(&dry.stderr)).ok()?;
                IncludeOrder::ask(compiler, &probe, &env, inputs.as_ref())
            };
            let under_root = |dirs: &IncludeOrder| {
                dirs.searched
                    .iter()
                    .filter_map(|dir| match dir {
                        Searched::Dir(path) => Path::new(path).canonicalize().ok(),
                        _ => None,
                    })
                    .filter_map(|dir| dir.strip_prefix(&root).ok().map(Path::to_path_buf))
                    .collect::<Vec<_>>()
            };
            let Some(dirs) = ask(&[], "c") else {
                // Not installed, or one that has no sysroot (Apple's gcc).
                eprintln!("skipped: {compiler} lists no directories here");
                continue;
            };
            if !under_root(&dirs).contains(&"usr/include".into()) {
                eprintln!("skipped: {compiler} does not search a plain sysroot");
                continue;
            }
            assert!(dirs.is_current(&env), "{compiler}");
            assert!(under_root(&ask(&["-nostdinc"], "c").unwrap()).is_empty(), "{compiler}");
            assert!(ask(&["-no-such-option-exists"], "c").is_none(), "{compiler}");

            let local = root.join("usr/local/include");
            std::os::unix::fs::symlink("../../other", &local).unwrap();
            assert!(!dirs.is_current(&env), "{compiler}: a directory appeared");
            let linked = ask(&[], "c").unwrap();
            assert!(under_root(&linked).contains(&"other".into()), "{compiler}");
            std::fs::remove_file(&local).unwrap();
            std::os::unix::fs::symlink("../include", &local).unwrap();
            assert!(!linked.is_current(&env), "{compiler}: a link leads elsewhere");
        }
    }
}
