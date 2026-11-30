//! Signal dispositions while Cargo runs and while a profile is collected, adapted from cargo-gc,
//! MIT.

use std::io;
use std::process::Child;
use std::sync::atomic::{AtomicI32, Ordering};

static CHILD: AtomicI32 = AtomicI32::new(0);
static RECEIVED: AtomicI32 = AtomicI32::new(0);

const HANDLED: [libc::c_int; 4] = [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGHUP];

extern "C" fn record(signal: libc::c_int) {
    RECEIVED.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst).ok();
}

extern "C" fn record_and_pass_on(signal: libc::c_int) {
    record(signal);
    let child = CHILD.load(Ordering::SeqCst);
    if child <= 0 {
        return;
    }
    let errno = errno_location();
    // SAFETY: errno_location returns this thread's errno, readable from a signal handler.
    let saved = unsafe { errno.read() };
    // SAFETY: kill is async-signal-safe and has no memory preconditions.
    unsafe { libc::kill(child, signal) };
    // SAFETY: as for the read.
    unsafe { errno.write(saved) };
}

#[cfg(target_os = "linux")]
fn errno_location() -> *mut libc::c_int {
    // SAFETY: __errno_location has no preconditions and returns this thread's errno.
    unsafe { libc::__errno_location() }
}

#[cfg(target_os = "macos")]
fn errno_location() -> *mut libc::c_int {
    // SAFETY: __error has no preconditions and returns this thread's errno.
    unsafe { libc::__error() }
}

pub(crate) fn received() -> Option<libc::c_int> {
    Some(RECEIVED.load(Ordering::SeqCst)).filter(|signal| *signal != 0)
}

pub(crate) fn interrupted() -> bool {
    received().is_some()
}

pub(crate) struct Signals {
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

impl Signals {
    pub(crate) fn forwarding_to_child() -> io::Result<Self> {
        Self::install(|signal| if signal == libc::SIGTERM || signal == libc::SIGHUP { record_and_pass_on } else { record })
    }

    pub(crate) fn cancelling() -> io::Result<Self> {
        Self::install(|_| record)
    }

    fn install(handler_for: impl Fn(libc::c_int) -> extern "C" fn(libc::c_int)) -> io::Result<Self> {
        CHILD.store(0, Ordering::SeqCst);
        RECEIVED.store(0, Ordering::SeqCst);
        let mut signals = Self { previous: Vec::new() };
        for signal in HANDLED {
            // SAFETY: sigaction is plain integers and pointers, for which all zeroes is valid.
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = handler_for(signal) as libc::sighandler_t;
            action.sa_flags = 0;
            // SAFETY: the mask pointer is valid and aligned.
            unsafe { libc::sigemptyset(&raw mut action.sa_mask) };
            // SAFETY: as for the action.
            let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: both pointers are valid and aligned, and the handlers only touch atomics, errno and kill, which are async-signal-safe. A handler, unlike an ignored disposition, is reset in a child that execs.
            if unsafe { libc::sigaction(signal, &action, &mut previous) } != 0 {
                return Err(io::Error::last_os_error());
            }
            signals.previous.push((signal, previous));
        }
        Ok(signals)
    }

    pub(crate) fn pass_on_to(&self, child: &Child) {
        let pid = i32::try_from(child.id()).expect("process ids fit in pid_t");
        CHILD.store(pid, Ordering::SeqCst);
        match received() {
            Some(signal) if signal == libc::SIGTERM || signal == libc::SIGHUP => {
                // SAFETY: kill has no memory preconditions.
                unsafe { libc::kill(pid, signal) };
            }
            _ => {}
        }
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        CHILD.store(0, Ordering::SeqCst);
        for (signal, previous) in self.previous.drain(..).rev() {
            // SAFETY: `previous` is the disposition sigaction returned for this signal.
            unsafe { libc::sigaction(signal, &previous, std::ptr::null_mut()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_is_recorded_while_installed_and_the_disposition_restored_after() {
        let signals = Signals::cancelling().unwrap();
        assert_eq!(received(), None);
        // SAFETY: raise has no memory preconditions; the handler only stores an atomic.
        unsafe { libc::raise(libc::SIGHUP) };
        assert_eq!(received(), Some(libc::SIGHUP));
        drop(signals);
        // SAFETY: as for the action in install.
        let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: a null new action only reads the current one into a valid pointer.
        unsafe { libc::sigaction(libc::SIGHUP, std::ptr::null(), &mut current) };
        assert_ne!(current.sa_sigaction, record as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
}
