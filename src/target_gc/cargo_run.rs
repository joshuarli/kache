//! Runs a Cargo command with the fingerprint log on and forwards its stderr without the log
//! lines, adapted from cargo-gc, MIT.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::io::{IsTerminal, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime};

use crate::target_gc::cargo_log;
use crate::target_gc::cargo_log::{Echo, LogFilter, LoggedUnit};
use crate::target_gc::signals;
use crate::target_gc::signals::Signals;

pub(crate) struct CargoRun {
    pub status: ExitStatus,
    pub units: Vec<LoggedUnit>,
    pub started_at: SystemTime,
    pub interrupted_by: Option<libc::c_int>,
}

impl CargoRun {
    pub(crate) fn was_interrupted(&self) -> bool {
        use std::os::unix::process::ExitStatusExt;
        self.status.signal().is_some()
    }
}

pub(crate) fn run(args: &[OsString]) -> io::Result<CargoRun> {
    let started_at = SystemTime::now();
    let (echo, cargo_log) = cargo_log_setting(std::env::var_os("CARGO_LOG"));
    let mut command = Command::new(cargo_program(args, std::env::var_os("CARGO")));
    command.args(args).env("CARGO_LOG", cargo_log);
    let signals = Signals::forwarding_to_child()?;
    let (mut child, stderr, held_secondary) = spawn_capturing_stderr(command)?;
    signals.pass_on_to(&child);
    let forwarded = forward_stderr(&mut child, stderr, echo);
    drop(held_secondary);
    let status = child.wait();
    let interrupted_by = signals::received();
    drop(signals);
    let units = forwarded?;
    Ok(CargoRun { status: status?, units, started_at, interrupted_by })
}

fn cargo_log_setting(existing: Option<OsString>) -> (Echo, OsString) {
    match existing.filter(|value| !value.is_empty()) {
        Some(mut value) => {
            value.push(",");
            value.push(cargo_log::DIRECTIVE);
            (Echo::Keep, value)
        }
        None => (Echo::Strip, OsString::from(cargo_log::DIRECTIVE)),
    }
}

fn cargo_program(args: &[OsString], cargo: Option<OsString>) -> OsString {
    let picks_toolchain = args.first().is_some_and(|arg| arg.as_encoded_bytes().starts_with(b"+"));
    match cargo.filter(|cargo| !cargo.is_empty()) {
        Some(cargo) if !picks_toolchain => cargo,
        _ => OsStr::new("cargo").to_owned(),
    }
}

/// The third value keeps the pseudo-terminal's secondary open in kache until
/// the primary is drained: macOS discards unread output when the last
/// secondary descriptor closes, which would lose what cargo wrote just
/// before exiting.
fn spawn_capturing_stderr(mut command: Command) -> io::Result<(Child, File, Option<OwnedFd>)> {
    let stderr = io::stderr();
    if stderr.is_terminal() {
        let pty = open_pty_like(stderr.as_fd())?;
        let held = pty.secondary.try_clone()?;
        command.stderr(Stdio::from(pty.secondary));
        let child = command.spawn()?;
        drop(command);
        return Ok((child, File::from(pty.primary), Some(held)));
    }
    command.stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let pipe = child.stderr.take().expect("stderr was configured as a pipe");
    Ok((child, File::from(OwnedFd::from(pipe)), None))
}

fn forward_stderr(child: &mut Child, mut stderr: File, echo: Echo) -> io::Result<Vec<LoggedUnit>> {
    const POLL: Duration = Duration::from_millis(50);
    const QUIET_AFTER_EXIT: Duration = Duration::from_millis(100);
    let mut filter = LogFilter::new(echo);
    let mut out = Vec::new();
    let mut buffer = vec![0u8; 16 * 1024];
    let mut terminal = io::stderr();
    let mut exited_at: Option<Instant> = None;
    loop {
        if readable(stderr.as_fd(), POLL)? {
            match stderr.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    out.clear();
                    filter.feed(&buffer[..read], &mut out);
                    let _ = terminal.write_all(&out);
                    if exited_at.is_some() {
                        exited_at = Some(Instant::now());
                    }
                    continue;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if err.raw_os_error() == Some(libc::EIO) => break,
                Err(err) => return Err(err),
            }
        }
        match exited_at {
            Some(at) if at.elapsed() >= QUIET_AFTER_EXIT => break,
            Some(_) => {}
            None if child.try_wait()?.is_some() => exited_at = Some(Instant::now()),
            None => {}
        }
    }
    out.clear();
    filter.finish(&mut out);
    let _ = terminal.write_all(&out);
    Ok(filter.into_units())
}

fn readable(fd: BorrowedFd<'_>, timeout: Duration) -> io::Result<bool> {
    let mut poll = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let timeout = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: `poll` reads and writes exactly one pollfd through a valid, aligned pointer.
    let ready = unsafe { libc::poll(&mut poll, 1, timeout) };
    if ready < 0 {
        let err = io::Error::last_os_error();
        return if err.kind() == io::ErrorKind::Interrupted { Ok(false) } else { Err(err) };
    }
    Ok(ready > 0 && poll.revents != 0)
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

    #[test]
    fn a_cargo_log_the_person_set_is_kept_and_shown() {
        let (echo, value) = cargo_log_setting(Some("cargo::ops=trace".into()));
        assert_eq!(echo, Echo::Keep);
        assert_eq!(value, OsString::from(format!("cargo::ops=trace,{}", cargo_log::DIRECTIVE)));
        assert_eq!(cargo_log_setting(Some("".into())).0, Echo::Strip);
        assert_eq!(cargo_log_setting(None), (Echo::Strip, OsString::from(cargo_log::DIRECTIVE)));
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
