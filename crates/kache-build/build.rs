//! Hash what the application is compiled from: every file by its path in the
//! workspace, so that two checkouts of one tree agree.

use std::path::{Path, PathBuf};

const SOURCES: [&str; 6] = ["Cargo.toml", "Cargo.lock", "build.rs", "launcher", "src", "crates"];
/// Below `crates`, what no Kache binary contains.
const APART: [&str; 2] = ["kache-e2e", "kache-proofs"];

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    if root.join("src/engine.rs").is_file() {
        for source in SOURCES {
            println!("cargo:rerun-if-changed={}", root.join(source).display());
            collect(&root, PathBuf::from(source), &mut files);
        }
    }
    files.sort();
    // FNV-1a. The hash tells builds of one version apart and guards nothing.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut fold = |bytes: &[u8]| {
        for byte in (bytes.len() as u64).to_le_bytes().iter().chain(bytes) {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    for file in &files {
        fold(file.to_string_lossy().as_bytes());
        fold(&std::fs::read(root.join(file)).expect("reading a source file"));
    }
    let identity = if files.is_empty() { String::new() } else { format!("{hash:016x}") };
    println!("cargo:rustc-env=KACHE_BUILD_SOURCES={identity}");
}

fn collect(root: &Path, path: PathBuf, files: &mut Vec<PathBuf>) {
    let full = root.join(&path);
    if !full.is_dir() {
        if full.is_file() {
            files.push(path);
        }
        return;
    }
    for entry in std::fs::read_dir(&full).expect("listing a source directory") {
        let name = entry.expect("listing a source directory").file_name();
        let hidden = name.to_string_lossy().starts_with('.');
        if !hidden && name != "target" && !APART.iter().any(|apart| name == *apart) {
            collect(root, path.join(name), files);
        }
    }
}
