//! Cargo's `prepare_target` fingerprint log, read from Cargo's stderr, adapted from cargo-gc,
//! MIT.
//!
//! With [`DIRECTIVE`] in `CARGO_LOG`, Cargo logs `fingerprint at: <path>` to stderr for every
//! unit it plans, fresh or not, in a span whose `package_id` field names the package. A new
//! unit's event goes on with an anyhow error: the message, a blank line, `Caused by:`, causes
//! indented by four spaces (numbered when there are several) and maybe a backtrace. Cargo
//! does not promise this wording; when it changes, a run names no units.

use std::path::{Path, PathBuf};

use crate::target_gc::outdated::PackageVersion;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoggedUnit {
    pub fingerprint: PathBuf,
    pub package: Option<LoggedPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoggedPackage {
    pub version: PackageVersion,
    pub dir: Option<PathBuf>,
}

pub(crate) const DIRECTIVE: &str = "cargo::core::compiler::fingerprint[prepare_target]=debug,cargo::compiler::fingerprint[prepare_target]=debug";

const FINGERPRINT_AT: &[u8] = b"fingerprint at: ";

const MAX_UNDECIDED: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Echo {
    Strip,
    Keep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineState {
    Deciding,
    Passing,
    Held(Held),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Log,
    Continuation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrorChain {
    Outside,
    Blank,
    CausedBy,
    FirstCause,
    AfterOneCause,
    NumberedCauses,
    BacktraceHeader,
    Backtrace,
}

pub(crate) struct LogFilter {
    echo: Echo,
    state: LineState,
    chain: ErrorChain,
    line: Vec<u8>,
    visible: Vec<u8>,
    units: Vec<LoggedUnit>,
}

impl LogFilter {
    pub(crate) fn new(echo: Echo) -> Self {
        Self { echo, state: LineState::Deciding, chain: ErrorChain::Outside, line: Vec::new(), visible: Vec::new(), units: Vec::new() }
    }

    pub(crate) fn feed(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        if self.echo == Echo::Keep {
            out.extend_from_slice(chunk);
        }
        for &byte in chunk {
            self.feed_byte(byte, out);
        }
    }

    fn feed_byte(&mut self, byte: u8, out: &mut Vec<u8>) {
        let ends_line = byte == b'\n' || byte == b'\r';
        match self.state {
            LineState::Passing => {
                self.emit(&[byte], out);
                if ends_line {
                    self.state = LineState::Deciding;
                }
            }
            LineState::Deciding => {
                self.line.push(byte);
                match self.classify_line() {
                    Kind::Undecided if ends_line || self.line.len() > MAX_UNDECIDED => self.pass_line(byte, out),
                    Kind::Undecided => {}
                    Kind::Other => self.pass_line(byte, out),
                    Kind::Held(held) if byte == b'\n' => self.end_held_line(held, out),
                    Kind::Held(held) => self.state = LineState::Held(held),
                }
            }
            LineState::Held(held) => {
                self.line.push(byte);
                if byte == b'\n' {
                    self.end_held_line(held, out);
                }
            }
        }
    }

    fn classify_line(&mut self) -> Kind {
        let prefix = if visible_into(&self.line, &mut self.visible) { classify_prefix(&self.visible) } else { Prefix::Undecided };
        match (prefix, continues(self.chain, &self.line)) {
            (Prefix::Log, _) => Kind::Held(Held::Log),
            (_, Prefix::Log) => Kind::Held(Held::Continuation),
            (Prefix::NotLog, Prefix::NotLog) => Kind::Other,
            _ => Kind::Undecided,
        }
    }

    fn pass_line(&mut self, byte: u8, out: &mut Vec<u8>) {
        self.end_chain(out);
        let line = std::mem::take(&mut self.line);
        self.emit(&line, out);
        let ends_line = byte == b'\n' || byte == b'\r';
        self.state = if ends_line { LineState::Deciding } else { LineState::Passing };
    }

    fn end_held_line(&mut self, held: Held, out: &mut Vec<u8>) {
        match held {
            Held::Log => {
                self.end_chain(out);
                if let Some(unit) = logged_unit(&self.line) {
                    self.units.push(unit);
                }
                if starts_error(&self.line) {
                    self.chain = ErrorChain::Blank;
                }
            }
            Held::Continuation => self.chain = next_in_chain(self.chain, &self.line),
        }
        self.line.clear();
        self.state = LineState::Deciding;
    }

    fn end_chain(&mut self, out: &mut Vec<u8>) {
        if self.chain == ErrorChain::BacktraceHeader {
            self.emit(b"\n", out);
        }
        self.chain = ErrorChain::Outside;
    }

    pub(crate) fn finish(&mut self, out: &mut Vec<u8>) {
        match self.state {
            LineState::Held(held) => self.end_held_line(held, out),
            LineState::Deciding | LineState::Passing => {
                self.end_chain(out);
                let line = std::mem::take(&mut self.line);
                self.emit(&line, out);
            }
        }
        self.end_chain(out);
    }

    pub(crate) fn into_units(self) -> Vec<LoggedUnit> {
        self.units
    }

    #[cfg(test)]
    fn units(&self) -> &[LoggedUnit] {
        &self.units
    }

    fn emit(&self, bytes: &[u8], out: &mut Vec<u8>) {
        if self.echo == Echo::Strip {
            out.extend_from_slice(bytes);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Held(Held),
    Other,
    Undecided,
}

fn starts_error(line: &[u8]) -> bool {
    without_ansi(line).is_some_and(|visible| find(&visible, b"fingerprint:     err: ").is_some())
}

fn continues(chain: ErrorChain, line: &[u8]) -> Prefix {
    match chain {
        ErrorChain::Outside => Prefix::NotLog,
        ErrorChain::Blank => exactly(line, b"\n"),
        ErrorChain::CausedBy => exactly(line, b"Caused by:\n"),
        ErrorChain::FirstCause => indented_text(line),
        ErrorChain::AfterOneCause => exactly(line, b"\n"),
        ErrorChain::NumberedCauses => either(exactly(line, b"\n"), numbered_cause(line)),
        ErrorChain::BacktraceHeader => exactly(line, b"Stack backtrace:\n"),
        ErrorChain::Backtrace => backtrace_line(line),
    }
}

fn next_in_chain(chain: ErrorChain, line: &[u8]) -> ErrorChain {
    let blank = line == b"\n";
    match chain {
        ErrorChain::Blank => ErrorChain::CausedBy,
        ErrorChain::CausedBy => ErrorChain::FirstCause,
        ErrorChain::FirstCause if numbered_cause(line) == Prefix::Log => ErrorChain::NumberedCauses,
        ErrorChain::FirstCause => ErrorChain::AfterOneCause,
        ErrorChain::AfterOneCause | ErrorChain::NumberedCauses if blank => ErrorChain::BacktraceHeader,
        ErrorChain::NumberedCauses => ErrorChain::NumberedCauses,
        ErrorChain::BacktraceHeader | ErrorChain::Backtrace => ErrorChain::Backtrace,
        ErrorChain::AfterOneCause | ErrorChain::Outside => ErrorChain::Outside,
    }
}

fn either(a: Prefix, b: Prefix) -> Prefix {
    match (a, b) {
        (Prefix::Log, _) | (_, Prefix::Log) => Prefix::Log,
        (Prefix::NotLog, Prefix::NotLog) => Prefix::NotLog,
        _ => Prefix::Undecided,
    }
}

fn exactly(line: &[u8], expected: &[u8]) -> Prefix {
    if line == expected {
        Prefix::Log
    } else if expected.starts_with(line) {
        Prefix::Undecided
    } else {
        Prefix::NotLog
    }
}

fn indented_text(line: &[u8]) -> Prefix {
    let mut rest = line;
    match take_run(&mut rest, |b| b == b' ', 4) {
        Run::Incomplete => Prefix::Undecided,
        Run::Mismatch => Prefix::NotLog,
        Run::Matched if line.len() - rest.len() == 4 && rest[0] != b'\n' => Prefix::Log,
        Run::Matched => Prefix::NotLog,
    }
}

fn numbered_cause(line: &[u8]) -> Prefix {
    let mut rest = line;
    match take_runs(&mut rest, &[(|b| b == b' ', 1), (|b| b.is_ascii_digit(), 1)]) {
        Prefix::Log => {}
        undecided_or_not => return undecided_or_not,
    }
    if line.len() - rest.len() != 5 {
        return Prefix::NotLog;
    }
    exactly_prefix(rest, b": ")
}

fn backtrace_line(line: &[u8]) -> Prefix {
    let mut rest = line;
    match take_run(&mut rest, |b| b == b' ', 1) {
        Run::Incomplete => return Prefix::Undecided,
        Run::Mismatch => return Prefix::NotLog,
        Run::Matched => {}
    }
    let frame = {
        let mut frame = rest;
        match take_run(&mut frame, |b| b.is_ascii_digit(), 1) {
            Run::Incomplete => Prefix::Undecided,
            Run::Mismatch => Prefix::NotLog,
            Run::Matched => exactly_prefix(frame, b": "),
        }
    };
    either(frame, exactly_prefix(rest, b"at "))
}

fn exactly_prefix(rest: &[u8], expected: &[u8]) -> Prefix {
    if rest.starts_with(expected) {
        Prefix::Log
    } else if expected.starts_with(rest) {
        Prefix::Undecided
    } else {
        Prefix::NotLog
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prefix {
    Log,
    NotLog,
    Undecided,
}

fn classify_prefix(visible: &[u8]) -> Prefix {
    let mut rest = visible;
    let uptime: [Step; 5] = [(|b| b == b' ', 0), (|b| b.is_ascii_digit(), 1), (|b| b == b'.', 1), (|b| b.is_ascii_digit(), 1), (|b| b == b's', 1)];
    match take_runs(&mut rest, &uptime) {
        Prefix::Log => {}
        undecided_or_not => return undecided_or_not,
    }
    let spaces = rest.iter().take_while(|b| **b == b' ').count();
    if spaces == 0 {
        return Prefix::NotLog;
    }
    let after_spaces = &rest[spaces..];
    let level_len = after_spaces.iter().take_while(|b| b.is_ascii_uppercase()).count();
    let (level, after_level) = after_spaces.split_at(level_len);
    const LEVELS: [&[u8]; 5] = [b"TRACE", b"DEBUG", b"INFO", b"WARN", b"ERROR"];
    if !LEVELS.iter().any(|known| known.starts_with(level)) {
        return Prefix::NotLog;
    }
    match after_level.first() {
        None => Prefix::Undecided,
        Some(b' ') if LEVELS.contains(&level) => Prefix::Log,
        Some(_) => Prefix::NotLog,
    }
}

#[derive(PartialEq, Eq)]
enum Run {
    Matched,
    Incomplete,
    Mismatch,
}

type Step = (fn(u8) -> bool, usize);

fn take_runs(rest: &mut &[u8], steps: &[Step]) -> Prefix {
    for &(accept, at_least) in steps {
        match take_run(rest, accept, at_least) {
            Run::Incomplete => return Prefix::Undecided,
            Run::Mismatch => return Prefix::NotLog,
            Run::Matched => {}
        }
    }
    Prefix::Log
}

fn take_run(rest: &mut &[u8], accept: fn(u8) -> bool, at_least: usize) -> Run {
    let count = rest.iter().take_while(|b| accept(**b)).count();
    *rest = &rest[count..];
    if rest.is_empty() {
        Run::Incomplete
    } else if count < at_least {
        Run::Mismatch
    } else {
        Run::Matched
    }
}

fn without_ansi(line: &[u8]) -> Option<Vec<u8>> {
    let mut visible = Vec::with_capacity(line.len());
    visible_into(line, &mut visible).then_some(visible)
}

fn visible_into(line: &[u8], visible: &mut Vec<u8>) -> bool {
    const ESC: u8 = 0x1b;
    visible.clear();
    let mut bytes = line.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != ESC {
            visible.push(byte);
            continue;
        }
        let Some(introducer) = bytes.next() else { return false };
        if introducer == b'[' {
            loop {
                match bytes.next() {
                    None => return false,
                    Some(final_byte) if (0x40..=0x7e).contains(&final_byte) => break,
                    Some(_) => {}
                }
            }
        }
    }
    true
}

fn logged_unit(line: &[u8]) -> Option<LoggedUnit> {
    let visible = without_ansi(line)?;
    let start = find(&visible, FINGERPRINT_AT)? + FINGERPRINT_AT.len();
    let path = visible[start..].trim_ascii_end();
    if path.is_empty() {
        return None;
    }
    Some(LoggedUnit { fingerprint: path_from_bytes(path), package: logged_package(&visible[..start]) })
}

fn logged_package(span: &[u8]) -> Option<LoggedPackage> {
    const FIELD: &[u8] = b"package_id=";
    let rest = &span[find(span, FIELD)? + FIELD.len()..];
    let end = find(rest, b" target=\"").or_else(|| find(rest, b"}:"))?;
    let id = std::str::from_utf8(&rest[..end]).ok()?;
    let (name, rest) = id.split_once(" v")?;
    let (version, source) = match rest.split_once(' ') {
        Some((version, source)) => (version, Some(source)),
        None => (rest, None),
    };
    if name.is_empty() || version.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    let dir = source.and_then(|source| source.strip_prefix('(')?.strip_suffix(')')).map(Path::new).filter(|dir| dir.is_absolute()).map(Path::to_path_buf);
    Some(LoggedPackage { version: PackageVersion { name: name.to_owned(), version: version.to_owned() }, dir })
}

fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target_gc::test_rng::Rng;

    const PLAIN: &str = "   0.022028000s DEBUG prepare_target{force=false package_id=cr-probe v0.1.0 (/private/tmp/cr-probe) target=\"cr-probe\"}: cargo::compiler::fingerprint: fingerprint at: /private/tmp/cr-probe/target/debug/build/cr-probe/79e076832f50e6da/fingerprint/bin-cr-probe\n";
    const COLORED: &str = "\x1b[2m   0.022028000s\x1b[0m \x1b[34mDEBUG\x1b[0m \x1b[1mprepare_target\x1b[0m\x1b[1m{\x1b[0m\x1b[3mforce\x1b[0m\x1b[2m=\x1b[0mfalse\x1b[1m}\x1b[0m\x1b[2m:\x1b[0m \x1b[2mcargo::compiler::fingerprint\x1b[0m\x1b[2m:\x1b[0m fingerprint at: /t/debug/build/serde/855cbe78cdaa3efc/fingerprint/lib-serde\n";
    const INFO: &str = "   0.022458584s  INFO prepare_target{force=false}:calculate: cargo::compiler::fingerprint: stale: changed \"/private/tmp/cr-probe/src/main.rs\"\n";
    const ERR: &str = "   0.022972583s  INFO prepare_target{force=false}: cargo::compiler::fingerprint:     err: failed to read `/t/debug/build/app/79e076832f50e6da/fingerprint/bin-app`\n\nCaused by:\n    No such file or directory (os error 2)\n";
    const CARGO_OUTPUT: &str = "\x1b[1m\x1b[92m   Compiling\x1b[0m cr-probe v0.1.0 (/private/tmp/cr-probe)\n\x1b[1m\x1b[96m    Building\x1b[0m [=====>  ] 17/18: cr-probe(bin)   \r\x1b[K\x1b[1m\x1b[33mwarning\x1b[0m: unused\n7 | serde = { version = \"1\" }\n  12.5 is a number\n   0.5s left\n    Finished `dev` profile in 0.48s";
    const CARGO_1_102: &str = "   0.037285026s DEBUG prepare_target{force=false package_id=probe v0.1.0 (/w/p) target=\"probe\"}: cargo::compiler::fingerprint: fingerprint at: /w/p/target/debug/build/probe/5428cb47015f0706/fingerprint/bin-probe\n   0.037320084s  INFO prepare_target{force=false package_id=probe v0.1.0 (/w/p) target=\"probe\"}: cargo::compiler::fingerprint: fingerprint error for probe v0.1.0 (/w/p)/Build/TargetInner { name: \"probe\", doc: true, ..: with_path(\"/w/p/src/main.rs\", Edition2021) }\n   0.037328159s  INFO prepare_target{force=false package_id=probe v0.1.0 (/w/p) target=\"probe\"}: cargo::compiler::fingerprint:     err: failed to read `/w/p/target/debug/build/probe/5428cb47015f0706/fingerprint/bin-probe`\n\nCaused by:\n    No such file or directory (os error 2)\n   Compiling probe v0.1.0 (/w/p)\n    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.10s\n";

    fn filter_chunks(echo: Echo, chunks: &[&[u8]]) -> (Vec<u8>, Vec<PathBuf>) {
        let mut filter = LogFilter::new(echo);
        let mut out = Vec::new();
        for chunk in chunks {
            filter.feed(chunk, &mut out);
        }
        filter.finish(&mut out);
        (out, filter.units().iter().map(|unit| unit.fingerprint.clone()).collect())
    }

    fn filter_all(echo: Echo, input: &str) -> (Vec<u8>, Vec<PathBuf>) {
        filter_chunks(echo, &[input.as_bytes()])
    }

    #[test]
    fn the_installed_cargo_wording_is_read_and_removed() {
        let (out, fingerprints) = filter_all(Echo::Strip, CARGO_1_102);
        assert_eq!(String::from_utf8(out).unwrap(), "   Compiling probe v0.1.0 (/w/p)\n    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.10s\n");
        assert_eq!(fingerprints, [PathBuf::from("/w/p/target/debug/build/probe/5428cb47015f0706/fingerprint/bin-probe")]);
    }

    #[test]
    fn log_lines_name_the_package_and_a_path_package_its_directory() {
        let mut filter = LogFilter::new(Echo::Strip);
        let registry = PLAIN.replace("cr-probe v0.1.0 (/private/tmp/cr-probe)", "itoa v1.0.19");
        let git = PLAIN.replace("cr-probe v0.1.0 (/private/tmp/cr-probe)", "gix v0.70.0 (https://github.com/x/gix?rev=1#abc)");
        let colored = "\x1b[2m   0.022028000s\x1b[0m \x1b[34mDEBUG\x1b[0m \x1b[1mprepare_target\x1b[0m\x1b[1m{\x1b[0m\x1b[3mforce\x1b[0m\x1b[2m=\x1b[0mfalse \x1b[3mpackage_id\x1b[0m\x1b[2m=\x1b[0mserde v1.0.228 \x1b[3mtarget\x1b[0m\x1b[2m=\x1b[0m\"serde\"\x1b[1m}\x1b[0m\x1b[2m:\x1b[0m cargo::compiler::fingerprint: fingerprint at: /t/debug/build/serde/855cbe78cdaa3efc/fingerprint/lib-serde\n";
        let mut out = Vec::new();
        for line in [PLAIN, &registry, &git, COLORED, colored] {
            filter.feed(line.as_bytes(), &mut out);
        }
        filter.finish(&mut out);
        let packages: Vec<Option<(String, String, Option<PathBuf>)>> = filter.units().iter().map(|unit| unit.package.clone().map(|p| (p.version.name, p.version.version, p.dir))).collect();
        let some = |name: &str, version: &str, dir: Option<&str>| Some((name.into(), version.into(), dir.map(PathBuf::from)));
        assert_eq!(packages, [some("cr-probe", "0.1.0", Some("/private/tmp/cr-probe")), some("itoa", "1.0.19", None), some("gix", "0.70.0", None), None, some("serde", "1.0.228", None)]);
    }

    #[test]
    fn log_lines_are_read_and_removed() {
        let (out, fingerprints) = filter_all(Echo::Strip, &format!("{PLAIN}{INFO}{COLORED}{CARGO_OUTPUT}"));
        assert_eq!(String::from_utf8(out).unwrap(), CARGO_OUTPUT);
        assert_eq!(fingerprints, [PathBuf::from("/private/tmp/cr-probe/target/debug/build/cr-probe/79e076832f50e6da/fingerprint/bin-cr-probe"), PathBuf::from("/t/debug/build/serde/855cbe78cdaa3efc/fingerprint/lib-serde")]);
    }

    #[test]
    fn log_lines_are_kept_when_the_person_asked_for_them() {
        let input = format!("{PLAIN}{CARGO_OUTPUT}");
        let (out, fingerprints) = filter_all(Echo::Keep, &input);
        assert_eq!(String::from_utf8(out).unwrap(), input);
        assert_eq!(fingerprints.len(), 1);
    }

    #[test]
    fn lines_that_only_start_like_a_log_line_pass_through() {
        for line in ["   0.5s left\n", "  1.0s\n", "1.0s DEBUGGER here\n", "1.0s DEBUG", "12 | x\n", "0.\n"] {
            let (out, fingerprints) = filter_all(Echo::Strip, line);
            assert_eq!(String::from_utf8(out).unwrap(), line);
            assert!(fingerprints.is_empty());
        }
    }

    #[test]
    fn errors_a_log_line_goes_on_with_are_removed_too() {
        let numbered = ERR.replace("    No such file or directory (os error 2)\n", "    0: failed to read\n    1: No such file\n   10: deeper\n");
        let backtrace = format!("{ERR}\nStack backtrace:\n   0: std::backtrace::capture\n             at /rustc/x/backtrace.rs:331:13\n  12: main\n");
        for chain in [ERR.to_owned(), numbered, backtrace] {
            let mut nexts = vec!["    Checking app v0.1.0 (/t)\n", "   Compiling app\n", "\n   Compiling app\n"];
            if chain == ERR {
                nexts.push("    0: not ours\n");
            }
            for next in nexts {
                let (out, _) = filter_all(Echo::Strip, &format!("{PLAIN}{chain}{next}{PLAIN}"));
                assert_eq!(String::from_utf8(out).unwrap(), next, "{chain:?} then {next:?}");
            }
        }
    }

    #[test]
    fn error_lines_without_their_log_line_pass_through() {
        let text = "\nCaused by:\n    No such file or directory (os error 2)\n";
        let (out, _) = filter_all(Echo::Strip, &format!("{PLAIN}{text}"));
        assert_eq!(String::from_utf8(out).unwrap(), text);
    }

    #[test]
    fn a_progress_bar_passes_through_before_its_line_ends() {
        let mut filter = LogFilter::new(Echo::Strip);
        let mut out = Vec::new();
        filter.feed(b"\x1b[1m\x1b[96m    Building\x1b[0m [==>   ] 3/18", &mut out);
        assert_eq!(out, b"\x1b[1m\x1b[96m    Building\x1b[0m [==>   ] 3/18");
    }

    #[test]
    fn any_chunking_gives_the_same_result() {
        let mut rng = Rng::new(0x5eed_0005);
        for _ in 0..2000 {
            let extra: Vec<u8> = (0..rng.below(24)).map(|_| rng.below(256) as u8).collect();
            let non_log = String::from_utf8_lossy(&extra).replace(['\n', '\r'], " ");
            let input = format!("{PLAIN}{ERR}{CARGO_OUTPUT}\n{COLORED}{non_log}\n{INFO}");
            let bytes = input.as_bytes();
            let mut cuts: Vec<usize> = (0..rng.below(8)).map(|_| rng.below(bytes.len() as u64 + 1) as usize).collect();
            cuts.sort();
            let mut chunks = Vec::new();
            let mut start = 0;
            for cut in cuts.into_iter().chain([bytes.len()]) {
                chunks.push(&bytes[start..cut]);
                start = cut;
            }
            let whole = filter_chunks(Echo::Strip, &[bytes]);
            let split = filter_chunks(Echo::Strip, &chunks);
            assert_eq!(whole, split, "{input:?}");
            assert_eq!(whole.1.len(), 2);
            let expected = format!("{CARGO_OUTPUT}\n{non_log}\n");
            assert!(non_log.trim_start().starts_with(|c: char| c.is_ascii_digit()) || whole.0 == expected.as_bytes(), "{non_log:?}");
        }
    }
}
