use super::{AUTO_ROOT, LOCK_FILE, POLICY_VERSION, STATE_FILE, UnitLock};
use crate::args::RustcArgs;
use deser::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MARKER_FILE: &str = "cargo-unit.json";
const MARKER_SCHEMA: u32 = 1;
const MAX_MARKER_BYTES: u64 = 4096;

#[derive(Debug, Deserialize, Serialize)]
#[deser(deny_unknown_fields)]
struct CargoUnitMarker {
    schema: u32,
    fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManagedDir {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) fingerprint: Option<String>,
    pub(crate) modified: Option<SystemTime>,
}

pub(super) fn fingerprint_dir(args: &RustcArgs, out_dir: &Path, unit_id: &str) -> Option<String> {
    if let Some(unit) = crate::cargo_layout::per_unit_out_dir(out_dir) {
        return Some(format!("build/{}/{}/fingerprint", unit.package, unit.hash));
    }
    let package = args.invocation_env().var_os("CARGO_PKG_NAME")?;
    let package = package.to_str()?;
    let named = !package.is_empty() && package.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    let hashed = unit_id.len() == 16 && unit_id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    (named && hashed).then(|| format!(".fingerprint/{package}-{unit_id}"))
}

pub(super) fn record_cargo_unit(unit_dir: &Path, profile: &Path, fingerprint: &str) {
    let path = unit_dir.join(MARKER_FILE);
    let marker = CargoUnitMarker { schema: MARKER_SCHEMA, fingerprint: fingerprint.to_owned() };
    let Ok(bytes) = deser_json::to_string(&marker).map(String::into_bytes) else { return };
    let intact = fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64)
        && fs::read(&path).is_ok_and(|written| written == bytes);
    if intact {
        return;
    }
    // Cargo writes `invoked.timestamp` in the unit's fingerprint directory before it runs rustc.
    if !fs::symlink_metadata(profile.join(fingerprint).join("invoked.timestamp")).is_ok_and(|meta| meta.is_file()) {
        return;
    }
    let _ = crate::atomic::atomic_replace_deferrable(&path, &bytes, false);
}

pub(crate) fn managed_dirs(profile: &Path) -> io::Result<Vec<ManagedDir>> {
    let version_root = profile.join(AUTO_ROOT).join(POLICY_VERSION);
    if !super::real_directory(&profile.join(AUTO_ROOT)) || !super::real_directory(&version_root) {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(&version_root)? {
        let entry = entry?;
        let Some(key) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !super::valid_hex_digest(&key) || !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        found.push(ManagedDir { name: format!("{POLICY_VERSION}/{key}"), fingerprint: read_marker(&path), modified: last_written(&path), path });
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

fn read_marker(unit_dir: &Path) -> Option<String> {
    let path = unit_dir.join(MARKER_FILE);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_MARKER_BYTES {
        return None;
    }
    let marker: CargoUnitMarker = deser_json::from_slice(&fs::read(&path).ok()?).ok()?;
    (marker.schema == MARKER_SCHEMA).then_some(marker.fingerprint)
}

fn last_written(unit_dir: &Path) -> Option<SystemTime> {
    let own = fs::symlink_metadata(unit_dir).and_then(|meta| meta.modified()).ok()?;
    let state = fs::symlink_metadata(unit_dir.join(STATE_FILE)).and_then(|meta| meta.modified()).ok();
    Some(state.map_or(own, |state| state.max(own)))
}

pub(crate) fn is_managed_name(name: &str) -> bool {
    let Some((version, key)) = name.split_once('/') else { return false };
    let numbered = version.strip_prefix('v').is_some_and(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()));
    numbered && super::valid_hex_digest(key)
}

pub(crate) fn retire(unit_dir: &Path, take: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let Some(lock) = UnitLock::try_acquire(&unit_dir.join(LOCK_FILE)) else {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, "a kache compile holds its lock, or it cannot be locked"));
    };
    let taken = take(unit_dir);
    drop(lock);
    taken
}
