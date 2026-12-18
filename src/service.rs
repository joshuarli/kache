use crate::term::{self, human_println as println};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

const LABEL: &str = "com.joshuarli.kache";
const MACOS_BUNDLE_IDENTIFIER: &str = LABEL;
const PLIST_NAME: &str = "com.joshuarli.kache.plist";
const LEGACY_LABEL: &str = "ninja.kunobi.kache";
const OLDER_LABEL: &str = "com.zondax.kache";
const UNIT_NAME: &str = "kache.service";

// ── Path helpers ─────────────────────────────────────────────────

fn plist_path() -> PathBuf {
    kache_fs::home_dir()
        .unwrap_or_default()
        .join("Library/LaunchAgents")
        .join(PLIST_NAME)
}

fn launchd_services() -> [(&'static str, PathBuf); 3] {
    let dir = kache_fs::home_dir().unwrap_or_default().join("Library/LaunchAgents");
    [LABEL, LEGACY_LABEL, OLDER_LABEL].map(|label| (label, dir.join(format!("{label}.plist"))))
}

/// The launchd domain that runs this user's agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchdDomain {
    /// Exists only while the user is logged in at the GUI.
    Gui(u32),
    /// Exists without a GUI login, as for SSH sessions.
    User(u32),
}

impl LaunchdDomain {
    fn current() -> Self {
        Self::choose(crate::platform::current_uid(), |gui| {
            launchctl_succeeds(&["print", &gui.to_string()])
        })
    }

    fn choose(uid: u32, exists: impl FnOnce(Self) -> bool) -> Self {
        let gui = Self::Gui(uid);
        if exists(gui) { gui } else { Self::User(uid) }
    }

    /// A job loaded into the user domain stays there after a GUI login creates the GUI domain.
    fn with_user_domain(self) -> Vec<Self> {
        let user = match self {
            Self::Gui(uid) | Self::User(uid) => Self::User(uid),
        };
        if self == user { vec![self] } else { vec![self, user] }
    }
}

impl std::fmt::Display for LaunchdDomain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Gui(uid) => write!(f, "gui/{uid}"),
            Self::User(uid) => write!(f, "user/{uid}"),
        }
    }
}

fn launchd_target(domain: LaunchdDomain, label: &str) -> String {
    format!("{domain}/{label}")
}

fn select_launchd_service(
    services: [(&'static str, PathBuf); 3],
    mut registered: impl FnMut(&str) -> bool,
) -> Option<(&'static str, PathBuf)> {
    services.into_iter().find(|(label, path)| path.is_file() || registered(label))
}

fn installed_launchd_service(domain: LaunchdDomain) -> Option<(&'static str, PathBuf)> {
    select_launchd_service(launchd_services(), |label| launchd_service_registered(domain, label))
}

fn unit_path() -> PathBuf {
    kache_fs::home_dir()
        .unwrap_or_default()
        .join(".config/systemd/user")
        .join(UNIT_NAME)
}

/// Returns the service file path for the current platform, or None on unsupported OS.
pub(crate) fn service_file_path() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some(launchd_services().into_iter().find(|(_, path)| path.is_file()).map_or_else(plist_path, |(_, path)| path))
    } else if cfg!(target_os = "linux") {
        Some(unit_path())
    } else {
        None
    }
}

pub(crate) fn installed_service_file_path() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        installed_launchd_service(LaunchdDomain::current()).map(|(_, path)| path)
    } else {
        service_file_path().filter(|path| path.is_file())
    }
}

pub(crate) fn service_installed() -> bool {
    installed_service_file_path().is_some()
}

fn log_dir() -> PathBuf {
    kache_fs::home_dir()
        .unwrap_or_default()
        .join("Library/Logs/kache")
}

fn stop_launchd_service(domain: LaunchdDomain, label: &str, plist: &std::path::Path) {
    let mut stopped = false;
    for domain in domain.with_user_domain() {
        stopped |= launchctl_succeeds(&["bootout", &launchd_target(domain, label)]);
    }
    if !stopped {
        let _ = std::process::Command::new("launchctl")
            .args(["unload", &plist.display().to_string()])
            .output();
    }
}

fn launchd_service_registered(domain: LaunchdDomain, label: &str) -> bool {
    launchctl_succeeds(&["print", &launchd_target(domain, label)])
}

fn launchctl_succeeds(args: &[&str]) -> bool {
    std::process::Command::new("launchctl")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn canonical_or_original(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// What is wrong with the binary a service file runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ServiceExeProblem {
    Missing {
        recorded: PathBuf,
    },
    NotExecutable {
        recorded: PathBuf,
    },
    OtherBinary {
        recorded: PathBuf,
        current: PathBuf,
    },
    /// The running kache cannot be read, so the two cannot be compared.
    Unverifiable {
        recorded: PathBuf,
        current: PathBuf,
    },
}

impl ServiceExeProblem {
    pub(crate) fn detail(&self) -> String {
        match self {
            Self::Missing { recorded } => {
                format!(
                    "the service runs {}, which no longer exists",
                    recorded.display()
                )
            }
            Self::NotExecutable { recorded } => {
                format!(
                    "the service runs {}, which is not executable",
                    recorded.display()
                )
            }
            Self::OtherBinary { recorded, current } => format!(
                "the service runs {}, a different file from this kache ({})",
                recorded.display(),
                current.display()
            ),
            Self::Unverifiable { recorded, current } => format!(
                "the service runs {}, which cannot be compared with this kache ({}): its file cannot be read",
                recorded.display(),
                current.display()
            ),
        }
    }
}

/// By file identity, so a link, hardlink or bind mount of the same file matches.
fn recorded_exe_problem(
    recorded: &Path,
    current: &Path,
    current_id: Option<kache_shims::InodeId>,
    frontend_id: Option<kache_shims::InodeId>,
    fs: &dyn kache_shims::Fs,
) -> Option<ServiceExeProblem> {
    let recorded_id = fs.identity(recorded);
    if recorded_id.is_none() {
        return Some(ServiceExeProblem::Missing {
            recorded: recorded.to_path_buf(),
        });
    }
    if !fs.is_executable_file(recorded) {
        return Some(ServiceExeProblem::NotExecutable {
            recorded: recorded.to_path_buf(),
        });
    }
    let (recorded, current) = (recorded.to_path_buf(), current.to_path_buf());
    match current_id {
        None => Some(ServiceExeProblem::Unverifiable { recorded, current }),
        Some(id) if recorded_id != Some(id) && recorded_id != frontend_id => {
            Some(ServiceExeProblem::OtherBinary { recorded, current })
        }
        Some(_) => None,
    }
}

pub(crate) fn service_exe_problem(path: &Path) -> Option<ServiceExeProblem> {
    let recorded = parse_exe_from_service_file(path)?;
    let current = std::env::current_exe().unwrap_or_default();
    let current_id = kache_shims::running_identity();
    // A pre-v2 service may still enter through the paired frontend. Selection
    // verifies this installation before accepting that path as an alias.
    let fs = kache_shims::RealFs;
    let frontend_id = crate::platform::frontend_selection()
        .ok()
        .filter(|_| {
            kache_shims::engine_for(&recorded)
                .ok()
                .and_then(|engine| kache_shims::Fs::identity(&fs, &engine))
                == current_id
        })
        .and_then(|selection| kache_shims::Fs::identity(&fs, &selection.path));
    recorded_exe_problem(&recorded, &current, current_id, frontend_id, &fs)
}

/// Why `kache init` rewrites an installed service file that runs the right binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutdatedServiceFile {
    LegacyLabel(&'static str),
    /// Written by a kache whose launchd settings differ, such as one that
    /// launchd cannot load without a GUI login.
    Settings,
}

impl OutdatedServiceFile {
    pub(crate) fn detail(self) -> String {
        match self {
            Self::LegacyLabel(label) => format!("the service uses the legacy label {label}"),
            Self::Settings => "the service's launchd settings differ from this kache's".into(),
        }
    }
}

pub(crate) fn service_file_outdated(path: &Path) -> Option<OutdatedServiceFile> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    launchd_plist_outdated(launchd_services(), path, &log_dir())
}

fn launchd_plist_outdated(
    services: [(&'static str, PathBuf); 3],
    path: &Path,
    log_dir: &Path,
) -> Option<OutdatedServiceFile> {
    let (label, _) = services.into_iter().find(|(_, plist)| plist == path)?;
    if label != LABEL {
        return Some(OutdatedServiceFile::LegacyLabel(label));
    }
    let installed = std::fs::read_to_string(path).ok()?;
    let current = launchd_plist_content(
        &parse_exe_from_plist(&installed)?,
        &log_dir.join("out.log"),
        &log_dir.join("err.log"),
    );
    (installed != current).then_some(OutdatedServiceFile::Settings)
}

// ── Install ──────────────────────────────────────────────────────

/// Whether [`install`] can register a login service on this machine.
///
/// Linux needs a reachable systemd user manager. Containers and most CI
/// runners have none, and every `systemctl --user` call there fails with
/// "Failed to connect to bus" (#1080).
pub(crate) fn login_service_available() -> bool {
    if !cfg!(target_os = "linux") {
        return true;
    }
    systemd_user_manager_reachable()
}

fn systemd_user_manager_reachable() -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub(crate) fn install() -> Result<()> {
    let selection = crate::platform::frontend_selection().context("locating the kache binary")?;
    for line in selection_lines(&selection) {
        if line.starts_with("warning:") {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    }
    let exe = kache_shims::engine_beside(&selection.path).context("locating the daemon engine")?;

    if cfg!(target_os = "macos") {
        install_launchd(&exe)
    } else if cfg!(target_os = "linux") {
        install_systemd(&exe)
    } else {
        anyhow::bail!("unsupported platform");
    }
}

/// What `kache daemon install` says about the path it records.
fn selection_lines(selection: &kache_shims::Selection) -> Vec<String> {
    let mut lines = vec![format!(
        "Recording {} ({}, {}).",
        selection.path.display(),
        selection.kind,
        selection.stability
    )];
    match selection.stability {
        kache_shims::Stability::Versioned => lines.push(format!(
            "note: {}. Rerun `kache daemon install` after upgrading kache.",
            selection.reason
        )),
        kache_shims::Stability::Unverified => lines.push(format!(
            "warning: {}. The service may run as a user who cannot reach this path.",
            selection.reason
        )),
        kache_shims::Stability::InstallerManaged | kache_shims::Stability::UserManaged => {}
    }
    lines
}

/// Render the launchd plist that runs `exe daemon run` with the given log paths.
/// Pure (no I/O) so the generated XML is unit-testable without touching launchd.
///
/// Without `LimitLoadToSessionType`, launchd loads an agent only into the Aqua
/// session of a GUI login, and `launchctl bootstrap user/<uid>` refuses it with
/// "5: Input/output error". `Background` is the session of the user domain.
fn launchd_plist_content(
    exe: &std::path::Path,
    stdout_log: &std::path::Path,
    stderr_log: &std::path::Path,
) -> String {
    let exe_str = exe.display();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe_str}</string>
        <string>daemon</string>
        <string>run</string>
    </array>
    <key>AssociatedBundleIdentifiers</key>
    <array>
        <string>{MACOS_BUNDLE_IDENTIFIER}</string>
    </array>
    <key>LimitLoadToSessionType</key>
    <array>
        <string>Aqua</string>
        <string>Background</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>StandardOutPath</key>
    <string>{stdout}</string>
    <key>StandardErrorPath</key>
    <string>{stderr}</string>
    <key>EnvironmentVariables</key>
    <dict>
        <key>KACHE_LOG</key>
        <string>kache=info</string>
    </dict>
    <key>ThrottleInterval</key>
    <integer>5</integer>
</dict>
</plist>
"#,
        stdout = stdout_log.display(),
        stderr = stderr_log.display(),
    )
}

fn install_launchd(exe: &std::path::Path) -> Result<()> {
    let plist = plist_path();
    let domain = LaunchdDomain::current();
    for (label, path) in launchd_services() {
        stop_launchd_service(domain, label, &path);
        if label != LABEL && path.exists() {
            std::fs::remove_file(&path).context("removing legacy plist")?;
        }
    }

    // Ensure directories exist
    if let Some(parent) = plist.parent() {
        std::fs::create_dir_all(parent).context("creating LaunchAgents directory")?;
    }
    let log_dir = log_dir();
    std::fs::create_dir_all(&log_dir).context("creating log directory")?;

    let stdout_log = log_dir.join("out.log");
    let stderr_log = log_dir.join("err.log");

    let content = launchd_plist_content(exe, &stdout_log, &stderr_log);

    std::fs::write(&plist, &content).context("writing plist")?;

    // Load the service — try modern API first, fall back to legacy
    let bootstrap = std::process::Command::new("launchctl")
        .args([
            "bootstrap",
            &domain.to_string(),
            &plist.display().to_string(),
        ])
        .output();

    match bootstrap {
        Ok(out) if out.status.success() => {}
        bootstrap_result => {
            // Fallback to legacy load
            let load = std::process::Command::new("launchctl")
                .args(["load", "-w", &plist.display().to_string()])
                .output()
                .context("running launchctl load")?;
            if !load.status.success() {
                let bootstrap_stderr = bootstrap_result
                    .as_ref()
                    .ok()
                    .map(|out| String::from_utf8_lossy(&out.stderr).trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "launchctl bootstrap failed".to_string());
                let stderr = String::from_utf8_lossy(&load.stderr);
                anyhow::bail!(
                    "launchctl bootstrap {domain} failed: {bootstrap_stderr}; launchctl load failed: {stderr}"
                );
            }
        }
    }

    if !launchd_service_registered(domain, LABEL) {
        anyhow::bail!(
            "launchctl did not register {LABEL}; try running `launchctl bootstrap {domain} {}`",
            plist.display()
        );
    }

    println!("Service installed and started.");
    println!("  plist:  {}", plist.display());
    println!("  logs:   {}", log_dir.display());
    println!("  domain: {domain}");
    match domain {
        LaunchdDomain::Gui(_) => {
            println!("\nThe daemon will now start automatically on login and restart on crash.")
        }
        LaunchdDomain::User(_) => println!(
            "\nNo one is logged in at the GUI, so launchd runs the daemon in {domain} and restarts it on crash. Whenever launchd has not loaded it, kache loads it the next time it starts the daemon."
        ),
    }
    println!("Use `kache daemon` to verify, `kache daemon log` to stream logs.");
    Ok(())
}

/// Render the systemd user unit that runs `exe daemon run`. Pure (no I/O) so the
/// generated unit text is unit-testable without touching systemctl.
fn systemd_unit_content(exe: &std::path::Path) -> String {
    format!(
        r#"[Unit]
Description=kache build cache daemon
After=default.target

[Service]
Type=simple
ExecStart={exe} daemon run
Restart=on-failure
RestartSec=5s
Environment=KACHE_LOG=kache=info

[Install]
WantedBy=default.target
"#,
        exe = exe.display(),
    )
}

fn install_systemd(exe: &std::path::Path) -> Result<()> {
    // Check before writing the unit, so a failed install leaves no file behind.
    anyhow::ensure!(
        systemd_user_manager_reachable(),
        "no systemd user session is available (systemctl --user cannot connect); \
         start the daemon with `kache daemon start` instead"
    );
    let unit = unit_path();

    // If already installed, stop old service first
    if unit.exists() {
        println!("Existing service found — upgrading in place...");
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "stop", UNIT_NAME])
            .output();
    }

    // Ensure directory exists
    if let Some(parent) = unit.parent() {
        std::fs::create_dir_all(parent).context("creating systemd user directory")?;
    }

    let content = systemd_unit_content(exe);

    let created = !unit.exists();
    std::fs::write(&unit, &content).context("writing systemd unit")?;

    let registered = run_systemctl_user(&["daemon-reload"])
        .and_then(|()| run_systemctl_user(&["enable", "--now", UNIT_NAME]));
    if let Err(error) = registered {
        // Do not leave a unit behind that systemd never accepted.
        if created {
            let _ = std::fs::remove_file(&unit);
        }
        return Err(error);
    }

    // Best-effort: enable linger so user services survive logout
    let user = std::env::var("USER").unwrap_or_default();
    if !user.is_empty() {
        let _ = std::process::Command::new("loginctl")
            .args(["enable-linger", &user])
            .output();
    }

    println!("Service installed and started.");
    println!("  unit: {}", unit.display());
    println!("  logs: journalctl --user -u {UNIT_NAME}");
    println!("\nThe daemon will now start automatically on login and restart on crash.");
    println!("Use `kache daemon` to verify, `kache daemon log` to stream logs.");
    Ok(())
}

fn run_systemctl_user(args: &[&str]) -> Result<()> {
    let command = args.join(" ");
    let output = std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .with_context(|| format!("running systemctl --user {command}"))?;
    anyhow::ensure!(
        output.status.success(),
        "systemctl --user {command} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

/// Whether the installed login service owns this configured runtime instance.
/// Login services load user/host configuration, not a build's KACHE_* overrides.
pub(crate) fn manages_instance(config: &crate::config::Config) -> Result<bool> {
    if !service_installed() {
        return Ok(false);
    }
    configured_instance_matches(
        &config.socket_path(),
        crate::config::default_cache_dir(),
        crate::config::host_config_path()
            .into_iter()
            .chain(std::iter::once(crate::config::config_file_path())),
    )
}

/// Where a daemon started for this instance writes the error that stops it
/// from starting. The log file is opened only
/// once the daemon is up, so it never holds that error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartupLog {
    File(PathBuf),
    /// The systemd journal of the user unit.
    Journal,
}

impl StartupLog {
    /// The log for people to read: a file under home starts with `~`.
    fn human(&self) -> String {
        match self {
            Self::File(path) => term::home_path(path),
            Self::Journal => self.to_string(),
        }
    }
}

impl std::fmt::Display for StartupLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(path) => write!(f, "{}", path.display()),
            Self::Journal => write!(f, "journalctl --user -u {UNIT_NAME}"),
        }
    }
}

pub(crate) fn startup_log(config: &crate::config::Config) -> StartupLog {
    startup_log_for(
        manages_instance(config).unwrap_or(false),
        config.socket_path().with_extension("log"),
    )
}

/// The installed service starts a daemon it manages, with its own stderr;
/// anything else starts it through `daemon start` or auto-start, which send
/// stderr to `runtime_log`.
fn startup_log_for(managed: bool, runtime_log: PathBuf) -> StartupLog {
    if !managed {
        return StartupLog::File(runtime_log);
    }
    if cfg!(target_os = "macos") {
        StartupLog::File(log_dir().join("err.log"))
    } else {
        StartupLog::Journal
    }
}

fn configured_instance_matches(
    requested_socket: &Path,
    mut store: PathBuf,
    config_paths: impl IntoIterator<Item = PathBuf>,
) -> Result<bool> {
    let mut runtime = None;
    for path in config_paths {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("reading login service configuration"),
        };
        let file: crate::config::FileConfig =
            deser_toml::from_str(&text).context("parsing login service configuration")?;
        if let Some(cache) = file.cache {
            if let Some(path) = cache.local_store {
                store = crate::config::shellexpand(&path);
            }
            if let Some(path) = cache.runtime_dir {
                runtime = Some(crate::config::shellexpand(&path));
            }
        }
    }
    let explicit = runtime.is_some();
    let runtime = runtime.unwrap_or_else(|| store.clone());
    let socket = kache_config::resolve_runtime(&store, runtime, explicit, None)?.join("daemon.sock");
    Ok(canonical_or_original(requested_socket) == canonical_or_original(&socket))
}

// ── Kickstart ────────────────────────────────────────────────────

/// What asking the installed service manager to start the daemon did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ServiceStart {
    Started,
    NotInstalled,
    /// launchd cannot run the installed job in this login session; the
    /// caller starts the daemon itself.
    #[cfg(any(test, target_os = "macos"))]
    Unavailable(String),
}

/// Start the installed service after the coordinator has drained its old owner.
/// Never terminate a process the manager may have started in the meantime.
pub(crate) fn kickstart(deadline: std::time::Instant) -> Result<ServiceStart> {
    #[cfg(target_os = "macos")]
    {
        let domain = LaunchdDomain::current();
        let Some((label, plist)) = installed_launchd_service(domain) else {
            return Ok(ServiceStart::NotInstalled);
        };
        let target = launchd_target(domain, label);
        start_launchd_job(
            domain,
            label,
            || {
                command_output_until(
                    std::process::Command::new("launchctl").args(["kickstart", &target]),
                    deadline,
                )
                .context("running launchctl kickstart")
            },
            || {
                command_output_until(
                    std::process::Command::new("launchctl")
                        .arg("bootstrap")
                        .arg(domain.to_string())
                        .arg(&plist),
                    deadline,
                )
                .context("running launchctl bootstrap")
            },
        )
    }
    #[cfg(target_os = "linux")]
    {
        let unit = unit_path();
        if !unit.exists() {
            return Ok(ServiceStart::NotInstalled);
        }
        let out = command_output_until(
            std::process::Command::new("systemctl").args(["--user", "start", UNIT_NAME]),
            deadline,
        )
        .context("running systemctl --user start")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            anyhow::bail!("systemctl --user start {UNIT_NAME} failed: {stderr}");
        }
        Ok(ServiceStart::Started)
    }
}

/// `launchctl kickstart` exits with this when launchd has no job by that
/// label: "Could not find service".
#[cfg(any(target_os = "macos", all(test, unix)))]
const LAUNCHCTL_NO_SUCH_SERVICE: i32 = 113;

/// `launchctl` exits with this when the domain does not exist, such as
/// `gui/<uid>` while no one is logged in at the GUI: "Domain does not support
/// specified action".
#[cfg(any(target_os = "macos", all(test, unix)))]
const LAUNCHCTL_DOMAIN_UNSUPPORTED: i32 = 125;

/// Start the installed launchd job, loading it first when launchd does not
/// have it.
///
/// A plist in `~/Library/LaunchAgents` is loaded at login, but a job booted
/// out since then (`launchctl bootout`, an interrupted reinstall) stays
/// unknown to launchd until the next login, and `kickstart` refuses it.
/// Bootstrapping the plist loads it, and `RunAtLoad` starts it.
///
/// Without a GUI login, a refusal leaves the start to the caller, so builds
/// keep their daemon.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn start_launchd_job(
    domain: LaunchdDomain,
    label: &str,
    kickstart: impl FnOnce() -> Result<std::process::Output>,
    bootstrap: impl FnOnce() -> Result<std::process::Output>,
) -> Result<ServiceStart> {
    let target = launchd_target(domain, label);
    let refused = |output: &std::process::Output, failure: String| {
        let error = launchctl_error(output);
        anyhow::ensure!(
            matches!(domain, LaunchdDomain::User(_))
                || output.status.code() == Some(LAUNCHCTL_DOMAIN_UNSUPPORTED),
            "{failure}: {error}"
        );
        Ok(ServiceStart::Unavailable(format!(
            "launchd cannot run {label} in {domain}: {error}"
        )))
    };
    let started = kickstart()?;
    if started.status.success() {
        return Ok(ServiceStart::Started);
    }
    if started.status.code() != Some(LAUNCHCTL_NO_SUCH_SERVICE) {
        return refused(&started, format!("launchctl kickstart {target} failed"));
    }
    let loaded = bootstrap()?;
    if loaded.status.success() {
        return Ok(ServiceStart::Started);
    }
    refused(
        &loaded,
        format!("{target} is installed but not loaded, and launchctl bootstrap failed"),
    )
}

/// The first line of launchctl's error; the rest suggests running it as root.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn launchctl_error(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr.trim().lines().next().unwrap_or_default().to_string()
}

fn command_output_until(
    command: &mut std::process::Command,
    deadline: std::time::Instant,
) -> Result<std::process::Output> {
    use std::io::{Read, Seek};
    anyhow::ensure!(
        std::time::Instant::now() < deadline,
        "service command deadline expired"
    );
    let mut stderr = tempfile::tempfile()?;
    let process = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let mut child = kache_daemon::Candidate::new(process);
    let status = kache_daemon::readiness::wait_until(deadline, |_| child.try_wait())?
        .context("service manager command timed out; startup remains unverified")?;
    stderr.rewind()?;
    let mut diagnostic = Vec::new();
    stderr.take(16_384).read_to_end(&mut diagnostic)?;
    Ok(std::process::Output {
        status,
        stdout: Vec::new(),
        stderr: diagnostic,
    })
}

// ── Uninstall ────────────────────────────────────────────────────

pub(crate) fn uninstall() -> Result<()> {
    if cfg!(target_os = "macos") {
        uninstall_launchd()
    } else if cfg!(target_os = "linux") {
        uninstall_systemd()
    } else {
        anyhow::bail!("unsupported platform");
    }
}

fn uninstall_launchd() -> Result<()> {
    let domain = LaunchdDomain::current();
    let mut found = false;
    for (label, path) in launchd_services() {
        found |= path.exists() || launchd_service_registered(domain, label);
        stop_launchd_service(domain, label, &path);
        if path.exists() {
            std::fs::remove_file(&path).context("removing plist")?;
            println!("  removed: {}", path.display());
        }
    }
    if found {
        println!("Service stopped and removed.");
    } else {
        println!("Service is not installed (no plist found).");
    }
    Ok(())
}

fn uninstall_systemd() -> Result<()> {
    let unit = unit_path();

    if !unit.exists() {
        println!("Service is not installed (no unit file found).");
        return Ok(());
    }

    let _ = std::process::Command::new("systemctl")
        .args(["--user", "disable", "--now", UNIT_NAME])
        .output();

    std::fs::remove_file(&unit).context("removing unit file")?;

    let _ = std::process::Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .output();

    println!("Service stopped and removed.");
    println!("  removed: {}", unit.display());
    Ok(())
}

// ── Status ───────────────────────────────────────────────────────

pub(crate) fn status(json: bool) -> Result<()> {
    let config = crate::config::Config::load().ok();
    let service_path = service_file_path();
    let installed_service_path = if cfg!(target_os = "macos") {
        installed_launchd_service(LaunchdDomain::current()).map(|(_, path)| path)
    } else {
        service_path.as_ref().filter(|path| path.exists()).cloned()
    };
    let legacy_service_installed = cfg!(target_os = "macos")
        && installed_service_path.as_ref().is_some_and(|path| path != &plist_path());

    // Daemon running? (check IPC socket / named pipe)
    let running = if let Some(ref cfg) = config {
        crate::transport::is_reachable(&cfg.socket_path())
    } else {
        false
    };

    let daemon_stats = if running {
        config
            .as_ref()
            .and_then(|cfg| crate::daemon::send_stats_request_without_restart(cfg, false).ok())
    } else {
        None
    };
    let exe_problem = installed_service_path
        .as_deref()
        .and_then(service_exe_problem);

    if json {
        #[derive(deser::Serialize)]
        struct Body {
            version: &'static str,
            epoch: u64,
            daemon_running: bool,
            service_installed: bool,
            service_path: Option<String>,
            socket: Option<String>,
            daemon_version: Option<String>,
            daemon_epoch: Option<u64>,
            daemon_config_path: Option<String>,
            startup_log: Option<String>,
            service_executable_mismatch: bool,
        }
        return crate::machine::emit(
            "daemon-status",
            Body {
                version: crate::VERSION,
                epoch: crate::daemon::build_epoch(),
                daemon_running: running,
                service_installed: installed_service_path.is_some(),
                service_path: installed_service_path
                    .as_ref()
                    .map(|path| path.display().to_string()),
                socket: config
                    .as_ref()
                    .map(|cfg| cfg.socket_path().display().to_string()),
                daemon_version: daemon_stats.as_ref().map(|stats| stats.version.clone()),
                daemon_epoch: daemon_stats.as_ref().map(|stats| stats.build_epoch),
                daemon_config_path: daemon_stats
                    .as_ref()
                    .and_then(|stats| stats.effective_config.as_ref())
                    .map(|config| config.config_path.clone()),
                startup_log: config.as_ref().map(|cfg| startup_log(cfg).to_string()),
                service_executable_mismatch: exe_problem.is_some(),
            },
            if running {
                Vec::new()
            } else {
                vec![crate::machine::NextAction {
                    argv: vec!["kache".into(), "daemon".into(), "start".into()],
                    why: "daemon is not running".into(),
                }]
            },
        );
    }

    let mut status_rows = vec![("CLI", format!("v{}", crate::VERSION), String::new())];
    status_rows.push(daemon_row(
        running,
        daemon_stats.as_ref().map(|stats| stats.version.as_str()),
        crate::VERSION,
    ));
    status_rows.extend(format_service_line(
        installed_service_path.as_deref(),
        legacy_service_installed,
        service_path.is_some(),
    ));

    let mut runtime_rows = Vec::new();
    if let Some(ref cfg) = config {
        // Spelled out in full, never with `~`: kache-action finds
        // `<KACHE_RUNTIME_DIR>/daemon.sock` in this output to tell whether the
        // release honors the runtime directory, and GitHub runners keep that
        // directory under $HOME.
        runtime_rows.push((
            "Socket",
            cfg.socket_path().display().to_string(),
            String::new(),
        ));
    }
    let diag = crate::diagnostic_log_path();
    if diag.exists() {
        runtime_rows.push(("Logs", term::home_path(&diag), String::new()));
    } else if cfg!(target_os = "macos") {
        runtime_rows.push((
            "Logs",
            term::home_path(&log_dir().join("err.log")),
            String::new(),
        ));
    } else if cfg!(target_os = "linux") {
        runtime_rows.push((
            "Logs",
            format!("journalctl --user -u {UNIT_NAME}"),
            String::new(),
        ));
    }
    if let Some(ref cfg) = config {
        runtime_rows.push((
            "Startup",
            startup_log(cfg).human(),
            "why a daemon failed to start".into(),
        ));
    }
    // The config file the DAEMON loaded, not
    // necessarily the one this invocation resolves, which is what
    // `kache stats` warns about when the two disagree on rendered values.
    runtime_rows.extend(format_config_status(
        daemon_stats
            .as_ref()
            .and_then(|stats| stats.effective_config.as_ref())
            .map(|effective| effective.config_path.as_str()),
    ));

    println!("{}\n", term::heading("kache · daemon"));
    for line in term::named_sections(&[("Status", status_rows), ("Runtime", runtime_rows)]) {
        println!("{line}");
    }

    if let Some(problem) = exe_problem {
        eprintln!(
            "warning: {}; run `kache daemon install` to update",
            problem.detail()
        );
    }

    println!();
    Ok(())
}

fn format_config_status(config_path: Option<&str>) -> Option<term::Row<'static>> {
    config_path.map(|path| {
        (
            "Config",
            term::home_path(Path::new(path)),
            "loaded by the daemon".to_string(),
        )
    })
}

/// The "Service" row(s) for `status`: installed (with an optional
/// legacy-label migration note), not-installed (with a setup hint), or
/// unsupported-platform. Pure so the branches are testable without an installed
/// service file.
fn format_service_line(
    installed_path: Option<&Path>,
    legacy: bool,
    supported: bool,
) -> Vec<term::Row<'static>> {
    if let Some(path) = installed_path {
        let mut rows = vec![(
            "Service",
            term::paint("installed", term::Style::Success),
            term::home_path(path),
        )];
        if legacy {
            rows.push((
                "",
                term::paint("legacy label", term::Style::Warning),
                format!("run `kache daemon install` to migrate to {LABEL}"),
            ));
        }
        rows
    } else if supported {
        vec![(
            "Service",
            term::paint("not installed", term::Style::Warning),
            "run `kache daemon install` to set up".into(),
        )]
    } else {
        vec![(
            "Service",
            term::paint("unsupported platform", term::Style::Muted),
            String::new(),
        )]
    }
}

/// The "Daemon" row for `status`: whether it runs and its release next to
/// the CLI's, without inferring an upgrade from file timestamps.
fn daemon_row(
    running: bool,
    daemon_version: Option<&str>,
    cli_version: &str,
) -> term::Row<'static> {
    if !running {
        return (
            "Daemon",
            term::paint("not running", term::Style::Error),
            "start it with `kache daemon start`".into(),
        );
    }
    let Some(daemon_version) = daemon_version else {
        return (
            "Daemon",
            term::paint("running", term::Style::Success),
            String::new(),
        );
    };
    let (style, note) = match crate::daemon::compare_daemon_version(cli_version, daemon_version) {
        Some(std::cmp::Ordering::Equal) => (term::Style::Success, format!("v{daemon_version}")),
        Some(std::cmp::Ordering::Greater) => (
            term::Style::Warning,
            format!("v{daemon_version}; upgrade to v{cli_version} available"),
        ),
        Some(std::cmp::Ordering::Less) => (
            term::Style::Success,
            format!("v{daemon_version}; newer than the CLI, kept"),
        ),
        None => (
            term::Style::Warning,
            "version unknown; automatic upgrade disabled".into(),
        ),
    };
    ("Daemon", term::paint("running", style), note)
}

/// Extract the executable path from a service file.
pub(crate) fn parse_exe_from_service_file(path: &std::path::Path) -> Option<PathBuf> {
    let content = std::fs::read_to_string(path).ok()?;

    if cfg!(target_os = "macos") {
        parse_exe_from_plist(&content)
    } else {
        // ExecStart=<exe> daemon
        for line in content.lines() {
            if let Some(rest) = line.strip_prefix("ExecStart=") {
                let exe = rest.split_whitespace().next()?;
                return Some(PathBuf::from(exe));
            }
        }
        None
    }
}

fn parse_exe_from_plist(content: &str) -> Option<PathBuf> {
    // Find first <string> inside <array> after ProgramArguments
    let after_prog = content.split("ProgramArguments").nth(1)?;
    let start = after_prog.find("<string>")? + "<string>".len();
    let end = after_prog[start..].find("</string>")? + start;
    Some(PathBuf::from(after_prog[start..end].trim()))
}

// ── Log ──────────────────────────────────────────────────────────

pub(crate) fn log() -> Result<()> {
    if cfg!(target_os = "macos") {
        let diag_log = crate::diagnostic_log_path();
        let err_log = log_dir().join("err.log");

        // Prefer the diagnostic log (debug-level, both daemon + client).
        // Fall back to the launchd err.log if diagnostic log doesn't exist yet.
        let log_file = if diag_log.exists() {
            diag_log
        } else if err_log.exists() {
            err_log
        } else {
            anyhow::bail!(
                "no log files found in {}\nIs the service installed? Run `kache daemon install`",
                log_dir().display()
            );
        };

        eprintln!("Streaming {}", log_file.display());
        let status = std::process::Command::new("tail")
            .args(["-f", &log_file.display().to_string()])
            .status()
            .context("running tail -f")?;
        std::process::exit(status.code().unwrap_or(1));
    } else if cfg!(target_os = "linux") {
        let status = std::process::Command::new("journalctl")
            .args(["--user", "-u", UNIT_NAME, "-f"])
            .status()
            .context("running journalctl")?;
        std::process::exit(status.code().unwrap_or(1));
    } else {
        anyhow::bail!("unsupported platform");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_service_file(path: &Path, exe: &Path) {
        if cfg!(target_os = "macos") {
            let content = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>ProgramArguments</key>
    <array>
        <string>{}</string>
        <string>daemon</string>
        <string>run</string>
    </array>
</dict>
</plist>"#,
                exe.display()
            );
            fs::write(path, content).unwrap();
        } else if cfg!(target_os = "linux") {
            fs::write(path, format!("ExecStart={} daemon run\n", exe.display())).unwrap();
        }
    }

    #[test]
    fn a_startup_failure_is_looked_for_where_the_starter_sent_stderr() {
        let runtime_log = PathBuf::from("/run/kache/daemon.log");
        assert_eq!(
            startup_log_for(false, runtime_log.clone()),
            StartupLog::File(runtime_log.clone())
        );
        let managed = startup_log_for(true, runtime_log.clone());
        if cfg!(target_os = "macos") {
            assert_eq!(managed, StartupLog::File(log_dir().join("err.log")));
        } else {
            assert_eq!(managed, StartupLog::Journal);
        }
        assert_eq!(
            StartupLog::File(runtime_log.clone()).to_string(),
            runtime_log.display().to_string()
        );
        assert_eq!(
            StartupLog::Journal.to_string(),
            "journalctl --user -u kache.service"
        );
    }

    #[test]
    fn login_service_configuration_distinguishes_missing_from_unreadable() {
        let root = tempfile::tempdir().unwrap();
        let store = root.path().join("cache");
        let file = root.path().join("config.toml");
        assert!(
            configured_instance_matches(&store.join("daemon.sock"), store.clone(), [file.clone()])
                .unwrap()
        );
        std::fs::create_dir(&file).unwrap();
        let error =
            configured_instance_matches(&store.join("daemon.sock"), store, [file]).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("reading login service configuration")
        );
    }

    #[cfg(unix)]
    #[test]
    fn login_service_matches_the_daemons_relocated_default_runtime() {
        let root = tempfile::tempdir().unwrap();
        let store = root.path().join("deep-cache-".repeat(13)).join("store");
        let file = root.path().join("config.toml");
        fs::write(&file, format!("[cache]\nlocal_store = {store:?}\n")).unwrap();
        let invocation = kache_config::InvocationEnv::from_parts(
            [
                ("KACHE_CONFIG", file.clone().into_os_string()),
                ("KACHE_HOST_CONFIG", "".into()),
            ],
            Some(root.path().to_owned()),
            None,
            root.path().to_owned(),
        );
        let config = crate::config::Config::load_for(&invocation).unwrap();
        let socket = config.socket_path();
        assert_ne!(socket, store.join("daemon.sock"));
        let matched = configured_instance_matches(&socket, store.clone(), [file.clone()]);
        let matched_default = configured_instance_matches(&socket, store.clone(), []);
        let unmatched = configured_instance_matches(&socket, root.path().join("other-cache"), []);
        fs::write(
            &file,
            format!("[cache]\nlocal_store = {store:?}\nruntime_dir = {store:?}\n"),
        )
        .unwrap();
        let explicit = configured_instance_matches(&socket, store, [file]);
        fs::remove_dir(&config.runtime_dir).unwrap();
        assert!(matched.unwrap());
        assert!(matched_default.unwrap());
        assert!(!unmatched.unwrap());
        assert!(explicit.is_err());
    }

    #[test]
    fn login_service_configuration_does_not_claim_another_cache_instance() {
        let root = tempfile::tempdir().unwrap();
        let store = root.path().join("cache");
        let configured = root.path().join("runtime");
        let file = root.path().join("config.toml");
        let text = format!(
            "[cache]\nruntime_dir = {:?}\n",
            configured.to_str().unwrap()
        );
        std::fs::write(&file, text).unwrap();
        assert!(
            configured_instance_matches(&store.join("daemon.sock"), store.clone(), []).unwrap()
        );
        assert!(
            !configured_instance_matches(&configured.join("daemon.sock"), store.clone(), [])
                .unwrap()
        );
        assert!(
            configured_instance_matches(
                &configured.join("daemon.sock"),
                store.clone(),
                [file.clone()]
            )
            .unwrap()
        );
        assert!(
            !configured_instance_matches(&store.join("daemon.sock"), store.clone(), [file.clone()])
                .unwrap()
        );
        std::fs::write(&file, "malformed = [").unwrap();
        assert!(configured_instance_matches(&store.join("daemon.sock"), store, [file]).is_err());
    }

    #[test]
    fn manager_command_deadline_bounds_wait_and_caps_diagnostics() {
        use std::{
            process::Command,
            time::{Duration, Instant},
        };
        let error = command_output_until(
            Command::new("sh").args(["-c", "exec sleep 30"]),
            Instant::now() + Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(error.to_string().contains("timed out"));
        let output = command_output_until(
            Command::new("sh").args(["-c", "sleep 0.2; head -c 20000 /dev/zero >&2; exit 3"]),
            Instant::now() + Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stderr.len(), 16_384);
        assert!(output.stdout.is_empty());
        assert!(
            command_output_until(Command::new("sh").arg("-c"), Instant::now())
                .unwrap_err()
                .to_string()
                .contains("expired")
        );
    }

    #[test]
    fn test_plist_path() {
        let p = plist_path();
        assert!(p.to_string_lossy().contains("LaunchAgents"));
        assert!(p.to_string_lossy().contains(PLIST_NAME));
    }

    #[test]
    fn test_unit_path() {
        let p = unit_path();
        assert!(p.to_string_lossy().contains("systemd/user"));
        assert!(p.to_string_lossy().contains(UNIT_NAME));
    }

    #[test]
    fn test_service_file_path_returns_some() {
        // On macOS or Linux, should return Some
        let result = service_file_path();
        if cfg!(target_os = "macos") || cfg!(target_os = "linux") {
            assert!(result.is_some());
        }
    }

    #[test]
    fn test_log_dir() {
        let d = log_dir();
        assert!(d.to_string_lossy().contains("Logs/kache"));
    }

    #[test]
    fn test_parse_exe_from_plist() {
        let dir = tempfile::tempdir().unwrap();
        let plist_file = dir.path().join("test.plist");

        let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.joshuarli.kache</string>
    <key>ProgramArguments</key>
    <array>
        <string>/usr/local/bin/kache</string>
        <string>daemon</string>
        <string>run</string>
    </array>
</dict>
</plist>"#;
        fs::write(&plist_file, content).unwrap();

        if cfg!(target_os = "macos") {
            let exe = parse_exe_from_service_file(&plist_file);
            assert_eq!(exe, Some(PathBuf::from("/usr/local/bin/kache")));
        }
    }

    #[test]
    fn test_parse_exe_from_systemd_unit() {
        let dir = tempfile::tempdir().unwrap();
        let unit_file = dir.path().join("kache.service");

        let content = r#"[Unit]
Description=kache build cache daemon

[Service]
Type=simple
ExecStart=/home/user/.cargo/bin/kache daemon run
Restart=on-failure

[Install]
WantedBy=default.target
"#;
        fs::write(&unit_file, content).unwrap();

        if cfg!(target_os = "linux") {
            let exe = parse_exe_from_service_file(&unit_file);
            assert_eq!(exe, Some(PathBuf::from("/home/user/.cargo/bin/kache")));
        }
    }

    #[test]
    fn test_parse_exe_from_nonexistent_file() {
        let result = parse_exe_from_service_file(std::path::Path::new("/nonexistent/path"));
        assert!(result.is_none());
    }

    #[test]
    fn test_parse_exe_from_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("empty");
        fs::write(&file, "").unwrap();

        let result = parse_exe_from_service_file(&file);
        assert!(result.is_none());
    }

    #[test]
    fn test_service_exe_problem_accepts_current_exe() {
        if !(cfg!(target_os = "macos") || cfg!(target_os = "linux")) {
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let service_file = dir.path().join("service");
        let current = std::env::current_exe().unwrap();
        write_service_file(&service_file, &current);

        assert_eq!(service_exe_problem(&service_file), None);
    }

    #[test]
    fn test_service_exe_problem_detects_a_removed_exe() {
        if !(cfg!(target_os = "macos") || cfg!(target_os = "linux")) {
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let service_file = dir.path().join("service");
        let stale = dir.path().join("old-kache");
        write_service_file(&service_file, &stale);

        assert_eq!(
            service_exe_problem(&service_file),
            Some(ServiceExeProblem::Missing { recorded: stale })
        );
    }

    #[test]
    fn recorded_exe_problems_are_told_apart() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("kache");
        fs::write(&current, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&current, fs::Permissions::from_mode(0o755)).unwrap();
        let link = dir.path().join("opt-kache");
        std::os::unix::fs::symlink(&current, &link).unwrap();
        let hardlink = dir.path().join("hardlinked-kache");
        fs::hard_link(&current, &hardlink).unwrap();
        let other = dir.path().join("other-kache");
        fs::copy(&current, &other).unwrap();
        let plain = dir.path().join("plain-kache");
        fs::write(&plain, "").unwrap();
        let real = kache_shims::RealFs;
        let id = kache_shims::Fs::identity(&real, &current);
        let check = |recorded: &Path| recorded_exe_problem(recorded, &current, id, None, &real);

        assert_eq!(check(&current), None);
        assert_eq!(check(&link), None);
        assert_eq!(check(&hardlink), None);
        assert_eq!(
            check(&other),
            Some(ServiceExeProblem::OtherBinary {
                recorded: other.clone(),
                current: current.clone()
            })
        );
        assert_eq!(
            check(&plain),
            Some(ServiceExeProblem::NotExecutable {
                recorded: plain.clone()
            })
        );
        let gone = dir.path().join("gone");
        assert_eq!(
            check(&gone),
            Some(ServiceExeProblem::Missing {
                recorded: gone.clone()
            })
        );
        // Without the running binary's identity there is nothing to compare
        // against, which is not the same as healthy.
        assert_eq!(
            recorded_exe_problem(&current, &gone, None, None, &real),
            Some(ServiceExeProblem::Unverifiable {
                recorded: current.clone(),
                current: gone.clone()
            })
        );
    }

    #[test]
    fn services_accept_the_paired_frontend_but_not_another_installation() {
        use kache_shims::Fs;
        let dir = tempfile::tempdir().unwrap();
        let engine = dir.path().join("kache-engine");
        let frontend = dir.path().join("kache");
        let other = dir.path().join("other-kache");
        for path in [&engine, &frontend, &other] {
            kache_fs::testutil::write_executable(path, "#!/bin/sh\nexit 0\n");
        }
        let fs = kache_shims::RealFs;
        let engine_id = fs.identity(&engine);
        let frontend_id = fs.identity(&frontend);
        let check = |recorded| recorded_exe_problem(recorded, &engine, engine_id, frontend_id, &fs);
        assert_eq!(check(&frontend), None);
        assert_eq!(check(&engine), None);
        assert_eq!(
            check(&other),
            Some(ServiceExeProblem::OtherBinary {
                recorded: other,
                current: engine.clone(),
            })
        );
        assert!(matches!(
            recorded_exe_problem(&frontend, &engine, None, frontend_id, &fs),
            Some(ServiceExeProblem::Unverifiable { .. })
        ));
    }

    #[test]
    fn service_exe_problems_name_the_recorded_path() {
        let recorded = PathBuf::from("/nix/store/abc-kache/bin/kache");
        assert_eq!(
            ServiceExeProblem::Missing {
                recorded: recorded.clone()
            }
            .detail(),
            "the service runs /nix/store/abc-kache/bin/kache, which no longer exists"
        );
        assert_eq!(
            ServiceExeProblem::NotExecutable {
                recorded: recorded.clone()
            }
            .detail(),
            "the service runs /nix/store/abc-kache/bin/kache, which is not executable"
        );
        assert_eq!(
            ServiceExeProblem::OtherBinary {
                recorded,
                current: "/usr/bin/kache".into()
            }
            .detail(),
            "the service runs /nix/store/abc-kache/bin/kache, a different file from this kache (/usr/bin/kache)"
        );
        assert_eq!(
            ServiceExeProblem::Unverifiable {
                recorded: "/usr/bin/kache".into(),
                current: "/usr/bin/kache (deleted)".into()
            }
            .detail(),
            "the service runs /usr/bin/kache, which cannot be compared with this kache (/usr/bin/kache (deleted)): its file cannot be read"
        );
    }

    #[test]
    fn install_reports_the_recorded_path_and_warns_when_it_is_versioned() {
        let mut selection = kache_shims::Selection {
            path: "/opt/homebrew/opt/kache/bin/kache".into(),
            kind: kache_shims::Kind::Homebrew,
            stability: kache_shims::Stability::InstallerManaged,
            reason: "Homebrew's opt link for kache, which each upgrade repoints".into(),
        };
        assert_eq!(
            selection_lines(&selection),
            ["Recording /opt/homebrew/opt/kache/bin/kache (Homebrew, installer-managed)."]
        );
        selection.stability = kache_shims::Stability::Versioned;
        let lines = selection_lines(&selection);
        assert_eq!(lines.len(), 2);
        assert!(
            lines[1].contains("Rerun `kache daemon install`"),
            "{lines:?}"
        );
        selection.stability = kache_shims::Stability::Unverified;
        let lines = selection_lines(&selection);
        assert_eq!(lines.len(), 2);
        assert!(lines[1].starts_with("warning: "), "{lines:?}");
        assert!(
            lines[1].contains("may run as a user who cannot reach"),
            "{lines:?}"
        );
    }

    #[test]
    fn test_label_constant() {
        assert_eq!(LABEL, "com.joshuarli.kache");
    }

    #[test]
    fn test_plist_name_constant() {
        assert_eq!(PLIST_NAME, "com.joshuarli.kache.plist");
    }

    #[test]
    fn legacy_launchd_migration_targets_registered_service_and_plist() {
        let services = launchd_services();
        let (label, path) = &services[1];
        assert_eq!(*label, "ninja.kunobi.kache");
        assert_eq!(
            launchd_target(LaunchdDomain::Gui(501), label),
            "gui/501/ninja.kunobi.kache"
        );
        assert_eq!(path.file_name().unwrap(), "ninja.kunobi.kache.plist");
        let dir = tempfile::tempdir().unwrap();
        let fixtures = [LABEL, LEGACY_LABEL, OLDER_LABEL]
            .map(|label| (label, dir.path().join(format!("{label}.plist"))));
        let selected = select_launchd_service(fixtures, |label| label == LEGACY_LABEL).unwrap();
        assert_eq!(selected.0, LEGACY_LABEL);
        assert_eq!(selected.1.file_name().unwrap(), path.file_name().unwrap());
    }

    #[test]
    fn launchd_jobs_run_in_the_gui_domain_only_while_someone_is_logged_in_there() {
        let probed = |exists: bool| {
            move |domain: LaunchdDomain| {
                assert_eq!(domain.to_string(), "gui/501");
                exists
            }
        };
        let gui = LaunchdDomain::choose(501, probed(true));
        let user = LaunchdDomain::choose(501, probed(false));
        assert_eq!(gui, LaunchdDomain::Gui(501));
        assert_eq!(user, LaunchdDomain::User(501));
        assert_eq!(launchd_target(gui, LABEL), "gui/501/com.joshuarli.kache");
        assert_eq!(launchd_target(user, LABEL), "user/501/com.joshuarli.kache");
        assert_eq!(gui.with_user_domain(), [gui, user]);
        assert_eq!(user.with_user_domain(), [user]);
    }

    #[cfg(unix)]
    fn launchctl_output(code: i32, stderr: &str) -> std::process::Output {
        use std::os::unix::process::ExitStatusExt;
        std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_launchd_domain_that_cannot_run_the_job_leaves_the_start_to_the_caller() {
        let output = launchctl_output;
        assert_eq!(LAUNCHCTL_DOMAIN_UNSUPPORTED, 125);
        let unsupported = "Could not kickstart service \"com.joshuarli.kache\": 125: Domain does not support specified action";
        for domain in [LaunchdDomain::Gui(501), LaunchdDomain::User(501)] {
            assert_eq!(
                start_launchd_job(
                    domain,
                    LABEL,
                    || Ok(output(LAUNCHCTL_DOMAIN_UNSUPPORTED, unsupported)),
                    || panic!("a domain that does not exist is not bootstrapped"),
                )
                .unwrap(),
                ServiceStart::Unavailable(format!(
                    "launchd cannot run {LABEL} in {domain}: {unsupported}"
                ))
            );
        }
        assert_eq!(
            start_launchd_job(
                LaunchdDomain::User(501),
                LABEL,
                || Ok(output(LAUNCHCTL_NO_SUCH_SERVICE - 1, "refused")),
                || panic!("only a missing job is bootstrapped"),
            )
            .unwrap(),
            ServiceStart::Unavailable(format!("launchd cannot run {LABEL} in user/501: refused"))
        );
        let refused = "Bootstrap failed: 5: Input/output error\nTry re-running the command as root for richer errors.";
        assert_eq!(
            start_launchd_job(
                LaunchdDomain::User(501),
                LABEL,
                || Ok(output(LAUNCHCTL_NO_SUCH_SERVICE, "Could not find service")),
                || Ok(output(5, refused)),
            )
            .unwrap(),
            ServiceStart::Unavailable(format!(
                "launchd cannot run {LABEL} in user/501: Bootstrap failed: 5: Input/output error"
            ))
        );
        assert!(matches!(
            start_launchd_job(
                LaunchdDomain::Gui(501),
                LABEL,
                || Ok(output(LAUNCHCTL_NO_SUCH_SERVICE, "Could not find service")),
                || Ok(output(LAUNCHCTL_DOMAIN_UNSUPPORTED, unsupported)),
            )
            .unwrap(),
            ServiceStart::Unavailable(_)
        ));
        let error = start_launchd_job(
            LaunchdDomain::Gui(501),
            LABEL,
            || Ok(output(LAUNCHCTL_NO_SUCH_SERVICE, "Could not find service")),
            || Ok(output(5, refused)),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("not loaded"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_legacy_plist_on_a_host_without_a_gui_login_is_migrated_and_never_fails_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let fixtures = fixtures_in(dir.path());
        let legacy_plist = fixtures[1].1.clone();
        let engine = Path::new("/Users/me/.cargo/bin/kache");
        let (stdout, stderr) = (Path::new("/logs/out.log"), Path::new("/logs/err.log"));
        let legacy = launchd_plist_content(engine, stdout, stderr)
            .replace(LABEL, LEGACY_LABEL)
            .replace(
                "    <key>LimitLoadToSessionType</key>\n    <array>\n        <string>Aqua</string>\n        <string>Background</string>\n    </array>\n",
                "",
            );
        fs::write(&legacy_plist, &legacy).unwrap();
        let (label, plist) = select_launchd_service(fixtures, |_| false).unwrap();
        assert_eq!((label, &plist), (LEGACY_LABEL, &legacy_plist));

        let domain = LaunchdDomain::choose(501, |_| false);
        let bootstrapped = std::cell::Cell::new(false);
        let start = start_launchd_job(
            domain,
            label,
            || {
                Ok(launchctl_output(
                    LAUNCHCTL_NO_SUCH_SERVICE,
                    "Could not find service \"ninja.kunobi.kache\" in domain for uid: 501",
                ))
            },
            || {
                bootstrapped.set(true);
                Ok(launchctl_output(5, "Bootstrap failed: 5: Input/output error"))
            },
        )
        .unwrap();
        assert!(bootstrapped.get());
        assert_eq!(
            start,
            ServiceStart::Unavailable(
                "launchd cannot run ninja.kunobi.kache in user/501: Bootstrap failed: 5: Input/output error"
                    .into()
            )
        );

        let services = || fixtures_in(dir.path());
        let logs = Path::new("/logs");
        assert_eq!(
            launchd_plist_outdated(services(), &plist, logs),
            Some(OutdatedServiceFile::LegacyLabel(LEGACY_LABEL))
        );
        let current_plist = services()[0].1.clone();
        fs::write(&current_plist, legacy.replace(LEGACY_LABEL, LABEL)).unwrap();
        assert_eq!(
            launchd_plist_outdated(services(), &current_plist, logs),
            Some(OutdatedServiceFile::Settings)
        );
        fs::write(&current_plist, launchd_plist_content(engine, stdout, stderr)).unwrap();
        assert_eq!(launchd_plist_outdated(services(), &current_plist, logs), None);
        assert_eq!(
            launchd_plist_outdated(services(), &dir.path().join("other.plist"), logs),
            None
        );
    }

    fn fixtures_in(dir: &Path) -> [(&'static str, PathBuf); 3] {
        [LABEL, LEGACY_LABEL, OLDER_LABEL].map(|label| (label, dir.join(format!("{label}.plist"))))
    }

    #[test]
    fn test_unit_name_constant() {
        assert_eq!(UNIT_NAME, "kache.service");
    }

    #[test]
    fn test_launchd_plist_content_includes_exe_and_logs() {
        let content = launchd_plist_content(
            std::path::Path::new("/opt/kache/bin/kache"),
            std::path::Path::new("/var/log/kache/out.log"),
            std::path::Path::new("/var/log/kache/err.log"),
        );
        assert!(content.contains(&format!("<string>{LABEL}</string>")));
        assert!(content.contains("/opt/kache/bin/kache"));
        assert!(content.contains("<string>daemon</string>"));
        assert!(content.contains("<string>run</string>"));
        assert!(content.contains("AssociatedBundleIdentifiers"));
        assert!(content.contains(&format!("<string>{MACOS_BUNDLE_IDENTIFIER}</string>")));
        assert!(content.contains("/var/log/kache/out.log"));
        assert!(content.contains("/var/log/kache/err.log"));
        assert!(content.contains("RunAtLoad"));
        assert!(content.contains(
            "<key>LimitLoadToSessionType</key>\n    <array>\n        <string>Aqua</string>\n        <string>Background</string>\n    </array>"
        ));
    }

    #[test]
    fn test_embedded_macos_info_plist_matches_launchd_identity() {
        let info = include_str!("Info.plist");
        assert!(info.contains(&format!("<string>{MACOS_BUNDLE_IDENTIFIER}</string>")));
        assert!(info.contains("NSLocalNetworkUsageDescription"));
        assert!(info.contains("build-cache servers configured on your local network"));
    }

    #[test]
    fn test_systemd_unit_content_runs_daemon() {
        let content = systemd_unit_content(std::path::Path::new("/opt/kache/bin/kache"));
        assert!(content.contains("ExecStart=/opt/kache/bin/kache daemon run"));
        assert!(content.contains("Restart=on-failure"));
        assert!(content.contains("WantedBy=default.target"));
        assert!(content.contains("KACHE_LOG=kache=info"));
    }

    #[test]
    fn test_format_service_line_all_states() {
        // Installed, no legacy -> one green line.
        let installed = term::rows(&format_service_line(
            Some(Path::new("/x/kache.plist")),
            false,
            true,
        ));
        assert_eq!(installed, ["  Service   installed   /x/kache.plist"]);

        // Installed + legacy -> adds the migration note.
        let legacy = term::rows(&format_service_line(
            Some(Path::new("/x/old.plist")),
            true,
            true,
        ));
        assert_eq!(legacy.len(), 2);
        assert!(legacy[1].contains("legacy label"));
        assert!(legacy[1].ends_with(&format!("to migrate to {LABEL}")));

        // Not installed but supported -> not-installed with a setup hint.
        let not = term::rows(&format_service_line(None, false, true));
        assert_eq!(
            not,
            ["  Service   not installed   run `kache daemon install` to set up"]
        );

        // Unsupported platform -> single line.
        let unsup = term::rows(&format_service_line(None, false, false));
        assert_eq!(unsup, ["  Service   unsupported platform"]);
    }

    #[test]
    fn the_daemon_row_names_its_state_and_release_once() {
        for (daemon, expected) in [
            ("", "running   version unknown; automatic upgrade disabled"),
            ("1.2.3+build.2", "running   v1.2.3+build.2"),
            (
                "1.2.2",
                "running   v1.2.2; upgrade to v1.2.3+build.1 available",
            ),
            ("1.3.0", "running   v1.3.0; newer than the CLI, kept"),
        ] {
            let lines = term::rows(&[daemon_row(true, Some(daemon), "1.2.3+build.1")]);
            assert_eq!(lines, [format!("  Daemon   {expected}")]);
        }
        assert_eq!(
            term::rows(&[daemon_row(true, None, "1.2.3")]),
            ["  Daemon   running"]
        );
        assert_eq!(
            term::rows(&[daemon_row(false, Some("1.2.3"), "1.2.3")]),
            ["  Daemon   not running   start it with `kache daemon start`"]
        );
    }

    #[test]
    fn test_format_config_status_requires_a_daemon_report() {
        assert_eq!(
            term::rows(&[format_config_status(Some("/daemon/config.toml")).unwrap()]),
            ["  Config   /daemon/config.toml   loaded by the daemon"]
        );
        assert!(format_config_status(None).is_none());
    }

    #[test]
    fn a_startup_log_file_is_shown_like_other_paths() {
        let path = PathBuf::from("/var/run/kache/daemon.log");
        assert_eq!(
            StartupLog::File(path.clone()).human(),
            term::home_path(&path)
        );
        assert_eq!(StartupLog::Journal.human(), StartupLog::Journal.to_string());
    }

    #[cfg(unix)]
    #[test]
    fn a_launchd_job_that_is_not_loaded_is_bootstrapped_instead() {
        let output = launchctl_output;
        assert_eq!(LAUNCHCTL_NO_SUCH_SERVICE, 113);
        for domain in [LaunchdDomain::Gui(501), LaunchdDomain::User(501)] {
            assert_eq!(
                start_launchd_job(
                    domain,
                    LABEL,
                    || Ok(output(0, "")),
                    || panic!("a loaded job is not bootstrapped")
                )
                .unwrap(),
                ServiceStart::Started
            );
            let bootstrapped = std::cell::Cell::new(false);
            assert_eq!(
                start_launchd_job(
                    domain,
                    LABEL,
                    || Ok(output(LAUNCHCTL_NO_SUCH_SERVICE, "Could not find service")),
                    || {
                        bootstrapped.set(true);
                        Ok(output(0, ""))
                    }
                )
                .unwrap(),
                ServiceStart::Started
            );
            assert!(bootstrapped.get());
        }
        let error = start_launchd_job(
            LaunchdDomain::Gui(501),
            LABEL,
            || Ok(output(LAUNCHCTL_NO_SUCH_SERVICE - 1, "refused")),
            || panic!("only a missing job is bootstrapped"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("kickstart") && error.contains("refused"),
            "{error}"
        );
        let error = start_launchd_job(
            LaunchdDomain::Gui(501),
            LABEL,
            || Ok(output(LAUNCHCTL_NO_SUCH_SERVICE, "")),
            || Ok(output(5, "Input/output error")),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("not loaded") && error.contains("Input/output error"),
            "{error}"
        );
    }
}
