//! The include directories built into a compiler, from `cc -E -v`.
//!
//! A header that appears in one of them can hide the header a unit read, and
//! nothing on the command line names them: they follow from the compiler, the
//! language, the target, the sysroot and the environment. So the compiler is
//! asked, once per probe record, with the unit's own flags.

use crate::invocation::{CompilerCommand, InvocationEnv};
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

/// Variables that name directories of the build's own. The caller knows them
/// and where they are searched.
const NAMED_BY_THE_BUILD: [&str; 5] =
    ["CPATH", "C_INCLUDE_PATH", "CPLUS_INCLUDE_PATH", "OBJC_INCLUDE_PATH", "OBJCPLUS_INCLUDE_PATH"];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BuiltinIncludeDirs {
    /// In search order, as the compiler spells them.
    pub searched: Vec<SearchedDir>,
    /// Where the names behind the list led when it was printed, `None` for one
    /// that did not exist: a directory the compiler left out for that reason
    /// joins the search when it appears. GCC prints its own directories by
    /// their real path, so a link among them shows only here.
    places: Vec<(String, Option<String>)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SearchedDir {
    pub path: String,
    /// Searched for `Name/Header.h` in `Name.framework`, never for a plain
    /// path.
    pub framework: bool,
}

impl BuiltinIncludeDirs {
    /// `None` when the compiler cannot be run this way or does not print the
    /// list; the caller must then not rely on one.
    pub(super) fn ask(compiler: &str, probe: &IncludeProbe, env: &InvocationEnv) -> Option<Self> {
        let dir = tempfile::tempdir_in(env.temp_dir()).ok()?;
        let source = dir.path().join("probe").with_extension(&probe.extension);
        std::fs::write(&source, "").ok()?;
        let conventional = places(conventional_names(&probe.args, None), env);
        let mut command = CompilerCommand::new(env, compiler).ok()?;
        for name in NAMED_BY_THE_BUILD {
            command.env_remove(name);
        }
        let output = command
            .env("LC_ALL", "C")
            .args(&probe.args)
            .arg("-v")
            .arg(&source)
            .output()
            .ok()?;
        if !output.status.success() {
            log::debug!("{compiler} -E -v exited {}; no built-in include list", output.status);
            return None;
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let Some((searched, absent)) = parse(&stderr) else {
            log::debug!("{compiler} -E -v printed no include search list");
            return None;
        };
        // Changed while the compiler looked: which one it saw is unknown.
        if places(conventional_names(&probe.args, None), env) != conventional {
            return None;
        }
        // What the compiler called missing was missing, whatever is there now.
        let mut places = places(conventional_names(&probe.args, multiarch(&stderr).as_deref()), env);
        places.extend(absent.into_iter().map(|name| (name, None)));
        Some(Self { searched, places })
    }

    /// Whether the compiler would still print the same list. A relative name
    /// is under the invocation's directory, which the record is keyed by.
    pub(super) fn is_current(&self, env: &InvocationEnv) -> bool {
        self.places.iter().all(|(name, then)| place(name, env) == *then)
    }
}

fn places(names: Vec<String>, env: &InvocationEnv) -> Vec<(String, Option<String>)> {
    names
        .into_iter()
        .map(|name| {
            let place = place(&name, env);
            (name, place)
        })
        .collect()
}

fn place(name: &str, env: &InvocationEnv) -> Option<String> {
    let path = env.resolve(Path::new(name))?.canonicalize().ok()?;
    Some(path.to_string_lossy().into_owned())
}

/// The names GCC and Clang build their list from on a system that follows the
/// usual layout, below the sysroot the arguments give.
fn conventional_names(args: &[String], multiarch: Option<&str>) -> Vec<String> {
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
    names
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

/// The directories `-v` lists, and the ones it says it left out because they
/// do not exist. `None` without a complete list.
fn parse(stderr: &str) -> Option<(Vec<SearchedDir>, Vec<String>)> {
    let mut searched = Vec::new();
    let mut absent = Vec::new();
    let mut listing = false;
    for line in stderr.lines() {
        if let Some(name) = line
            .strip_prefix("ignoring nonexistent directory \"")
            .and_then(|rest| rest.strip_suffix('"'))
        {
            absent.push(name.to_string());
        } else if line.starts_with("#include ") && line.ends_with(" search starts here:") {
            // Clang prints the `<...>` heading only when something follows it.
            listing = true;
        } else if line.starts_with("End of search list.") {
            return listing.then_some((searched, absent));
        } else if listing
            && let Some(name) = line.strip_prefix(' ')
        {
            let framework = name.strip_suffix(" (framework directory)");
            searched.push(SearchedDir {
                path: framework.unwrap_or(name).to_string(),
                framework: framework.is_some(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const GCC: &str = "\
 /usr/libexec/gcc/x86_64-linux-gnu/13/cc1 -E -quiet -v -imultiarch x86_64-linux-gnu /dev/null
ignoring nonexistent directory \"/usr/local/include/x86_64-linux-gnu\"
ignoring duplicate directory \"/usr/include/x86_64-linux-gnu\"
#include \"...\" search starts here:
#include <...> search starts here:
 /usr/lib/gcc/x86_64-linux-gnu/13/include
 /usr/local/include
 /usr/include
End of search list.
";
    const APPLE: &str = "\
Apple clang version 17.0.0
Target: arm64-apple-darwin25.0.0
#include \"...\" search starts here:
#include <...> search starts here:
 /usr/local/include
 /Library/Developer/CommandLineTools/SDKs/MacOSX.sdk/usr/include
 /Library/Developer/CommandLineTools/SDKs/MacOSX.sdk/System/Library/Frameworks (framework directory)
End of search list.
";

    #[test]
    fn the_list_keeps_its_order_and_names_what_was_missing() {
        let plain = |path: &str| SearchedDir { path: path.to_string(), framework: false };
        let (searched, absent) = parse(GCC).unwrap();
        assert_eq!(
            searched,
            ["/usr/lib/gcc/x86_64-linux-gnu/13/include", "/usr/local/include", "/usr/include"].map(plain)
        );
        assert_eq!(absent, ["/usr/local/include/x86_64-linux-gnu"]);
        let (searched, absent) = parse(APPLE).unwrap();
        assert_eq!(
            searched,
            [
                plain("/usr/local/include"),
                plain("/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk/usr/include"),
                SearchedDir {
                    path: "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk/System/Library/Frameworks".to_string(),
                    framework: true,
                },
            ]
        );
        assert!(absent.is_empty());
    }

    #[test]
    fn an_empty_list_is_a_list_and_a_cut_off_one_is_not() {
        let end = "#include <...> search starts here:\nEnd of search list.\n";
        assert_eq!(parse(end), Some((vec![], vec![])), "GCC with -nostdinc");
        let end = "#include \"...\" search starts here:\nEnd of search list.\n";
        assert_eq!(parse(end), Some((vec![], vec![])), "Clang with -nostdinc");
        assert_eq!(parse(""), None);
        assert_eq!(parse("End of search list.\n"), None);
        assert_eq!(parse(&GCC[..GCC.find("End of").unwrap()]), None);
    }

    #[test]
    fn the_target_directory_comes_from_either_compiler() {
        assert_eq!(multiarch(GCC).as_deref(), Some("x86_64-linux-gnu"));
        let clang = "clang version 18\nTarget: aarch64-unknown-linux-musl\n";
        assert_eq!(multiarch(clang).as_deref(), Some("aarch64-linux-musl"));
        assert_eq!(multiarch(APPLE), None);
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
                BuiltinIncludeDirs::ask(compiler, &probe, &env)
            };
            let under_root = |dirs: &BuiltinIncludeDirs| {
                dirs.searched
                    .iter()
                    .filter_map(|dir| Path::new(&dir.path).canonicalize().ok())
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
