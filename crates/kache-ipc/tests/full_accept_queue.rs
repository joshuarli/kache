//! A stopped daemon keeps accepting until its listen queue is full; after that
//! a blocking `connect` on Linux waits for it without end. The handoff must
//! still give up, because fallback rights exist only before Commit and the
//! compiler is waiting behind this connect (KACH-104).
//!
//! macOS refuses the connection at once instead, which the handoff already
//! treats as "no daemon", so this is Linux-only. It lives in its own test
//! binary because it leaves a connect blocked for the rest of the process.

#![cfg(target_os = "linux")]

use kache_ipc::execution::{Handoff, try_handoff};
use kache_protocol::execution::{
    EXECUTION_VERSION, ExecutionChannels, ExecutionEntry, ExecutionRequest, NativeString,
};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

#[test]
fn a_full_accept_queue_is_unresponsive_not_a_hang() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("daemon.sock");
    let _listener = UnixListener::bind(&socket).unwrap();

    // Queue connections nobody accepts until a connect no longer completes.
    let connected = Arc::new(AtomicUsize::new(0));
    std::thread::spawn({
        let (socket, connected) = (socket.clone(), Arc::clone(&connected));
        move || {
            // Closing the client end leaves the connection in the queue, and
            // keeps the test under the descriptor limit however deep the
            // queue is.
            while let Ok(stream) = UnixStream::connect(&socket) {
                drop(stream);
                connected.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let mut last = 0;
    let mut quiet = Instant::now();
    while quiet.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(20));
        let now = connected.load(Ordering::SeqCst);
        if now != last {
            last = now;
            quiet = Instant::now();
        }
    }
    assert!(last > 0, "no connection was queued");

    // The queue is full: a plain connect does not return.
    let (done, finished) = mpsc::channel();
    std::thread::spawn({
        let socket = socket.clone();
        move || {
            let _ = done.send(UnixStream::connect(socket).map(drop));
        }
    });
    let plain = finished.recv_timeout(Duration::from_millis(500));
    assert!(
        plain.is_err(),
        "the listen queue did not fill after {last} connections: {plain:?}"
    );

    let native = |value: &std::ffi::OsStr| NativeString::capture(value);
    let request = ExecutionRequest {
        version: EXECUTION_VERSION,
        entry: ExecutionEntry::Compiler,
        client_version: env!("CARGO_PKG_VERSION").into(),
        client_pid: std::process::id(),
        creation_mask: Some(0o022),
        argv: vec![native("/bin/true".as_ref())],
        env: vec![],
        cwd: native(root.path().as_os_str()),
        home: None,
        temp: native(root.path().as_os_str()),
        cache: None,
        executable: native(std::env::current_exe().unwrap().as_os_str()),
        startup_micros: 0,
        channels: ExecutionChannels::Unix {
            terminal: false,
            jobserver: vec![],
        },
    };
    let files = ["in", "out", "err"]
        .map(|name| std::fs::File::create(root.path().join(name)).unwrap());
    let descriptors = files.iter().map(AsFd::as_fd).collect::<Vec<_>>();

    let started = Instant::now();
    let handoff = try_handoff(&socket, &request, &descriptors).unwrap();
    assert_eq!(handoff, Handoff::Unresponsive);
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
    assert!(!kache_ipc::is_reachable(&socket));
}
