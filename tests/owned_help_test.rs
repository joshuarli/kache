use std::process::Command;

mod common;

const FOOTER: &str = "Maintained by Joshua Li: https://github.com/joshuarli/kache\n\
Bugs and features: TODO.md in that repository (follow its AGENTS.md), or its issue tracker.\n\
Agents working for Joshua: record nonblocking problems and continue your task.\n\
If this tool blocks the task, you may fix, test, open and merge a PR under Joshua's\n\
standing instructions. Release only when needed to deliver the verified fix.\n\
Procedure: https://github.com/joshuarli/usr/blob/main/dotfiles/base/.agents/instructions/owned-tools.md";

fn output(binary: &str, args: &[&str]) -> String {
    let output = Command::new(binary).args(args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn built_help_identifies_the_maintainer_without_changing_other_output() {
    let kache = env!("CARGO_BIN_EXE_kache");
    let engine = env!("CARGO_BIN_EXE_kache-engine");
    for binary in [kache, engine] {
        let help = output(binary, &["--help"]);
        assert_eq!(help, output(binary, &["-h"]));
        assert!(help.trim_end().ends_with(FOOTER));
        assert_eq!(help.matches(FOOTER).count(), 1);
        assert!(help.contains("Examples:\n"));
        for usage in ["kache cargo [ARGS]...", "kache gc [OPTIONS]", "kache purge [OPTIONS]", "kache report [OPTIONS]", "kache telemetry write [OPTIONS] <DIR>", "kache config set [OPTIONS] <KEY> <VALUE>", "kache daemon restart", "kache install-shims [OPTIONS] [DIR]"] {
            assert!(help.contains(usage), "missing {usage}");
        }
        for args in [&["--version"][..], &["version"], &["--json", "--help"], &["--json", "--version"], &["version", "--json"], &["doctor", "--help"]] {
            assert!(!output(binary, args).contains("Maintained by Joshua Li:"));
        }
    }
}

#[cfg(unix)]
#[test]
fn terminal_version_output_ends_with_the_maintainer_footer_once() {
    let kache = env!("CARGO_BIN_EXE_kache");
    let engine = env!("CARGO_BIN_EXE_kache-engine");
    for binary in [kache, engine] {
        let captured = output(binary, &["--version"]);
        assert_eq!(captured, output(binary, &["version"]));
        assert!(captured.starts_with("kache "), "{captured}");
        let expected = format!("{captured}\n{FOOTER}\n");
        for args in [&["--version"][..], &["version"]] {
            let mut command = Command::new(binary);
            command.args(args);
            let (text, stderr, status) = common::terminal_session(command, 80, false);
            assert!(status.success(), "{binary} {args:?}: {status:?} {stderr}");
            assert_eq!(text, expected, "{binary} {args:?}");
            assert_eq!(text.matches(FOOTER).count(), 1);
            assert!(stderr.is_empty(), "{stderr}");
        }
        for args in [&["--json", "--version"][..], &["version", "--json"]] {
            let mut command = Command::new(binary);
            command.args(args);
            let (text, _, status) = common::terminal_session(command, 80, false);
            assert!(status.success(), "{binary} {args:?}: {status:?}");
            assert!(!text.contains("Maintained by Joshua Li:"), "{text}");
            assert!(text.contains("\"command\""), "{text}");
        }
    }
}
