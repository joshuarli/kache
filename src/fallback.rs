//! macOS compiler admission uses the peer's kernel audit identity.

pub(crate) use kache_protocol::fallback::Attempt;

#[cfg(any(test, target_os = "macos"))]
#[path = "fallback/sandbox.rs"]
mod sandbox;

#[cfg(target_os = "macos")]
#[path = "fallback/macos.rs"]
mod macos;

#[cfg(target_os = "macos")]
pub(crate) fn compiler_peer_may_delegate(
    token: kache_ipc::PeerAuditToken,
    trusted_pipeline: bool,
) -> bool {
    macos::compiler_peer_may_delegate(token, trusted_pipeline)
}

/// Whether a daemon could accept compiler execution from this process. A daemon
/// started when it cannot would refuse its parent and inherit its sandbox.
#[cfg(unix)]
pub(crate) fn daemon_could_accept_this_process(_trusted_pipeline: bool) -> bool {
    #[cfg(target_os = "macos")]
    return macos::own_process_may_delegate(_trusted_pipeline);
    #[cfg(not(target_os = "macos"))]
    true
}
