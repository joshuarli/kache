//! What Cargo wrote in a unit's fingerprint directory, adapted from cargo-gc, MIT.
//!
//! Cargo keeps `<name>`, the fingerprint hash as the hex of its little-endian bytes, beside
//! `<name>.json`, whose `rustc` hashes the compiler and whose `deps` entries end with each
//! dependency's fingerprint hash. Neither format is stable.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::target_gc::layout;
use crate::target_gc::layout::UnitId;
use crate::target_gc::outdated;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Fingerprint {
    pub hash: Option<u64>,
    pub rustc: Option<u64>,
    pub deps: Vec<u64>,
    pub krate: Option<String>,
}

#[derive(deser::Deserialize)]
struct FingerprintJson {
    #[deser(default)]
    rustc: Option<u64>,
    #[deser(default)]
    deps: Vec<deser_value::Value>,
}

pub(crate) fn read_all(profile: &Path, units: &[UnitId]) -> BTreeMap<UnitId, Fingerprint> {
    let read = layout::parallel_map(units, |unit| read(&layout::fingerprint_dir(profile, unit)));
    units.iter().cloned().zip(read).collect()
}

pub(crate) fn read(dir: &Path) -> Fingerprint {
    let Ok(entries) = layout::entries(dir) else { return Fingerprint::default() };
    let mut names: Vec<String> = entries.iter().filter_map(|entry| entry.file_name().to_str().map(str::to_owned)).collect();
    names.sort();
    let Some(name) = names.iter().find(|name| names.contains(&format!("{name}.json"))) else { return Fingerprint::default() };
    let hash = fs::read_to_string(dir.join(name)).ok().and_then(|text| parse_hash(text.trim()));
    let json: Option<FingerprintJson> = fs::read(dir.join(format!("{name}.json"))).ok().and_then(|bytes| deser_json::from_slice(&bytes).ok());
    let rustc = json.as_ref().and_then(|json| json.rustc);
    let deps = json.map(|json| json.deps.iter().filter_map(|dep| dep.as_seq()?.iter().last()?.as_u64()).collect()).unwrap_or_default();
    Fingerprint { hash, rustc, deps, krate: outdated::crate_of_fingerprint_file(name) }
}

fn parse_hash(text: &str) -> Option<u64> {
    if text.len() != 16 || !text.is_ascii() {
        return None;
    }
    let mut bytes = [0u8; 8];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(u64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dependency_names_its_unit_by_the_hash_in_its_fingerprint_file() {
        let dir = tempfile::tempdir().unwrap();
        let dep = dir.path().join("itoa");
        fs::create_dir_all(&dep).unwrap();
        fs::write(dep.join("lib-itoa"), "af75fa5db2ddafd7").unwrap();
        fs::write(dep.join("lib-itoa.json"), r#"{"rustc":7,"features":"[]","deps":[]}"#).unwrap();
        fs::write(dep.join("invoked.timestamp"), "").unwrap();
        let app = dir.path().join("app");
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("test-lib-app"), "0100000000000000").unwrap();
        fs::write(app.join("test-lib-app.json"), r#"{"rustc":7,"deps":[[5037372466785579007,"itoa",false,15541884597229483439],[1,"old",2]],"local":[{"Precalculated":"x"}]}"#).unwrap();
        let itoa = read(&dep);
        assert_eq!(itoa.hash, Some(15541884597229483439));
        assert_eq!((itoa.rustc, itoa.krate.as_deref()), (Some(7), Some("itoa")));
        let app = read(&app);
        assert_eq!(app.deps, [15541884597229483439, 2]);
        assert_eq!((app.hash, app.krate.as_deref()), (Some(1), Some("app")));
        assert_eq!(read(&dir.path().join("missing")), Fingerprint::default());
    }

    #[test]
    fn unreadable_fingerprints_know_nothing() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("lib-x"), "not a hash").unwrap();
        fs::write(dir.path().join("lib-x.json"), "{").unwrap();
        let read = read(dir.path());
        assert_eq!((read.hash, read.rustc, read.deps.len()), (None, None, 0));
        assert_eq!(parse_hash("0100000000000000"), Some(1));
        assert_eq!(parse_hash("01000000000000"), None);
        assert_eq!(parse_hash("zz00000000000000"), None);
    }
}
