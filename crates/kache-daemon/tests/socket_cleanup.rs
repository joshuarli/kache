//! Successor-safe cleanup on real Unix sockets.
#![cfg(feature = "local")]
use kache_daemon::local::unix_socket::{self, Bound, SocketGuard};
use std::os::unix::{fs::MetadataExt, net::UnixStream};

#[test]
fn late_cleanup_cannot_unlink_the_successor() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("service.sock");
    let Bound::Won(old) = unix_socket::acquire(&socket).unwrap() else {
        panic!("first owner")
    };
    let cleanup = SocketGuard::capture(&socket).unwrap();
    let old_inode = std::fs::metadata(&socket).unwrap().ino();
    std::fs::remove_file(&socket).unwrap();
    let Bound::Won(new) = unix_socket::acquire(&socket).unwrap() else {
        panic!("successor")
    };
    assert_ne!(std::fs::metadata(&socket).unwrap().ino(), old_inode);
    drop(cleanup);
    assert!(UnixStream::connect(&socket).is_ok());
    let cleanup = SocketGuard::capture(&socket).unwrap();
    drop(new);
    drop(cleanup);
    assert!(!socket.exists());
    drop(old);
}

#[test]
fn a_captured_socket_stops_being_current_once_removed_or_replaced() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("service.sock");
    let Bound::Won(old) = unix_socket::acquire(&socket).unwrap() else {
        panic!("first owner")
    };
    let cleanup = SocketGuard::capture(&socket).unwrap();
    let identity = cleanup.identity();
    assert!(identity.is_current());
    std::fs::remove_file(&socket).unwrap();
    assert!(!identity.is_current());
    let Bound::Won(new) = unix_socket::acquire(&socket).unwrap() else {
        panic!("successor")
    };
    assert!(!identity.is_current());
    assert!(SocketGuard::capture(&socket).unwrap().identity().is_current());
    drop((old, new));
}
