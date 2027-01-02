use super::*;
use crate::test_support::test_config;
use std::os::unix::fs::PermissionsExt;

const BACKEND: &str = "forge:blake3-aaaa";

#[test]
fn distinguish_help_and_invalid_requests() {
    assert_eq!(run(&["--help".into()]), 0);
    assert_eq!(run(&["get".into()]), 2);
    assert_eq!(run(&["unknown".into()]), 2);
}

#[test]
fn build_script_takes_only_a_script_in_a_cargo_build_directory() {
    let dir = tempfile::tempdir().unwrap();
    let unit = dir.path().join("debug/build/pkg-1");
    fs::create_dir_all(&unit).unwrap();
    let install = |path: &Path| run(&["build-script".into(), path.into()]);
    let script = unit.join("build_script_build-1");
    kache_fs::testutil::write_executable(&script, "#!/bin/sh\necho real\n");
    assert_eq!(install(&script), 0);
    assert_eq!(
        fs::read_to_string(unit.join("build_script_build-1.kache-real")).unwrap(),
        "#!/bin/sh\necho real\n"
    );
    assert!(unit.join(crate::build_script::LAUNCH_RECORD).is_file());

    let program = dir.path().join("program");
    kache_fs::testutil::write_executable(&program, "#!/bin/sh\necho program\n");
    assert_eq!(install(&program), 3);
    assert_eq!(install(&unit.join("absent")), 3);
    assert_eq!(fs::read_to_string(&program).unwrap(), "#!/bin/sh\necho program\n");
}

#[test]
fn interrupt_discards_staging_without_evicting_the_unit() {
    const CHILD: &str = "KACHE_TEST_ARTIFACT_INTERRUPT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--nocapture", "--exact", "artifact::tests::interrupt_discards_staging_without_evicting_the_unit"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(output.status.signal(), Some(libc::SIGINT), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("interrupted"));
        return;
    }
    let fixture = Fixture::new();
    let (dir, receipt) = fixture.unit("unit");
    fixture.put(&dir).unwrap();
    let dest = fixture.dest("restore/out");
    let result = run_guarded(|owner| {
        // SAFETY: the isolated test process owns the installed SIGINT handler.
        assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
        assert!(matches!(put(&fixture.config, &fixture.trusted, &dir, Some(owner)), Err(Failure::Interrupted(_))));
        get(&fixture.config, &fixture.trusted, BACKEND, &receipt.key, &dest, Some(owner))
    });
    assert_eq!(fs::read_dir(dest.parent().unwrap()).unwrap().count(), 0);
    fixture.get(&receipt.key, &dest).unwrap();
    drop(fixture);
    finish(result.map(|()| "restored"));
}

fn hex(seed: u8) -> String {
    blake3::hash(&[seed]).to_hex().to_string()
}

struct Fixture {
    root: tempfile::TempDir,
    config: Config,
    trusted: Vec<String>,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let config = test_config(root.path().join("cache"));
        Self {
            root,
            config,
            trusted: vec!["other".into(), BACKEND.into()],
        }
    }

    /// A valid unit: lib.rlib (exec false), tool (exec true), empty.d, manifest.
    fn unit(&self, name: &str) -> (PathBuf, Receipt) {
        let dir = self.root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut outputs = Vec::new();
        for (file, body, exec, role) in [
            ("lib.rlib", &b"rlib bytes"[..], false, "rlib"),
            ("tool", &b"#!bin"[..], true, "exe"),
            ("empty.d", &b""[..], false, "dep-info"),
            ("unit.manifest", &b"inputs: a b\n"[..], false, "manifest"),
        ] {
            fs::write(dir.join(file), body).unwrap();
            outputs.push(Output {
                name: file.into(),
                blake3: blake3::hash(body).to_hex().to_string(),
                size: body.len() as u64,
                exec,
                role: role.into(),
            });
        }
        let receipt = Receipt {
            schema: SCHEMA.into(),
            key: hex(1),
            backend: BACKEND.into(),
            crate_name: "demo-crate".into(),
            target: "x86_64-unknown-linux-musl".into(),
            outputs,
        };
        self.write_receipt(&dir, &receipt);
        (dir, receipt)
    }

    fn write_receipt(&self, dir: &Path, receipt: &Receipt) {
        fs::write(dir.join(RECEIPT), deser_json::to_string(receipt).unwrap()).unwrap();
    }

    fn put(&self, dir: &Path) -> Result<Stored, Failure> {
        put(&self.config, &self.trusted, dir, None)
    }

    fn get(&self, key: &str, dest: &Path) -> Result<(), Failure> {
        get(&self.config, &self.trusted, BACKEND, key, dest, None)
    }

    fn dest(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
}

fn refusal(result: Result<Stored, Failure>) -> String {
    match result {
        Err(Failure::Refused(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn restore_preserves_existing_sibling_directories() {
    let f = Fixture::new();
    let (dir, receipt) = f.unit("unit");
    f.put(&dir).unwrap();
    let sibling = f.dest(&format!(".restored.kache-tmp-{}", std::process::id()));
    fs::create_dir(&sibling).unwrap();
    let marker = sibling.join("in-progress");
    fs::write(&marker, b"other restore").unwrap();

    let restored = f.dest("restored");
    f.get(&receipt.key, &restored).unwrap();
    assert_eq!(fs::read(marker).unwrap(), b"other restore");
    assert_eq!(
        fs::metadata(restored).unwrap().permissions().mode(),
        fs::metadata(sibling).unwrap().permissions().mode()
    );
}

#[test]
fn put_then_get_restores_every_file_byte_for_byte() {
    let f = Fixture::new();
    let (dir, receipt) = f.unit("unit");
    assert_eq!(f.put(&dir).unwrap(), Stored::New);
    assert_eq!(f.put(&dir).unwrap(), Stored::AlreadyPresent);

    let dest = f.dest("restored");
    f.get(&receipt.key, &dest).unwrap();
    let mut names: Vec<_> = fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "empty.d",
            "lib.rlib",
            "receipt.json",
            "tool",
            "unit.manifest"
        ]
    );
    for name in names {
        assert_eq!(
            fs::read(dest.join(&name)).unwrap(),
            fs::read(dir.join(&name)).unwrap(),
            "{name}"
        );
    }
    let mode = |n: &str| fs::metadata(dest.join(n)).unwrap().permissions().mode() & 0o111;
    assert_ne!(mode("tool"), 0);
    assert_eq!(mode("lib.rlib"), 0);
    assert_eq!(mode(RECEIPT), 0);
    // No temp sibling is left behind.
    assert_eq!(
        fs::read_dir(dest.parent().unwrap())
            .unwrap()
            .filter(|e| e
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains("kache-tmp"))
            .count(),
        0
    );
}

#[test]
fn put_refuses_what_the_contract_names() {
    let f = Fixture::new();
    let case = |name: &str, edit: &dyn Fn(&Path, &mut Receipt)| {
        let (dir, mut receipt) = f.unit(name);
        edit(&dir, &mut receipt);
        f.write_receipt(&dir, &receipt);
        refusal(f.put(&dir))
    };
    assert!(
        case("backend", &|_, r| r.backend = "forge:blake3-bbbb".into())
            .contains("not in KACHE_TRUSTED_BACKENDS")
    );
    assert!(case("schema", &|_, r| r.schema = "forge-receipt/2".into()).contains("bad schema"));
    assert!(case("key", &|_, r| r.key = r.key.to_uppercase()).contains("bad key"));
    assert!(case("short", &|_, r| r.key = "abc".into()).contains("bad key"));
    assert!(
        case("unsafe", &|_, r| r.outputs[0].name = "../lib.rlib".into()).contains("unsafe name")
    );
    assert!(case("nested", &|_, r| r.outputs[0].name = "a/b".into()).contains("unsafe name"));
    assert!(case("selfname", &|_, r| r.outputs[0].name = RECEIPT.into()).contains("unsafe name"));
    assert!(case("dup", &|_, r| r.outputs[1].name = "lib.rlib".into()).contains("duplicate"));
    assert!(case("role", &|_, r| r.outputs[0].role = "weird".into()).contains("bad role"));
    assert!(case("badhash", &|_, r| r.outputs[0].blake3 = "zz".into()).contains("bad blake3"));
    assert!(
        case("missing", &|d, _| fs::remove_file(d.join("tool")).unwrap()).contains("is missing")
    );
    assert!(case("size", &|_, r| r.outputs[0].size += 1).contains("size mismatch"));
    assert!(
        case("hash", &|d, _| fs::write(d.join("lib.rlib"), b"rlib bytez")
            .unwrap())
        .contains("blake3 mismatch")
    );
    assert!(
        case("extra", &|d, _| fs::write(d.join("stray"), b"x").unwrap())
            .contains("unlisted extra file")
    );
    assert!(
        case("subdir", &|d, _| fs::create_dir(d.join("sub")).unwrap())
            .contains("not a regular file")
    );
    assert!(
        case("lto", &|d, r| {
            r.outputs[0].role = "forge-lto".into();
            fs::remove_file(d.join("lib.rlib")).unwrap();
        })
        .contains("role forge-lto")
    );
}

#[test]
fn put_refuses_without_an_allowlist_and_without_receipt() {
    let f = Fixture::new();
    let (dir, _) = f.unit("unit");
    assert!(refusal(put(&f.config, &[], &dir, None)).contains("is not set"));
    fs::remove_file(dir.join(RECEIPT)).unwrap();
    assert!(refusal(f.put(&dir)).contains("receipt.json missing"));
    assert_eq!(trusted_from(Some(" a, ,b ,")), ["a", "b"]);
    assert!(trusted_from(None).is_empty());
    // A refused put stores nothing.
    let store = Store::open(&f.config).unwrap();
    assert_eq!(store.entry_count().unwrap(), 0);
}

#[test]
fn publication_requires_the_receipt_that_was_checked() {
    let f = Fixture::new();
    let (dir, receipt) = f.unit("unit");
    let paths = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| {
            let file = entry.unwrap();
            (file.file_name().into_string().unwrap(), file.path())
        })
        .collect();
    let hash = blake3::hash(&fs::read(dir.join(RECEIPT)).unwrap()).to_hex();
    let mut changed = receipt.clone();
    changed.outputs[0].exec = true;
    f.write_receipt(&dir, &changed);
    let result = publish(&f.config, &receipt, hash.as_str(), &paths, None);
    assert!(refusal(result).contains("changed while storing"));
    let dest = f.dest("restore");
    assert!(matches!(f.get(&receipt.key, &dest), Err(Failure::Miss)));
    assert!(!dest.exists());
    f.write_receipt(&dir, &receipt);
    assert_eq!(f.put(&dir).unwrap(), Stored::New);
    f.get(&receipt.key, &dest).unwrap();
    assert_eq!(fs::metadata(dest.join("lib.rlib")).unwrap().permissions().mode() & 0o111, 0);
}

#[test]
fn concurrent_publishers_restore_isolated_backend_units() {
    let f = Fixture::new();
    let (dir, receipt) = f.unit("forge");
    let (other, mut alternate) = f.unit("alternate");
    alternate.backend = "other".into();
    let bytes = b"different compiler";
    fs::write(other.join("lib.rlib"), bytes).unwrap();
    alternate.outputs[0].blake3 = blake3::hash(bytes).to_hex().to_string();
    alternate.outputs[0].size = bytes.len() as u64;
    f.write_receipt(&other, &alternate);
    assert_eq!(receipt.key, alternate.key);

    let units = [(&dir, &receipt), (&other, &alternate)];
    let start = std::sync::Barrier::new(2 * units.len());
    let fixture = &f;
    let barrier = &start;
    std::thread::scope(|scope| {
        for (index, (unit, expected)) in units.into_iter().chain(units).enumerate() {
            let dest = f.dest(&format!("build-{index}/unit"));
            scope.spawn(move || {
                barrier.wait();
                fixture.put(unit).unwrap();
                get(&fixture.config, &fixture.trusted, &expected.backend, &expected.key, &dest, None)
                    .unwrap();
                for entry in fs::read_dir(unit).unwrap() {
                    let entry = entry.unwrap();
                    assert_eq!(
                        fs::read(entry.path()).unwrap(),
                        fs::read(dest.join(entry.file_name())).unwrap()
                    );
                }
                fs::write(dest.join("lib.rlib"), b"edited locally").unwrap();
            });
        }
    });
    assert_eq!(Store::open(&f.config).unwrap().entry_count().unwrap(), 2);
    for (index, (unit, expected)) in units.into_iter().enumerate() {
        let dest = f.dest(&format!("relocated-{index}"));
        get(&f.config, &f.trusted, &expected.backend, &expected.key, &dest, None).unwrap();
        assert_eq!(fs::read(dest.join("lib.rlib")).unwrap(), fs::read(unit.join("lib.rlib")).unwrap());
    }
}

#[test]
fn an_entry_that_another_build_stored_meanwhile_is_kept() {
    let f = Fixture::new();
    // Each build writes its own receipt for the same key, for example with the time its compile took.
    let (first, receipt) = f.unit("first");
    let (second, mut other) = f.unit("second");
    fs::write(second.join("lib.rlib"), b"another build").unwrap();
    other.outputs[0].blake3 = blake3::hash(b"another build").to_hex().to_string();
    other.outputs[0].size = 13;
    f.write_receipt(&second, &other);
    assert_eq!(receipt.key, other.key);

    let key = cache_key(&receipt.backend, &receipt.key);
    let store = Store::open(&f.config).unwrap();
    f.put(&first).unwrap();
    let files = store.stored_meta(&key).unwrap().files;
    f.put(&second).unwrap();

    let hash = |dir: &Path| blake3::hash(&fs::read(dir.join(RECEIPT)).unwrap()).to_hex().to_string();
    accept(&store, &key, &files, &receipt, &hash(&first)).unwrap();
    assert!(matches!(
        accept(&store, &key, &files, &receipt, &hash(&second)),
        Err(Failure::Refused(_))
    ));
    let dest = f.dest("restored");
    f.get(&receipt.key, &dest).unwrap();
    assert_eq!(fs::read(dest.join("lib.rlib")).unwrap(), b"another build");
}

#[test]
fn get_misses_and_refuses_untrusted_backends() {
    let f = Fixture::new();
    let (dir, receipt) = f.unit("unit");
    let dest = f.dest("out");
    assert!(matches!(f.get(&receipt.key, &dest), Err(Failure::Miss)));
    f.put(&dir).unwrap();
    assert!(matches!(
        get(
            &f.config,
            &f.trusted,
            "forge:blake3-bbbb",
            &receipt.key,
            &dest,
            None,
        ),
        Err(Failure::Refused(_))
    ));
    assert!(matches!(
        get(&f.config, &[], BACKEND, &receipt.key, &dest, None),
        Err(Failure::Refused(_))
    ));
    // A different trusted backend with the same unit key is a different entry.
    assert!(matches!(
        get(&f.config, &f.trusted, "other", &receipt.key, &dest, None),
        Err(Failure::Miss)
    ));
    assert!(matches!(
        f.get(&receipt.key, f.root.path()),
        Err(Failure::Internal(_))
    ));
    assert!(!dest.exists());
}

#[test]
fn restore_preserves_receipt_bytes_across_chunks_and_rejects_changed_whitespace() {
    let f = Fixture::new();
    let (dir, receipt) = f.unit("unit");
    let path = dir.join(RECEIPT);
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend(std::iter::repeat_n(b' ', 1 << 16));
    fs::write(&path, &bytes).unwrap();
    f.put(&dir).unwrap();
    let dest = f.dest("first");
    f.get(&receipt.key, &dest).unwrap();
    assert_eq!(fs::read(dest.join(RECEIPT)).unwrap(), bytes);

    let blob = Store::open(&f.config)
        .unwrap()
        .blob_path(blake3::hash(&bytes).to_hex().as_str());
    fs::set_permissions(&blob, fs::Permissions::from_mode(0o644)).unwrap();
    *bytes.last_mut().unwrap() = b'\n';
    fs::write(blob, bytes).unwrap();
    let dest = f.dest("second");
    assert!(matches!(f.get(&receipt.key, &dest), Err(Failure::Corrupt(_))));
    assert!(!dest.exists());
    assert!(matches!(f.get(&receipt.key, &dest), Err(Failure::Miss)));
}

#[test]
fn a_flipped_blob_byte_is_corrupt_writes_nothing_and_drops_the_entry() {
    let f = Fixture::new();
    let (dir, receipt) = f.unit("unit");
    f.put(&dir).unwrap();
    let blob = Store::open(&f.config)
        .unwrap()
        .blob_path(&receipt.outputs[0].blake3);
    fs::set_permissions(&blob, fs::Permissions::from_mode(0o644)).unwrap();
    let mut bytes = fs::read(&blob).unwrap();
    bytes[0] ^= 1; // same size, one bit changed: only a digest check can see it
    fs::write(&blob, bytes).unwrap();

    let dest = f.dest("out");
    let error = f.get(&receipt.key, &dest).unwrap_err();
    assert!(matches!(error, Failure::Corrupt(_)), "{error:?}");
    assert_eq!(error.exit(), 4);
    assert!(!dest.exists());
    let leftovers: Vec<_> = fs::read_dir(f.root.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        leftovers
            .iter()
            .all(|n| !n.to_string_lossy().contains("kache-tmp")),
        "{leftovers:?}"
    );
    // The poisoned entry was dropped: the next lookup is a plain miss.
    assert!(matches!(f.get(&receipt.key, &dest), Err(Failure::Miss)));
}

#[test]
fn an_index_that_refuses_writes_neither_fails_a_stored_put_nor_drops_an_entry() {
    let f = Fixture::new();
    let (dir, receipt) = f.unit("unit");
    let index = Store::open(&f.config).unwrap();
    let db = rusqlite::Connection::open(f.config.index_db_path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_flush BEFORE UPDATE OF durable ON entries
         BEGIN SELECT RAISE(ABORT, 'injected flush failure'); END;",
    )
    .unwrap();
    assert_eq!(f.put(&dir).unwrap(), Stored::New);
    assert_eq!(index.pending_durability().unwrap(), 1);

    db.execute_batch(
        "UPDATE entries SET last_accessed = '2000-01-01 00:00:00';
         CREATE TRIGGER refuse_stamp BEFORE UPDATE OF last_accessed ON entries
         BEGIN SELECT RAISE(ABORT, 'injected stamp failure'); END;",
    )
    .unwrap();
    let error = f.get(&receipt.key, &f.dest("refused")).unwrap_err();
    assert!(matches!(error, Failure::Internal(_)), "{error:?}");
    db.execute_batch("DROP TRIGGER refuse_stamp").unwrap();
    f.get(&receipt.key, &f.dest("restored")).unwrap();
}

#[test]
fn a_missing_blob_is_corrupt_not_a_hit() {
    let f = Fixture::new();
    let (dir, receipt) = f.unit("unit");
    f.put(&dir).unwrap();
    let blob = Store::open(&f.config)
        .unwrap()
        .blob_path(&receipt.outputs[3].blake3);
    fs::remove_file(blob).unwrap();
    let dest = f.dest("out");
    assert!(matches!(
        f.get(&receipt.key, &dest),
        Err(Failure::Corrupt(_))
    ));
    assert!(!dest.exists());
}

#[test]
fn stored_files_match_each_receipt_member_exactly_once() {
    let f = Fixture::new();
    let (dir, receipt) = f.unit("unit");
    f.put(&dir).unwrap();
    let store = Store::open(&f.config).unwrap();
    let mut meta = store.stored_meta(&cache_key(BACKEND, &receipt.key)).unwrap();
    let hash = blake3::hash(&fs::read(dir.join(RECEIPT)).unwrap()).to_hex();
    meta.files.reverse();
    assert!(files_match(&meta.files, &receipt, hash.as_str()));
    let tool = meta.files.iter().find(|file| file.name == "tool").unwrap().clone();
    for missing in ["lib.rlib", RECEIPT] {
        let mut duplicate = meta.clone();
        *duplicate.files.iter_mut().find(|file| file.name == missing).unwrap() = tool.clone();
        assert!(!files_match(&duplicate.files, &receipt, hash.as_str()), "{missing}");
    }
}

#[test]
fn store_eviction_reclaims_a_receipt_entry() {
    let f = Fixture::new();
    let (dir, receipt) = f.unit("unit");
    // The unit keeps its zero-byte output: it must not make the entry unreclaimable.
    f.put(&dir).unwrap();
    let store = Store::open(&f.config).unwrap();
    let key = cache_key(BACKEND, &receipt.key);
    assert_eq!(store.entry_count().unwrap(), 1);
    // Age it past the idle grace, as `kache gc --max-age` would find it.
    // The unit dir may share blocks with the blobs (reflink); eviction only
    // reclaims once the producer has dropped its copy, as Forge does after put.
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if fs::metadata(&path).unwrap().len() > 0 {
            store.remove_clone_for_test(&path); // a zero-byte file shares no blocks
        }
    }
    store.set_last_accessed_for_test(&key, "-48 hours");
    let stats = store.evict_older_than(1).unwrap();
    assert_eq!(stats.entries_evicted, 1, "{stats:?}");
    assert!(stats.bytes_freed > 0);
    assert_eq!(store.entry_count().unwrap(), 0);
    assert!(matches!(
        f.get(&receipt.key, &f.dest("out")),
        Err(Failure::Miss)
    ));
}

/// Writes a valid sample unit directory to $FKC_SAMPLE_UNIT (for scripted CLI runs).
/// Backend id is "forge:sample". Run with: cargo test -p kache --lib emit_sample_unit -- --ignored
#[test]
#[ignore]
fn emit_sample_unit() {
    let dir = PathBuf::from(std::env::var("FKC_SAMPLE_UNIT").expect("FKC_SAMPLE_UNIT"));
    let f = Fixture::new();
    let (src, mut receipt) = f.unit("unit");
    receipt.backend = "forge:sample".into();
    f.write_receipt(&src, &receipt);
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    fs::rename(&src, &dir)
        .or_else(|_| -> std::io::Result<()> {
            fs::create_dir(&dir)?;
            for e in fs::read_dir(&src)? {
                let e = e?;
                fs::copy(e.path(), dir.join(e.file_name()))?;
            }
            Ok(())
        })
        .unwrap();
    println!("key={}", receipt.key);
}
