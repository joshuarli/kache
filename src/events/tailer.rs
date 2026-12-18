//! Test-only readers of the event log: a record parser and the cursor
//! `EventTailer` that the rotation tests drive. Production readers read the
//! whole log; the rotation marker they interpret is documented on
//! `RotationMarker` in the parent module.

use super::*;

/// One parsed line of the event log, for the rotation tests' tail reader.
/// Existing [`BuildEvent`]-only readers keep their narrow view and skip
/// heartbeat lines by parse failure.
#[derive(Debug, Clone)]
pub(crate) enum EventRecord {
    // Boxed: BuildEvent is ~350 bytes vs the heartbeat's ~140 (clippy
    // large_enum_variant), and records are consumed one at a time.
    Build(Box<BuildEvent>),
    Heartbeat(HeartbeatEvent),
}

/// Parse one event-log line into whichever record type it is. Heartbeats are
/// tried first: a heartbeat line can never parse as a `BuildEvent` (missing
/// required fields), but the reverse must also never happen, which the
/// required `event` tag guarantees.
fn parse_event_line(line: &str) -> Option<EventRecord> {
    if let Ok(hb) = deser_json::from_str::<HeartbeatEvent>(line) {
        if hb.event == HEARTBEAT_EVENT_TAG {
            return Some(EventRecord::Heartbeat(hb));
        }
        return None;
    }
    deser_json::from_str::<BuildEvent>(line)
        .ok()
        .map(|e| EventRecord::Build(Box::new(e)))
}

/// Tail the event log, returning new events since the last known position.
/// Only the rotation tests read through this; production readers use the
/// whole-log functions below.
pub(crate) struct EventTailer {
    path: PathBuf,
    position: u64,
    /// Last rotation-marker generation this tailer reconciled its cursor with.
    generation: u64,
    file: Option<File>,
}

impl EventTailer {
    /// Start from the beginning.
    pub(crate) fn from_start(path: PathBuf) -> Self {
        let file = File::open(&path).ok();
        let generation = read_rotation_marker(&path)
            .map(|m| m.generation)
            .unwrap_or(0);
        EventTailer {
            path,
            position: 0,
            generation,
            file,
        }
    }

    /// Read new build events since last poll. Note that log rotation is lossy
    /// and may discard events that were never polled. Heartbeat lines are
    /// skipped — use [`EventTailer::poll_records`] for the mixed stream (all
    /// live consumers do; this narrow view is kept for the rotation/truncation
    /// tests and future builds-only consumers).
    pub(crate) fn poll(&mut self) -> Result<Vec<BuildEvent>> {
        Ok(self
            .poll_records()?
            .into_iter()
            .filter_map(|r| match r {
                EventRecord::Build(e) => Some(*e),
                EventRecord::Heartbeat(_) => None,
            })
            .collect())
    }

    /// Read all new records since last poll — build events AND heartbeats.
    pub(crate) fn poll_records(&mut self) -> Result<Vec<EventRecord>> {
        // Nothing was ever logged: don't create the lock sidecar in a
        // directory that doesn't exist yet.
        if let Some(parent) = self.path.parent()
            && !parent.exists()
        {
            return Ok(Vec::new());
        }

        // Hold the shared sidecar lock across the whole rotation-check → read
        // → cursor-update transaction: it excludes a
        // writer's in-progress append (a torn final line) and a rotation
        // landing between the rotation check and the read.
        let lock = open_log_lock(&self.path).context("opening event log lock")?;
        lock.lock_shared().context("locking event log for poll")?;
        let res = self.poll_records_locked();
        let _ = lock.unlock();
        res
    }

    fn poll_records_locked(&mut self) -> Result<Vec<EventRecord>> {
        if self.file.is_none() {
            match File::open(&self.path) {
                Ok(file) => self.file = Some(file),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(e.into()),
            }
        }

        // Rotation reconciliation, exact path first (#528): a single rotation
        // recorded by the marker maps the old cursor onto the new file — the
        // retained tail we already returned is skipped, retained-but-never-
        // delivered bytes are not.
        let mut handled_rotation = false;
        if let Some(marker) = read_rotation_marker(&self.path) {
            if marker.generation == self.generation + 1 {
                let dropped = marker.prev_len.saturating_sub(marker.retained_len);
                self.position = self
                    .position
                    .saturating_sub(dropped)
                    .min(marker.retained_len);
                self.generation = marker.generation;
                handled_rotation = true;
            } else if marker.generation != self.generation {
                // Missed more than one rotation: anything between the two
                // markers is unrecoverable, so restart from the head. May
                // re-deliver retained lines; never loses new ones.
                self.position = 0;
                self.generation = marker.generation;
                handled_rotation = true;
            }
        }

        // Identity fallback for rotations the marker can't vouch for (legacy
        // rotator, or a crash between the log replace and the marker write).
        let mut rotated = handled_rotation;
        if !handled_rotation && let Some(file) = &self.file {
            {
                use std::os::unix::fs::MetadataExt;
                if let Ok(m1) = file.metadata()
                    && let Ok(m2) = std::fs::metadata(&self.path)
                    && (m1.dev() != m2.dev() || m1.ino() != m2.ino())
                {
                    rotated = true;
                    self.position = 0;
                }
            }
        }

        if rotated {
            match File::open(&self.path) {
                Ok(file) => self.file = Some(file),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    self.file = None;
                    self.position = 0;
                    return Ok(Vec::new());
                }
                Err(e) => return Err(e.into()),
            }
        }

        let file = self.file.as_mut().unwrap();
        let file_len = file.metadata()?.len();

        if file_len < self.position {
            // File was truncated in place (no marker, same identity):
            // start from the beginning.
            self.position = 0;
        }

        if file_len <= self.position {
            return Ok(Vec::new());
        }

        file.seek(SeekFrom::Start(self.position))?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;

        let mut records = Vec::new();
        let mut consumed = 0usize;
        for chunk in buf.split_inclusive(|&b| b == b'\n') {
            if chunk.last() != Some(&b'\n') {
                // Unterminated tail: a short write the writer never completed.
                // Leave the cursor before it — consuming it here would lose
                // the event permanently if the line is completed later (#528).
                break;
            }
            consumed += chunk.len();
            // trim() drops the terminating newline along with any other
            // whitespace, so the chunk can be parsed as-is.
            let line = String::from_utf8_lossy(chunk);
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            match parse_event_line(line) {
                Some(record) => records.push(record),
                None => log::debug!("skipping invalid event line: {line}"),
            }
        }

        self.position += consumed as u64;
        Ok(records)
    }
}
