//! The files a native link read, kept with the entry that link produced.
//!
//! A row belongs to one generation of its entry: it carries the entry's
//! metadata hash, and is only served while the committed entry still has
//! that hash. Deleting the entry row deletes it too.

use rusqlite::{Connection, OptionalExtension, params};

/// One file a link read: its path as the linker named it, and the digest of
/// its content.
#[derive(Debug, Clone, PartialEq, Eq, deser::Serialize, deser::Deserialize)]
pub struct LinkReadInput {
    pub path: String,
    pub digest: String,
}

pub(crate) fn ensure_schema(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS link_read_sets (
            cache_key     TEXT PRIMARY KEY,
            metadata_hash TEXT NOT NULL,
            inputs        TEXT NOT NULL
        );
        CREATE TRIGGER IF NOT EXISTS link_read_sets_follow_entries
        AFTER DELETE ON entries
        BEGIN
            DELETE FROM link_read_sets WHERE cache_key = OLD.cache_key;
        END;",
    )
}

pub(crate) fn record(
    db: &Connection,
    cache_key: &str,
    metadata_hash: &str,
    inputs: &[LinkReadInput],
) -> anyhow::Result<()> {
    let encoded = deser_json::to_string(&inputs.to_vec())?;
    db.execute(
        "INSERT OR REPLACE INTO link_read_sets (cache_key, metadata_hash, inputs) VALUES (?1, ?2, ?3)",
        params![cache_key, metadata_hash, encoded],
    )?;
    Ok(())
}

/// The read set recorded with the committed entry `cache_key` whose metadata
/// hash is `metadata_hash`. `None` when there is none, or it does not decode.
pub(crate) fn lookup(
    db: &Connection,
    cache_key: &str,
    metadata_hash: &str,
) -> rusqlite::Result<Option<Vec<LinkReadInput>>> {
    let encoded: Option<String> = db
        .query_row(
            "SELECT l.inputs FROM link_read_sets l
             JOIN entries e ON e.cache_key = l.cache_key
             WHERE l.cache_key = ?1 AND l.metadata_hash = ?2
               AND e.metadata_hash = ?2 AND e.committed = 1",
            params![cache_key, metadata_hash],
            |row| row.get(0),
        )
        .optional()?;
    Ok(encoded.and_then(|encoded| deser_json::from_str(&encoded).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::open_index_db(&dir.path().join("index.db")).unwrap();
        (dir, db)
    }

    fn entry(db: &Connection, key: &str, metadata_hash: &str) {
        db.execute(
            "INSERT OR REPLACE INTO entries (cache_key, crate_name, metadata_hash, committed) VALUES (?1, 'linked', ?2, 1)",
            params![key, metadata_hash],
        )
        .unwrap();
    }

    fn inputs() -> Vec<LinkReadInput> {
        vec![
            LinkReadInput {
                path: "/sysroot/lib/libc.so".into(),
                digest: "a".repeat(64),
            },
            LinkReadInput {
                path: "obj/relative input.a".into(),
                digest: "b".repeat(64),
            },
        ]
    }

    #[test]
    fn a_read_set_is_served_only_with_the_generation_it_was_recorded_for() {
        let (_dir, db) = index();
        entry(&db, "key", "first");
        record(&db, "key", "first", &inputs()).unwrap();
        assert_eq!(lookup(&db, "key", "first").unwrap(), Some(inputs()));
        assert_eq!(lookup(&db, "key", "second").unwrap(), None);
        entry(&db, "key", "second");
        assert_eq!(
            lookup(&db, "key", "first").unwrap(),
            None,
            "a republished entry does not inherit the read set of the one it replaced"
        );
        db.execute(
            "UPDATE entries SET committed = 0 WHERE cache_key = 'key'",
            [],
        )
        .unwrap();
        record(&db, "key", "second", &inputs()).unwrap();
        assert_eq!(lookup(&db, "key", "second").unwrap(), None);
    }

    #[test]
    fn deleting_an_entry_deletes_its_read_set() {
        let (_dir, db) = index();
        entry(&db, "gone", "hash");
        entry(&db, "kept", "hash");
        record(&db, "gone", "hash", &inputs()).unwrap();
        record(&db, "kept", "hash", &inputs()).unwrap();
        db.execute("DELETE FROM entries WHERE cache_key = 'gone'", [])
            .unwrap();
        let rows: Vec<String> = db
            .prepare("SELECT cache_key FROM link_read_sets")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows, vec!["kept".to_string()]);
    }

    #[test]
    fn an_undecodable_read_set_is_not_served() {
        let (_dir, db) = index();
        entry(&db, "key", "hash");
        db.execute(
            "INSERT INTO link_read_sets (cache_key, metadata_hash, inputs) VALUES ('key', 'hash', 'not json')",
            [],
        )
        .unwrap();
        assert_eq!(lookup(&db, "key", "hash").unwrap(), None);
    }
}
