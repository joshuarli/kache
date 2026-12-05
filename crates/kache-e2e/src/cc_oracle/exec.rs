//! Runs one arm of a case through its steps and records what it observed.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use super::case::{Action, Case, Profile, Reuse, StoreFault};
use super::judge::{Entry, EntryKind, Executions, Inventory, Observation};

/// The deterministic modification time given to fixture files, so tools that
/// refuse to trust files modified moments before a compile behave the same
/// in every arm. Later writes advance from here a minute per step.
const FIXTURE_EPOCH: u64 = 1_767_225_600;

/// A step's edits must be settled before it compiles: an edit inside the
/// stamp window both caches use to detect a racing write is not the
/// quiescent state the step describes. The window follows kache's
/// (`kache_store::file_hash::stamp_window_ns`): 1 ms for fine stamps, plus
/// 10 ms when a stamp sits on a centisecond and 2 s when it sits on a whole
/// second, since such a stamp may have been truncated. Linux's coarse file
/// clock trails the wall clock by up to a tick, so add 10 ms more.
pub fn settled_after_ns(stamps: impl IntoIterator<Item = i64>) -> i64 {
    stamps
        .into_iter()
        .map(|stamp| {
            let grain = if stamp.rem_euclid(1_000_000_000) == 0 {
                2_000_000_000
            } else if stamp.rem_euclid(10_000_000) == 0 {
                10_000_000
            } else {
                0
            };
            stamp + grain + 1_000_000 + 10_000_000
        })
        .max()
        .unwrap_or(0)
}

fn wait_until_settled(root: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let mut stamps = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let meta = std::fs::symlink_metadata(&path)?;
        stamps.push(meta.mtime() * 1_000_000_000 + meta.mtime_nsec());
        stamps.push(meta.ctime() * 1_000_000_000 + meta.ctime_nsec());
        if meta.is_dir() {
            for entry in std::fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
        }
    }
    let deadline = settled_after_ns(stamps);
    loop {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_nanos() as i64;
        if now > deadline {
            return Ok(());
        }
        std::thread::sleep(Duration::from_nanos((deadline - now) as u64 + 1));
    }
}

/// The prefix map kache documents adding to GCC/Clang misses.
pub const KACHE_CC_ROOT: &str = "/kache/cc-root";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Arm {
    Raw,
    RawRepeat,
    /// Reproducible profile only: the case's own command, which is what a
    /// kache passthrough runs and so what it must match.
    RawPassthrough,
    Ccache,
    CcachePreprocessor,
    Kache,
}

impl Arm {
    pub const ALL: [Arm; 5] = [Arm::Raw, Arm::RawRepeat, Arm::Ccache, Arm::CcachePreprocessor, Arm::Kache];

    pub fn for_profile(profile: Profile) -> Vec<Arm> {
        let mut arms = Arm::ALL.to_vec();
        if profile == Profile::Reproducible {
            arms.insert(2, Arm::RawPassthrough);
        }
        arms
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Arm::Raw => "raw",
            Arm::RawRepeat => "raw-repeat",
            Arm::RawPassthrough => "raw-passthrough",
            Arm::Ccache => "ccache",
            Arm::CcachePreprocessor => "ccache-preprocessor",
            Arm::Kache => "kache",
        }
    }
}

/// A fault the negative-control mode injects into the kache arm (or, for
/// `ReferenceFailure`, the raw arms) to prove the oracle detects it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// After the first recompilation, put the populate step's outputs back.
    StaleOutput,
    /// After the first required restore, delete one declared output.
    OmitSidecar,
    /// Hide the first recompilation's code generation, as if kache reused a
    /// stale entry whose bytes happened to match.
    DisabledInvalidation,
    /// Run the kache arm with `KACHE_DISABLED=1`.
    CacheDisabled,
    /// Point the raw arms at a compiler that always fails.
    ReferenceFailure,
    WrongEffectiveArgs,
}

impl Control {
    pub const ALL: [Control; 6] = [
        Control::WrongEffectiveArgs,
        Control::StaleOutput,
        Control::OmitSidecar,
        Control::DisabledInvalidation,
        Control::CacheDisabled,
        Control::ReferenceFailure,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Control::StaleOutput => "stale-output",
            Control::OmitSidecar => "omit-sidecar",
            Control::DisabledInvalidation => "disabled-invalidation",
            Control::CacheDisabled => "cache-disabled",
            Control::ReferenceFailure => "reference-failure",
            Control::WrongEffectiveArgs => "wrong-effective-args",
        }
    }

    pub fn parse(s: &str) -> Option<Control> {
        Control::ALL.into_iter().find(|c| c.as_str() == s)
    }
}

#[derive(Debug, Clone)]
pub struct Toolchain {
    pub name: String,
    /// From `cc --version`; `None` when the banner names neither family.
    pub family: Option<super::case::Family>,
    pub cc_name: String,
    pub cxx_name: String,
    pub cc: PathBuf,
    pub cxx: PathBuf,
}

/// `gcc-15` drives C++ as `g++-15`, `clang` as `clang++`, `cc` as `c++`.
pub fn cxx_driver_name(cc: &str) -> String {
    if let Some(rest) = cc.strip_prefix("gcc") {
        format!("g++{rest}")
    } else if let Some(rest) = cc.strip_prefix("clang") {
        format!("clang++{rest}")
    } else if let Some(rest) = cc.strip_suffix("cc") {
        format!("{rest}c++")
    } else {
        format!("{cc}++")
    }
}

/// `PATH` without directories that would put another compiler cache in
/// front of the real compiler.
pub fn clean_path(path: &std::ffi::OsStr) -> OsString {
    let kept: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|dir| !dir.join(".kache-shims").exists())
        .filter(|dir| !dir.components().any(|c| c.as_os_str() == "ccache"))
        .collect();
    std::env::join_paths(kept).unwrap_or_default()
}

fn is_cache_wrapper(path: &Path) -> bool {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    matches!(target.file_name().and_then(|n| n.to_str()), Some("kache" | "ccache" | "sccache"))
}

fn find_compiler(name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file() && !is_cache_wrapper(candidate))
}

pub fn resolve_toolchain(name: &str, path: &std::ffi::OsStr) -> Result<Toolchain, String> {
    let cxx_name = cxx_driver_name(name);
    let cc = find_compiler(name, path).ok_or_else(|| format!("`{name}` not found on PATH"))?;
    let cxx = find_compiler(&cxx_name, path).ok_or_else(|| format!("`{cxx_name}` not found on PATH"))?;
    let banner = Command::new(&cc)
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    Ok(Toolchain {
        name: name.to_string(),
        family: super::case::Family::from_version(&banner),
        cc_name: name.to_string(),
        cxx_name,
        cc,
        cxx,
    })
}

/// Write the observation shims: one script per driver name that logs its
/// working directory and arguments, then execs the real compiler. Every arm
/// runs the same shim bytes, so compiler identity is equal across arms.
pub fn write_shims(dir: &Path, toolchain: &Toolchain, real_override: Option<&Path>) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    for (name, real) in [(&toolchain.cc_name, &toolchain.cc), (&toolchain.cxx_name, &toolchain.cxx)] {
        let real = real_override.unwrap_or(real);
        let script = format!(
            "#!/bin/sh\ni=0\nfor a in \"$@\"; do\n case \"$a\" in @*) p=${{a#@}}; if [ -n \"$CC_ORACLE_RSP_DIR\" ] && [ -f \"$p\" ] && [ -r \"$p\" ]; then cp -- \"$p\" \"$CC_ORACLE_RSP_DIR/$$.$i\"; fi;; esac\n i=$((i + 1))\ndone\n{{ printf '%s\\037' \"$PWD\" \"$$\"; for a in \"$@\"; do printf '%s\\037' \"$a\"; done; printf '\\n'; }} >> \"$CC_ORACLE_LOG\"\nexec '{}' \"$@\"\n",
            real.display().to_string().replace('\'', "'\\''")
        );
        let path = dir.join(name);
        std::fs::write(&path, script)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// Classify the shim log records one invocation produced.
#[cfg(test)]
pub fn classify(log: &str, fixture: &Path, unit_names: &[String]) -> Executions {
    classify_captured(log, fixture, unit_names, None, false)
}

pub(super) fn classify_captured(
    log: &str,
    fixture: &Path,
    unit_names: &[String],
    captures: Option<&Path>,
    tamper: bool,
) -> Executions {
    let mut out = Executions::default();
    let fixture = fixture.to_string_lossy();
    for line in log.lines().filter(|l| !l.is_empty()) {
        let mut fields: Vec<&str> = line.split('\u{1f}').collect();
        if fields.last() == Some(&"") {
            fields.pop();
        }
        if fields.len() < 2 {
            continue;
        }
        let (cwd, pid) = (fields[0], fields[1]);
        let mut record = super::judge::Invocation {
            cwd: cwd.into(),
            argv: fields[2..].iter().map(|a| a.to_string()).collect(),
            ..Default::default()
        };
        for (i, arg) in record.argv.iter().enumerate() {
            if arg.starts_with('@')
                && let Some(body) =
                    captures.and_then(|dir| std::fs::read(dir.join(format!("{pid}.{i}"))).ok())
            {
                record.response_bodies.insert(arg.clone(), body);
            }
        }
        let files = response_evidence(&record.argv, Path::new(cwd), &mut record.response_bodies);
        record.effective_argv = super::judge::expand_response_files(&record.argv, &files);
        let names_unit = cwd == fixture && record
                .argv
                .iter()
                .chain(&record.effective_argv)
                .any(|a| unit_names.contains(a));
        if tamper
            && names_unit
            && !record.effective_argv.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "-E" | "-M" | "-MM" | "-###" | "--version" | "-fsyntax-only"
                )
            })
        {
            if let Some(body) = record.response_bodies.values_mut().next() {
                body.extend_from_slice(b" -DORACLE_WRONG_ARG=1");
            } else {
                record.argv.push("-DORACLE_WRONG_ARG=1".into());
            }
            let files =
                response_evidence(&record.argv, Path::new(cwd), &mut record.response_bodies);
            record.effective_argv = super::judge::expand_response_files(&record.argv, &files);
        }
        let args = &record.effective_argv;
        let has = |flag: &str| args.iter().any(|a| a == flag);
        if !names_unit || has("-###") || has("--version") || has("-fsyntax-only") {
            out.probe += 1;
        } else if has("-E") || has("-M") || has("-MM") {
            out.preprocess += 1;
        } else {
            out.codegen += 1;
            out.codegen_argv.push(args.clone());
        }
        out.records.push(record);
    }
    out
}

pub fn inventory(root: &Path) -> Result<Inventory> {
    let mut out = Inventory::new();
    walk(root, root, &mut out)?;
    Ok(out)
}

fn without_unstable_bytes(mut tree: Inventory, unstable: &[String]) -> Inventory {
    for path in unstable {
        if let Some(entry) = tree.get_mut(path).filter(|entry| entry.kind == EntryKind::File) {
            entry.digest = String::from("unstable");
            entry.size = 0;
        }
    }
    tree
}

fn walk(root: &Path, dir: &Path, out: &mut Inventory) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let rel = path.strip_prefix(root)?.to_string_lossy().into_owned();
        let meta = std::fs::symlink_metadata(&path)?;
        let mode = meta.permissions().mode() & 0o7777;
        let entry = if meta.file_type().is_symlink() {
            Entry {
                kind: EntryKind::Symlink,
                mode,
                digest: std::fs::read_link(&path)?.to_string_lossy().into_owned(),
                size: 0,
                stamp_free: None,
                stamp_unresolved: None,
            }
        } else if meta.is_dir() {
            walk(root, &path, out)?;
            Entry {
                kind: EntryKind::Dir,
                mode,
                digest: String::new(),
                size: 0,
                stamp_free: None,
                stamp_unresolved: None,
            }
        } else {
            let bytes = std::fs::read(&path)?;
            let (stamp_free, stamp_unresolved) = match super::gcov::stamp(&path, &bytes)? {
                super::gcov::Stamp::None => (None, None),
                super::gcov::Stamp::Zeroed(digest) => (Some(digest), None),
                super::gcov::Stamp::Unresolved(why) => (None, Some(why)),
            };
            Entry {
                kind: EntryKind::File,
                mode,
                digest: blake3::hash(&bytes).to_hex().to_string(),
                size: bytes.len() as u64,
                stamp_free,
                stamp_unresolved,
            }
        };
        out.insert(rel, entry);
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            symlink(std::fs::read_link(&src)?, &dst)?;
        } else if kind.is_dir() {
            copy_tree(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst)?;
            set_mtime(&dst, FIXTURE_EPOCH)?;
        }
    }
    Ok(())
}

fn set_mtime(path: &Path, unix_secs: u64) -> Result<()> {
    set_mtime_to(path, SystemTime::UNIX_EPOCH + Duration::from_secs(unix_secs))
}

fn set_mtime_to(path: &Path, time: SystemTime) -> Result<()> {
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(time))
        .with_context(|| format!("setting the mtime of {}", path.display()))
}

/// Everything an arm needs from the run besides the case itself.
pub struct ArmContext<'a> {
    pub kache: &'a Path,
    pub ccache: &'a Path,
    pub toolchain: &'a Toolchain,
    pub shims: &'a Path,
    pub failing_shims: &'a Path,
    pub fixture: &'a Path,
    pub state: &'a Path,
    pub system_path: &'a std::ffi::OsStr,
    pub control: Option<Control>,
}

pub struct ArmRun {
    /// `[step][compile]`.
    pub observations: Vec<Vec<Observation>>,
    pub durations_ms: Vec<Vec<u64>>,
    /// Whether the selected control found a step to fault in this arm.
    pub injected: bool,
}

/// A disabled kache runs the case's own arguments, so it equals the raw
/// reference only in the transparent profile; in the reproducible profile
/// the reference carries kache's prefix map and the control would report
/// wrong output instead of the missed reuse it exists to prove.
fn cache_disabled_applies(control: Option<Control>, profile: Profile) -> bool {
    control == Some(Control::CacheDisabled) && profile == Profile::Transparent
}

/// Whether `control` has a step to fault in this case and profile. Every
/// fault waits for a step after populate with a particular requirement, so
/// a case without one runs the control untouched and proves nothing.
pub fn control_can_inject(control: Control, case: &Case, profile: Profile) -> bool {
    let mut later = case
        .steps
        .iter()
        .skip(1)
        .flat_map(|step| case.compiles.iter().map(move |compile| step.reuse_for(compile)));
    match control {
        Control::StaleOutput => !case.outputs.is_empty() && later.any(|reuse| reuse == Reuse::Miss),
        Control::DisabledInvalidation => later.any(|reuse| reuse == Reuse::Miss),
        Control::WrongEffectiveArgs => case.steps.iter().skip(1).any(|step| {
            step.status == 0 && case.compiles.iter().any(|compile| step.reuse_for(compile) == Reuse::Miss)
        }),
        Control::OmitSidecar => !case.outputs.is_empty() && later.any(|reuse| reuse == Reuse::Hit),
        Control::CacheDisabled => cache_disabled_applies(Some(control), profile) && later.any(|reuse| reuse == Reuse::Hit),
        Control::ReferenceFailure => case.steps.iter().any(|step| step.status == 0),
    }
}

/// Expand `{fixture}` in a case-supplied argument or environment value.
pub fn expand(value: &str, fixture: &Path) -> String {
    value.replace("{fixture}", &fixture.to_string_lossy())
}

/// libiberty's `buildargv`, which GCC uses for `@file`: whitespace
/// separates arguments, a backslash takes the next character, quotes group.
pub fn split_response_file(body: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut chars = body.chars().peekable();
    loop {
        while chars.next_if(char::is_ascii_whitespace).is_some() {}
        if chars.peek().is_none() {
            return args;
        }
        let (mut arg, mut quote, mut escaped) = (String::new(), None, false);
        for c in chars.by_ref() {
            if escaped {
                arg.push(c);
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if let Some(open) = quote {
                if c == open { quote = None } else { arg.push(c) }
            } else if c == '\'' || c == '"' {
                quote = Some(c);
            } else if c.is_ascii_whitespace() {
                break;
            } else {
                arg.push(c);
            }
        }
        args.push(arg);
    }
}

fn snapshot_response_files(args: &[String], fixture: &Path) -> BTreeMap<String, Vec<String>> {
    response_evidence(args, fixture, &mut BTreeMap::new())
}

fn response_evidence(
    args: &[String],
    fixture: &Path,
    bodies: &mut BTreeMap<String, Vec<u8>>,
) -> BTreeMap<String, Vec<String>> {
    let mut files = BTreeMap::new();
    let mut pending = args.to_vec();
    while let Some(arg) = pending.pop() {
        if files.contains_key(&arg) || files.len() >= 4096 {
            continue;
        }
        let Some(path) = arg.strip_prefix('@') else {
            continue;
        };
        if !bodies.contains_key(&arg) {
            let Ok(body) = std::fs::read(fixture.join(path)) else {
                continue;
            };
            bodies.insert(arg.clone(), body);
        }
        let tokens = split_response_file(&String::from_utf8_lossy(&bodies[&arg]));
        pending.extend(tokens.iter().cloned());
        files.insert(arg, tokens);
    }
    files
}

/// ccache's configuration file syntax: one `key = value` per line.
fn ccache_config_text(settings: &std::collections::BTreeMap<String, String>) -> String {
    settings.iter().map(|(key, value)| format!("{key} = {value}\n")).collect()
}

pub fn effective_args(case_argv: &[String], profile: Profile, fixture: &Path) -> Vec<String> {
    let mut args: Vec<String> = case_argv[1..].iter().map(|a| expand(a, fixture)).collect();
    if profile == Profile::Reproducible {
        let end_of_options = args.iter().position(|arg| arg == "--").unwrap_or(args.len());
        args.insert(end_of_options, format!("-ffile-prefix-map={}={KACHE_CC_ROOT}", fixture.display()));
    }
    args
}

pub fn run_arm(case: &Case, profile: Profile, arm: Arm, ctx: &ArmContext<'_>) -> Result<ArmRun> {
    let state = ctx.state.join(arm.as_str());
    if state.exists() {
        std::fs::remove_dir_all(&state)?;
    }
    for sub in ["store", "home", "tmp"] {
        std::fs::create_dir_all(state.join(sub))?;
    }
    let config = state.join("config");
    let ccache_settings = if matches!(arm, Arm::Ccache | Arm::CcachePreprocessor) {
        ccache_config_text(&case.ccache_config)
    } else {
        String::new()
    };
    std::fs::write(&config, ccache_settings)?;
    let log = state.join("exec.log");
    if ctx.fixture.exists() {
        std::fs::remove_dir_all(ctx.fixture)?;
    }
    copy_tree(&case.source_dir, ctx.fixture).with_context(|| format!("preparing {}", case.id))?;
    for action in &case.setup {
        apply(action, case, arm, ctx, &state.join("store"), 0).with_context(|| format!("setting up {}", case.id))?;
    }
    wait_until_settled(ctx.fixture)?;

    let raw_like = matches!(arm, Arm::Raw | Arm::RawRepeat | Arm::RawPassthrough);
    let shims = if raw_like && ctx.control == Some(Control::ReferenceFailure) {
        ctx.failing_shims
    } else {
        ctx.shims
    };
    let captures = state.join("response-captures");
    std::fs::create_dir_all(&captures)?;
    let mut path = OsString::from(shims);
    path.push(":");
    path.push(ctx.system_path);

    let mut env: Vec<(&str, OsString)> = vec![
        ("PATH", path),
        ("HOME", state.join("home").into()),
        ("TMPDIR", state.join("tmp").into()),
        ("LC_ALL", "C".into()),
        ("LANG", "C".into()),
        ("CC_ORACLE_LOG", log.clone().into()),
        ("CC_ORACLE_RSP_DIR", captures.clone().into()),
    ];
    let store = state.join("store");
    match arm {
        Arm::Raw | Arm::RawRepeat | Arm::RawPassthrough => {}
        Arm::Ccache | Arm::CcachePreprocessor => {
            env.push(("CCACHE_DIR", store.clone().into()));
            env.push(("CCACHE_CONFIGPATH", config.clone().into()));
            if arm == Arm::CcachePreprocessor {
                env.push(("CCACHE_NODIRECT", "1".into()));
            }
        }
        Arm::Kache => {
            env.push(("KACHE_CACHE_DIR", store.clone().into()));
            env.push(("KACHE_CONFIG", config.clone().into()));
            if profile == Profile::Transparent {
                env.push(("KACHE_CC_PATH_NORMALIZE", "0".into()));
                env.push(("KACHE_CC_SOURCE_DATE_EPOCH", "passthrough".into()));
            }
            if cache_disabled_applies(ctx.control, profile) {
                env.push(("KACHE_DISABLED", "1".into()));
            }
            for (key, value) in &case.kache_env {
                env.push((key.as_str(), value.into()));
            }
        }
    }
    let case_env: Vec<(String, String)> = case.env.iter().map(|(k, v)| (k.clone(), expand(v, ctx.fixture))).collect();
    for (k, v) in &case_env {
        env.push((k.as_str(), v.into()));
    }
    if profile == Profile::Reproducible
        && !matches!(arm, Arm::Kache | Arm::RawPassthrough)
        && !case.env.contains_key("SOURCE_DATE_EPOCH")
    {
        env.push(("SOURCE_DATE_EPOCH", "0".into()));
    }

    let arm_env = ArmEnv {
        shims,
        vars: &env,
        log: &log,
        store: &store,
    };
    let result = run_steps(case, profile, arm, ctx, &arm_env);
    if arm == Arm::Kache {
        crate::daemon::stop_and_wait(ctx.kache, &store, Duration::from_secs(60));
    }
    let mut run = result?;
    // Only a required hit can reveal a disabled cache.
    if cache_disabled_applies(ctx.control, profile)
        && arm == Arm::Kache
        && case.steps.iter().any(|step| case.compiles.iter().any(|c| step.reuse_for(c) == Reuse::Hit))
    {
        run.injected = true;
    }
    // An always-failing reference is visible only where raw must succeed.
    if ctx.control == Some(Control::ReferenceFailure)
        && raw_like
        && case.steps.iter().any(|step| step.status == 0)
    {
        run.injected = true;
    }
    Ok(run)
}

/// What a step's own profile changes in the arm environment `run_arm` built
/// for the run's profile: the same variables, set or removed.
fn switch_profile_env(command: &mut Command, case: &Case, arm: Arm, to: Profile) {
    match arm {
        Arm::Kache => match to {
            Profile::Transparent => {
                command.env("KACHE_CC_PATH_NORMALIZE", "0").env("KACHE_CC_SOURCE_DATE_EPOCH", "passthrough");
            }
            Profile::Reproducible => {
                command.env_remove("KACHE_CC_PATH_NORMALIZE").env_remove("KACHE_CC_SOURCE_DATE_EPOCH");
            }
        },
        Arm::RawPassthrough => {}
        _ if case.env.contains_key("SOURCE_DATE_EPOCH") => {}
        _ => match to {
            Profile::Reproducible => {
                command.env("SOURCE_DATE_EPOCH", "0");
            }
            Profile::Transparent => {
                command.env_remove("SOURCE_DATE_EPOCH");
            }
        },
    }
}

struct ArmEnv<'a> {
    shims: &'a Path,
    vars: &'a [(&'a str, OsString)],
    log: &'a Path,
    store: &'a Path,
}

fn run_steps(case: &Case, profile: Profile, arm: Arm, ctx: &ArmContext<'_>, arm_env: &ArmEnv<'_>) -> Result<ArmRun> {
    let captures = ctx.state.join(arm.as_str()).join("response-captures");
    let ArmEnv {
        shims,
        vars: env,
        log,
        store,
    } = *arm_env;
    let mut run = ArmRun {
        observations: Vec::new(),
        durations_ms: Vec::new(),
        injected: false,
    };
    let mut populated: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut kache_events = (0usize, 0u64);
    for (index, step) in case.steps.iter().enumerate() {
        for action in &step.action {
            apply(action, case, arm, ctx, store, index)?;
        }
        if step.action.iter().any(Action::edits_files) {
            wait_until_settled(ctx.fixture)?;
        }
        let fault_here = arm == Arm::Kache && !run.injected && index > 0;
        let mut step_obs = Vec::new();
        let mut step_ms = Vec::new();
        for compile in &case.compiles {
            std::fs::write(log, "")?;
            let driver = match compile.argv[0].as_str() {
                "{cc}" => shims.join(&ctx.toolchain.cc_name),
                "{cxx}" => shims.join(&ctx.toolchain.cxx_name),
                fixture_driver => PathBuf::from(expand(fixture_driver, ctx.fixture)),
            };
            let mut command = match arm {
                Arm::Raw | Arm::RawRepeat | Arm::RawPassthrough => Command::new(&driver),
                Arm::Ccache | Arm::CcachePreprocessor => {
                    let mut c = Command::new(ctx.ccache);
                    c.arg(&driver);
                    c
                }
                Arm::Kache => {
                    let mut c = Command::new(ctx.kache);
                    c.arg(&driver);
                    c
                }
            };
            let step_profile = step.profile_or(profile);
            let args = match arm {
                Arm::Kache => compile.argv[1..].iter().map(|a| expand(a, ctx.fixture)).collect(),
                Arm::RawPassthrough => effective_args(&compile.argv, Profile::Transparent, ctx.fixture),
                _ => effective_args(&compile.argv, step_profile, ctx.fixture),
            };
            command.args(&args).current_dir(ctx.fixture).env_clear();
            for (k, v) in env {
                command.env(k, v);
            }
            if step_profile != profile {
                switch_profile_env(&mut command, case, arm, step_profile);
            }
            std::fs::remove_dir_all(&captures)?;
            std::fs::create_dir_all(&captures)?;
            let started = Instant::now();
            let output = output_within(&mut command, INVOCATION_LIMIT)
                .with_context(|| format!("{} arm: running {}", arm.as_str(), driver.display()))?;
            step_ms.push(started.elapsed().as_millis() as u64);
            let log_text = std::fs::read_to_string(log).unwrap_or_default();
            let unit_names: Vec<String> = std::iter::once(&compile.source)
                .chain(&compile.also_names)
                .map(|name| expand(name, ctx.fixture))
                .collect();
            let tamper = fault_here
                && ctx.control == Some(Control::WrongEffectiveArgs)
                && step.status == 0
                && step.reuse_for(compile) == Reuse::Miss;
            let mut executions =
                classify_captured(&log_text, ctx.fixture, &unit_names, Some(&captures), tamper);
            if tamper && executions.codegen > 0 {
                run.injected = true;
            }
            let kache_result = if arm == Arm::Kache {
                kache_event_since(ctx.kache, store, &mut kache_events, !cache_disabled_applies(ctx.control, profile))?
            } else {
                None
            };

            if fault_here {
                match ctx.control {
                    Some(Control::StaleOutput) if step.reuse_for(compile) == Reuse::Miss && !populated.is_empty() => {
                        for (path, bytes) in &populated {
                            if std::fs::read(path).ok().as_ref() != Some(bytes) {
                                std::fs::write(path, bytes)?;
                                run.injected = true;
                            }
                        }
                    }
                    Some(Control::DisabledInvalidation) if step.reuse_for(compile) == Reuse::Miss => {
                        executions.codegen = 0;
                        executions.codegen_argv.clear();
                        run.injected = true;
                    }
                    Some(Control::OmitSidecar) if step.reuse_for(compile) == Reuse::Hit => {
                        if let Some(path) = case
                            .outputs
                            .iter()
                            .rev()
                            .map(|o| ctx.fixture.join(o))
                            .find(|p| p.exists())
                        {
                            std::fs::remove_file(path)?;
                            run.injected = true;
                        }
                    }
                    _ => {}
                }
            }

            let response_files = snapshot_response_files(&args, ctx.fixture);
            step_obs.push(Observation {
                response_files,
                status: output.status.code(),
                stdout: output.stdout,
                stderr: output.stderr,
                tree: without_unstable_bytes(inventory(ctx.fixture)?, &case.unstable),
                executions,
                kache_result,
            });
        }
        if index == 0 && arm == Arm::Kache {
            populated = case
                .outputs
                .iter()
                .map(|o| ctx.fixture.join(o))
                .filter(|p| p.is_file())
                .map(|p| std::fs::read(&p).map(|b| (p, b)))
                .collect::<std::io::Result<_>>()?;
        }
        run.observations.push(step_obs);
        run.durations_ms.push(step_ms);
    }
    Ok(run)
}

fn apply(action: &Action, case: &Case, arm: Arm, ctx: &ArmContext<'_>, store: &Path, step: usize) -> Result<()> {
    let root = ctx.fixture;
    match action {
        Action::Write {
            path,
            content,
            keep_mtime,
            executable,
        } => {
            let target = root.join(path);
            let previous = std::fs::metadata(&target).and_then(|m| m.modified()).ok();
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let raw_like = matches!(arm, Arm::Raw | Arm::RawRepeat | Arm::RawPassthrough);
            let shims = if raw_like && ctx.control == Some(Control::ReferenceFailure) { ctx.failing_shims } else { ctx.shims };
            let content = content
                .replace("{cc}", &shims.join(&ctx.toolchain.cc_name).to_string_lossy())
                .replace("{cxx}", &shims.join(&ctx.toolchain.cxx_name).to_string_lossy());
            std::fs::write(&target, content)?;
            if *executable {
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))?;
            }
            match (keep_mtime, previous) {
                (true, Some(time)) => set_mtime_to(&target, time)?,
                (true, None) => bail!("case {}: keep_mtime on {path}, which did not exist", case.id),
                (false, _) => set_mtime(&target, FIXTURE_EPOCH + 60 * (step as u64 + 1))?,
            }
        }
        Action::Replace { path, content } => {
            let target = root.join(path);
            let staged = target.with_file_name(format!(
                ".{}.oracle-tmp",
                target.file_name().and_then(|n| n.to_str()).unwrap_or("file")
            ));
            std::fs::write(&staged, content)?;
            set_mtime(&staged, FIXTURE_EPOCH + 60 * (step as u64 + 1))?;
            std::fs::rename(&staged, &target)?;
        }
        Action::Symlink { path, target } => {
            let link = root.join(path);
            remove_if_present(&link)?;
            symlink(target, &link)?;
        }
        Action::Touch { path } => set_mtime(&root.join(path), FIXTURE_EPOCH + 60 * (step as u64 + 1))?,
        Action::Remove { path } => remove_if_present(&root.join(path))?,
        Action::DeleteOutputs {} => {
            for output in &case.outputs {
                remove_if_present(&root.join(output))?;
            }
        }
        Action::RestartDaemon {} => {
            if arm == Arm::Kache {
                anyhow::ensure!(
                    crate::daemon::stop_and_wait(ctx.kache, store, Duration::from_secs(60)),
                    "kache daemon did not stop"
                );
            }
        }
        Action::KacheStoreFault { fault } => {
            if arm == Arm::Kache {
                anyhow::ensure!(
                    crate::daemon::stop_and_wait(ctx.kache, store, Duration::from_secs(60)),
                    "kache daemon did not stop"
                );
                let damaged = damage_store(&store.join("store"), *fault)?;
                anyhow::ensure!(damaged > 0, "case {}: {fault:?} found nothing to damage", case.id);
            }
        }
    }
    Ok(())
}

/// Apply `fault` to a kache store directory; returns how many files it hit.
pub fn damage_store(store: &Path, fault: StoreFault) -> Result<usize> {
    let mut damaged = 0;
    match fault {
        StoreFault::CorruptMeta | StoreFault::TruncateMeta | StoreFault::DeleteMeta => {
            for entry in std::fs::read_dir(store)? {
                let meta = entry?.path().join("meta.json");
                if meta.is_file() {
                    make_writable(&meta)?;
                    match fault {
                        StoreFault::DeleteMeta => std::fs::remove_file(&meta)?,
                        StoreFault::TruncateMeta => {
                            let mut bytes = std::fs::read(&meta)?;
                            bytes.truncate(bytes.len() / 2);
                            std::fs::write(&meta, bytes)?;
                        }
                        _ => std::fs::write(&meta, b"{ not json")?,
                    }
                    damaged += 1;
                }
            }
        }
        StoreFault::TruncateBlobs | StoreFault::CorruptBlobs | StoreFault::DeleteBlobs
        | StoreFault::DeleteOneBlob | StoreFault::CorruptOneBlob => {
            let blobs = store.join("blobs");
            if !blobs.is_dir() {
                return Ok(0);
            }
            let mut paths = Vec::new();
            for shard in std::fs::read_dir(&blobs)? {
                for blob in std::fs::read_dir(shard?.path())? {
                    paths.push(blob?.path());
                }
            }
            paths.sort();
            if matches!(fault, StoreFault::DeleteOneBlob | StoreFault::CorruptOneBlob) {
                paths.truncate(1);
            }
            for blob in paths {
                if matches!(fault, StoreFault::DeleteBlobs | StoreFault::DeleteOneBlob) {
                    std::fs::remove_file(&blob)?;
                } else {
                    make_writable(&blob)?;
                    let mut bytes = std::fs::read(&blob)?;
                    if fault == StoreFault::TruncateBlobs {
                        bytes.truncate(bytes.len() / 2);
                    } else {
                        let middle = bytes.len() / 2;
                        if let Some(byte) = bytes.get_mut(middle) {
                            *byte ^= 0xff;
                        }
                    }
                    std::fs::write(&blob, bytes)?;
                }
                damaged += 1;
            }
        }
    }
    Ok(damaged)
}

fn make_writable(path: &Path) -> Result<()> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_mode(permissions.mode() | 0o200);
    std::fs::set_permissions(path, permissions)?;
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path)?,
        Ok(_) => std::fs::remove_file(path)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// Results of the compile events kache recorded since the last call,
/// skipping probe passthroughs.
/// How long one compiler, cache or kache invocation may run. A hang (ccache
/// 4.14.3 never returns on a cyclic response file) becomes this case's
/// harness error instead of stalling the run.
const INVOCATION_LIMIT: Duration = Duration::from_secs(300);

fn output_within(command: &mut Command, limit: Duration) -> Result<std::process::Output> {
    let streams = tempfile::tempdir()?;
    let (stdout_path, stderr_path) = (streams.path().join("stdout"), streams.path().join("stderr"));
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::fs::File::create(&stdout_path)?)
        .stderr(std::fs::File::create(&stderr_path)?)
        .spawn()?;
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("timed out after {}s", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    Ok(std::process::Output { status, stdout: std::fs::read(&stdout_path)?, stderr: std::fs::read(&stderr_path)? })
}

/// The result of the compile that just ran. The daemon publishes a `dup`
/// after the compile returns, so wait for this compile's own event before
/// the next compile starts; otherwise a late event lands on the next one.
/// A disabled kache records nothing, so it is read once without waiting.
fn kache_event_since(kache: &Path, store: &Path, seen: &mut (usize, u64), records_events: bool) -> Result<Option<String>> {
    let deadline = Instant::now() + if records_events { Duration::from_secs(30) } else { Duration::ZERO };
    loop {
        let output = Command::new(kache)
            .args(["report", "--format", "json", "--since", "1h"])
            .env_clear()
            .env("KACHE_CACHE_DIR", store)
            .env("KACHE_CONFIG", store.with_file_name("config"))
            .env("HOME", store.with_file_name("home"))
            .output()
            .context("running kache report")?;
        if !output.status.success() {
            bail!("kache report exited {}: {}", output.status, String::from_utf8_lossy(&output.stderr));
        }
        let (report, raw) = crate::report::parse_report_json(&output.stdout)?;
        let recorded = report.all_events.len() as u64
            + ["passthroughs", "errors", "skipped", "fallbacks"].iter()
                .map(|counter| raw["summary"][*counter].as_u64().unwrap_or(0)).sum::<u64>();
        if recorded > seen.1 || Instant::now() >= deadline {
            let fresh = report.all_events.get(seen.0..).unwrap_or_default().iter()
                .rfind(|e| !e.is_probe_passthrough()).map(|e| e.result.clone());
            *seen = (report.all_events.len(), recorded);
            return Ok(fresh);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invocations_past_the_limit_fail_instead_of_hanging() {
        let started = Instant::now();
        let error = output_within(Command::new("sleep").arg("30"), Duration::from_millis(200)).unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(10));
        let output = output_within(Command::new("sh").args(["-c", "printf out; printf err >&2; exit 3"]), Duration::from_secs(10)).unwrap();
        assert_eq!((output.status.code(), &output.stdout[..], &output.stderr[..]), (Some(3), &b"out"[..], &b"err"[..]));
    }

    #[test]
    fn controls_skip_cases_without_a_step_to_fault() {
        let case = |steps: &str| {
            let text = format!(
                "summary = \"s\"\ncohort = \"blocking\"\nprofiles = [\"transparent\"]\noutputs = [\"a.o\"]\n\n[[compile]]\nargv = [\"{{cc}}\", \"-c\", \"a.c\"]\nsource = \"a.c\"\n\n[[step]]\nname = \"populate\"\nreuse = \"miss\"\n{steps}"
            );
            super::super::case::parse("c", &text, PathBuf::from("s")).unwrap()
        };
        let populate_only = case("");
        let restore = case("\n[[step]]\nname = \"restore\"\nreuse = \"hit\"\n");
        let edit = case("\n[[step]]\nname = \"edit\"\nreuse = \"miss\"\n");
        let (t, r) = (Profile::Transparent, Profile::Reproducible);
        for control in [Control::StaleOutput, Control::DisabledInvalidation, Control::WrongEffectiveArgs] {
            assert!(!control_can_inject(control, &populate_only, t), "{control:?}");
            assert!(!control_can_inject(control, &restore, t), "{control:?}");
            assert!(control_can_inject(control, &edit, t), "{control:?}");
        }
        let failing_edit = case("\n[[step]]\nname = \"edit\"\nreuse = \"miss\"\nstatus = 1\n");
        assert!(control_can_inject(Control::DisabledInvalidation, &failing_edit, t));
        assert!(!control_can_inject(Control::WrongEffectiveArgs, &failing_edit, t));
        assert!(!control_can_inject(Control::OmitSidecar, &edit, t));
        assert!(control_can_inject(Control::OmitSidecar, &restore, r));
        assert!(control_can_inject(Control::CacheDisabled, &restore, t));
        assert!(!control_can_inject(Control::CacheDisabled, &restore, r));
        assert!(!control_can_inject(Control::CacheDisabled, &edit, t));
        assert!(control_can_inject(Control::ReferenceFailure, &populate_only, r));
    }

    #[test]
    fn cxx_drivers_follow_the_c_driver_name() {
        assert_eq!(cxx_driver_name("gcc"), "g++");
        assert_eq!(cxx_driver_name("gcc-15"), "g++-15");
        assert_eq!(cxx_driver_name("clang"), "clang++");
        assert_eq!(cxx_driver_name("clang-21"), "clang++-21");
        assert_eq!(cxx_driver_name("cc"), "c++");
        assert_eq!(cxx_driver_name("x86_64-linux-musl-cc"), "x86_64-linux-musl-c++");
        assert_eq!(cxx_driver_name("icx"), "icx++");
    }

    fn record(cwd: &str, args: &[&str]) -> String {
        let mut s = format!("{cwd}\u{1f}123\u{1f}");
        for a in args {
            s.push_str(a);
            s.push('\u{1f}');
        }
        s.push('\n');
        s
    }

    #[test]
    fn classifies_unit_codegen_preprocessing_and_probes() {
        let fx = Path::new("/fx");
        let log = [
            record("/fx", &["--version"]),
            record("/fx", &["-###", "-c", "a.c"]),
            record("/tmp/probe", &["-c", "probe.c", "-o", "probe.o"]),
            record("/other", &["-c", "a.c"]),
            record("/fx", &["-E", "a.c"]),
            record("/fx", &["-c", "a.c", "-o", "a.o"]),
            record("/fx", &["-S", "a.c"]),
            record("/fx", &["-fsyntax-only", "a.c"]),
            record("/fx", &["-MM", "a.c"]),
            record("/fx", &["-x", "c-header", "a.c", "-o", "a.pch"]),
            String::new(),
        ]
        .concat();
        let e = classify(&log, fx, &["a.c".to_string()]);
        assert_eq!((e.codegen, e.preprocess, e.probe), (3, 2, 5));
        let rsp = record("/fx", &["@args.rsp"]);
        assert_eq!(classify(&rsp, fx, &["a.c".to_string()]).probe, 1);
        assert_eq!(classify(&rsp, fx, &["a.c".to_string(), "@args.rsp".to_string()]).codegen, 1);
        assert_eq!(e.codegen_argv[0], ["-c", "a.c", "-o", "a.o"]);
    }

    #[test]
    fn arguments_with_spaces_survive_the_log() {
        let log = record("/f x", &["-c", "my file.c", "-DA=1 2"]);
        let e = classify(&log, Path::new("/f x"), &["my file.c".to_string()]);
        assert_eq!(e.codegen_argv, vec![vec!["-c", "my file.c", "-DA=1 2"]]);
    }

    #[test]
    fn reproducible_profile_appends_the_documented_prefix_map() {
        let argv: Vec<String> = ["{cc}", "-c", "a.c"].map(String::from).to_vec();
        let fx = Path::new("/w/fixture");
        assert_eq!(effective_args(&argv, Profile::Transparent, fx), ["-c", "a.c"]);
        assert_eq!(
            effective_args(&argv, Profile::Reproducible, fx),
            ["-c", "a.c", "-ffile-prefix-map=/w/fixture=/kache/cc-root"]
        );
        let separated: Vec<String> = ["{cc}", "-c", "--", "a.c"].map(String::from).to_vec();
        assert_eq!(
            effective_args(&separated, Profile::Reproducible, fx),
            ["-c", "-ffile-prefix-map=/w/fixture=/kache/cc-root", "--", "a.c"]
        );
    }

    #[test]
    fn settling_widens_for_truncated_looking_stamps() {
        let ms = 1_000_000;
        assert_eq!(settled_after_ns([5 * 1_000_000_000 + 3 * ms]), 5 * 1_000_000_000 + 14 * ms);
        assert_eq!(settled_after_ns([5 * 1_000_000_000 + 20 * ms]), 5 * 1_000_000_000 + 41 * ms);
        assert_eq!(settled_after_ns([5 * 1_000_000_000]), 7 * 1_000_000_000 + 11 * ms);
        assert_eq!(settled_after_ns([3 * ms, 5 * 1_000_000_000 + 3 * ms]), 5 * 1_000_000_000 + 14 * ms);
        assert_eq!(settled_after_ns([]), 0);
    }

    #[test]
    fn cache_disabled_runs_only_where_disabled_kache_equals_raw() {
        assert!(cache_disabled_applies(Some(Control::CacheDisabled), Profile::Transparent));
        assert!(!cache_disabled_applies(Some(Control::CacheDisabled), Profile::Reproducible));
        assert!(!cache_disabled_applies(Some(Control::StaleOutput), Profile::Transparent));
        assert!(!cache_disabled_applies(None, Profile::Transparent));
    }

    #[test]
    fn fixture_placeholders_expand_in_arguments() {
        let argv: Vec<String> = ["{cc}", "-I{fixture}/inc", "-c", "a.c"].map(String::from).to_vec();
        assert_eq!(
            effective_args(&argv, Profile::Transparent, Path::new("/w/fx")),
            ["-I/w/fx/inc", "-c", "a.c"]
        );
        assert_eq!(expand("{fixture}:{fixture}", Path::new("/r")), "/r:/r");
    }

    #[test]
    fn the_passthrough_reference_runs_only_in_the_reproducible_profile() {
        assert!(!Arm::for_profile(Profile::Transparent).contains(&Arm::RawPassthrough));
        let reproducible = Arm::for_profile(Profile::Reproducible);
        assert!(reproducible.contains(&Arm::RawPassthrough));
        assert_eq!(reproducible.last(), Some(&Arm::Kache));
    }

    #[test]
    fn ccache_settings_render_as_config_lines() {
        let mut settings = std::collections::BTreeMap::new();
        assert_eq!(ccache_config_text(&settings), "");
        settings.insert("sloppiness".to_string(), "pch_defines,time_macros".to_string());
        settings.insert("depend_mode".to_string(), "true".to_string());
        assert_eq!(ccache_config_text(&settings), "depend_mode = true\nsloppiness = pch_defines,time_macros\n");
    }

    #[test]
    fn store_faults_damage_every_blob_or_entry() {
        let root = tempfile::tempdir().unwrap();
        let store = root.path();
        std::fs::create_dir_all(store.join("blobs/ab")).unwrap();
        std::fs::create_dir_all(store.join("key1")).unwrap();
        let blob = store.join("blobs/ab/abcd");
        let meta = store.join("key1/meta.json");
        let reset = || {
            let _ = std::fs::remove_file(&blob);
            std::fs::write(&blob, b"0123456789").unwrap();
            std::fs::set_permissions(&blob, std::fs::Permissions::from_mode(0o444)).unwrap();
            std::fs::write(&meta, b"{}").unwrap();
        };
        reset();
        assert_eq!(damage_store(store, StoreFault::TruncateBlobs).unwrap(), 1);
        assert_eq!(std::fs::read(&blob).unwrap(), b"01234");
        reset();
        assert_eq!(damage_store(store, StoreFault::CorruptBlobs).unwrap(), 1);
        let corrupted = std::fs::read(&blob).unwrap();
        assert_eq!(corrupted.len(), 10);
        assert_ne!(corrupted, b"0123456789");
        reset();
        assert_eq!(damage_store(store, StoreFault::CorruptMeta).unwrap(), 1);
        assert_eq!(std::fs::read(&meta).unwrap(), b"{ not json");
        assert_eq!(damage_store(store, StoreFault::DeleteBlobs).unwrap(), 1);
        assert!(!blob.exists());
        reset();
        assert_eq!(damage_store(store, StoreFault::TruncateMeta).unwrap(), 1);
        assert_eq!(std::fs::read(&meta).unwrap(), b"{");
        reset();
        assert_eq!(damage_store(store, StoreFault::DeleteMeta).unwrap(), 1);
        assert!(!meta.exists() && blob.exists());
        let second = store.join("blobs/cd/cdef");
        std::fs::create_dir_all(second.parent().unwrap()).unwrap();
        reset();
        std::fs::write(&second, b"abcdefghij").unwrap();
        assert_eq!(damage_store(store, StoreFault::CorruptOneBlob).unwrap(), 1);
        assert_ne!(std::fs::read(&blob).unwrap(), b"0123456789");
        assert_eq!(std::fs::read(&second).unwrap(), b"abcdefghij");
        reset();
        assert_eq!(damage_store(store, StoreFault::DeleteOneBlob).unwrap(), 1);
        assert!(!blob.exists() && second.exists());
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(damage_store(empty.path(), StoreFault::DeleteBlobs).unwrap(), 0);
    }

    #[test]
    fn response_files_split_like_libiberty() {
        assert_eq!(
            split_response_file("'-DMSG=\"hello world\"' \"-Iinc dir\" a\\ b \"\" -c\n"),
            ["-DMSG=\"hello world\"", "-Iinc dir", "a b", "", "-c"]
        );
        assert!(split_response_file(" \n").is_empty());
    }

    #[test]
    fn captured_private_response_survives_deletion_and_expands_nested_cwd_tokens() {
        let root = tempfile::tempdir().unwrap();
        let captures = root.path().join("captures");
        std::fs::create_dir(&captures).unwrap();
        std::fs::create_dir(root.path().join("sub")).unwrap();
        std::fs::write(root.path().join("sub/nested.rsp"), "-DVALUE=2 'a b.c'").unwrap();
        let private = root.path().join("private.rsp");
        let body = b"-c @sub/nested.rsp -o a.o";
        std::fs::write(&private, body).unwrap();
        std::fs::copy(&private, captures.join("123.0")).unwrap();
        std::fs::remove_file(&private).unwrap();
        let arg = format!("@{}", private.display());
        let log = record(root.path().to_str().unwrap(), &[&arg]);
        let observed = classify_captured(&log, root.path(), &["a b.c".into()], Some(&captures), false);
        assert_eq!(observed.codegen, 1);
        assert_eq!(observed.codegen_argv[0], ["-c", "-DVALUE=2", "a b.c", "-o", "a.o"]);
        assert_eq!(observed.records[0].argv, std::slice::from_ref(&arg));
        assert_eq!(observed.records[0].response_bodies[&arg], body);
        assert_eq!(observed.records[0].cwd, root.path().to_str().unwrap());
        assert_eq!(observed.records[0].effective_argv, observed.codegen_argv[0]);
    }

    #[test]
    fn response_contents_determine_preprocess_and_probe_classification() {
        let root = tempfile::tempdir().unwrap();
        let log = record(root.path().to_str().unwrap(), &["@args.rsp"]);
        for (body, counts) in [("-E a.c", (0, 1, 0)), ("--version", (0, 0, 1)), ("", (0, 0, 1)), ("-O2", (0, 0, 1))] {
            std::fs::write(root.path().join("args.rsp"), body).unwrap();
            let e = classify(&log, root.path(), &["a.c".into()]);
            assert_eq!((e.codegen, e.preprocess, e.probe), counts, "{body}");
        }
        std::fs::remove_file(root.path().join("args.rsp")).unwrap();
        let e = classify(&log, root.path(), &["a.c".into()]);
        assert_eq!(e.probe, 1);
        assert_eq!(e.records[0].effective_argv, ["@args.rsp"]);
        assert!(e.records[0].response_bodies.is_empty());
    }

    #[test]
    fn response_file_snapshots_follow_nested_cwd_paths_and_stop_cycles() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/outer.rsp"), "@inner.rsp").unwrap();
        std::fs::write(dir.path().join("inner.rsp"), "-DV=1").unwrap();
        let args = vec!["@sub/outer.rsp".to_string()];
        let files = snapshot_response_files(&args, dir.path());
        assert_eq!(files["@inner.rsp"], ["-DV=1"]);
        std::fs::write(dir.path().join("inner.rsp"), "@sub/outer.rsp").unwrap();
        assert_eq!(snapshot_response_files(&args, dir.path()).len(), 2);
        assert!(snapshot_response_files(&["@missing".into()], dir.path()).is_empty());
        assert!(snapshot_response_files(&[], dir.path()).is_empty());
    }

    #[test]
    fn controls_round_trip_their_names() {
        for c in Control::ALL {
            assert_eq!(Control::parse(c.as_str()), Some(c));
        }
        assert_eq!(Control::parse("nope"), None);
    }

    #[test]
    fn clean_path_drops_cache_shim_directories() {
        let root = tempfile::tempdir().unwrap();
        let shims = root.path().join("shims");
        let plain = root.path().join("bin");
        let ccache = root.path().join("lib/ccache");
        for d in [&shims, &plain, &ccache] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(shims.join(".kache-shims"), "").unwrap();
        let joined = std::env::join_paths([&shims, &plain, &ccache]).unwrap();
        assert_eq!(clean_path(&joined), plain.as_os_str());
    }

    #[test]
    fn resolve_skips_cache_wrappers_named_like_compilers() {
        let root = tempfile::tempdir().unwrap();
        let wrapped = root.path().join("wrapped");
        let real = root.path().join("real");
        std::fs::create_dir_all(&wrapped).unwrap();
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(root.path().join("ccache"), "").unwrap();
        symlink(root.path().join("ccache"), wrapped.join("gcc")).unwrap();
        for name in ["gcc", "g++"] {
            std::fs::write(real.join(name), "").unwrap();
        }
        let path = std::env::join_paths([&wrapped, &real]).unwrap();
        let tc = resolve_toolchain("gcc", &path).unwrap();
        assert_eq!(tc.cc, real.join("gcc"));
        assert_eq!(tc.cxx, real.join("g++"));
        assert!(resolve_toolchain("clang", &path).is_err());
    }

    #[test]
    fn unstable_files_compare_by_kind_and_mode_but_not_bytes() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("h.gch"), "one build").unwrap();
        std::fs::write(root.path().join("u.o"), "object").unwrap();
        let unstable = ["h.gch".to_string()];
        let first = without_unstable_bytes(inventory(root.path()).unwrap(), &unstable);
        std::fs::write(root.path().join("h.gch"), "another build").unwrap();
        let second = without_unstable_bytes(inventory(root.path()).unwrap(), &unstable);
        assert_eq!(first, second);
        std::fs::write(root.path().join("u.o"), "other object").unwrap();
        let third = without_unstable_bytes(inventory(root.path()).unwrap(), &unstable);
        assert_ne!(second["u.o"], third["u.o"]);
        std::fs::remove_file(root.path().join("h.gch")).unwrap();
        let fourth = without_unstable_bytes(inventory(root.path()).unwrap(), &unstable);
        assert!(!fourth.contains_key("h.gch"));
    }

    #[test]
    fn inventory_records_kind_mode_and_content() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("d")).unwrap();
        std::fs::write(root.path().join("d/f"), "abc").unwrap();
        symlink("d/f", root.path().join("l")).unwrap();
        let inv = inventory(root.path()).unwrap();
        assert_eq!(inv.keys().collect::<Vec<_>>(), ["d", "d/f", "l"]);
        assert_eq!(inv["d"].kind, EntryKind::Dir);
        assert_eq!(inv["d/f"].digest, blake3::hash(b"abc").to_hex().to_string());
        assert_eq!(inv["d/f"].size, 3);
        assert_eq!(inv["l"].kind, EntryKind::Symlink);
        assert_eq!(inv["l"].digest, "d/f");
    }

    #[test]
    fn coverage_pairs_compare_without_their_own_stamp_only() {
        use super::super::gcov::tests::{VERSION, notes, object};
        use super::super::judge::differences;
        let observe = |gcno: Vec<u8>, o: Vec<u8>| {
            let root = tempfile::tempdir().unwrap();
            std::fs::write(root.path().join("u.gcno"), gcno).unwrap();
            std::fs::write(root.path().join("u.o"), o).unwrap();
            Observation { tree: inventory(root.path()).unwrap(), ..Default::default() }
        };
        let pair = |text: &[u8], stamp: [u8; 4]| observe(notes(VERSION, stamp), object(text, VERSION, stamp));
        let (one, two) = (*b"\x01\x02\x03\x04", *b"\x05\x06\x07\x08");
        let first = pair(b"code", one);
        let second = pair(b"code", two);
        assert_ne!(first.tree["u.o"].digest, second.tree["u.o"].digest, "the raw digests are kept");
        assert!(differences(&first, &second).is_empty(), "two raw runs differ only by their stamp");

        // Object bytes that happen to equal the stamp are ordinary data.
        let copy = pair(&[&b"code"[..], &one].concat(), one);
        let other = pair(&[&b"code"[..], &two].concat(), two);
        assert_eq!(differences(&copy, &other), ["u.o: content differs"]);

        let unrelated = pair(b"CODE", two);
        assert_eq!(differences(&first, &unrelated), ["u.o: content differs"]);

        let inconsistent = observe(notes(VERSION, one), object(b"code", VERSION, two));
        let found = differences(&first, &inconsistent);
        assert_eq!(found.len(), 1, "the notes file is the reference's own: {found:?}");
        assert!(found[0].starts_with("u.o: content differs (coverage stamp unresolved"), "{found:?}");

        let zero = pair(b"code", [0; 4]);
        assert!(differences(&first, &zero).is_empty());

        let truncated = observe(b"oncg*51B\x01".to_vec(), object(b"code", VERSION, one));
        assert_eq!(truncated.tree["u.o"].stamp_free, None);
        assert!(differences(&first, &truncated).iter().all(|d| d.contains("coverage stamp unresolved")));
    }

    #[test]
    fn shims_log_and_exec_the_real_compiler() {
        if std::env::var_os("KACHE_TEST_ORACLE_SHIMS_CHILD").is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "cc_oracle::exec::tests::shims_log_and_exec_the_real_compiler"])
                .env("KACHE_TEST_ORACLE_SHIMS_CHILD", "1")
                .status().unwrap();
            assert!(status.success());
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let tc = Toolchain {
            name: "cc".into(),
            family: None,
            cc_name: "cc".into(),
            cxx_name: "c++".into(),
            cc: PathBuf::from("/bin/echo"),
            cxx: PathBuf::from("/bin/echo"),
        };
        let dir = root.path().join("shims");
        write_shims(&dir, &tc, None).unwrap();
        let log = root.path().join("log");
        let out = Command::new(dir.join("cc"))
            .args(["-c", "a b.c"])
            .current_dir(root.path())
            .env("CC_ORACLE_LOG", &log)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "-c a b.c\n");
        let cwd = std::fs::canonicalize(root.path()).unwrap();
        let e = classify(&std::fs::read_to_string(&log).unwrap(), &cwd, &["a b.c".to_string()]);
        assert_eq!(e.codegen_argv, vec![vec!["-c", "a b.c"]]);

        let captures = root.path().join("captures");
        std::fs::create_dir(&captures).unwrap();
        let body = b"-c 'a b.c'\n-DVALUE=1\n";
        std::fs::write(root.path().join("args.rsp"), body).unwrap();
        std::fs::write(&log, "").unwrap();
        let out = Command::new(dir.join("cc"))
            .arg("@args.rsp")
            .current_dir(root.path())
            .env("CC_ORACLE_LOG", &log)
            .env("CC_ORACLE_RSP_DIR", &captures)
            .output().unwrap();
        assert!(out.status.success());
        std::fs::remove_file(root.path().join("args.rsp")).unwrap();
        let e = classify_captured(&std::fs::read_to_string(&log).unwrap(), &cwd, &["a b.c".into()], Some(&captures), false);
        assert_eq!(e.codegen_argv, vec![vec!["-c", "a b.c", "-DVALUE=1"]]);
        assert_eq!(e.records[0].response_bodies["@args.rsp"], body);

        write_shims(&dir, &tc, Some(Path::new("/usr/bin/false"))).unwrap();
        let status = Command::new(dir.join("c++")).env("CC_ORACLE_LOG", &log).status().unwrap();
        assert!(!status.success());
    }
}
