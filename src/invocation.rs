mod compiler;
pub(crate) mod execution;
pub(crate) mod io;
pub(crate) mod process;
pub(crate) mod unix_broker;
mod workspace;

/// Inputs and timing transferred to one synchronous compiler request.
pub(crate) struct InvocationContext {
    /// The existing daemon owns background work started by this invocation.
    pub(crate) daemon: Option<std::sync::Arc<crate::daemon::Daemon>>,
    pub(crate) env: InvocationEnv,
    pub(crate) started_at: std::time::Instant,
    pub(crate) shim_stem: String,
    pub(crate) io: io::InvocationIo,
    pub(crate) cancellation: Option<process::Cancellation>,
    pub(crate) jobserver: kache_ipc::jobserver::Descriptors,
}

/// Keep a store-key waiter inside the caller's cancellation lifetime.
pub(crate) fn wait_for_committed(
    store: &crate::store::Store,
    key: &str,
    timeout: Option<std::time::Duration>,
) -> anyhow::Result<bool> {
    store.wait_for_committed_with(key, timeout, || Ok(process::check()?))
}

pub(crate) use compiler::CompilerCommand;
pub(crate) use kache_config::InvocationEnv;

/// Variables a shell or build driver rewrites for each command it runs. None
/// changes what a compiler driver's probe reports or what the preprocessor
/// expands: `_`, `OLDPWD` and `SHLVL` are shell bookkeeping, and the rest
/// name this run's jobserver (`--jobserver-auth=fifo:/tmp/GMfifo…` differs
/// per GNU make run) or its parallelism.
pub(crate) const PER_COMMAND_ENV: &[&str] = &[
    "_",
    "OLDPWD",
    "SHLVL",
    "CARGO_MAKEFLAGS",
    "MAKEFLAGS",
    "MFLAGS",
    "MAKELEVEL",
    "NUM_JOBS",
];
