//! Prototype FKC-01: store, verify, restore and collect Forge unit receipts.
//!
//! `kache artifact put <unit-dir>` and `kache artifact get <backend> <key> <dest>`
//! keep a closed per-unit receipt in the ordinary kache store, so accounting,
//! eviction and `kache gc` cover it. Kache never trusts a backend by itself: a
//! receipt is accepted only when its backend id is in the exact allowlist
//! `KACHE_TRUSTED_BACKENDS` (comma separated), and every restored byte is
//! re-hashed against the receipt. Synchronous; the daemon is not involved.
//!
//! `kache artifact build-script <path>` puts the build-script launcher in the
//! place of a script that Forge compiled or restored, so its runs are cached as
//! they are behind `RUSTC_WRAPPER`.

use crate::config::Config;
use crate::target_gc::signals;
use deser::{Deserialize, Serialize};
use kache_format::{CachedFile, is_safe_artifact_name, is_valid_cache_key, is_valid_crate_name};
use kache_store::{ArtifactPolicy, ArtifactStore};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub(crate) const TRUSTED_ENV: &str = "KACHE_TRUSTED_BACKENDS";
const SCHEMA: &str = "forge-receipt/1";
const RECEIPT: &str = "receipt.json";
const MAX_RECEIPT_BYTES: u64 = 16 << 20;
const ROLES: [&str; 8] = [
    "rlib",
    "rmeta",
    "forge-lto",
    "exe",
    "dylib",
    "dep-info",
    "manifest",
    "other",
];

/// Receipt entries share the compiler store's directory and index; only the
/// publication rules differ: no shared inodes, empty outputs allowed.
struct ReceiptPolicy;
impl ArtifactPolicy for ReceiptPolicy {
    fn allow_hardlink(_: &str) -> bool {
        false
    }
    fn allow_empty(_: &str, _: &[String]) -> bool {
        true
    }
    fn emit_kind(_: &str) -> Option<&'static str> {
        None
    }
    fn stable_after_store(_: &str) -> bool {
        true
    }
}
type Store = ArtifactStore<ReceiptPolicy>;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Output {
    name: String,
    blake3: String,
    size: u64,
    exec: bool,
    role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Receipt {
    schema: String,
    key: String,
    backend: String,
    #[deser(rename = "crate")]
    crate_name: String,
    target: String,
    outputs: Vec<Output>,
}

/// Why a command did not succeed; the variant fixes the exit status.
#[derive(Debug)]
pub(crate) enum Failure {
    Usage,
    Interrupted(libc::c_int),
    /// Exit 3: the receipt or request was refused.
    Refused(String),
    /// Exit 4: nothing stored under that key.
    Miss,
    /// Exit 4: the entry exists but is incomplete or fails verification.
    Corrupt(String),
    /// Exit 1.
    Internal(String),
}

impl Failure {
    fn exit(&self) -> u8 {
        match self {
            Failure::Usage => 2,
            Failure::Interrupted(signal) => kache_client::raise_to_signal(*signal),
            Failure::Refused(_) => 3,
            Failure::Miss | Failure::Corrupt(_) => 4,
            Failure::Internal(_) => 1,
        }
    }
    fn line(&self) -> String {
        match self {
            Failure::Usage => USAGE.to_owned(),
            Failure::Interrupted(_) => "interrupted; completed entries kept, rerun to resume".to_owned(),
            Failure::Refused(reason) => format!("refused: {reason}"),
            Failure::Miss => "miss".to_owned(),
            Failure::Corrupt(reason) => format!("corrupt: {reason}"),
            Failure::Internal(reason) => format!("error: {reason}"),
        }
    }
}

fn internal(error: impl std::fmt::Display) -> Failure {
    Failure::Internal(format!("{error:#}").replace('\n', " "))
}
fn refuse<T>(reason: impl Into<String>) -> Result<T, Failure> {
    Err(Failure::Refused(reason.into()))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stored {
    New,
    AlreadyPresent,
}

const USAGE: &str =
    "usage: kache artifact put <unit-dir> | get <backend> <key> <dest-dir> | build-script <path>";

fn check_signal(owner: Option<&signals::Signals>) -> Result<(), Failure> {
    match owner.and_then(|_| signals::received()) {
        Some(signal) => Err(Failure::Interrupted(signal)),
        None => Ok(()),
    }
}

fn run_guarded<T>(operation: impl FnOnce(&signals::Signals) -> Result<T, Failure>) -> Result<T, Failure> {
    let owner = signals::Signals::cancelling().map_err(internal)?;
    let result = operation(&owner);
    check_signal(Some(&owner))?;
    result
}

pub(crate) fn run(args: &[std::ffi::OsString]) -> u8 {
    let result = (|| {
        let trusted = trusted_from(std::env::var(TRUSTED_ENV).ok().as_deref());
        let args: Vec<&std::ffi::OsStr> = args.iter().map(|a| a.as_os_str()).collect();
        match args.as_slice() {
            [flag] if *flag == "--help" || *flag == "-h" => Ok(USAGE),
            [cmd, dir] if *cmd == "put" => {
                run_guarded(|owner| put(&load_config()?, &trusted, Path::new(dir), Some(owner))).map(|stored| match stored {
                    Stored::New => "stored",
                    Stored::AlreadyPresent => "present",
                })
            }
            [cmd, backend, key, dest] if *cmd == "get" => {
                let (Some(backend), Some(key)) = (backend.to_str(), key.to_str()) else {
                    return refuse("backend and key must be UTF-8");
                };
                run_guarded(|owner| get(&load_config()?, &trusted, backend, key, Path::new(dest), Some(owner))).map(|()| "restored")
            }
            [cmd, script] if *cmd == "build-script" => {
                match crate::build_script::install_at(Path::new(script)) {
                    Ok(true) => Ok("installed"),
                    Ok(false) => Ok("disabled"),
                    Err(error) => refuse(format!("{error:#}").replace('\n', " ")),
                }
            }
            _ => Err(Failure::Usage),
        }
    })();
    finish(result)
}

fn finish(result: Result<&str, Failure>) -> u8 {
    match result {
        Ok(word) => {
            println!("{word}");
            0
        }
        Err(failure) => {
            eprintln!("artifact: {}", failure.line());
            failure.exit()
        }
    }
}

fn load_config() -> Result<Config, Failure> {
    Config::load().map_err(internal)
}

fn trusted_from(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Kache's own lookup key for a receipt: blake3("forge-receipt/1\0" backend "\0" key).
pub(crate) fn cache_key(backend: &str, key: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"forge-receipt/1\0");
    hasher.update(backend.as_bytes());
    hasher.update(b"\0");
    hasher.update(key.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn check_backend(trusted: &[String], backend: &str) -> Result<(), Failure> {
    if trusted.is_empty() {
        return refuse(format!("{TRUSTED_ENV} is not set; no backend is trusted"));
    }
    if backend.is_empty() || !trusted.iter().any(|id| id == backend) {
        return refuse(format!("backend {backend:?} is not in {TRUSTED_ENV}"));
    }
    Ok(())
}

/// Everything about a receipt that does not need the files.
fn check_receipt(receipt: &Receipt, trusted: &[String]) -> Result<(), Failure> {
    if receipt.schema != SCHEMA {
        return refuse(format!("bad schema {:?}", receipt.schema));
    }
    if !is_valid_cache_key(&receipt.key) {
        return refuse("bad key: want 64 lowercase hex");
    }
    check_backend(trusted, &receipt.backend)?;
    if !is_valid_crate_name(&receipt.crate_name) {
        return refuse("bad crate name");
    }
    if receipt.target.is_empty() || receipt.target.chars().any(char::is_control) {
        return refuse("bad target");
    }
    let mut seen = std::collections::HashSet::new();
    for output in &receipt.outputs {
        if !is_safe_artifact_name(&output.name) || output.name == RECEIPT {
            return refuse(format!("unsafe name {:?}", output.name));
        }
        if !seen.insert(output.name.as_str()) {
            return refuse(format!("duplicate output {:?}", output.name));
        }
        if !is_valid_cache_key(&output.blake3) {
            return refuse(format!("bad blake3 for {:?}", output.name));
        }
        if !ROLES.contains(&output.role.as_str()) {
            return refuse(format!("bad role {:?} for {:?}", output.role, output.name));
        }
    }
    Ok(())
}

fn parse_receipt(bytes: &[u8]) -> Result<Receipt, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "receipt.json is not UTF-8".to_owned())?;
    deser_json::from_str(text).map_err(|error| format!("receipt.json does not parse: {error}"))
}

/// blake3 and length of a file, streamed.
fn digest(path: &Path, owner: Option<&signals::Signals>) -> Result<(String, u64), Failure> {
    let mut file = fs::File::open(path).map_err(internal)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut len = 0u64;
    loop {
        check_signal(owner)?;
        let n = file.read(&mut buf).map_err(internal)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        len += n as u64;
    }
    Ok((hasher.finalize().to_hex().to_string(), len))
}

fn read_receipt(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_RECEIPT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// `kache artifact put`: validate the unit directory against its receipt and store it.
fn put(config: &Config, trusted: &[String], dir: &Path, owner: Option<&signals::Signals>) -> Result<Stored, Failure> {
    check_signal(owner)?;
    // Exactly the receipt plus the listed files, all regular (no symlinks, no subdirectories).
    let mut on_disk: BTreeMap<String, PathBuf> = BTreeMap::new();
    let entries =
        fs::read_dir(dir).map_err(|e| Failure::Refused(format!("unit dir unreadable: {e}")))?;
    for entry in entries {
        check_signal(owner)?;
        let entry = entry.map_err(internal)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type().map_err(internal)?;
        if !kind.is_file() {
            return refuse(format!("{name:?} is not a regular file"));
        }
        on_disk.insert(name, entry.path());
    }
    let Some(receipt_path) = on_disk.get(RECEIPT) else {
        return refuse("receipt.json missing");
    };
    let bytes = read_receipt(receipt_path).map_err(internal)?;
    if bytes.len() as u64 > MAX_RECEIPT_BYTES {
        return refuse("receipt.json too large");
    }
    let receipt = parse_receipt(&bytes).map_err(Failure::Refused)?;
    check_receipt(&receipt, trusted)?;
    let receipt_hash = blake3::hash(&bytes).to_hex();
    drop(bytes);

    for output in &receipt.outputs {
        if !on_disk.contains_key(&output.name) {
            let lto = if output.role == "forge-lto" {
                " (role forge-lto)"
            } else {
                ""
            };
            return refuse(format!("listed file {:?}{lto} is missing", output.name));
        }
    }
    let listed: std::collections::HashSet<&str> =
        receipt.outputs.iter().map(|o| o.name.as_str()).collect();
    if let Some(extra) = on_disk
        .keys()
        .find(|n| n.as_str() != RECEIPT && !listed.contains(n.as_str()))
    {
        return refuse(format!("unlisted extra file {extra:?}"));
    }
    for output in &receipt.outputs {
        let (hash, len) = digest(&on_disk[&output.name], owner)?;
        if len != output.size {
            return refuse(format!(
                "size mismatch for {:?}: {len} != {}",
                output.name, output.size
            ));
        }
        if hash != output.blake3 {
            return refuse(format!("blake3 mismatch for {:?}", output.name));
        }
    }

    publish(config, &receipt, receipt_hash.as_str(), &on_disk, owner)
}

fn publish(
    config: &Config,
    receipt: &Receipt,
    receipt_hash: &str,
    on_disk: &BTreeMap<String, PathBuf>,
    owner: Option<&signals::Signals>,
) -> Result<Stored, Failure> {
    let key = cache_key(&receipt.backend, &receipt.key);
    let store = Store::open(config).map_err(internal)?;
    if let Some(meta) = store.stored_meta(&key)
        && store.contains(&key)
        && files_match(&meta.files, receipt, receipt_hash)
    {
        return Ok(Stored::AlreadyPresent);
    }
    let mut files: Vec<(PathBuf, String)> = receipt
        .outputs
        .iter()
        .map(|o| (on_disk[&o.name].clone(), o.name.clone()))
        .collect();
    files.push((on_disk[RECEIPT].clone(), RECEIPT.to_owned()));
    check_signal(owner)?;
    let (_, files) = store
        .put_with_compile_time_independent(
            &key,
            &receipt.crate_name,
            &[],
            std::slice::from_ref(&receipt.backend),
            &receipt.target,
            SCHEMA,
            &files,
            "",
            "",
            0,
        )
        .map_err(internal)?;
    accept(&store, &key, &files, receipt, receipt_hash)?;
    crate::wrapper::flush_or_hand_off_durability(config, &store, &key);
    Ok(Stored::New)
}

/// Refuse and undo a store of `files` that differ from the checked receipt: one changed after the check.
/// Another build may have stored the key since, with a receipt of its own. That entry is neither judged nor removed.
fn accept(
    store: &Store,
    key: &str,
    files: &[CachedFile],
    receipt: &Receipt,
    receipt_hash: &str,
) -> Result<(), Failure> {
    if files_match(files, receipt, receipt_hash) {
        return Ok(());
    }
    if store.stored_meta(key).is_some_and(|meta| meta.files == files) {
        let _ = store.remove_entry(key);
    }
    refuse("unit files changed while storing")
}

/// Whether stored files are exactly the receipt's outputs, by hash and size.
fn files_match(files: &[CachedFile], receipt: &Receipt, receipt_hash: &str) -> bool {
    let mut want: BTreeMap<&str, (&str, Option<u64>)> = receipt
        .outputs
        .iter()
        .map(|o| (o.name.as_str(), (o.blake3.as_str(), Some(o.size))))
        .collect();
    want.insert(RECEIPT, (receipt_hash, None));
    files.len() == want.len()
        && files.iter().all(|f: &CachedFile| {
            want.remove(f.name.as_str())
                .is_some_and(|(hash, size)| hash == f.hash && size.is_none_or(|s| s == f.size))
        })
}

/// `kache artifact get`: re-verify the entry and restore it atomically to `dest`.
/// The restored files are not synced: the entry outlives them, so a caller that
/// loses one to a crash restores it again.
fn get(
    config: &Config,
    trusted: &[String],
    backend: &str,
    key: &str,
    dest: &Path,
    owner: Option<&signals::Signals>,
) -> Result<(), Failure> {
    check_backend(trusted, backend)?;
    if !is_valid_cache_key(key) {
        return refuse("bad key: want 64 lowercase hex");
    }
    if dest.symlink_metadata().is_ok() {
        return Err(Failure::Internal(format!(
            "dest-dir {} already exists",
            dest.display()
        )));
    }
    let store = Store::open(config).map_err(internal)?;
    let ckey = cache_key(backend, key);
    if !store.contains(&ckey) {
        return Err(Failure::Miss);
    }
    let corrupt = |reason: String| {
        let _ = store.remove_entry(&ckey);
        Failure::Corrupt(reason)
    };
    // Store::get checks blob presence and size and drops what it cannot serve.
    let meta = match store.get(&ckey) {
        Ok(Some(meta)) => meta,
        Ok(None) => {
            return Err(Failure::Corrupt(
                "entry failed the store's checks".to_owned(),
            ));
        }
        // A busy or failing index says nothing about the stored bytes.
        Err(error) if error.chain().any(|cause| cause.is::<rusqlite::Error>()) => {
            return Err(internal(error));
        }
        Err(error) => return Err(corrupt(format!("{error:#}"))),
    };
    let Some(receipt_file) = meta.files.iter().find(|file| file.name == RECEIPT) else {
        return Err(corrupt("receipt.json not stored".to_owned()));
    };
    if receipt_file.size > MAX_RECEIPT_BYTES {
        return Err(corrupt("receipt.json too large".to_owned()));
    }
    let receipt_blob = store.blob_path(&receipt_file.hash);
    let bytes = read_receipt(&receipt_blob).map_err(|e| corrupt(format!("receipt blob: {e}")))?;
    if bytes.len() as u64 != receipt_file.size {
        return Err(corrupt("receipt.json size mismatch".to_owned()));
    }
    if blake3::hash(&bytes).to_hex().as_str() != receipt_file.hash {
        return Err(corrupt("receipt.json blake3 mismatch".to_owned()));
    }
    let receipt = parse_receipt(&bytes).map_err(corrupt)?;
    if check_receipt(&receipt, trusted).is_err()
        || receipt.backend != backend
        || receipt.key != key
        || !files_match(&meta.files, &receipt, &receipt_file.hash)
    {
        return Err(corrupt(
            "receipt does not match the stored files".to_owned(),
        ));
    }

    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(internal)?;
    let staging = tempfile::Builder::new()
        .prefix(".kache-tmp-")
        .tempdir_in(parent)
        .map_err(internal)?;
    let tmp = staging.path();
    let mut buf = vec![0u8; 1 << 16];
    for output in &receipt.outputs {
        let name = &output.name;
        let mut src = fs::File::open(store.blob_path(&output.blake3))
            .map_err(|e| corrupt(format!("{name}: {e}")))?;
        let mut out = fs::File::create(tmp.join(name)).map_err(internal)?;
        let mut hasher = blake3::Hasher::new();
        let mut len = 0u64;
        loop {
            check_signal(owner)?;
            let n = src
                .read(&mut buf)
                .map_err(|e| corrupt(format!("{name}: {e}")))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            len += n as u64;
            out.write_all(&buf[..n]).map_err(internal)?;
        }
        if len != output.size || hasher.finalize().to_hex().as_str() != output.blake3 {
            return Err(corrupt(format!("{name}: blob does not match its digest")));
        }
        set_mode(&tmp.join(name), output.exec).map_err(internal)?;
    }
    let receipt_path = tmp.join(RECEIPT);
    let mut out = fs::File::create(&receipt_path).map_err(internal)?;
    for chunk in bytes.chunks(buf.len()) {
        check_signal(owner)?;
        out.write_all(chunk).map_err(internal)?;
    }
    drop(out);
    set_mode(&receipt_path, false).map_err(internal)?;
    if dest.symlink_metadata().is_ok() {
        return Err(Failure::Internal(format!(
            "dest-dir {} appeared concurrently",
            dest.display()
        )));
    }
    check_signal(owner)?;
    fs::rename(tmp, dest).map_err(internal)?;
    let _ = staging.keep();
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, exec: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 }),
    )
}
#[cfg(not(unix))]
fn set_mode(_: &Path, _: bool) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests;
