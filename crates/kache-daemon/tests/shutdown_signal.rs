//! `local::shutdown_signal` against real stop requests.
//!
//! Unix sends SIGTERM and SIGINT to this test process. Windows cannot raise a
//! console close, logoff or shutdown from a test, and Ctrl+C reaches every
//! process on a console, so a helper process with a console of its own sends
//! Ctrl+C to itself.

#![cfg(all(feature = "local", feature = "async"))]

use std::{future::Future, pin::Pin, task::Poll, time::Duration};

use kache_daemon::local::shutdown_signal;

/// True when `future` is not complete yet. Polls it once.
async fn is_pending(mut future: Pin<&mut impl Future<Output = ()>>) -> bool {
    std::future::poll_fn(move |cx| Poll::Ready(future.as_mut().poll(cx).is_pending())).await
}

#[tokio::test]
async fn sigterm_and_sigint_each_complete_the_shutdown_signal() {
    use std::process::Command;
    for signal in ["TERM", "INT"] {
        let mut shutdown = std::pin::pin!(shutdown_signal().unwrap());
        assert!(
            is_pending(shutdown.as_mut()).await,
            "complete before SIG{signal}"
        );

        // Handlers are installed when `shutdown_signal` returns, so the signal
        // reaches them instead of ending this process.
        let sent = Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(std::process::id().to_string())
            .status()
            .unwrap();
        assert!(sent.success());
        tokio::time::timeout(Duration::from_secs(10), shutdown)
            .await
            .unwrap_or_else(|_| panic!("SIG{signal} did not complete the shutdown signal"));
    }
}
