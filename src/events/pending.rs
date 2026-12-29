//! Events whose writer gave up on a busy log lock.
//!
//! A build waits a few milliseconds for the event log's lock and no longer.
//! An event that did not get it goes to a file of its own in
//! `events.jsonl.pending/`, which needs no lock: the name is unique and only
//! a file that ends in a newline counts. Readers of the log add these events
//! to what the log holds, and the next writer that gets the lock moves them
//! into the log. Both hold the log's lock while they look, so an event is
//! never seen in neither place.
use super::*;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicU64, Ordering};

/// What one append moves into the log at most, so a backlog cannot hold the
/// lock for long: every append moves more than the one event it adds, so the
/// backlog still shrinks.
const DRAIN_MAX_BYTES: usize = 256 * 1024;
const DRAIN_MAX_FILES: usize = 256;

/// How far back [`Backlog::skip_already_logged`] looks: the bytes one drain
/// appends plus a generous event of the writer's own.
const LOGGED_TAIL_BYTES: u64 = 2 * DRAIN_MAX_BYTES as u64;

/// An unfinished file this old belongs to a writer that died.
const UNFINISHED_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(300);

fn pending_dir(event_log_path: &Path) -> PathBuf {
    let mut path = event_log_path.as_os_str().to_owned();
    path.push(".pending");
    PathBuf::from(path)
}

/// Keep `line` beside the log for the next writer or reader. Takes no lock.
pub(super) fn defer(event_log_path: &Path, line: &str) -> Result<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let dir = pending_dir(event_log_path);
    fs::create_dir_all(&dir).context("creating the pending events directory")?;
    // The time sorts events by age, and also tells apart processes that share
    // a pid because they run in different containers.
    let name = format!(
        "{:020}-{}-{}.json",
        UtcTime::now().timestamp_nanos_opt().unwrap_or_default(),
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(dir.join(name))
        .context("creating a pending event")?;
    file.write_all(format!("{line}\n").as_bytes())
        .context("writing a pending event")
}

pub(super) fn exist(event_log_path: &Path) -> bool {
    fs::read_dir(pending_dir(event_log_path)).is_ok_and(|mut entries| entries.next().is_some())
}

/// Every complete pending event line, oldest first, without its newline.
/// For readers, which hold the shared lock and change nothing.
pub(super) fn read_all(event_log_path: &Path) -> Vec<Vec<u8>> {
    let mut paths = list(event_log_path, usize::MAX);
    paths.sort();
    paths.iter().filter_map(|path| read_complete(path)).collect()
}

fn list(event_log_path: &Path, max: usize) -> Vec<PathBuf> {
    fs::read_dir(pending_dir(event_log_path))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .take(max)
        .collect()
}

/// The event in `path`, or `None` while its writer has not finished it.
fn read_complete(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = fs::read(path).ok()?;
    (bytes.pop() == Some(b'\n')).then_some(bytes)
}

/// Pending events the holder of the exclusive lock is moving into the log.
#[derive(Default)]
pub(super) struct Backlog {
    lines: Vec<Vec<u8>>,
    paths: Vec<PathBuf>,
}

impl Backlog {
    /// The oldest pending events, up to one drain's worth. Call it with the
    /// exclusive lock held.
    pub(super) fn take(event_log_path: &Path) -> Self {
        let mut candidates = list(event_log_path, DRAIN_MAX_FILES);
        candidates.sort();
        let mut backlog = Self::default();
        let mut bytes = 0;
        for path in candidates {
            if bytes >= DRAIN_MAX_BYTES {
                break;
            }
            match read_complete(&path) {
                Some(line) => {
                    bytes += line.len();
                    backlog.lines.push(line);
                    backlog.paths.push(path);
                }
                None => remove_abandoned(&path),
            }
        }
        backlog
    }

    /// Drop the lines the log already ends with. A writer that died between
    /// appending a backlog and removing its files leaves them in both places.
    pub(super) fn skip_already_logged(&mut self, log: &mut File) -> Result<()> {
        if self.lines.is_empty() {
            return Ok(());
        }
        let len = log.metadata().context("statting event log")?.len();
        log.seek(SeekFrom::Start(len.saturating_sub(LOGGED_TAIL_BYTES)))
            .context("seeking in the event log tail")?;
        let mut tail = Vec::new();
        log.take(LOGGED_TAIL_BYTES)
            .read_to_end(&mut tail)
            .context("reading the event log tail")?;
        let logged: std::collections::HashSet<&[u8]> = tail.split(|&byte| byte == b'\n').collect();
        self.lines.retain(|line| !logged.contains(line.as_slice()));
        Ok(())
    }

    /// The lines to append, each with its newline.
    pub(super) fn bytes(&self) -> Vec<u8> {
        self.lines.iter().flat_map(|line| line.iter().copied().chain([b'\n'])).collect()
    }

    /// Remove the files once their events are in the log.
    pub(super) fn finish(self) {
        for path in self.paths {
            if let Err(error) = fs::remove_file(&path)
                && error.kind() != ErrorKind::NotFound
            {
                log::warn!("removing a logged pending event {}: {error}", path.display());
            }
        }
    }
}

fn remove_abandoned(path: &Path) {
    let age = fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok());
    if age.is_some_and(|age| age > UNFINISHED_MAX_AGE) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(name: &str) -> String {
        deser_json::to_string(&BuildEvent::new_for_test(name, EventResult::Miss)).unwrap()
    }

    fn names(log: &Path) -> Vec<String> {
        read_events(log).unwrap().into_iter().map(|event| event.crate_name).collect()
    }

    fn pending_files(log: &Path) -> Vec<PathBuf> {
        list(log, usize::MAX)
    }

    #[test]
    fn an_event_kept_before_the_log_exists_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        assert!(!exist(&log));
        assert!(names(&log).is_empty());
        assert!(!sidecar_lock_path(&log).exists(), "nothing to read takes no lock");
        defer(&log, &line("first")).unwrap();
        assert!(exist(&log));
        defer(&log, &line("second")).unwrap();
        assert_eq!(names(&log), ["first", "second"]);
        assert!(!log.exists(), "reading moves nothing");
    }

    #[test]
    fn an_unfinished_event_is_left_until_its_writer_must_be_dead() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        defer(&log, &line("whole")).unwrap();
        let unfinished = pending_dir(&log).join("00000000000000000000-1-0.json");
        fs::write(&unfinished, line("torn")).unwrap();
        fs::write(pending_dir(&log).join("00000000000000000000-1-1.json"), "").unwrap();
        assert_eq!(names(&log), ["whole"]);
        log_event(&log, &BuildEvent::new_for_test("own", EventResult::Miss)).unwrap();
        assert_eq!(names(&log), ["whole", "own"]);
        assert_eq!(pending_files(&log).len(), 2, "a live writer may still finish them");

        let old = std::time::SystemTime::now() - UNFINISHED_MAX_AGE * 2;
        for path in pending_files(&log) {
            filetime::set_file_mtime(&path, old.into()).unwrap();
        }
        log_event(&log, &BuildEvent::new_for_test("later", EventResult::Miss)).unwrap();
        assert_eq!(names(&log), ["whole", "own", "later"]);
        assert!(pending_files(&log).is_empty());
    }

    /// A writer killed after its append and before it removed the files.
    #[test]
    fn an_event_in_both_places_counts_once() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        defer(&log, &line("moved")).unwrap();
        defer(&log, &line("waiting")).unwrap();
        fs::write(&log, format!("{}\n{{\"crate_name\":\"tor", line_of(&log, "moved"))).unwrap();
        assert_eq!(names(&log), ["moved", "waiting"]);
        log_event(&log, &BuildEvent::new_for_test("own", EventResult::Miss)).unwrap();
        assert_eq!(names(&log), ["moved", "waiting", "own"]);
        assert!(pending_files(&log).is_empty());
    }

    fn line_of(log: &Path, name: &str) -> String {
        read_all(log)
            .into_iter()
            .map(|line| String::from_utf8(line).unwrap())
            .find(|line| line.contains(name))
            .unwrap()
    }

    #[test]
    fn one_append_moves_a_bounded_part_of_a_backlog() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        for index in 0..DRAIN_MAX_FILES + 10 {
            defer(&log, &line(&format!("kept-{index}"))).unwrap();
        }
        log_event(&log, &BuildEvent::new_for_test("own", EventResult::Miss)).unwrap();
        let left = pending_files(&log).len();
        assert!((10..DRAIN_MAX_FILES).contains(&left), "{left} events left");
        assert_eq!(names(&log).len(), DRAIN_MAX_FILES + 11);
        while exist(&log) {
            log_event(&log, &BuildEvent::new_for_test("own", EventResult::Miss)).unwrap();
        }
        let names = names(&log);
        let distinct: std::collections::HashSet<_> =
            names.iter().filter(|name| name.starts_with("kept-")).collect();
        assert_eq!(distinct.len(), DRAIN_MAX_FILES + 10);

        // Bytes bound it too, and an event larger than the bound still moves.
        for name in ["big-1", "big-2"] {
            let mut event = BuildEvent::new_for_test(name, EventResult::Miss);
            event.store_error = "x".repeat(DRAIN_MAX_BYTES);
            defer(&log, &deser_json::to_string(&event).unwrap()).unwrap();
        }
        log_event(&log, &BuildEvent::new_for_test("own", EventResult::Miss)).unwrap();
        assert_eq!(pending_files(&log).len(), 1);
    }

    /// Writers, a holder that keeps the lock past their budget and a reader
    /// together: every event ends up in the log once.
    #[test]
    fn concurrent_writers_lose_nothing_to_a_busy_lock() {
        const WRITERS: usize = 8;
        const EVENTS: usize = 40;
        let dir = tempfile::tempdir().unwrap();
        let log = &dir.path().join("events.jsonl");
        let done = &std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let (held_tx, held_rx) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let lock = open_log_lock(log).unwrap();
                while !done.load(Ordering::Relaxed) {
                    lock.lock().unwrap();
                    let _ = held_tx.send(());
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    lock.unlock().unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            });
            held_rx.recv().unwrap();
            let writers: Vec<_> = (0..WRITERS)
                .map(|writer| {
                    scope.spawn(move || {
                        for index in 0..EVENTS {
                            let name = format!("{writer}-{index}");
                            let event = BuildEvent::new_for_test(&name, EventResult::Miss);
                            log_event_for_build(log, &event).unwrap();
                            assert!(names(log).contains(&name), "{name} is visible at once");
                        }
                    })
                })
                .collect();
            let results: Vec<_> = writers.into_iter().map(|writer| writer.join()).collect();
            done.store(true, Ordering::Relaxed);
            for result in results {
                result.unwrap();
            }
        });
        let names = names(log);
        let distinct: std::collections::HashSet<_> = names.iter().collect();
        assert_eq!((names.len(), distinct.len()), (WRITERS * EVENTS, WRITERS * EVENTS));
    }
}
