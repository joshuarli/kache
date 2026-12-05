//! Home and cache directories for the current user.
//!
//! Two functions, the only `dirs` queries kache ever made: [`home_dir`]
//! and [`cache_dir`], with the same per-platform answers. Unix reads
//! `$HOME` with a passwd fallback when it is unset; Linux honors
//! `$XDG_CACHE_HOME` when absolute; macOS uses `~/Library/Caches`;
//! Windows asks the shell for the profile and local-app-data folders.

#![deny(clippy::cast_sign_loss)]

use std::path::PathBuf;

/// The current user's home directory: `$HOME` on unix (falling back to
/// the passwd entry when unset), the profile folder on Windows.
pub fn home_dir() -> Option<PathBuf> {
    imp::home_dir()
}

/// Directory for cached data: `$XDG_CACHE_HOME` when absolute, else
/// `~/.cache` on Linux; `~/Library/Caches` on macOS; local app data on
/// Windows.
pub fn cache_dir() -> Option<PathBuf> {
    imp::cache_dir()
}

#[cfg(unix)]
mod imp {
    use std::ffi::{CStr, OsString};
    use std::mem;
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;
    use std::ptr;

    pub fn home_dir() -> Option<PathBuf> {
        std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .or_else(passwd_home)
            .map(PathBuf::from)
    }

    pub fn cache_dir() -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            home_dir().map(|home| home.join("Library/Caches"))
        }
        #[cfg(not(target_os = "macos"))]
        {
            std::env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| home_dir().map(|home| home.join(".cache")))
        }
    }

    fn passwd_home() -> Option<OsString> {
        // Mirrors the libc fallback the previous implementation used: look
        // up the current uid when `$HOME` is missing (daemons, launchd).
        // Safety: `storage` has `capacity` allocated bytes, so the buffer
        // pointer is valid for `getpwuid_r` to fill; the entry's `pw_dir`
        // points into that buffer and is copied out before it drops.
        let capacity =
            usize::try_from(unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) }).unwrap_or(512);
        let mut storage = Vec::with_capacity(capacity);
        let mut entry: libc::passwd = unsafe { mem::zeroed() };
        let mut found = ptr::null_mut();
        let status = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut entry,
                storage.as_mut_ptr() as *mut libc::c_char,
                capacity,
                &mut found,
            )
        };
        if status != 0 || found.is_null() || entry.pw_dir.is_null() {
            return None;
        }
        let dir = unsafe { CStr::from_ptr(entry.pw_dir) };
        if dir.is_empty() {
            return None;
        }
        Some(OsStringExt::from_vec(dir.to_bytes().to_vec()))
    }
}



#[cfg(all(test, unix))]
mod tests {
    use super::home_dir;
    use crate::process_state_test::process_state_test_lock;
    use std::ffi::{OsStr, OsString};
    use std::path::PathBuf;

    struct HomeGuard {
        previous: Option<OsString>,
    }

    impl HomeGuard {
        fn set(value: Option<&OsStr>) -> Self {
            let previous = std::env::var_os("HOME");
            unsafe {
                match value {
                    Some(value) => std::env::set_var("HOME", value),
                    None => std::env::remove_var("HOME"),
                }
            }
            Self { previous }
        }
    }

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            unsafe {
                match self.previous.as_ref() {
                    Some(value) => std::env::set_var("HOME", value),
                    None => std::env::remove_var("HOME"),
                }
            }
        }
    }

    #[test]
    fn home_dir_prefers_non_empty_home() {
        let _lock = process_state_test_lock();
        let dir = PathBuf::from("/nonexistent-kache-home-filter-test");
        let _guard = HomeGuard::set(Some(dir.as_os_str()));
        assert_eq!(home_dir(), Some(dir));
    }

    #[test]
    fn home_dir_ignores_empty_home() {
        let _lock = process_state_test_lock();
        let _guard = HomeGuard::set(Some(OsStr::new("")));
        assert_ne!(home_dir(), Some(PathBuf::from("")));
    }
}
