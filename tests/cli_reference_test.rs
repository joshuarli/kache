use deser_value::Value;
use std::collections::BTreeSet;
use std::process::Command;

const REFERENCE: &str = include_str!("../docs/commands/reference.mdx");

fn kache(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_kache"))
        .args(args)
        .output()
        .unwrap()
}

fn help_tree() -> Value {
    let output = kache(&["--json", "--help"]);
    assert!(output.status.success(), "{output:?}");
    let document: Value = deser_json::from_slice(&output.stdout).unwrap();
    document["cli"].clone()
}

fn subcommands(command: &Value) -> Vec<&Value> {
    command["subcommands"].as_seq().unwrap().iter().collect()
}

fn names(commands: &[&Value]) -> BTreeSet<String> {
    commands
        .iter()
        .map(|command| command["name"].as_str().unwrap().to_owned())
        .collect()
}

fn backticked(cell: &str) -> Vec<String> {
    cell.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// The commands in the table that follows the first line starting with `marker`.
fn table_after(marker: &str) -> BTreeSet<String> {
    let mut lines = REFERENCE.lines();
    assert!(
        lines.any(|line| line.starts_with(marker)),
        "the reference has no line starting {marker:?}"
    );
    lines
        .skip_while(|line| !line.starts_with("| Command |"))
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .flat_map(|line| backticked(line.split('|').nth(1).unwrap()))
        .collect()
}

fn visible_documented() -> BTreeSet<String> {
    table_after("Every document includes")
}

fn hidden_documented() -> BTreeSet<String> {
    table_after("These are for CI")
}

/// Command name and body of each `## \`kache NAME\`` section of the reference.
fn sections() -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut open = false;
    for line in REFERENCE.lines() {
        if let Some(rest) = line.strip_prefix("## `kache ") {
            sections.push((rest.trim_end_matches('`').to_owned(), String::new()));
            open = true;
        } else if line.starts_with("## ") {
            open = false;
        } else if open && let Some((_, body)) = sections.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    sections
}

fn long_flags(command: &Value, out: &mut Vec<(String, String)>, path: &str) {
    for argument in command["arguments"].as_seq().unwrap() {
        if let Some(long) = argument["long"].as_str()
            && long != "json"
        {
            out.push((path.to_owned(), format!("--{long}")));
        }
    }
    for sub in subcommands(command) {
        let name = sub["name"].as_str().unwrap();
        long_flags(sub, out, &format!("{path} {name}"));
    }
}

#[test]
fn the_reference_table_lists_the_commands_help_lists() {
    let tree = help_tree();
    let listed = names(&subcommands(&tree));
    assert_eq!(
        visible_documented(),
        listed,
        "docs/commands/reference.mdx and `kache --json --help` list different commands"
    );
}

#[test]
fn the_reference_hidden_commands_run_and_are_not_listed() {
    let tree = help_tree();
    let listed = names(&subcommands(&tree));
    let hidden = hidden_documented();
    assert!(!hidden.is_empty());
    for command in &hidden {
        assert!(
            !listed.contains(command),
            "{command} is documented as hidden but `kache --help` lists it"
        );
        let output = kache(&[command, "--help"]);
        assert!(
            output.status.success(),
            "{command} is documented but `kache {command} --help` fails: {output:?}"
        );
    }
}

#[test]
fn every_reference_section_names_a_command() {
    let tree = help_tree();
    let known: BTreeSet<String> = names(&subcommands(&tree))
        .union(&hidden_documented())
        .cloned()
        .collect();
    for (name, _) in sections() {
        assert!(
            known.contains(&name),
            "docs/commands/reference.mdx has a section for `kache {name}`, which is not a command"
        );
    }
}

#[test]
fn every_flag_of_a_listed_command_is_in_its_reference_section() {
    let tree = help_tree();
    let sections = sections();
    for command in subcommands(&tree) {
        let name = command["name"].as_str().unwrap();
        let body = sections
            .iter()
            .find(|(section, _)| section == name)
            .unwrap_or_else(|| panic!("the reference has no section for `kache {name}`"))
            .1
            .as_str();
        let mut flags = Vec::new();
        long_flags(command, &mut flags, name);
        for (path, flag) in flags {
            assert!(
                body.contains(&flag),
                "`kache {path}` takes {flag}, which the `kache {name}` section does not mention"
            );
        }
    }
}
