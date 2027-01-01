//! Compiler probe memoization.
//!
//! A "probe" is the act of asking a compiler about itself — today,
//! running `<cc> --version` to capture its version-stamped identity
//! line for the cache key. A probe's result depends only on the
//! compiler *binary*, so it is identical for every translation unit in
//! a build.
//!
//! kache runs as a fresh process per compile line (`CC=kache cc ...`),
//! so without memoization a 2000-file build would fork `cc --version`
//! 2000 times for 2000 identical answers. This module turns that into
//! one probe per build: the first process to need a compiler's config
//! runs the probe and writes a content-addressed record under the
//! cache dir; every later process reads that record instead.
//!
//! ## Why a file, not a daemon round-trip
//!
//! The record is a small JSON file. After the first write the kernel
//! page cache holds it in RAM, so every subsequent read is a
//! RAM-speed `read()` with no IPC and no dependency on the daemon
//! being alive. A regular file *is* the shared-memory area across the
//! build's processes — the kernel deduplicates it.
//!
//! ## Correctness
//!
//! A record is bound to the exact compiler binary via a `stat`
//! fingerprint (path + size + mtime, plus ctime + inode on Unix). Any
//! compiler change — an upgrade, or even a mtime-preserving `cp -p`
//! swap, which still bumps ctime — changes the key, so a stale record
//! is simply never looked up. [`ResolvedConfig::schema_version`] guards
//! against a record written by a different kache version being
//! mis-read.
//!
//! A probe-cache fault is never a compile fault: if the cache cannot be
//! keyed, read, or written, [`probe`] just runs the probe directly.
//!
//! ## Plugin seam
//!
//! [`Prober`] is the extension point. [`CcProber`] handles the
//! C-family compilers today; a `RustcProber`, or compiler-specific
//! probers that also capture the resolved `cc -###` invocation, slot
//! in behind the same trait without touching callers.

mod cache;
mod config_files;
mod include_dirs;
mod resolve;

pub(crate) use cache::prune as prune_records;
pub(crate) use resolve::is_prefix_map_flag;

use crate::invocation::CompilerCommand;
use crate::invocation::InvocationEnv;
use crate::invocation::process::CommandExt as _;
use anyhow::{Context, Result};
use deser::{Deserialize, Serialize};
pub(crate) use config_files::{ConfigInputs, config_file_flags};
pub(crate) use include_dirs::{IncludeOrder, IncludeProbe, Searched};
use std::path::Path;
use std::process::Command;

/// Schema version of a [`ResolvedConfig`] record. Bump whenever the
/// struct's shape or the probe logic changes in a way that would make
/// an old on-disk record wrong: a mismatch turns the record into a
/// cache miss (re-probe), never a wrong hit.
pub(crate) const PROBE_SCHEMA_VERSION: u32 = 15;

/// The memoized result of probing a compiler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ResolvedConfig {
    /// A self-identifying Clang driver, eligible for documented-environment keying.
    pub native_driver: bool,
    /// Schema of this record — see [`PROBE_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// Id of the [`Prober`] that produced this record (`"cc"`). Lets
    /// one cache dir hold records from multiple probers safely.
    pub prober: String,
    /// `file_name` of the compiler executable, e.g. `clang`.
    pub compiler_name: String,
    /// First line of `<cc> --version` — the version-stamped identity
    /// string. gcc, clang and Apple clang each emit a distinct line.
    pub version_line: String,
    /// Codegen-semantic tokens of the resolved `cc -###` invocation —
    /// the driver's fully-expanded `-cc1` line with host-local paths
    /// sentinelled (see [`resolve`]). `None` when `-###` produced no
    /// resolvable compile line.
    pub resolved_tokens: Option<Vec<String>>,
    /// First line of a **host** compiler's `--version` output, for
    /// driver compilers that delegate code generation to a host
    /// compiler. A host upgrade changes emitted objects with the
    /// driver itself unchanged, so drivers that need it fold this into
    /// the cache key alongside [`Self::version_line`]. `None` for
    /// probers without a host compiler (cc probes the compiler itself).
    pub host_version_line: Option<String>,
    /// The configuration files the resolved tokens were read under, checked
    /// before the record is served. `None` for a driver that names none.
    pub config_inputs: Option<ConfigInputs>,
    /// The assembler GCC runs after `cc1`, as `-###` spells it: a bare name
    /// is looked up in `PATH`. `None` when the driver assembles by itself.
    pub assembler: Option<String>,
    /// The order in which the compiler searches for headers. `None` when it did
    /// not say, and for a probe that did not ask.
    pub include_dirs: Option<IncludeOrder>,
}

impl ResolvedConfig {
    fn is_current(&self, env: &InvocationEnv) -> bool {
        self.config_inputs.as_ref().is_none_or(ConfigInputs::is_current)
            && self.include_dirs.as_ref().is_none_or(|dirs| dirs.is_current(env))
    }
}

/// What to probe.
pub(crate) struct ProbeRequest<'a> {
    /// Additional environment inputs declared for the compile key.
    pub key_env_vars: &'a [String],
    /// The compiler as named on the command line: `cc`, `clang-17`, or
    /// a path like `/usr/bin/gcc`.
    pub compiler: &'a str,
    /// Full compile arguments. `cc -###` is run with these so the
    /// driver resolves exactly what the real compile would.
    pub args: &'a [String],
    /// The configuration-identifying subset of `args` — per-TU noise
    /// (source files, `-o`, dep-file flags) removed. The probe cache
    /// is keyed on this, so every TU of a build that shares a flag set
    /// shares one resolved-invocation record.
    pub key_args: &'a [String],
    /// Per-TU path strings (this invocation's source, output, dep-file
    /// paths) to blank out of the resolved tokens. Because the record is
    /// SHARED across the build's TUs (keyed by `key_args`), a per-TU path
    /// left in the tokens would make the record TU-specific — and under
    /// `make -j` the TUs race over whose paths the first-probing TU stored,
    /// corrupting other TUs' cache keys. Blanking them keeps the record
    /// invariant. Empty for callers that have no per-TU paths to hide.
    pub per_tu_paths: &'a [String],
    /// Declared base dirs as `(root, target)` pairs: `KACHE_BASE_DIR` and
    /// `[paths].base_dirs`. A cwd or `PWD` under one is keyed by its path
    /// below the root, so a relocated tree reuses its probes. Empty keys
    /// the cwd literally.
    pub base_dirs: &'a [(String, String)],
    /// What to run to learn the compiler's built-in include directories.
    /// `None` leaves [`ResolvedConfig::include_dirs`] unset.
    pub include_probe: Option<&'a IncludeProbe>,
}

/// A compiler-family-specific probe strategy — the plugin seam.
pub(crate) trait Prober {
    /// Short, stable identifier, stored in the record and mixed into
    /// the cache key so different probers never collide.
    fn id(&self) -> &'static str;

    /// Run the probe. This forks the compiler; [`probe`] calls it at
    /// most once per compiler binary per build.
    fn probe(&self, req: &ProbeRequest<'_>) -> Result<ResolvedConfig>;

    /// Probe with the invoking client's environment and working directory.
    /// Legacy test probers can implement only `probe`; production probers
    /// override this method to launch commands from the explicit snapshot.
    fn probe_for(&self, req: &ProbeRequest<'_>, _env: &InvocationEnv) -> Result<ResolvedConfig> {
        self.probe(req)
    }
}

/// Prober for the C-family compilers (`cc`, `gcc`, `clang`, …).
pub(crate) struct CcProber;

impl Prober for CcProber {
    fn id(&self) -> &'static str {
        "cc"
    }

    fn probe(&self, req: &ProbeRequest<'_>) -> Result<ResolvedConfig> {
        self.probe_for(req, &InvocationEnv::capture())
    }

    fn probe_for(&self, req: &ProbeRequest<'_>, env: &InvocationEnv) -> Result<ResolvedConfig> {
        // Compiler identity — `cc --version`.
        let output = env
            .command(req.compiler)?
            .env("LC_ALL", "C")
            .arg("--version")
            .invocation_output()
            .with_context(|| format!("running `{} --version`", req.compiler))?;
        if !output.status.success() {
            anyhow::bail!("`{} --version` exited {}", req.compiler, output.status);
        }
        let version_line = String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .unwrap_or("unknown")
            .to_string();
        let compiler_name = Path::new(req.compiler)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(req.compiler)
            .to_string();

        let Resolution { tokens: resolved_tokens, executable, config_inputs, assembler } = resolve_invocation_for(
            req.compiler,
            req.args,
            req.per_tu_paths,
            env,
        )?;
        let compiler_path = env.resolve_program(Path::new(req.compiler))
            .and_then(|path| path.canonicalize().ok());
        let native_driver = cache::native_probe_key_for(self.id(), req, env).is_some()
            && cc_native_driver_identity(
                &version_line, compiler_path.as_deref(),
                executable.as_deref(),
            );
        let include_dirs = req.include_probe
            .and_then(|probe| IncludeOrder::ask(req.compiler, probe, env, config_inputs.as_ref()));
        Ok(ResolvedConfig {
            native_driver,
            schema_version: PROBE_SCHEMA_VERSION,
            prober: self.id().to_string(),
            compiler_name,
            version_line,
            resolved_tokens,
            host_version_line: None,
            config_inputs,
            assembler,
            include_dirs,
        })
    }
}

fn cc_native_driver_identity(version: &str, invoked: Option<&Path>, cc1: Option<&Path>) -> bool {
    version.contains("clang version ") && invoked.is_some() && invoked == cc1
}

pub(crate) fn opaque_env_is_keyed(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_none_or(|name| !cache::is_volatile_env_name(name))
}

/// Compiler family detected via `-E` preprocessing probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbedFamily {
    Gnu,
    Clang,
}

/// Probe an unknown binary via `-E -P -x c <source-file>` to detect its
/// compiler family.
///
/// Writes a small C snippet containing `#if defined(__clang__)` /
/// `#elif defined(__GNUC__)` markers to a temporary source file and scans
/// the preprocessor output.
///
/// Results are memoized in the existing probe cache under prober id
/// `"cc-family"`. No changes to `ResolvedConfig` — the family string
/// is stored in the `version_line` field of the existing record format.
///
/// Cache directory for the family probe, straight from the environment.
///
/// Avoids parsing the full TOML config just to get the cache directory on
/// the fast path — but expands a tilde exactly like `Config::load` would.
/// Taking the env value verbatim wrote probe records under a literal
/// `./~/probes/` for values the shell never expanded (systemd Environment=
/// files, and the tilde-expansion tests' env windows in CI) (#673).
#[cfg(test)]
fn family_probe_cache_dir() -> std::path::PathBuf {
    family_probe_cache_dir_for(&InvocationEnv::capture()).expect("client cache directory resolves")
}

fn family_probe_cache_dir_for(env: &InvocationEnv) -> Option<std::path::PathBuf> {
    let path = env
        .var_os("KACHE_CACHE_DIR")
        .map(|path| crate::config::shellexpand_for(env, &path.to_string_lossy()))
        .unwrap_or_else(|| {
            env.cache_dir()
                .unwrap_or_else(|| Path::new("/tmp"))
                .join("kache")
        });
    env.resolve(&path)
}

/// Returns `None` if the binary isn't a recognized C compiler.
#[cfg(test)]
pub(crate) fn probe_compiler_family(program: &str) -> Option<ProbedFamily> {
    probe_compiler_family_for(program, &InvocationEnv::capture())
}

pub(crate) fn probe_compiler_family_for(
    program: &str,
    env: &InvocationEnv,
) -> Option<ProbedFamily> {
    let cache_dir = family_probe_cache_dir_for(env);
    let request = ProbeRequest {
        key_env_vars: &[],
        compiler: program,
        args: &[],
        key_args: &[],
        per_tu_paths: &[],
        base_dirs: &[],
        include_probe: None,
    };
    let key = cache::probe_key_for("cc-family", &request, env);

    // Cache hit: read family from version_line.
    if let Some(ref k) = key
        && let Some(ref cache_dir) = cache_dir
        && let Some(hit) = cache::load(cache_dir, k)
    {
        match hit.version_line.as_str() {
            "clang" => return Some(ProbedFamily::Clang),
            "gnu" => return Some(ProbedFamily::Gnu),
            "none" => return None, // Cached negative!
            _ => {}                // Invalid/corrupted, treat as miss and re-probe
        }
    }

    // Miss: run the probe.
    let family = run_family_probe_for(program, env);
    let family_str = match family {
        Ok(Some(ProbedFamily::Clang)) => "clang",
        Ok(Some(ProbedFamily::Gnu)) => "gnu",
        Ok(None) => "none",
        Err(_) => return None, // Do not cache transient failures
    };

    // Store in the existing probe cache. Family (or "none") is encoded in
    // version_line — no ResolvedConfig changes needed.
    if let Some(ref k) = key
        && let Some(ref cache_dir) = cache_dir
    {
        cache::store(
            cache_dir,
            k,
            &ResolvedConfig {
                native_driver: false,
                schema_version: PROBE_SCHEMA_VERSION,
                prober: "cc-family".to_string(),
                host_version_line: None, config_inputs: None, assembler: None, include_dirs: None,
                compiler_name: std::path::Path::new(program)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(program)
                    .to_string(),
                version_line: family_str.to_string(),
                resolved_tokens: None,
            },
        );
    }

    match family {
        Ok(Some(f)) => Some(f),
        _ => None,
    }
}

const FAMILY_PROBE_SOURCE: &[u8] = b"\
#if defined(__clang__)\n\
KACHE_PROBE_CLANG\n\
#elif defined(__GNUC__)\n\
KACHE_PROBE_GNU\n\
#endif\n";

#[cfg(test)]
fn run_family_probe(program: &str) -> Result<Option<ProbedFamily>, ()> {
    run_family_probe_for(program, &InvocationEnv::capture())
}

fn run_family_probe_for(program: &str, env: &InvocationEnv) -> Result<Option<ProbedFamily>, ()> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    // Use a file rather than stdin: Windows batch wrappers pass ordinary
    // arguments through reliably, but stdin is consumed by cmd.exe instead
    // of reaching the compiler invoked by the wrapper.
    let source_file = tempfile::NamedTempFile::new_in(env.temp_dir()).map_err(|_| ())?;
    std::fs::write(source_file.path(), FAMILY_PROBE_SOURCE).map_err(|_| ())?;

    let mut child_cmd = env.command(program).map_err(|_| ())?;
    child_cmd
        .args(["-E", "-P", "-x", "c"])
        .arg(source_file.path())
        .env("LC_ALL", "C")
        .env("KACHE_FAMILY_PROBE_ACTIVE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = child_cmd
        .invocation_spawn_in_group_with_io(kache_protocol::execution::process::Stdio::STDOUT)
        .map_err(|_| ())?;
    let mut stdout_handle = child.stdout.take().ok_or(())?;
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        // Drain the child's stdout to EOF, keeping up to MAX_PROBE_OUTPUT for
        // marker scanning. Draining (rather than stopping at a fixed prefix)
        // matters twofold: the family marker can appear anywhere in the output —
        // shell stdio buffering can reorder a builtin `echo` marker behind a
        // child pipeline's bytes — and a child that keeps writing into a pipe we
        // stopped reading would block or die on SIGPIPE mid-write. The cap bounds
        // memory against a pathological program; past it we stop and let the
        // family stay undetected (the probe then falls back to a normal compile).
        const MAX_PROBE_OUTPUT: usize = 1 << 20; // 1 MiB
        let mut buf = Vec::with_capacity(8192);
        let mut chunk = [0u8; 8192];
        loop {
            match stdout_handle.read(&mut chunk) {
                Ok(0) => break,
                // Keep reading to EOF even past the cap (retaining only the
                // first MAX_PROBE_OUTPUT for marker scanning): stopping mid-write
                // would leave the child to die on SIGPIPE, whose non-success exit
                // would then discard an already-captured family marker.
                Ok(n) => {
                    let retain = n.min(MAX_PROBE_OUTPUT.saturating_sub(buf.len()));
                    buf.extend_from_slice(&chunk[..retain]);
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(buf);
    });
    let probe_timeout = env
        .var("KACHE_PROBE_TIMEOUT_MS")
        .ok()
        .and_then(|ms| ms.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(5));
    let deadline = Instant::now() + probe_timeout;
    let output = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    if output.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();
        return Err(());
    }
    let _ = reader.join();
    // Keep the leader unreaped until stdout reaches EOF. A timed-out probe
    // can then terminate descendants that still hold its output pipe.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(());
            }
        }
    };
    let output_buf = output.map_err(|_| ())?;
    if !status.success() {
        return Ok(None);
    }

    let stdout_str = String::from_utf8_lossy(&output_buf);
    let clang = stdout_str.contains("KACHE_PROBE_CLANG");
    let gnu = stdout_str.contains("KACHE_PROBE_GNU");
    match (clang, gnu) {
        (true, false) => Ok(Some(ProbedFamily::Clang)),
        (false, true) => Ok(Some(ProbedFamily::Gnu)),
        _ => Ok(None),
    }
}

/// Run `cc -### <args>` and reduce the resolved `-cc1` invocation to
/// its codegen-semantic token list.
///
/// `-###` prints the fully-resolved command lines to stderr without
/// compiling. Returns `None` on any failure — a missing compiler, a
/// non-zero exit (bad flags), or output with no `-cc1` line. The probe
/// degrades to "no resolved invocation"; it never turns a `-###`
/// hiccup into a hard error.
fn resolve_invocation_for(
    compiler: &str,
    args: &[String],
    per_tu_paths: &[String],
    env: &InvocationEnv,
) -> Result<Resolution> {
    let Some(output) = CompilerCommand::new(env, compiler)
        .ok()
        .and_then(|mut command| command.env("LC_ALL", "C").arg("-###").args(args).output().ok())
    else {
        return Ok(Resolution::default());
    };
    if !output.status.success() {
        return Ok(Resolution::default());
    }
    let stderr = std::str::from_utf8(&output.stderr).context("cc driver output is not UTF-8")?;
    let config_inputs = ConfigInputs::from_driver_output(stderr)?;
    let resolved = resolve::resolved_semantic_tokens(&stderr, per_tu_paths);
    if resolved.is_none() {
        // Every unresolvable probe looks identical from the outside: the
        // caller refuses with "resolved invocation unavailable" and the one
        // fact that would explain it — what shape `-###` actually printed —
        // was discarded here. That cost four CI rounds on #580's Windows
        // failure, where gcc quoted the `cc1.exe` path and neither extractor
        // matched. `stdout_lines` is worth recording too: a driver shim that
        // prints the resolved command to stdout leaves stderr empty, which is
        // otherwise indistinguishable from an unrecognised shape.
        log::debug!(
            "cc -### resolved no cc1 line; probe-captured flags will refuse; compiler={compiler} exit_code={:?} stderr_lines={} stdout_lines={} head:\n{}",
            output.status.code(),
            stderr.lines().count(),
            output.stdout.iter().filter(|b| **b == b'\n').count(),
            probe_stderr_head(&stderr)
        );
    }
    let executable = resolved
        .as_ref()
        .and_then(|_| resolve::cc1_executable(&stderr))
        .and_then(|path| env.resolve(Path::new(&path)))
        .and_then(|path| path.canonicalize().ok());
    Ok(Resolution {
        tokens: resolved,
        executable,
        config_inputs,
        assembler: resolve::gnu_assembler(&stderr),
    })
}

/// What `cc -###` showed: the resolved tokens, the `-cc1` executable and the
/// configuration files it was read under.
#[derive(Default)]
struct Resolution {
    tokens: Option<Vec<String>>,
    executable: Option<std::path::PathBuf>,
    config_inputs: Option<ConfigInputs>,
    assembler: Option<String>,
}

/// A bounded, log-safe head of `-###` stderr.
///
/// `-###` output is unbounded (gcc's `Configured with:` line alone runs to
/// several KB), so the head is clipped on both axes before it reaches a log
/// line. Clipping is on char boundaries, since the output carries filesystem
/// paths that need not be ASCII.
fn probe_stderr_head(stderr: &str) -> String {
    const MAX_LINES: usize = 12;
    const MAX_CHARS: usize = 300;
    stderr
        .lines()
        .take(MAX_LINES)
        .map(|line| {
            let line = line.trim();
            match line.char_indices().nth(MAX_CHARS) {
                Some((cut, _)) => format!("{}…", &line[..cut]),
                None => line.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What running the compiler probe against the live toolchain found.
///
/// Distinguishes "no compiler" (nothing to diagnose) from "compiler present
/// but `-###` resolves no compile line". The latter makes every probe-keyed
/// C/C++ flag refuse to cache — correct but silent, which is how #607's
/// Windows regressions shipped unnoticed (#626).
#[derive(Debug)]
pub(crate) enum LiveProbeDiagnostic {
    /// `cc` is missing from PATH; there is no system C toolchain to diagnose.
    NoCompiler,
    /// `cc` exists, but the diagnostic itself could not run reliably. Kept
    /// distinct from [`Self::NoCompiler`]: only genuine absence is
    /// informational, everything else can hide exactly the silent caching
    /// loss this check exists to expose (#626).
    ProbeError { detail: String },
    /// `cc -###` resolved a compile line: probe-keyed flags can cache.
    Resolved { version_line: String },
    /// The compiler runs but its `-###` output yielded no compile line:
    /// probe-keyed flags will refuse to cache on this toolchain.
    Unresolved {
        version_line: String,
        stderr_head: String,
    },
}

/// Run the compiler probe against the live toolchain, for `kache doctor`.
///
/// Calls [`CcProber`] directly rather than through [`probe`]: the on-disk
/// record may hold `resolved_tokens: None` from before a toolchain change,
/// and doctor's job is to report what the compiler does NOW (#626).
pub(crate) fn live_probe_diagnostic() -> LiveProbeDiagnostic {
    // A `cc` shim may route `-###` through Kache's fallback wrapper (such as
    // sccache), which expects an object that the dry run never creates. Probe
    // the compiler Kache actually invokes behind the shim.
    match crate::compiler::shim::resolve_real_compiler_from_env("cc") {
        Some(compiler) => live_probe_diagnostic_for(&compiler.to_string_lossy()),
        None => live_probe_diagnostic_for("cc"),
    }
}

/// [`live_probe_diagnostic`] against an explicit compiler, so the
/// absent / broken / unresolvable classifications are testable with
/// stand-in compilers.
fn live_probe_diagnostic_for(compiler: &str) -> LiveProbeDiagnostic {
    // Absence is the one informational state; every other failure below is a
    // diagnostic that could not run and must surface as such.
    match Command::new(compiler)
        .env("LC_ALL", "C")
        .arg("--version")
        .invocation_output()
    {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return LiveProbeDiagnostic::NoCompiler;
        }
        Err(error) => {
            return LiveProbeDiagnostic::ProbeError {
                detail: format!("could not run `cc --version`: {error}"),
            };
        }
        Ok(output) if !output.status.success() => {
            return LiveProbeDiagnostic::ProbeError {
                detail: format!("`{compiler} --version` exited {}", output.status),
            };
        }
        Ok(_) => {}
    }
    let dir = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(error) => {
            return LiveProbeDiagnostic::ProbeError {
                detail: format!("could not create compiler-probe directory: {error}"),
            };
        }
    };
    let source = dir.path().join("kache-doctor-probe.c");
    if let Err(error) = std::fs::write(&source, "int kache_doctor_probe(void) { return 0; }\n") {
        return LiveProbeDiagnostic::ProbeError {
            detail: format!("could not write compiler-probe source: {error}"),
        };
    }
    let args: Vec<String> = ["-O2", "-x", "c", "-c"]
        .iter()
        .map(|s| s.to_string())
        .chain([source.to_string_lossy().into_owned()])
        .collect();
    let req = ProbeRequest {
        key_env_vars: &[],
        compiler,
        args: &args,
        key_args: &args,
        per_tu_paths: &[],
        base_dirs: &[],
        include_probe: None,
    };
    let config = match CcProber.probe(&req) {
        Ok(config) => config,
        Err(error) => {
            return LiveProbeDiagnostic::ProbeError {
                detail: format!("compiler probe failed: {error:#}"),
            };
        }
    };
    if config.resolved_tokens.is_some() {
        return LiveProbeDiagnostic::Resolved {
            version_line: config.version_line,
        };
    }
    // The prober discards the raw `-###` output; re-run it for the head,
    // which is the one fact an "unresolvable probe" report needs.
    let stderr_head = Command::new(compiler)
        .env("LC_ALL", "C")
        .arg("-###")
        .args(&args)
        .invocation_output()
        .map(|o| probe_stderr_head(&String::from_utf8_lossy(&o.stderr)))
        .unwrap_or_default();
    LiveProbeDiagnostic::Unresolved {
        version_line: config.version_line,
        stderr_head,
    }
}

/// Probe a compiler, memoized through an on-disk cache under
/// `cache_dir`.
///
/// The first call for a given compiler binary runs `prober` and writes
/// a content-addressed record; later calls — this process or any
/// other — read the record. Resilient: if the cache cannot be keyed or
/// read the probe simply runs directly. A probe-cache fault never
/// fails a compile.
#[cfg(test)]
pub(crate) fn probe(
    cache_dir: &Path,
    prober: &dyn Prober,
    req: &ProbeRequest<'_>,
) -> Result<ResolvedConfig> {
    probe_for(cache_dir, prober, req, &InvocationEnv::capture())
}

pub(crate) fn probe_for(
    cache_dir: &Path,
    prober: &dyn Prober,
    req: &ProbeRequest<'_>,
    env: &InvocationEnv,
) -> Result<ResolvedConfig> {
    let key = cache::probe_key_for(prober.id(), req, env);
    let native_key = cache::native_probe_key_for(prober.id(), req, env);
    let cache_dir = env.resolve(cache_dir);

    if let Some(key) = &native_key
        && let Some(cache_dir) = &cache_dir
        && let Some(hit) = cache::load(cache_dir, key)
        && hit.native_driver
        && hit.is_current(env)
    {
        return Ok(hit);
    }

    if let Some(key) = &key
        && let Some(cache_dir) = &cache_dir
        && let Some(hit) = cache::load(cache_dir, key)
        && hit.is_current(env)
    {
        return Ok(hit);
    }

    // Miss, or the probe could not be keyed: run the real probe.
    crate::opcounts::record_probe_run();
    let config = prober.probe_for(req, env)?;

    let key = if config.native_driver {
        native_key.or(key)
    } else {
        key
    };
    if let Some(key) = &key
        && let Some(cache_dir) = &cache_dir
    {
        cache::store(cache_dir, key, &config);
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_family(s: &str) -> Option<ProbedFamily> {
        match s {
            "clang" => Some(ProbedFamily::Clang),
            "gnu" => Some(ProbedFamily::Gnu),
            _ => None,
        }
    }
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::{NamedTempFile, TempDir};

    /// A `Prober` that records how many times it actually ran — lets a
    /// test prove memoization without forking a real compiler.
    #[derive(Default)]
    struct CountingProber {
        runs: AtomicUsize,
    }

    impl Prober for CountingProber {
        fn id(&self) -> &'static str {
            "test"
        }

        fn probe(&self, _req: &ProbeRequest<'_>) -> Result<ResolvedConfig> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            Ok(ResolvedConfig {
                native_driver: false,
                schema_version: PROBE_SCHEMA_VERSION,
                prober: "test".to_string(),
                compiler_name: "fake".to_string(),
                version_line: "fake 1.0".to_string(),
                resolved_tokens: None,
                host_version_line: None, config_inputs: None, assembler: None, include_dirs: None,
            })
        }
    }

    /// A `ProbeRequest` for a compiler with no extra arguments.
    fn req(compiler: &str) -> ProbeRequest<'_> {
        ProbeRequest {
            key_env_vars: &[],
            compiler,
            args: &[],
            key_args: &[],
            per_tu_paths: &[],
            base_dirs: &[],
            include_probe: None,
        }
    }

    #[test]
    fn native_driver_identity_requires_clang_self_path() {
        let clang = Some(Path::new("/toolchain/clang"));
        let wrapper = Some(Path::new("/build/wrapper"));
        assert!(cc_native_driver_identity("clang version 18", clang, clang));
        assert!(!cc_native_driver_identity("clang version 18", wrapper, clang));
        assert!(!cc_native_driver_identity("gcc 11 Free Software Foundation", clang, clang));
        assert!(!cc_native_driver_identity("clang version 18", clang, None));
        assert!(!cc_native_driver_identity("clang version 18", None, None));
        assert!(!cc_native_driver_identity("", clang, clang));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn real_clang_remains_native() {
        let root = TempDir::new().unwrap();
        let env = InvocationEnv::from_parts(
            [("PATH", "/usr/local/bin:/usr/bin:/bin")],
            Some(root.path().into()), None, root.path().into(),
        );
        let Some(compiler) = env.resolve_program(Path::new("clang")) else {
            eprintln!("skipping: clang unavailable");
            return;
        };
        let args = ["-c".into(), "-x".into(), "c".into(), "-".into()];
        let mut request = req(compiler.to_str().unwrap());
        request.args = &args;
        let result = CcProber.probe_for(&request, &env).unwrap();
        assert!(result.native_driver, "{result:?}");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn real_clang_cached_probe_follows_an_explicit_config_file() {
        let root = TempDir::new().unwrap();
        let env = InvocationEnv::from_parts(
            [("PATH", "/usr/local/bin:/usr/bin:/bin")],
            Some(root.path().into()), None, root.path().into(),
        );
        let Some(compiler) = env.resolve_program(Path::new("clang")) else {
            eprintln!("skipping: clang unavailable");
            return;
        };
        let flags = root.path().join("flags.cfg");
        std::fs::write(&flags, "-Xclang -fno-trigraphs\n").unwrap();
        std::fs::write(root.path().join("unit.cc"), "int f();\n").unwrap();
        let args = [
            format!("--config={}", flags.display()),
            "-std=c++20".to_string(),
            "-c".to_string(),
            "unit.cc".to_string(),
        ];
        let mut request = req(compiler.to_str().unwrap());
        request.args = &args;
        request.key_args = &args;
        let cache_dir = root.path().join("cache");
        let cached = || probe_for(&cache_dir, &CcProber, &request, &env).unwrap();
        let first = cached();
        std::fs::write(&flags, "-Xclang -ftrigraphs\n").unwrap();
        let after = cached();
        assert_eq!(after.resolved_tokens, CcProber.probe_for(&request, &env).unwrap().resolved_tokens);
        assert_ne!(after.resolved_tokens, first.resolved_tokens);
    }

    #[test]
    #[cfg(unix)]
    fn non_utf8_driver_output_never_produces_a_cached_probe() {
        use std::os::unix::ffi::OsStrExt;
        let root = TempDir::new().unwrap();
        let driver = root.path().join("clang");
        kache_fs::testutil::write_executable(&driver, "#!/bin/sh\nif [ \"$1\" = --version ]; then echo clang; else printf 'Configuration file: %s/flags\\377.cfg\\n \"clang\" \"-cc1\" \"-triple\" \"x\"\\n' \"$(dirname \"$0\")\" >&2; fi\n");
        let flags = root.path().join(std::ffi::OsStr::from_bytes(b"flags\xff.cfg"));
        std::fs::write(root.path().join("flags\u{fffd}.cfg"), "-DDECOY\n").unwrap();
        let env = InvocationEnv::from_parts(
            std::env::vars_os(), Some(root.path().into()), None, root.path().into(),
        );
        let request = req(driver.to_str().unwrap());
        let cache_dir = root.path().join("cache");
        for value in ["-DFIRST\n", "-DSECOND\n"] {
            std::fs::write(&flags, value).unwrap();
            assert!(probe_for(&cache_dir, &CcProber, &request, &env).is_err());
        }
        assert!(!cache_dir.join("probes").exists());
    }

    #[test]
    #[cfg(unix)]
    fn non_utf8_config_include_never_produces_a_cached_probe() {
        use std::os::unix::ffi::OsStrExt;
        let root = TempDir::new().unwrap();
        let driver = root.path().join("clang");
        kache_fs::testutil::write_executable(&driver, "#!/bin/sh\nif [ \"$1\" = --version ]; then echo clang; else printf 'Configuration file: %s/flags.cfg\\n \"clang\" \"-cc1\" \"-triple\" \"x\"\\n' \"$(dirname \"$0\")\" >&2; fi\n");
        let flags = root.path().join("flags.cfg");
        let include = root.path().join(std::ffi::OsStr::from_bytes(b"include\xff.txt"));
        std::fs::write(&flags, b"@include\xff.txt\n").unwrap();
        std::fs::write(root.path().join("include\u{fffd}.txt"), "-DDECOY\n").unwrap();
        let env = InvocationEnv::from_parts(
            std::env::vars_os(), Some(root.path().into()), None, root.path().into(),
        );
        let request = req(driver.to_str().unwrap());
        let cache_dir = root.path().join("cache");
        for value in ["-DFIRST\n", "-DSECOND\n"] {
            std::fs::write(&include, value).unwrap();
            assert!(probe_for(&cache_dir, &CcProber, &request, &env).is_err());
        }
        assert!(!cache_dir.join("probes").exists());
    }

    #[test]
    #[cfg(unix)]
    fn real_clang_cached_probe_rechecks_a_config_include_symlink() {
        let root = TempDir::new().unwrap();
        let env = InvocationEnv::from_parts(
            std::env::vars_os(),
            Some(root.path().into()), None, root.path().into(),
        );
        let Some(compiler) = env.resolve_program(Path::new("clang")) else {
            eprintln!("skipping: clang unavailable");
            return;
        };
        let first = root.path().join("first");
        let second = root.path().join("second");
        let link = root.path().join("link");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::os::unix::fs::symlink(&first, &link).unwrap();
        let flags = root.path().join("flags.cfg");
        std::fs::write(&flags, format!("-I {}\n-isystem {}\n", link.display(), first.display())).unwrap();
        std::fs::write(root.path().join("unit.c"), "int x;\n").unwrap();
        let args = [format!("--config={}", flags.display()), "-c".into(), "unit.c".into()];
        let include = IncludeProbe { args: vec!["-E".into(), args[0].clone()], extension: "c".into() };
        let mut request = req(compiler.to_str().unwrap());
        request.args = &args;
        request.key_args = &args;
        request.include_probe = Some(&include);
        let cache_dir = root.path().join("cache");
        let cached = || probe_for(&cache_dir, &CcProber, &request, &env).unwrap();
        let old = cached().include_dirs.unwrap();
        assert!(old.is_current(&env));
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&second, &link).unwrap();
        assert!(!old.is_current(&env));
        let refreshed = cached().include_dirs.unwrap();
        assert!(refreshed.is_current(&env));
        assert_ne!(refreshed, old);
        assert_eq!(refreshed, CcProber.probe_for(&request, &env).unwrap().include_dirs.unwrap());
    }

    #[test]
    fn old_native_probe_record_cannot_bypass_identity() {
        let root = TempDir::new().unwrap();
        let driver = root.path().join("driver");
        std::fs::write(&driver, b"\x7fELFfixture").unwrap();
        let env = InvocationEnv::from_parts(
            std::iter::empty::<(&str, &str)>(), Some(root.path().into()), None, root.path().into(),
        );
        let request = req(driver.to_str().unwrap());
        let key = cache::native_probe_key_for("cc", &request, &env).unwrap();
        let old = ResolvedConfig {
            schema_version: 7, native_driver: true, prober: "cc".into(),
            compiler_name: "clang".into(), version_line: "clang version stale".into(),
            resolved_tokens: Some(vec!["-fsigned-char".into()]), host_version_line: None, config_inputs: None, assembler: None, include_dirs: None,
        };
        cache::store(root.path(), &key, &old);
        let prober = CountingProber::default();
        struct OpaqueCc<'a>(&'a CountingProber);
        impl Prober for OpaqueCc<'_> {
            fn id(&self) -> &'static str { "cc" }
            fn probe(&self, request: &ProbeRequest<'_>) -> Result<ResolvedConfig> { self.0.probe(request) }
        }
        let result = probe_for(root.path(), &OpaqueCc(&prober), &request, &env).unwrap();
        assert_eq!(prober.runs.load(Ordering::SeqCst), 1);
        assert!(!result.native_driver);
        assert_ne!(result.version_line, old.version_line);
    }

    #[test]
    fn native_probe_environment_contract() {
        struct NativeProber(AtomicUsize);
        impl Prober for NativeProber {
            fn id(&self) -> &'static str {
                "cc"
            }
            fn probe(&self, _: &ProbeRequest<'_>) -> Result<ResolvedConfig> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(ResolvedConfig {
                    native_driver: true,
                    schema_version: PROBE_SCHEMA_VERSION,
                    prober: "cc".into(),
                    compiler_name: "clang".into(),
                    version_line: "clang version test".into(),
                    resolved_tokens: Some(vec!["-cc1".into()]),
                    host_version_line: None, config_inputs: None, assembler: None, include_dirs: None,
                })
            }
        }
        let root = TempDir::new().unwrap();
        let driver = root.path().join("driver");
        std::fs::write(&driver, b"\x7fELFfixture").unwrap();
        let env = InvocationEnv::from_parts(
            std::iter::empty::<(&str, &str)>(),
            Some(root.path().into()),
            None,
            root.path().into(),
        );
        let alias = root.path().join("alias");
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.path(), &alias).unwrap();
        let request = req(driver.to_str().unwrap());
        let prober = NativeProber(AtomicUsize::new(0));
        let cache_dir = root.path().join("cache");
        probe_for(&cache_dir, &prober, &request, &env).unwrap();
        for value in ["1", "2"] {
            let mut changed = env.clone();
            changed.set("HYPERFINE_ITERATION", value);
            probe_for(&cache_dir, &prober, &request, &changed).unwrap();
        }
        assert_eq!(prober.0.load(Ordering::SeqCst), 1);
        assert_eq!(
            std::fs::read_dir(cache_dir.join("probes")).unwrap().count(),
            1
        );

        for name in [
            "CPATH",
            "C_INCLUDE_PATH",
            "CPLUS_INCLUDE_PATH",
            "OBJC_INCLUDE_PATH",
            "OBJCPLUS_INCLUDE_PATH",
            "GCC_EXEC_PREFIX",
            "COMPILER_PATH",
            "LIBRARY_PATH",
            "PATH",
            "PATHEXT",
            "HOME",
            "USERPROFILE",
            "XDG_CONFIG_HOME",
            "PWD",
            "DEVELOPER_DIR",
            "TOOLCHAINS",
            "TMPDIR",
            "TMP",
            "TEMP",
            "LANGUAGE",
            "TERM",
            "NO_COLOR",
            "COLORTERM",
            "ZERO_AR_DATE",
            "SystemRoot",
            "ComSpec",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "LC_MESSAGES",
            "LC_NUMERIC",
            "DEPENDENCIES_OUTPUT",
            "SUNPRO_DEPENDENCIES",
            "SOURCE_DATE_EPOCH",
            "CCC_OVERRIDE_OPTIONS",
            "CCC_TEST",
            "CLANG_CONFIG_FILE_SYSTEM_DIR",
            "CLANG_CONFIG_FILE_USER_DIR",
            "CLANG_NO_DEFAULT_CONFIG",
            "SDKROOT",
            "MACOSX_DEPLOYMENT_TARGET",
            "IPHONEOS_DEPLOYMENT_TARGET",
            "TVOS_DEPLOYMENT_TARGET",
            "WATCHOS_DEPLOYMENT_TARGET",
            "XROS_DEPLOYMENT_TARGET",
            "DRIVERKIT_DEPLOYMENT_TARGET",
            "NEW_DEPLOYMENT_TARGET",
            "INCLUDE",
            "EXTERNAL_INCLUDE",
            "VCINSTALLDIR",
            "VCToolsInstallDir",
            "VCToolsVersion",
            "WindowsSdkDir",
            "WindowsSDKVersion",
            "UCRTVersion",
            "Platform",
            "GCC_TEST",
            "CLANG_TEST",
            "VENDOR_INCLUDE",
            "VENDOR_SYSROOT",
            "VENDOR_SDK",
            "VENDORFLAGS",
            "CCACHE_TEST",
            "LLVM_TEST",
            "LD_LIBRARY_PATH",
            "LD_PRELOAD",
            "DYLD_LIBRARY_PATH",
            "COLLECT_LTO_WRAPPER",
            "COMPILER_RT_TEST",
            "RC_DEBUG_OPTIONS",
            "XCODE_TEST",
            "xcrun_verbose",
            "UniversalCRTSdkDir",
            "CUDA_PATH",
            "HIP_PATH",
            "ROCM_PATH",
            "HSA_TEST",
            "AMD_TEST",
            "OMP_TEST",
            "OFFLOAD_TEST",
            "EXPERIMENTAL_SARIF_SOCKET",
            "AS_SECURE_LOG_FILE",
            "FORCE_CLANG_DIAGNOSTICS_CRASH",
            "CC_PRINT_HEADERS_FILTERING",
            "CC_LOG_DIAGNOSTICS",
            "CC_LOG_DIAGNOSTICS_FILE",
            "OBJECT_MODE",
            "LIBPATH",
            "LIB",
            "TZ",
            "ROC_TEST",
            "SYCL_TEST",
            "SPIRV_TEST",
            "_CC_TEST",
            "_CEE_TEST",
        ] {
            let before = prober.0.load(Ordering::SeqCst);
            let values = if cfg!(unix) && name == "PWD" {
                [root.path().to_str().unwrap(), alias.to_str().unwrap()]
            } else {
                ["first", "second"]
            };
            for value in values {
                let mut changed = env.clone();
                changed.set(name, value);
                probe_for(&cache_dir, &prober, &request, &changed).unwrap();
            }
            assert_eq!(prober.0.load(Ordering::SeqCst), before + 2, "{name}");
        }

        for native in [false, true] {
            let patterns = ["client_*".to_string(), "KACHE_CUSTOM".to_string()];
            let request = ProbeRequest {
                key_env_vars: &patterns,
                ..req(driver.to_str().unwrap())
            };
            for name in ["CLIENT_VALUE", "KACHE_CUSTOM"] {
                let key = |value| {
                    let mut changed = env.clone();
                    changed.set(name, value);
                    if native {
                        cache::native_probe_key_for("cc", &request, &changed)
                    } else {
                        cache::probe_key_for("cc", &request, &changed)
                    }
                };
                assert_ne!(key("one"), key("two"), "native={native} {name}");
            }
            let mut changed = env.clone();
            changed.set("CLIENT_VALUE", "one");
            let before = prober.0.load(Ordering::SeqCst);
            probe_for(&cache_dir, &prober, &request, &changed).unwrap();
            changed.set("CLIENT_VALUE", "two");
            probe_for(&cache_dir, &prober, &request, &changed).unwrap();
            if native {
                assert_eq!(prober.0.load(Ordering::SeqCst), before);
            } else {
                assert_eq!(prober.0.load(Ordering::SeqCst), before + 2);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn opaque_script_wrapper_keeps_arbitrary_environment_inputs() {
        let root = TempDir::new().unwrap();
        let driver = root.path().join("gcc");
        kache_fs::testutil::write_executable(
            &driver,
            r##"#!/bin/sh
echo run >> runs
case "$1" in
--version) echo 'clang version test' ;;
'-###') printf '"clang" "-cc1" "-target-cpu" "%s" "unit.c"\n' "$BUILD_VARIANT" >&2 ;;
esac
"##,
        );
        let mut env = InvocationEnv::from_parts(
            [("BUILD_VARIANT", "first")],
            Some(root.path().into()),
            None,
            root.path().into(),
        );
        let request = req(driver.to_str().unwrap());
        let first = probe_for(root.path(), &CcProber, &request, &env).unwrap();
        assert!(!first.native_driver);
        env.set("HYPERFINE_ITERATION", "2");
        assert_eq!(
            probe_for(root.path(), &CcProber, &request, &env).unwrap(),
            first
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("runs"))
                .unwrap()
                .lines()
                .count(),
            4
        );
        env.set("BUILD_VARIANT", "second");
        let second = probe_for(root.path(), &CcProber, &request, &env).unwrap();
        assert_ne!(first.resolved_tokens, second.resolved_tokens);
        assert_eq!(
            std::fs::read_to_string(root.path().join("runs"))
                .unwrap()
                .lines()
                .count(),
            6
        );
        assert_eq!(
            std::fs::read_dir(root.path().join("probes"))
                .unwrap()
                .count(),
            3
        );
    }

    #[cfg(unix)]
    #[test]
    fn explicit_probes_use_each_clients_paths_env_cwd_temp_and_memo() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new().unwrap();
        let driver = root.path().join("shared-driver");
        kache_fs::testutil::write_executable(
            &driver,
            r#"#!/bin/sh
[ "$LC_ALL" = C ] || exit 71
IFS= read -r flavor < compiler-flavor || exit 72
printf '%s\n' "$1" >> driver-runs
case "$1" in
  --version) printf 'driver %s %s %s\n' "$CLIENT_VALUE" "$flavor" "$PWD" ;;
  '-###') printf '"mock-cc" "-cc1" "-triple" "%s" "unit.c"\n' "$CLIENT_VALUE" >&2 ;;
  -E)
    [ "$KACHE_FAMILY_PROBE_ACTIVE" = 1 ] || exit 73
    case "$5" in "$TMPDIR"/*) ;; *) exit 74 ;; esac
    [ -f "$5" ] || exit 75
    if [ "$flavor" = clang ]; then printf '%s\n' KACHE_PROBE_CLANG; else printf '%s\n' KACHE_PROBE_GNU; fi ;;
  *) exit 76 ;;
esac
"#,
        );
        let cache_dir = root.path().join("shared-cache");
        let clients: Vec<_> = [("first", "gnu"), ("second", "clang")]
            .into_iter()
            .map(|(name, flavor)| {
                let cwd = root.path().join(name);
                std::fs::create_dir_all(cwd.join("bin")).unwrap();
                std::fs::create_dir(cwd.join("tmp")).unwrap();
                std::fs::write(cwd.join("compiler-flavor"), format!("{flavor}\n")).unwrap();
                symlink(&driver, cwd.join("bin/mock-cc")).unwrap();
                let cwd = cwd.canonicalize().unwrap();
                let env = InvocationEnv::from_parts(
                    [
                        ("PATH", std::ffi::OsString::from("bin")),
                        ("CLIENT_VALUE", name.into()),
                        ("TMPDIR", cwd.join("tmp").into_os_string()),
                        ("KACHE_CACHE_DIR", cache_dir.clone().into_os_string()),
                        (
                            "KACHE_PROBE_TIMEOUT_MS",
                            std::ffi::OsString::from(TEST_PROBE_TIMEOUT_MS),
                        ),
                    ],
                    Some(cwd.clone()),
                    Some(cwd.clone()),
                    cwd.join("tmp"),
                );
                (name, flavor, cwd, env)
            })
            .collect();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            for (name, flavor, cwd, env) in &clients {
                let barrier = &barrier;
                let cache_dir = &cache_dir;
                threads.spawn(move || {
                    barrier.wait();
                    let cc_request = req("mock-cc");
                    let cc = probe_for(cache_dir, &CcProber, &cc_request, env).unwrap();
                    assert_eq!(
                        cc.version_line,
                        format!("driver {name} {flavor} {}", cwd.display())
                    );
                    assert!(
                        cc.resolved_tokens
                            .as_ref()
                            .unwrap()
                            .contains(&name.to_string())
                    );
                    assert_eq!(
                        probe_for(cache_dir, &CcProber, &cc_request, env).unwrap(),
                        cc
                    );
                    assert_eq!(
                        std::fs::read_to_string(cwd.join("driver-runs"))
                            .unwrap()
                            .lines()
                            .count(),
                        2
                    );
                    let family = parse_family(flavor);
                    assert_eq!(probe_compiler_family_for("mock-cc", env), family);
                    assert_eq!(probe_compiler_family_for("mock-cc", env), family);
                    assert_eq!(
                        std::fs::read_to_string(cwd.join("driver-runs"))
                            .unwrap()
                            .lines()
                            .count(),
                        3
                    );
                    assert!(
                        std::fs::read_dir(cwd.join("tmp")).unwrap().next().is_none(),
                        "probe source must be removed from the client's temp directory"
                    );
                });
            }
        });
        assert_eq!(
            std::fs::read_dir(cache_dir.join("probes")).unwrap().count(),
            4
        );
    }

    #[test]
    fn family_cache_selection_uses_client_home_and_cwd() {
        let root = TempDir::new().unwrap();
        let cwd = root.path().join("project");
        let home = root.path().join("home");
        let mut env = InvocationEnv::from_parts(
            [("KACHE_CACHE_DIR", "~/compiler-cache")],
            Some(cwd.clone()),
            Some(home.clone()),
            root.path().join("temp"),
        );
        assert_eq!(
            family_probe_cache_dir_for(&env),
            Some(home.join("compiler-cache"))
        );
        env.set("KACHE_CACHE_DIR", "relative-cache");
        assert_eq!(
            family_probe_cache_dir_for(&env),
            Some(cwd.join("relative-cache"))
        );
        let default_env = InvocationEnv::from_parts(
            std::iter::empty::<(&str, &str)>(),
            Some(cwd),
            Some(home),
            root.path().join("temp"),
        );
        assert_eq!(
            family_probe_cache_dir_for(&default_env),
            default_env.cache_dir().map(|path| path.join("kache"))
        );
    }

    #[test]
    fn probe_runs_prober_once_then_serves_from_cache() {
        let _lock = crate::config::config_path_lock();
        let cache = TempDir::new().unwrap();
        // A real, stat-able file stands in for the compiler binary —
        // the CountingProber never actually execs it.
        let compiler = NamedTempFile::new().unwrap();
        let prober = CountingProber::default();
        let req = req(compiler.path().to_str().unwrap());

        let first = probe(cache.path(), &prober, &req).unwrap();
        let second = probe(cache.path(), &prober, &req).unwrap();

        assert_eq!(first, second, "memoized result must match the original");
        assert_eq!(
            prober.runs.load(Ordering::SeqCst),
            1,
            "second probe must be served from the on-disk cache"
        );
    }

    #[test]
    fn probe_falls_back_to_running_when_compiler_is_unresolvable() {
        let _lock = crate::config::config_path_lock();
        // A path that doesn't exist cannot be keyed, so every call
        // re-probes — but each call still succeeds. Correctness is
        // never sacrificed for memoization.
        let cache = TempDir::new().unwrap();
        let prober = CountingProber::default();
        let req = req("/nonexistent/kache-probe-test-cc");

        let _ = probe(cache.path(), &prober, &req).unwrap();
        let _ = probe(cache.path(), &prober, &req).unwrap();

        assert_eq!(
            prober.runs.load(Ordering::SeqCst),
            2,
            "an unkeyable probe is not memoized — both calls run"
        );
    }

    #[test]
    fn cc_prober_has_stable_id() {
        assert_eq!(CcProber.id(), "cc");
    }

    #[test]
    fn cc_prober_reads_a_real_compiler_version() {
        // Forks `cc --version`. Every dev box and CI runner that builds
        // kache has a C compiler; if `cc` is somehow absent, skip
        // rather than fail.
        let Ok(config) = CcProber.probe(&req("cc")) else {
            return;
        };
        assert!(
            !config.version_line.is_empty(),
            "version line should be populated"
        );
        assert_eq!(config.prober, "cc");
        assert_eq!(config.schema_version, PROBE_SCHEMA_VERSION);
    }

    /// The doctor diagnostic's classification boundaries (#626): only a
    /// genuinely absent compiler is `NoCompiler`; a present-but-broken one is
    /// a `ProbeError` that doctor must flag, never silently downgrade.
    #[test]
    fn live_probe_diagnostic_classifies_an_absent_compiler() {
        match live_probe_diagnostic_for("kache-test-definitely-not-a-compiler") {
            LiveProbeDiagnostic::NoCompiler => {}
            other => panic!("absent compiler must classify NoCompiler, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn live_probe_diagnostic_flags_a_broken_compiler_as_probe_error() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();

        // Present but not executable: spawn fails with a non-NotFound error.
        let unexecutable = dir.path().join("cc-unexecutable");
        kache_fs::testutil::write_executable(&unexecutable, "#!/bin/sh\nexit 0\n");
        std::fs::set_permissions(&unexecutable, std::fs::Permissions::from_mode(0o644)).unwrap();
        match live_probe_diagnostic_for(&unexecutable.to_string_lossy()) {
            LiveProbeDiagnostic::ProbeError { detail } => {
                assert!(
                    detail.contains("could not run"),
                    "unexpected detail: {detail}"
                );
            }
            other => panic!("unexecutable compiler must be ProbeError, got {other:?}"),
        }

        // Present and executable but --version fails.
        let failing = dir.path().join("cc-version-fails");
        kache_fs::testutil::write_executable(&failing, "#!/bin/sh\nexit 1\n");
        match live_probe_diagnostic_for(&failing.to_string_lossy()) {
            LiveProbeDiagnostic::ProbeError { detail } => {
                // Specifically the PREFLIGHT's report, not the prober's later
                // "compiler probe failed" fallback: skipping the preflight
                // reaches the same variant with a different story, and the
                // preflight is what keeps the failure attributable.
                assert!(
                    detail.contains("--version` exited")
                        && !detail.contains("compiler probe failed"),
                    "expected the --version preflight to report the failure, got: {detail}"
                );
            }
            other => panic!("--version failure must be ProbeError, got {other:?}"),
        }
    }

    /// A fake compiler whose `--version` succeeds but whose `-###` resolves
    /// nothing classifies `Unresolved` — the state #626 exists to surface —
    /// and a real gcc/clang-family `cc` never lands in the error states.
    #[cfg(unix)]
    #[test]
    fn live_probe_diagnostic_classifies_unresolvable_and_real_compilers() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("cc-resolves-nothing");
        kache_fs::testutil::write_executable(&fake, "#!/bin/sh\necho fake-cc 1.0\nexit 0\n");
        match live_probe_diagnostic_for(&fake.to_string_lossy()) {
            LiveProbeDiagnostic::Unresolved { version_line, .. } => {
                assert_eq!(version_line, "fake-cc 1.0");
            }
            other => panic!("resolving nothing must be Unresolved, got {other:?}"),
        }

        // The real host compiler, when present, must reach a live verdict —
        // never NoCompiler/ProbeError (kills the inverted-success mutants).
        match live_probe_diagnostic_for("cc") {
            LiveProbeDiagnostic::Resolved { .. } | LiveProbeDiagnostic::Unresolved { .. } => {}
            LiveProbeDiagnostic::NoCompiler => eprintln!("skipping: no `cc` on PATH"),
            LiveProbeDiagnostic::ProbeError { detail } => {
                panic!("a working host `cc` must not classify as ProbeError: {detail}")
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn live_doctor_probe_skips_a_kache_cc_shim() {
        use std::os::unix::fs::symlink;

        if let Some(expected) = std::env::var_os("KACHE_DOCTOR_SHIM_TEST_CHILD") {
            match live_probe_diagnostic() {
                LiveProbeDiagnostic::Resolved { version_line } => {
                    assert_eq!(version_line, expected.to_string_lossy())
                }
                other => panic!("doctor must probe the compiler behind the shim: {other:?}"),
            }
            return;
        }

        let _lock = crate::config::config_path_lock();
        // Leave out PATH directories whose `cc` is a kache shim installed on
        // this machine. That kache is a different binary from the one under
        // test, so it does not recognize this test's shim as kache and would
        // run it as the compiler: the test would then measure the installed
        // kache, not the probe.
        let original_path = std::env::var_os("PATH").unwrap();
        let host_dirs: Vec<std::path::PathBuf> = std::env::split_paths(&original_path)
            .filter(|dir| !cc_is_an_installed_kache_shim(dir))
            .collect();
        let exe = std::env::current_exe().unwrap();
        let Some(real_cc) = crate::compiler::shim::resolve_real_compiler(
            "cc",
            &host_dirs,
            Some(&exe),
            &|candidate| is_executable_file(candidate),
            &|path| std::fs::canonicalize(path).ok(),
            &|dir| kache_shims::farm::has_marker(dir),
        ) else {
            eprintln!("skipping: no real `cc` on PATH");
            return;
        };
        let LiveProbeDiagnostic::Resolved { version_line } =
            live_probe_diagnostic_for(&real_cc.to_string_lossy())
        else {
            eprintln!("skipping: host `cc` has no resolved compile line");
            return;
        };

        let dir = tempfile::tempdir().unwrap();
        symlink(&exe, dir.path().join("cc")).unwrap();
        let mut dirs = vec![dir.path().to_path_buf()];
        dirs.extend(host_dirs);
        let output = Command::new(exe)
            .args([
                "--exact",
                "probe::tests::live_doctor_probe_skips_a_kache_cc_shim",
            ])
            .env("PATH", std::env::join_paths(dirs).unwrap())
            .env("KACHE_DOCTOR_SHIM_TEST_CHILD", version_line)
            .invocation_output()
            .unwrap();
        assert!(
            output.status.success(),
            "child probe failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Whether `dir/cc` resolves to a kache binary: a shim farm left by
    /// `kache install-shims` or a distro package.
    #[cfg(unix)]
    fn cc_is_an_installed_kache_shim(dir: &std::path::Path) -> bool {
        std::fs::canonicalize(dir.join("cc"))
            .ok()
            .and_then(|real| {
                real.file_name()
                    .map(|name| name.to_string_lossy().starts_with("kache"))
            })
            .unwrap_or(false)
    }

    #[cfg(unix)]
    fn is_executable_file(path: &std::path::Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }

    #[cfg(unix)]
    #[test]
    fn an_installed_kache_shim_is_recognized_and_a_real_compiler_is_not() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let kache = dir.path().join("kache");
        std::fs::write(&kache, b"").unwrap();
        let shims = dir.path().join("shims");
        let toolchain = dir.path().join("toolchain");
        std::fs::create_dir_all(&shims).unwrap();
        std::fs::create_dir_all(&toolchain).unwrap();
        symlink(&kache, shims.join("cc")).unwrap();
        std::fs::write(toolchain.join("cc"), b"").unwrap();

        assert!(cc_is_an_installed_kache_shim(&shims));
        assert!(!cc_is_an_installed_kache_shim(&toolchain));
        assert!(!cc_is_an_installed_kache_shim(&dir.path().join("absent")));
    }

    #[test]
    fn cc_prober_resolves_the_invocation_with_flags() {
        // Forks `cc -### -O2 -x c -c <file>` against the LIVE host compiler.
        // Both gcc- and clang-family drivers support `-###` and both have an
        // extractor in `resolve`, so on a family driver `resolved_tokens ==
        // None` is a FAILURE, never a skip: #607 shipped with the extractors
        // resolving nothing on Windows, and this test's old "assert only if
        // Some" shape waved it through (#626). Only a missing `cc` or a
        // non-gnu/clang driver skips.
        let src = NamedTempFile::new().unwrap();
        let args: Vec<String> = ["-O2", "-x", "c", "-c", src.path().to_str().unwrap()]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let request = ProbeRequest {
            key_env_vars: &[],
            compiler: "cc",
            args: &args,
            key_args: &args,
            per_tu_paths: &[],
            base_dirs: &[],
            include_probe: None,
        };
        let Ok(config) = CcProber.probe(&request) else {
            eprintln!("skipping: no `cc` on PATH");
            return;
        };
        // Family via the live `-E` probe, not the disk cache: the test's
        // subject is the host compiler, not a stored record.
        let family = match run_family_probe("cc") {
            Ok(Some(f)) => f,
            _ => {
                eprintln!("skipping: `cc` is not a gcc/clang-family driver");
                return;
            }
        };
        let Some(tokens) = config.resolved_tokens else {
            let head = Command::new("cc")
                .env("LC_ALL", "C")
                .arg("-###")
                .args(&args)
                .invocation_output()
                .map(|o| probe_stderr_head(&String::from_utf8_lossy(&o.stderr)))
                .unwrap_or_else(|e| format!("(could not re-run cc -###: {e})"));
            panic!(
                "`cc -###` resolved no compile line on a {family:?}-family driver \
                 ({}); every probe-keyed flag would silently refuse to cache (#626).\n\
                 -### head:\n{head}",
                config.version_line
            );
        };
        assert!(
            tokens.iter().any(|t| t == "-O2"),
            "resolved tokens should carry -O2: {tokens:?}"
        );
    }

    /// The head is what a future "unresolvable probe" investigation reads, so
    /// it has to stay bounded on both axes: gcc's `Configured with:` line
    /// alone runs to several KB, and `-###` output is unbounded in length.
    #[test]
    fn probe_stderr_head_is_bounded_on_lines_and_chars() {
        let long_line = "x".repeat(1000);
        let many = (0..50)
            .map(|i| format!("line{i} {long_line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let head = super::probe_stderr_head(&many);

        assert_eq!(head.lines().count(), 12, "line budget must be enforced");
        for line in head.lines() {
            assert!(
                line.chars().count() <= 301,
                "char budget must be enforced (300 + ellipsis): {}",
                line.chars().count()
            );
            assert!(line.ends_with('\u{2026}'), "a clipped line must say so");
        }
    }

    /// Multi-byte paths must not panic the clip. Slicing on a byte offset that
    /// is not a char boundary would.
    #[test]
    fn probe_stderr_head_clips_on_char_boundaries() {
        let wide = "é".repeat(400);
        let head = super::probe_stderr_head(&wide);
        assert!(head.chars().count() <= 301);
        assert!(head.starts_with('é'));
    }

    /// Short output passes through untouched — no ellipsis, no reflow.
    #[test]
    fn probe_stderr_head_leaves_short_output_alone() {
        let head = super::probe_stderr_head("clang version 19\nTarget: x86_64\n");
        assert_eq!(head, "clang version 19\nTarget: x86_64");
    }

    /// the family probe reads `KACHE_CACHE_DIR`
    /// straight from the env; a value the shell never expanded must be
    /// tilde-expanded like `Config::load` does, or probe records land in a
    /// literal `./~/probes/` directory relative to the build's cwd.
    #[test]
    fn family_probe_cache_dir_expands_tilde() {
        // Read HOME under the lock: other tests point it at a tempdir while
        // holding it, and a read taken before it can see their value.
        let lock = crate::config::config_path_lock();
        let Some(home) = kache_fs::home_dir() else {
            eprintln!("skipping: no home dir");
            return;
        };
        let previous = std::env::var_os("KACHE_CACHE_DIR");

        unsafe { std::env::set_var("KACHE_CACHE_DIR", "~") };
        let bare = family_probe_cache_dir();
        unsafe { std::env::set_var("KACHE_CACHE_DIR", "~/kache-cache") };
        let nested = family_probe_cache_dir();
        let dir = tempfile::tempdir().unwrap();
        let expected_absolute = dir.path().join("kache-cache");
        unsafe { std::env::set_var("KACHE_CACHE_DIR", &expected_absolute) };
        let absolute = family_probe_cache_dir();

        unsafe {
            match previous.as_ref() {
                Some(prev) => std::env::set_var("KACHE_CACHE_DIR", prev),
                None => std::env::remove_var("KACHE_CACHE_DIR"),
            }
        }
        drop(lock);

        assert_eq!(bare, home, "bare tilde must expand to the home dir");
        assert_eq!(nested, home.join("kache-cache"));
        assert_eq!(absolute, expected_absolute);
    }

    /// Probes that must succeed run under a deadline a loaded host cannot
    /// miss: the production default of 5 s expires on an oversubscribed
    /// machine for a script that exits at once.
    const TEST_PROBE_TIMEOUT_MS: &str = "60000";

    struct TestCacheDirGuard {
        _lock: crate::test_support::ProcessStateTestGuard,
        previous: Option<std::ffi::OsString>,
        previous_timeout: Option<std::ffi::OsString>,
    }

    impl Drop for TestCacheDirGuard {
        fn drop(&mut self) {
            unsafe {
                match self.previous.as_ref() {
                    Some(prev) => std::env::set_var("KACHE_CACHE_DIR", prev),
                    None => std::env::remove_var("KACHE_CACHE_DIR"),
                }
                match self.previous_timeout.as_ref() {
                    Some(prev) => std::env::set_var("KACHE_PROBE_TIMEOUT_MS", prev),
                    None => std::env::remove_var("KACHE_PROBE_TIMEOUT_MS"),
                }
            }
        }
    }

    fn set_test_cache_dir(path: &std::path::Path) -> TestCacheDirGuard {
        let lock = crate::config::config_path_lock();
        let previous = std::env::var_os("KACHE_CACHE_DIR");
        let previous_timeout = std::env::var_os("KACHE_PROBE_TIMEOUT_MS");
        unsafe {
            std::env::set_var("KACHE_CACHE_DIR", path);
            std::env::set_var("KACHE_PROBE_TIMEOUT_MS", TEST_PROBE_TIMEOUT_MS);
        }
        TestCacheDirGuard {
            _lock: lock,
            previous,
            previous_timeout,
        }
    }

    #[test]
    fn parse_family_handles_valid_and_invalid_inputs() {
        assert_eq!(parse_family("clang"), Some(ProbedFamily::Clang));
        assert_eq!(parse_family("gnu"), Some(ProbedFamily::Gnu));
        assert_eq!(parse_family("invalid"), None);
        assert_eq!(parse_family(""), None);
    }

    #[test]
    fn family_probe_detects_system_cc() {
        let temp = TempDir::new().unwrap();
        let _guard = set_test_cache_dir(temp.path());
        let res = probe_compiler_family("cc");
        if res.is_none() {
            return;
        }
        assert!(matches!(
            res,
            Some(ProbedFamily::Clang) | Some(ProbedFamily::Gnu)
        ));
    }

    #[test]
    fn family_probe_returns_none_for_non_compiler() {
        let temp = TempDir::new().unwrap();
        let _guard = set_test_cache_dir(temp.path());
        let res = probe_compiler_family("cargo");
        assert_eq!(res, None);
    }

    #[test]
    fn family_probe_cached_result_roundtrips() {
        let temp = TempDir::new().unwrap();
        let _guard = set_test_cache_dir(temp.path());
        let compiler =
            create_mock_probe_script(temp.path(), "mock_family_roundtrip", "echo KACHE_PROBE_GNU");
        let program = compiler.to_str().unwrap();
        // The first call executes the freshly written script; the second must read the cache.
        let res1 = probe_family_retrying(program).unwrap();
        let key = cache::probe_key_isolated("cc-family", program).unwrap();
        let mut hit = cache::load(temp.path(), &key).expect("probe result must be persisted");

        // Invert the family in the cached record.
        let original_family = hit.version_line.clone();
        let inverted_family = if original_family == "clang" {
            "gnu"
        } else {
            "clang"
        };
        hit.version_line = inverted_family.to_string();

        cache::store(temp.path(), &key, &hit);

        // Call the probe again. It should return the inverted family from the cache hit!
        let res2 = probe_compiler_family(program).unwrap();
        assert_ne!(res1, res2);
        assert_eq!(res2, parse_family(inverted_family).unwrap());
    }

    #[test]
    fn family_probe_reads_cached_gnu_clang_none_and_corrupt() {
        let temp = TempDir::new().unwrap();
        let _guard = set_test_cache_dir(temp.path());

        let compiler =
            create_mock_probe_script(temp.path(), "mock_cached_none", "echo KACHE_PROBE_GNU");
        let prog = compiler.to_str().unwrap();
        let key = cache::probe_key_isolated("cc-family", prog).unwrap();

        // 1. Cached "gnu"
        cache::store(
            temp.path(),
            &key,
            &ResolvedConfig {
                native_driver: false,
                schema_version: PROBE_SCHEMA_VERSION,
                prober: "cc-family".to_string(),
                compiler_name: "dummy".to_string(),
                version_line: "gnu".to_string(),
                resolved_tokens: None,
                host_version_line: None, config_inputs: None, assembler: None, include_dirs: None,
            },
        );
        assert_eq!(probe_compiler_family(prog), Some(ProbedFamily::Gnu));

        // 2. Cached "clang"
        cache::store(
            temp.path(),
            &key,
            &ResolvedConfig {
                native_driver: false,
                schema_version: PROBE_SCHEMA_VERSION,
                prober: "cc-family".to_string(),
                compiler_name: "dummy".to_string(),
                version_line: "clang".to_string(),
                resolved_tokens: None,
                host_version_line: None, config_inputs: None, assembler: None, include_dirs: None,
            },
        );
        assert_eq!(probe_compiler_family(prog), Some(ProbedFamily::Clang));

        // 3. Cached "none" (negative hit)
        cache::store(
            temp.path(),
            &key,
            &ResolvedConfig {
                native_driver: false,
                schema_version: PROBE_SCHEMA_VERSION,
                prober: "cc-family".to_string(),
                compiler_name: "dummy".to_string(),
                version_line: "none".to_string(),
                resolved_tokens: None,
                host_version_line: None, config_inputs: None, assembler: None, include_dirs: None,
            },
        );
        assert_eq!(probe_compiler_family(prog), None);
    }

    fn create_mock_probe_script(
        dir: &std::path::Path,
        name: &str,
        body: &str,
    ) -> std::path::PathBuf {
        let path = dir.join(name);
        kache_fs::testutil::write_executable(&path, format!("#!/bin/sh\n{body}\n"));
        path
    }

    /// `probe_compiler_family` with a brief retry:
    /// tests spawn a script written moments ago, and a concurrent test's
    /// fork can still hold the script's write fd open at exec time
    /// (ETXTBSY). Spawn failures are deliberately not negative-cached, so a
    /// retry re-probes. Only for call sites that EXPECT a family — a genuine
    /// misparse still fails after the retries.
    fn probe_family_retrying(program: &str) -> Option<ProbedFamily> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        for _ in 0..10 {
            if let Some(family) = probe_compiler_family(program) {
                return Some(family);
            }
            // Retry brief exec failures, without repeating a timed-out probe.
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        probe_compiler_family(program)
    }

    #[test]
    fn family_probe_executes_scripts_and_parses_outputs() {
        let temp = TempDir::new().unwrap();
        let _guard = set_test_cache_dir(temp.path());

        // 1. Script emitting GNU marker
        let gnu_script = create_mock_probe_script(temp.path(), "mock_gnu", "echo KACHE_PROBE_GNU");
        let gnu_str = gnu_script.to_str().unwrap();
        assert_eq!(probe_family_retrying(gnu_str), Some(ProbedFamily::Gnu));
        assert_eq!(probe_compiler_family(gnu_str), Some(ProbedFamily::Gnu));

        // 2. Script emitting Clang marker
        let clang_script =
            create_mock_probe_script(temp.path(), "mock_clang", "echo KACHE_PROBE_CLANG");
        let clang_str = clang_script.to_str().unwrap();
        assert_eq!(probe_family_retrying(clang_str), Some(ProbedFamily::Clang));
        assert_eq!(probe_compiler_family(clang_str), Some(ProbedFamily::Clang));

        // 3. Script emitting BOTH markers (ambiguous)
        let both_script = create_mock_probe_script(
            temp.path(),
            "mock_both",
            "echo KACHE_PROBE_CLANG\necho KACHE_PROBE_GNU",
        );
        let both_str = both_script.to_str().unwrap();
        assert_eq!(probe_compiler_family(both_str), None);

        // 4. Script emitting NEITHER marker
        let unk_script = create_mock_probe_script(temp.path(), "mock_unk", "echo UNKNOWN_COMPILER");
        let unk_str = unk_script.to_str().unwrap();
        assert_eq!(probe_compiler_family(unk_str), None);

        // 5. Script exiting with non-zero status
        let fail_script = create_mock_probe_script(
            temp.path(),
            "mock_fail",
            "exit 1",
        );
        let fail_str = fail_script.to_str().unwrap();
        assert_eq!(probe_compiler_family(fail_str), None);
    }

    #[test]
    fn run_family_probe_handles_large_output() {
        let temp = TempDir::new().unwrap();
        let _guard = set_test_cache_dir(temp.path());
        // Emit more than the old 8 KiB read limit before the family marker so
        // the regression is deterministic: `run_family_probe` must drain the
        // pipe and scan the whole bounded output. Its own timeout already
        // bounds hangs without relying on CI wall-clock scheduling.
        let large_body = "yes '0123456789012345678901234567890123456789' | head -n 300\necho KACHE_PROBE_GNU";
        let script = create_mock_probe_script(temp.path(), "mock_large", large_body);
        // Brief retry on the transient spawn-failure Err (ETXTBSY, #673);
        // a wrong Ok value fails immediately.
        let mut res = run_family_probe(script.to_str().unwrap());
        for _ in 0..10 {
            if res.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            res = run_family_probe(script.to_str().unwrap());
        }
        assert_eq!(res, Ok(Some(ProbedFamily::Gnu)));
    }

    #[cfg(unix)]
    #[test]
    fn family_probe_waits_for_exit_after_stdout_eof_and_enforces_its_deadline() {
        let root = tempfile::tempdir().unwrap();
        let program = root.path().join("probe");
        kache_fs::testutil::write_executable(
            &program,
            "#!/bin/sh\nprintf KACHE_PROBE_GNU\nexec 1>&-\nexec sleep \"$PROBE_DELAY\"\n",
        );
        let mut env = InvocationEnv::from_parts(
            [
                ("PATH", env!("PATH")),
                ("PROBE_DELAY", "1"),
                ("KACHE_PROBE_TIMEOUT_MS", TEST_PROBE_TIMEOUT_MS),
            ],
            Some(root.path().to_owned()),
            None,
            root.path().to_owned(),
        );
        assert_eq!(
            run_family_probe_for(program.to_str().unwrap(), &env),
            Ok(Some(ProbedFamily::Gnu))
        );
        env.set("PROBE_DELAY", "6");
        env.set("KACHE_PROBE_TIMEOUT_MS", "500");
        assert_eq!(
            run_family_probe_for(program.to_str().unwrap(), &env),
            Err(())
        );
    }

    #[cfg(unix)]
    #[test]
    fn family_probe_deadline_comes_from_the_clients_environment() {
        let root = tempfile::tempdir().unwrap();
        let program = root.path().join("probe");
        kache_fs::testutil::write_executable(
            &program,
            "#!/bin/sh\nprintf KACHE_PROBE_GNU\nexec 1>&-\nexec sleep 3\n",
        );
        let env = InvocationEnv::from_parts(
            [("PATH", env!("PATH")), ("KACHE_PROBE_TIMEOUT_MS", "200")],
            Some(root.path().to_owned()),
            None,
            root.path().to_owned(),
        );
        let started = std::time::Instant::now();
        assert_eq!(
            run_family_probe_for(program.to_str().unwrap(), &env),
            Err(())
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn probe_spawns_pin_lc_all_c() {
        let temp = TempDir::new().unwrap();
        let _cache_guard = set_test_cache_dir(temp.path());
        // This fixture is checked in, not written immediately before exec.
        // Runtime-created scripts can race another test's fork and fail with
        // ETXTBSY under coverage even after the writer itself is closed.
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/mock_cc_lc_all.sh");
        let compiler = script.to_str().unwrap();

        let req = ProbeRequest {
            key_env_vars: &[],
            compiler,
            args: &["-O2".to_string()],
            key_args: &["-O2".to_string()],
            per_tu_paths: &[],
            base_dirs: &[],
            include_probe: None,
        };
        let config = CcProber.probe(&req).expect("probe succeeds");
        assert_eq!(config.version_line, "mock-cc 1.0");
        assert!(config.resolved_tokens.is_some());

        let family = run_family_probe(compiler).expect("family probe succeeds");
        assert_eq!(family, Some(ProbedFamily::Gnu));

        let diag = live_probe_diagnostic_for(compiler);
        match diag {
            LiveProbeDiagnostic::Resolved { version_line } => {
                assert_eq!(version_line, "mock-cc 1.0");
            }
            other => panic!("expected Resolved diagnostic, got: {other:?}"),
        }

        // The fixture exits non-zero unless every spawn pins LC_ALL=C, so
        // reaching each successful assertion above proves the environment.
    }

    #[cfg(unix)]
    #[test]
    fn a_cached_probe_follows_the_config_files_its_tokens_came_from() {
        let root = TempDir::new().unwrap();
        let driver = root.path().join("mock-clang");
        kache_fs::testutil::write_executable(
            &driver,
            r#"#!/bin/sh
d=$(dirname "$0")
case "$1" in
  --version) echo 'mock clang version 1' ;;
  '-###')
    printf 'mock clang version 1\nInstalledDir: %s\nConfiguration file: %s/flags.cfg\n' "$d" "$d" >&2
    printf ' "mock-clang" "-cc1" "-triple" "x"' >&2
    for token in $(cat "$d/flags.cfg" "$d/extra.cfg"); do printf ' "%s"' "$token" >&2; done
    printf ' "unit.c"\n' >&2 ;;
  *) exit 76 ;;
esac
"#,
        );
        let flags = root.path().join("flags.cfg");
        let extra = root.path().join("extra.cfg");
        std::fs::write(&flags, "-fno-trigraphs @extra.cfg\n").unwrap();
        std::fs::write(&extra, "-fsigned-char\n").unwrap();
        let args = ["--config=flags.cfg".to_string(), "-c".to_string(), "unit.c".to_string()];
        let request = ProbeRequest {
            key_env_vars: &[],
            compiler: driver.to_str().unwrap(),
            args: &args,
            key_args: &args,
            per_tu_paths: &[],
            base_dirs: &[],
            include_probe: None,
        };
        let env = InvocationEnv::from_parts(
            std::iter::empty::<(&str, &str)>(),
            Some(root.path().to_owned()),
            None,
            root.path().to_owned(),
        );
        let cache_dir = root.path().join("cache");
        let cached = || probe_for(&cache_dir, &CcProber, &request, &env).unwrap().resolved_tokens.unwrap();
        let fresh = || CcProber.probe_for(&request, &env).unwrap().resolved_tokens.unwrap();

        let first = cached();
        assert!(first.iter().any(|t| t == "-fno-trigraphs"), "{first:?}");
        assert_eq!(cached(), first);
        for (path, text) in [
            (&flags, "-ftrigraphs @extra.cfg\n"),
            (&extra, "-funsigned-char\n"),
        ] {
            std::fs::write(path, text).unwrap();
            let after = cached();
            assert_eq!(after, fresh(), "{text}");
            assert_ne!(after, first);
        }
        std::fs::write(&flags, "-fno-trigraphs @extra.cfg\n").unwrap();
        std::fs::write(&extra, "-fsigned-char\n").unwrap();
        assert_eq!(cached(), first);
    }
}
