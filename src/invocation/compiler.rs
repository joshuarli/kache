//! The user's compiler, launched as the caller spelled it.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus, Output};

use super::InvocationEnv;
use super::process::CommandExt as _;

/// A compiler that runs in the invocation's own working directory.
///
/// A compiler may derive its resource directory from `argv[0]` and write it
/// into the object, so a relative spelling must reach it unchanged. The working
/// directory then selects the program, and any other directory would select a
/// different file. This type therefore offers no way to change it. Work that
/// runs elsewhere uses [`InvocationEnv::command`], which resolves the program.
pub(crate) struct CompilerCommand(Command);

impl CompilerCommand {
    pub(crate) fn new(env: &InvocationEnv, program: impl AsRef<OsStr>) -> io::Result<Self> {
        let program = program.as_ref();
        let mut command = env.command(program)?;
        let path = Path::new(program);
        if path.is_relative()
            && path.components().count() > 1
            && let Some(cwd) = env.cwd()
        {
            command = Command::new(program);
            command.env_clear().envs(env.vars_os()).current_dir(cwd);
        }
        Ok(Self(command))
    }

    pub(crate) fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.0.arg(arg);
        self
    }

    pub(crate) fn args(&mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> &mut Self {
        self.0.args(args);
        self
    }

    pub(crate) fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.0.env(name, value);
        self
    }

    pub(crate) fn env_remove(&mut self, name: impl AsRef<OsStr>) -> &mut Self {
        self.0.env_remove(name);
        self
    }

    /// Run with null stdin and both output streams captured.
    pub(crate) fn output(&mut self) -> io::Result<Output> {
        self.0.invocation_output()
    }

    /// Run with the invocation's own standard streams.
    pub(crate) fn status(&mut self) -> io::Result<ExitStatus> {
        super::io::status(&mut self.0)
    }
}
