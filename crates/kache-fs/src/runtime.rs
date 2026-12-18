use rustix::fs::{self, Mode, OFlags};
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub fn validate_socket_path(path: &Path) -> io::Result<()> {
    // SAFETY: sockaddr_un contains only integer fields and a char array.
    let address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let limit = address.sun_path.len() - 1;
    let bytes = path.as_os_str().as_encoded_bytes().len();
    if bytes > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "socket path is {bytes} bytes, but a Unix socket path can be at most {limit} on this platform: {}. Point KACHE_SOCKET_PATH at a shorter absolute path, or set a shorter KACHE_RUNTIME_DIR / [cache] runtime_dir.",
                path.display()
            ),
        ));
    }
    Ok(())
}

/// Stable, private node-local runtime. The shared directory outlives its callers;
/// daemon lifecycle locks own socket cleanup, not individual compiler clients.
pub fn private_runtime_dir(identity: &str) -> io::Result<PathBuf> {
    // Retain the system-owned alias: its resolved target can be arbitrarily deep.
    let directory = private_runtime_dir_in(Path::new("/tmp"), identity)?;
    Ok(Path::new("/tmp").join(directory.file_name().unwrap()))
}

fn private_runtime_dir_in(parent: &Path, identity: &str) -> io::Result<PathBuf> {
    if identity.len() != 32 || !identity.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid runtime identity",
        ));
    }
    let uid = rustix::process::geteuid().as_raw();
    let parent = parent.canonicalize()?;
    let parent_handle = trusted_parent(&parent, uid)?;
    let name = format!("kache-{uid}-{identity}");
    match fs::mkdirat(&parent_handle, name.as_str(), Mode::from_raw_mode(0o700)) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
        Err(error) => return Err(error.into()),
    }
    let directory = open_directory_at(&parent_handle, OsStr::new(&name))?;
    let metadata = directory.metadata()?;
    verify_private(&metadata, uid)?;
    let path = parent.join(name);
    verify_named_directory(&path, &metadata)?;
    Ok(path)
}

fn verify_named_directory(path: &Path, metadata: &std::fs::Metadata) -> io::Result<()> {
    let named = std::fs::symlink_metadata(path)?;
    if !named.is_dir() || named.dev() != metadata.dev() || named.ino() != metadata.ino() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "runtime directory was replaced",
        ));
    }
    Ok(())
}

const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

fn trusted_parent(parent: &Path, uid: u32) -> io::Result<File> {
    let mut directory = File::from(fs::open("/", DIRECTORY_FLAGS, Mode::empty())?);
    verify_parent(&directory.metadata()?, uid)?;
    for component in parent.components().skip(1) {
        directory = open_directory_at(&directory, component.as_os_str())?;
        verify_parent(&directory.metadata()?, uid)?;
    }
    Ok(directory)
}

fn verify_parent(metadata: &std::fs::Metadata, uid: u32) -> io::Result<()> {
    if (metadata.uid() != 0 && metadata.uid() != uid)
        || (metadata.mode() & 0o022 != 0 && metadata.mode() & 0o1000 == 0)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe runtime ancestor",
        ));
    }
    Ok(())
}

fn open_directory_at(parent: &File, name: &OsStr) -> io::Result<File> {
    Ok(File::from(fs::openat(
        parent,
        name,
        DIRECTORY_FLAGS,
        Mode::empty(),
    )?))
}

fn verify_private(metadata: &std::fs::Metadata, uid: u32) -> io::Result<()> {
    if metadata.uid() != uid || metadata.mode() & 0o7777 != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "runtime directory must be owned by the current user with permissions 0700",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::{PermissionsExt, symlink};
    const ID: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn private_runtime_is_shared_by_concurrent_callers_and_rejects_hostile_entries() {
        let root = crate::testutil::TempDir::new("runtime");
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let barrier = std::sync::Barrier::new(8);
        let paths = std::thread::scope(|scope| {
            (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        private_runtime_dir_in(root.path(), ID).unwrap()
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|t| t.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert!(paths.iter().all(|p| p == &paths[0]));
        let path = &paths[0];
        let metadata = std::fs::metadata(path).unwrap();
        assert_eq!(metadata.mode() & 0o7777, 0o700);
        assert!(verify_private(&metadata, metadata.uid().wrapping_add(1)).is_err());
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_runtime_dir_in(root.path(), ID).is_err());
        assert_eq!(std::fs::metadata(path).unwrap().mode() & 0o7777, 0o755);
        std::fs::remove_dir(path).unwrap();
        let victim = root.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        symlink(&victim, path).unwrap();
        assert!(private_runtime_dir_in(root.path(), ID).is_err());
        assert!(
            std::fs::symlink_metadata(path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn runtime_name_must_still_refer_to_the_opened_directory() {
        let root = crate::testutil::TempDir::new("runtime-replaced");
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = private_runtime_dir_in(root.path(), ID).unwrap();
        let parent = trusted_parent(&root.path().canonicalize().unwrap(), rustix::process::geteuid().as_raw()).unwrap();
        let handle = open_directory_at(&parent, path.file_name().unwrap()).unwrap();
        let opened = handle.metadata().unwrap();
        verify_named_directory(&path, &opened).unwrap();
        std::fs::rename(&path, root.path().join("old")).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(verify_named_directory(&path, &opened).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn runtime_rejects_a_regular_file_and_an_unsafe_parent() {
        let root = crate::testutil::TempDir::new("runtime-refusals");
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = private_runtime_dir_in(root.path(), ID).unwrap();
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, b"keep").unwrap();
        assert!(private_runtime_dir_in(root.path(), ID).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
        std::fs::remove_file(&path).unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(private_runtime_dir_in(root.path(), ID).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(private_runtime_dir_in(root.path(), ID).unwrap(), path);
    }

    #[test]
    fn socket_limits_count_native_bytes_and_accept_the_boundary() {
        let limit = if cfg!(target_os = "linux") { 107 } else { 103 };
        assert!(validate_socket_path(Path::new(&"x".repeat(limit))).is_ok());
        assert!(validate_socket_path(Path::new(&"x".repeat(limit + 1))).is_err());
        assert!(
            validate_socket_path(Path::new(&std::ffi::OsString::from_vec(vec![0xff; limit])))
                .is_ok()
        );
        assert!(
            validate_socket_path(Path::new(&std::ffi::OsString::from_vec(vec![
                0xff;
                limit + 1
            ])))
            .is_err()
        );
        assert!(private_runtime_dir_in(Path::new("/tmp"), "../bad").is_err());
    }
}
