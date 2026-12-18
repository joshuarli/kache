//! Adapt engine-owned streams to the shared synchronous client.

use super::InvocationContext;
use anyhow::Result;
use kache_ipc::execution::Handoff;
use std::path::Path;

#[cfg(test)]
pub(crate) fn try_execute(
    socket: &Path,
    args: &[String],
    context: &InvocationContext,
) -> Result<Option<i32>> {
    try_execute_with_trust(socket, args, context, false)
}

#[cfg(test)]
pub(crate) fn try_execute_with_trust(
    socket: &Path,
    args: &[String],
    context: &InvocationContext,
    trusted_pipeline: bool,
) -> Result<Option<i32>> {
    Ok(match handoff_with_trust(socket, args, context, trusted_pipeline)? {
        Handoff::Executed(exit) => Some(exit),
        Handoff::Local | Handoff::Unresponsive | Handoff::Remembered => None,
    })
}

pub(crate) fn handoff_with_trust(
    socket: &Path,
    args: &[String],
    context: &InvocationContext,
    trusted_pipeline: bool,
) -> Result<Handoff> {
    let (files, terminal) = match context.io.transfer_files() {
        Ok(files) => files,
        Err(error) => {
            log::debug!("compiler streams cannot be transferred: {error}");
            return Ok(Handoff::Local);
        }
    };
    let executable = match crate::platform::frontend_executable() {
        Ok(path) => path,
        Err(error) => {
            log::debug!("compiler client executable cannot be resolved: {error}");
            return Ok(Handoff::Local);
        }
    };
    let args = args
        .iter()
        .map(std::ffi::OsString::from)
        .collect::<Vec<_>>();
    kache_client::Execution {
        entry: kache_protocol::execution::ExecutionEntry::Compiler,
        args: &args,
        env: &context.env,
        started_at: context.started_at,
        executable: &executable,
        files: &files,
        terminal,
        client_version: crate::VERSION,
    }
    .handoff_with_trust(socket, trusted_pipeline)
}
