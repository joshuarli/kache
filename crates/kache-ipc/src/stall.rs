//! A short memory of a daemon that accepted a connection and stopped answering.
//!
//! A stopped or wedged daemon still completes `connect`, so every wrapper waits
//! out its handoff deadline before it may compile locally. The first wrapper to
//! see that records a marker beside the socket; wrappers that start inside the
//! window skip the daemon and compile locally at once. The marker only decides
//! to *skip* a handoff: a daemon is never trusted, and a cache decision is never
//! made, on its strength. It is advisory data under the same rules as the
//! socket: a regular file owned by this user that no one else can write.

use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long wrappers skip a daemon after one handoff found it unresponsive.
pub const WINDOW: Duration = Duration::from_secs(30);

/// What the marker beside a socket says now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Memory {
    /// No trustworthy marker.
    Absent,
    /// A trustworthy marker inside the window: skip the daemon.
    Recent,
    /// A trustworthy marker older than the window: ask the daemon again, and
    /// clear the marker once it answers.
    Expired,
}

/// The test seam for the window; wrappers never set it.
pub fn window() -> Duration {
    std::env::var("KACHE_TEST_STALL_WINDOW_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(WINDOW, Duration::from_millis)
}

/// Whether a handoff to the daemon at `socket` found it unresponsive within the
/// window, so work for it would wait on a daemon that is not serving.
pub fn is_recent(socket: &Path) -> bool {
    recall(socket, window()) == Memory::Recent
}

pub fn marker_path(socket: &Path) -> PathBuf {
    socket.with_extension("stalled")
}

/// Read the marker for `socket` without following links. A marker that is not
/// a regular file, belongs to another user, is writable by others, or is dated
/// in the future is ignored, as if absent.
pub fn recall(socket: &Path, window: Duration) -> Memory {
    recall_at(socket, window, SystemTime::now())
}

fn recall_at(socket: &Path, window: Duration, now: SystemTime) -> Memory {
    let Ok(metadata) = std::fs::symlink_metadata(marker_path(socket)) else {
        return Memory::Absent;
    };
    if !metadata.file_type().is_file()
        || metadata.uid() != crate::self_uid()
        || metadata.permissions().mode() & 0o022 != 0
    {
        return Memory::Absent;
    }
    match metadata
        .modified()
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
    {
        Some(age) if age < window => Memory::Recent,
        Some(_) => Memory::Expired,
        None => Memory::Absent,
    }
}

/// Date the marker now. Never follows a link, so a planted symlink cannot make
/// this write elsewhere.
pub fn record(socket: &Path) -> io::Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(marker_path(socket))?;
    file.set_modified(SystemTime::now())
}

/// Forget the marker. The daemon answered, or a new one became ready.
pub fn clear(socket: &Path) {
    let _ = std::fs::remove_file(marker_path(socket));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn socket(root: &Path) -> PathBuf {
        root.join("daemon.sock")
    }

    #[test]
    fn a_recorded_marker_is_recent_then_expires_and_clears() {
        let root = tempfile::tempdir().unwrap();
        let socket = socket(root.path());
        assert_eq!(recall(&socket, WINDOW), Memory::Absent);
        record(&socket).unwrap();
        assert_eq!(recall(&socket, WINDOW), Memory::Recent);
        let now = SystemTime::now();
        assert_eq!(
            recall_at(&socket, WINDOW, now + WINDOW + Duration::from_secs(1)),
            Memory::Expired
        );
        assert_eq!(recall(&socket, Duration::ZERO), Memory::Expired);
        clear(&socket);
        assert_eq!(recall(&socket, WINDOW), Memory::Absent);
        clear(&socket);
    }

    #[test]
    fn recording_again_renews_an_old_marker() {
        let root = tempfile::tempdir().unwrap();
        let socket = socket(root.path());
        record(&socket).unwrap();
        let old = SystemTime::now() - WINDOW * 2;
        std::fs::File::options()
            .write(true)
            .open(marker_path(&socket))
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(recall(&socket, WINDOW), Memory::Expired);
        record(&socket).unwrap();
        assert_eq!(recall(&socket, WINDOW), Memory::Recent);
    }

    #[test]
    fn a_marker_from_the_future_or_with_open_permissions_is_ignored() {
        let root = tempfile::tempdir().unwrap();
        let socket = socket(root.path());
        record(&socket).unwrap();
        assert_eq!(
            recall_at(&socket, WINDOW, SystemTime::now() - Duration::from_secs(60)),
            Memory::Absent
        );
        for mode in [0o620, 0o602, 0o666] {
            std::fs::set_permissions(marker_path(&socket), PermissionsExt::from_mode(mode))
                .unwrap();
            assert_eq!(recall(&socket, WINDOW), Memory::Absent, "{mode:o}");
        }
        std::fs::set_permissions(marker_path(&socket), PermissionsExt::from_mode(0o640)).unwrap();
        assert_eq!(recall(&socket, WINDOW), Memory::Recent);
    }

    #[test]
    fn a_link_or_directory_is_never_a_marker_and_is_never_written_through() {
        let root = tempfile::tempdir().unwrap();
        let socket = socket(root.path());
        let target = root.path().join("target");
        std::fs::write(&target, b"x").unwrap();
        let old = SystemTime::now() - WINDOW * 2;
        std::fs::File::options()
            .write(true)
            .open(&target)
            .unwrap()
            .set_modified(old)
            .unwrap();
        symlink(&target, marker_path(&socket)).unwrap();
        assert_eq!(recall(&socket, WINDOW), Memory::Absent);
        assert!(record(&socket).is_err());
        assert_eq!(
            std::fs::metadata(&target).unwrap().modified().unwrap(),
            old,
            "the link target must not be touched"
        );
        std::fs::remove_file(marker_path(&socket)).unwrap();
        std::fs::create_dir(marker_path(&socket)).unwrap();
        assert_eq!(recall(&socket, WINDOW), Memory::Absent);
    }
}
