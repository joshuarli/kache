//! Unix socket setup and timeout transitions for compiler handoff.

use anyhow::Result;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) struct Connection {
    inner: UnixStream,
}

#[cfg(unix)]
impl std::os::fd::AsFd for Connection {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.inner.as_fd()
    }
}

impl Connection {
    /// Connect, then bound every read and write by `limit`. A daemon that is
    /// stopped keeps accepting until its queue is full; after that a blocking
    /// `connect` on Linux waits for it without end, so the connect is bounded
    /// too. The peer must be this user's process.
    pub(super) fn connect_within(socket: &Path, limit: Duration) -> Result<Self> {
        let path = socket.to_owned();
        let inner = crate::finish_by(Instant::now() + limit, move || UnixStream::connect(path))
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "the daemon did not take the connection",
                )
            })??;
        crate::require_self_peer(crate::peer_euid_std(&inner))?;
        inner.set_read_timeout(Some(limit))?;
        inner.set_write_timeout(Some(limit))?;
        Ok(Self { inner })
    }

    /// Wait for Commit's acknowledgement for at most `limit`.
    pub(super) fn await_acceptance(&self, limit: Duration) -> Result<()> {
        self.inner.set_read_timeout(Some(limit))?;
        Ok(())
    }

    /// The daemon accepted: a compiler may now run for as long as it needs.
    /// Fails on macOS when the peer has already closed.
    pub(super) fn accepted(&self) -> Result<()> {
        self.inner.set_read_timeout(None)?;
        Ok(())
    }
}

impl Read for &Connection {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        (&self.inner).read(bytes)
    }
}

impl Write for &Connection {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        (&self.inner).write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&self.inner).flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    fn timeout(connection: &Connection, option: libc::c_int) -> std::time::Duration {
        let mut value: libc::timeval = unsafe { std::mem::zeroed() };
        let mut length = std::mem::size_of_val(&value) as libc::socklen_t;
        assert_eq!(
            unsafe {
                libc::getsockopt(
                    connection.inner.as_raw_fd(),
                    libc::SOL_SOCKET,
                    option,
                    (&mut value as *mut libc::timeval).cast(),
                    &mut length,
                )
            },
            0
        );
        assert!(value.tv_sec >= 0 && value.tv_usec >= 0);
        std::time::Duration::from_secs(value.tv_sec as u64)
            + std::time::Duration::from_micros(value.tv_usec as u64)
    }

    #[test]
    fn acceptance_has_its_own_read_deadline_and_a_long_compiler_run_has_none() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let path = root.path().join("control");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let connection =
            Connection::connect_within(&path, crate::execution::PREPARE_TIMEOUT).unwrap();
        assert_eq!(
            timeout(&connection, libc::SO_RCVTIMEO),
            std::time::Duration::from_secs(5)
        );
        connection
            .await_acceptance(std::time::Duration::from_secs(30))
            .unwrap();
        assert_eq!(
            timeout(&connection, libc::SO_RCVTIMEO),
            std::time::Duration::from_secs(30)
        );
        connection.accepted().unwrap();
        assert_eq!(
            timeout(&connection, libc::SO_RCVTIMEO),
            std::time::Duration::ZERO
        );
        assert_eq!(
            timeout(&connection, libc::SO_SNDTIMEO),
            std::time::Duration::from_secs(5)
        );
    }
}
