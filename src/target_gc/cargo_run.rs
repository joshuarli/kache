//! Runs a Cargo command with the fingerprint log on and forwards its stderr without the log
//! lines, adapted from cargo-gc, MIT.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::io::{IsTerminal, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use crate::target_gc::cargo_log;
use crate::target_gc::cargo_log::{Echo, LogFilter, LoggedUnit};
use crate::target_gc::signals;
use crate::target_gc::signals::Signals;

pub(crate) const NESTED_ENV: &str = "KACHE_CARGO_GC_NESTED";

const QUIET_AFTER_EXIT: Duration = Duration::from_millis(100);
#[cfg(target_os = "macos")]
const DRAIN_PTY_AFTER_EXIT: Duration = Duration::from_millis(10);

pub(crate) struct CargoRun {
    pub status: ExitStatus,
    pub units: Vec<LoggedUnit>,
    pub started_at: SystemTime,
    pub interrupted_by: Option<libc::c_int>,
    pub log_error: Option<io::Error>,
}

impl CargoRun {
    pub(crate) fn was_interrupted(&self) -> bool {
        use std::os::unix::process::ExitStatusExt;
        self.status.signal().is_some()
    }
}

pub(crate) enum Started {
    Ran(CargoRun),
    Unobserved(Command, io::Error),
}

pub(crate) fn run(args: &[OsString]) -> io::Result<CargoRun> {
    let mut command = Command::new(cargo_program(args, std::env::var_os("CARGO")));
    command.args(args);
    match run_command(command, std::env::var_os("CARGO_LOG"))? {
        Started::Ran(run) => Ok(run),
        Started::Unobserved(_, error) => Err(error),
    }
}

pub(crate) fn run_command(mut command: Command, cargo_log: Option<OsString>) -> io::Result<Started> {
    let started_at = SystemTime::now();
    let (echo, cargo_log) = cargo_log_setting(cargo_log, Nested::from_env().is_some());
    let setup = match Setup::new() {
        Ok(setup) => setup,
        Err(error) => return Ok(Started::Unobserved(command, error)),
    };
    let Setup { signals, capture, wake, waiter, hand_over } = setup;
    command.env("CARGO_LOG", cargo_log).env(NESTED_ENV, capture.identity.to_string()).stderr(capture.child_side);
    let child = command.spawn();
    drop(command);
    let child = match child {
        Ok(child) => child,
        Err(error) => {
            drop(hand_over);
            let _ = waiter.join();
            return Err(error);
        }
    };
    signals.pass_on_to(&child);
    let _ = hand_over.send(child);
    drop(hand_over);
    let (units, log_error) = forward_stderr(capture.ours, capture.held, &wake, echo);
    let status = waiter.join().map_err(|_| io::Error::other("the thread waiting for Cargo panicked"))?;
    let interrupted_by = signals::received();
    drop(signals);
    let status = status.ok_or_else(|| io::Error::other("Cargo was not handed to the thread waiting for it"))??;
    Ok(Started::Ran(CargoRun { status, units, started_at, interrupted_by, log_error }))
}

struct Setup {
    signals: Signals,
    capture: Capture,
    wake: UnixStream,
    waiter: JoinHandle<Option<io::Result<ExitStatus>>>,
    hand_over: mpsc::Sender<Child>,
}

impl Setup {
    fn new() -> io::Result<Self> {
        let signals = Signals::forwarding_to_child()?;
        let capture = Capture::new()?;
        let (wake, exited) = UnixStream::pair()?;
        let (hand_over, handed) = mpsc::channel::<Child>();
        let waiter = std::thread::Builder::new().name("cargo-wait".into()).spawn(move || {
            let mut child = handed.recv().ok()?;
            let status = child.wait();
            drop(exited);
            Some(status)
        })?;
        Ok(Self { signals, capture, wake, waiter, hand_over })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Identity {
    dev: u64,
    ino: u64,
}

impl Identity {
    fn of(file: &File) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok(Self { dev: metadata.dev(), ino: metadata.ino() })
    }

    fn parse(text: &OsStr) -> Option<Self> {
        let (dev, ino) = text.to_str()?.split_once(':')?;
        Some(Self { dev: dev.parse().ok()?, ino: ino.parse().ok()? })
    }
}

impl std::fmt::Display for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.dev, self.ino)
    }
}

pub(crate) struct Nested {
    outer: Option<Identity>,
}

impl Nested {
    pub(crate) fn from_env() -> Option<Self> {
        std::env::var_os(NESTED_ENV).map(|value| Self { outer: Identity::parse(&value) })
    }

    pub(crate) fn reaches_outer(&self) -> bool {
        let ours = io::stderr().as_fd().try_clone_to_owned().map(File::from).and_then(|file| Identity::of(&file));
        matches!((self.outer, ours), (Some(outer), Ok(ours)) if outer == ours)
    }

    pub(crate) fn cargo_log_without_ours(existing: Option<&OsStr>) -> Option<Option<OsString>> {
        use std::os::unix::ffi::OsStrExt;
        let existing = existing?.as_bytes();
        if existing == cargo_log::DIRECTIVE.as_bytes() {
            return Some(None);
        }
        let prefix = existing.strip_suffix(cargo_log::DIRECTIVE.as_bytes())?.strip_suffix(b",")?;
        Some(Some(OsStr::from_bytes(prefix).to_owned()))
    }
}

struct Capture {
    child_side: Stdio,
    ours: File,
    held: Option<OwnedFd>,
    identity: Identity,
}

impl Capture {
    fn new() -> io::Result<Self> {
        let stderr = io::stderr();
        if stderr.is_terminal() {
            let pty = open_pty_like(stderr.as_fd())?;
            let held = File::from(pty.secondary.try_clone()?);
            let identity = Identity::of(&held)?;
            return Ok(Self { child_side: Stdio::from(pty.secondary), ours: File::from(pty.primary), held: Some(OwnedFd::from(held)), identity });
        }
        let (reader, writer) = io::pipe()?;
        let identity = Identity::of(&File::from(writer.as_fd().try_clone_to_owned()?))?;
        Ok(Self { child_side: Stdio::from(writer), ours: File::from(OwnedFd::from(reader)), held: None, identity })
    }
}

fn cargo_log_setting(existing: Option<OsString>, nested: bool) -> (Echo, OsString) {
    let existing = match existing {
        Some(value) if nested => Nested::cargo_log_without_ours(Some(&value)).unwrap_or(Some(value)),
        other => other,
    };
    match existing.filter(|value| !value.is_empty()) {
        Some(mut value) => {
            value.push(",");
            value.push(cargo_log::DIRECTIVE);
            (Echo::Keep, value)
        }
        None => (Echo::Strip, OsString::from(cargo_log::DIRECTIVE)),
    }
}

pub(crate) fn cargo_program(args: &[OsString], cargo: Option<OsString>) -> OsString {
    let picks_toolchain = args.first().is_some_and(|arg| arg.as_encoded_bytes().starts_with(b"+"));
    match cargo.filter(|cargo| !cargo.is_empty()) {
        Some(cargo) if !picks_toolchain => cargo,
        _ => OsStr::new("cargo").to_owned(),
    }
}

/// Holding `held`, the pseudo-terminal's secondary, until Cargo exits keeps
/// what Cargo wrote readable: macOS discards unread output when the last
/// secondary descriptor closes. Linux keeps it, so there the secondary is
/// released at exit and reading ends as soon as the output is drained.
fn forward_stderr(mut stderr: File, mut held: Option<OwnedFd>, exited: &UnixStream, echo: Echo) -> (Vec<LoggedUnit>, Option<io::Error>) {
    let mut filter = LogFilter::new(echo);
    let mut out = Vec::new();
    let mut buffer = vec![0u8; 16 * 1024];
    let mut terminal = io::stderr();
    let mut cargo_exited = false;
    let mut error = None;
    loop {
        let quiet = match (cargo_exited, &held) {
            (false, _) => None,
            #[cfg(target_os = "macos")]
            (true, Some(_)) => Some(DRAIN_PTY_AFTER_EXIT),
            (true, _) => Some(QUIET_AFTER_EXIT),
        };
        let ready = match wait_readable(stderr.as_fd(), (!cargo_exited).then(|| exited.as_fd()), quiet) {
            Ok(ready) => ready,
            Err(err) => {
                error = Some(err);
                break;
            }
        };
        if ready.exited {
            cargo_exited = true;
            if cfg!(not(target_os = "macos")) {
                drop(held.take());
            }
        }
        if !ready.output {
            if cargo_exited && !ready.exited && !ready.interrupted {
                break;
            }
            continue;
        }
        match stderr.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                out.clear();
                filter.feed(&buffer[..read], &mut out);
                let _ = terminal.write_all(&out);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) if err.raw_os_error() == Some(libc::EIO) => break,
            Err(err) => {
                error = Some(err);
                break;
            }
        }
    }
    drop(stderr);
    drop(held);
    out.clear();
    filter.finish(&mut out);
    let _ = terminal.write_all(&out);
    (filter.into_units(), error)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Ready {
    output: bool,
    exited: bool,
    interrupted: bool,
}

fn wait_readable(output: BorrowedFd<'_>, exited: Option<BorrowedFd<'_>>, timeout: Option<Duration>) -> io::Result<Ready> {
    let watch = |fd: BorrowedFd<'_>| libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let mut fds = [watch(output), exited.map_or(libc::pollfd { fd: -1, events: 0, revents: 0 }, watch)];
    let timeout = timeout.map_or(-1, |timeout| libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX));
    // SAFETY: `poll` reads and writes exactly `fds.len()` pollfds through a valid, aligned pointer; a negative descriptor is ignored.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
    if ready < 0 {
        let err = io::Error::last_os_error();
        return if err.kind() == io::ErrorKind::Interrupted { Ok(Ready { interrupted: true, ..Ready::default() }) } else { Err(err) };
    }
    Ok(Ready { output: fds[0].revents != 0, exited: fds[1].revents != 0, interrupted: false })
}

struct Pty {
    primary: OwnedFd,
    secondary: OwnedFd,
}

fn open_pty_like(like: BorrowedFd<'_>) -> io::Result<Pty> {
    // SAFETY: winsize is plain integers, for which all zeroes is a valid value.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: TIOCGWINSZ writes one winsize through a valid, aligned pointer; when `like` has no size it fails and leaves the zeroes.
    unsafe { libc::ioctl(like.as_raw_fd(), libc::TIOCGWINSZ, &mut size) };
    let mut primary: RawFd = -1;
    let mut secondary: RawFd = -1;
    // SAFETY: both descriptor pointers are valid; openpty accepts a null name and termios.
    let opened = unsafe { libc::openpty(&mut primary, &mut secondary, std::ptr::null_mut(), std::ptr::null_mut(), &raw mut size) };
    if opened != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openpty succeeded, so `primary` is an open descriptor owned by nothing else.
    let primary = unsafe { OwnedFd::from_raw_fd(primary) };
    // SAFETY: as for `primary`.
    let secondary = unsafe { OwnedFd::from_raw_fd(secondary) };
    let pty = Pty { primary, secondary };
    close_on_exec(&pty.primary)?;
    close_on_exec(&pty.secondary)?;
    without_output_processing(&pty.secondary)?;
    Ok(pty)
}

fn close_on_exec(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: F_SETFD takes an int flag on an open descriptor.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn without_output_processing(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: termios is plain integers, for which all zeroes is a valid value.
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: fd is an open terminal and the pointer is valid and aligned.
    if unsafe { libc::tcgetattr(fd.as_raw_fd(), &mut termios) } != 0 {
        return Err(io::Error::last_os_error());
    }
    termios.c_oflag &= !libc::OPOST;
    // SAFETY: as for tcgetattr.
    if unsafe { libc::tcsetattr(fd.as_raw_fd(), libc::TCSANOW, &termios) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readable(fd: BorrowedFd<'_>, timeout: Duration) -> io::Result<bool> {
        wait_readable(fd, None, Some(timeout)).map(|ready| ready.output)
    }

    #[test]
    fn a_cargo_log_the_person_set_is_kept_and_shown() {
        let (echo, value) = cargo_log_setting(Some("cargo::ops=trace".into()), false);
        assert_eq!(echo, Echo::Keep);
        assert_eq!(value, OsString::from(format!("cargo::ops=trace,{}", cargo_log::DIRECTIVE)));
        assert_eq!(cargo_log_setting(Some("".into()), false).0, Echo::Strip);
        assert_eq!(cargo_log_setting(None, false), (Echo::Strip, OsString::from(cargo_log::DIRECTIVE)));
    }

    #[test]
    fn a_nested_kache_takes_back_only_the_log_kache_added() {
        let ours = OsString::from(cargo_log::DIRECTIVE);
        let merged = OsString::from(format!("cargo::ops=trace,{}", cargo_log::DIRECTIVE));
        assert_eq!(Nested::cargo_log_without_ours(Some(&ours)), Some(None));
        assert_eq!(Nested::cargo_log_without_ours(Some(&merged)), Some(Some(OsString::from("cargo::ops=trace"))));
        assert_eq!(Nested::cargo_log_without_ours(Some(OsStr::new("cargo::ops=trace"))), None);
        assert_eq!(Nested::cargo_log_without_ours(Some(OsStr::new(&format!("x{}", cargo_log::DIRECTIVE)))), None);
        assert_eq!(Nested::cargo_log_without_ours(None), None);
        assert_eq!(cargo_log_setting(Some(ours.clone()), true), (Echo::Strip, ours.clone()));
        assert_eq!(cargo_log_setting(Some(merged.clone()), true), (Echo::Keep, merged.clone()));
        assert_eq!(cargo_log_setting(Some(ours.clone()), false).0, Echo::Keep);
        assert_eq!(cargo_log_setting(Some("cargo::ops=trace".into()), true), (Echo::Keep, merged));
    }

    #[test]
    fn the_outer_capture_is_named_by_device_and_inode() {
        let identity = Identity { dev: 66307, ino: 64887769 };
        assert_eq!(identity.to_string(), "66307:64887769");
        assert_eq!(Identity::parse(OsStr::new("66307:64887769")), Some(identity));
        for bad in ["", "66307", "66307:", ":1", "a:1", "1:2:3"] {
            assert_eq!(Identity::parse(OsStr::new(bad)), None, "{bad:?}");
        }
        let (reader, writer) = io::pipe().unwrap();
        let reader = File::from(OwnedFd::from(reader));
        let writer = File::from(OwnedFd::from(writer));
        assert_eq!(Identity::of(&File::from(writer.as_fd().try_clone_to_owned().unwrap())).unwrap(), Identity::of(&writer).unwrap());
        let (other, _) = io::pipe().unwrap();
        assert_ne!(Identity::of(&File::from(OwnedFd::from(other))).unwrap(), Identity::of(&reader).unwrap());
    }

    #[test]
    fn cargo_exiting_ends_forwarding_once_its_output_is_drained() {
        const LINE: &[u8] = b"   0.022028000s DEBUG prepare_target{force=false}: cargo::compiler::fingerprint: fingerprint at: /t/debug/build/a/79e076832f50e6da/fingerprint/lib-a\n";
        for background in [false, true] {
            let (reader, mut writer) = io::pipe().unwrap();
            let (exited, cargo) = UnixStream::pair().unwrap();
            writer.write_all(LINE).unwrap();
            let holder = background.then(|| writer.try_clone().unwrap());
            drop(writer);
            drop(cargo);
            let started = std::time::Instant::now();
            let (units, error) = forward_stderr(File::from(OwnedFd::from(reader)), None, &exited, Echo::Strip);
            let waited = started.elapsed();
            assert!(error.is_none(), "{error:?}");
            assert_eq!(units.iter().map(|unit| unit.fingerprint.clone()).collect::<Vec<_>>(), [std::path::PathBuf::from("/t/debug/build/a/79e076832f50e6da/fingerprint/lib-a")]);
            assert!(!background || waited >= QUIET_AFTER_EXIT, "a writer still holds the pipe, so forwarding waits for quiet: {waited:?}");
            drop(holder);
        }
    }

    #[test]
    fn the_cargo_that_runs_kache_runs_unless_a_toolchain_is_picked() {
        assert_eq!(cargo_program(&["build".into()], Some("/opt/cargo".into())), OsString::from("/opt/cargo"));
        assert_eq!(cargo_program(&["+nightly".into(), "build".into()], Some("/opt/cargo".into())), OsString::from("cargo"));
        assert_eq!(cargo_program(&["build".into()], None), OsString::from("cargo"));
        assert_eq!(cargo_program(&["build".into()], Some("".into())), OsString::from("cargo"));
    }

    #[test]
    fn a_pseudo_terminal_passes_bytes_unchanged() {
        let pty = open_pty_like(io::stdin().as_fd()).unwrap();
        let held = pty.secondary.try_clone().unwrap();
        let mut secondary = File::from(pty.secondary);
        secondary.write_all(b"a\nb\n").unwrap();
        drop(secondary);
        let mut primary = File::from(pty.primary);
        let mut read = Vec::new();
        let mut buffer = [0u8; 64];
        while readable(primary.as_fd(), Duration::from_millis(200)).unwrap() {
            match primary.read(&mut buffer) {
                Ok(n @ 1..) => read.extend_from_slice(&buffer[..n]),
                _ => break,
            }
        }
        drop(held);
        assert_eq!(read, b"a\nb\n");
    }
}
