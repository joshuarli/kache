use anyhow::{Context, Result};
use kache_core::time::UtcTime;
use deser::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

mod build_path;
use build_path::LogLock;
pub(crate) use build_path::{lock_for_build, recent_events_for_build};

pub use kache_protocol::{BuildEvent, EventResult, MissReason};

/// A liveness ping for an in-flight compile (kunobi-ninja/kache#131),
/// appended to the same `events.jsonl` stream by the wrapper's monitor thread
/// while a cache-miss compile runs. Gives non-TTY consumers (bench harnesses,
/// dashboards, CI parsers) the same "still compiling X" signal the optional
/// stderr heartbeat gives humans — TTY throttling (mach) can eat stderr, this
/// can't.
///
/// Wire compatibility is load-bearing: pre-heartbeat readers per-line
/// try-parse `BuildEvent` and silently skip lines that fail, and `BuildEvent`
/// tolerates unknown fields — so an `event: "heartbeat"` tag alone would NOT
/// stop an old reader from mis-parsing this line. What does is omission: this
/// struct deliberately carries none of `result`/`elapsed_ms`/`size`, the
/// `BuildEvent` fields with no serde default, so old readers fail the parse
/// and skip the line. Conversely `event` has no default here, so a
/// `BuildEvent` line can never mis-parse as a heartbeat.
///
/// `schema` is the heartbeat record's OWN version lineage (starting at
/// [`HEARTBEAT_SCHEMA`] = 1), independent of `BuildEvent::schema`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatEvent {
    /// Always [`HEARTBEAT_EVENT_TAG`] — the discriminator for jsonl consumers.
    pub event: String,
    pub ts: UtcTime,
    pub crate_name: String,
    /// Build tree/root, same derivation as [`BuildEvent::root`].
    #[deser(default, skip_serializing_if = String::is_empty)]
    pub root: String,
    /// PID of the compiler child being waited on.
    pub pid: u32,
    /// Seconds since the compiler child was spawned.
    pub elapsed_s: u64,
    /// Median historical compile time for this crate (see
    /// [`typical_compile_ms`]), when history exists.
    #[deser(default, skip_serializing_if = Option::is_none)]
    pub typical_s: Option<u64>,
    /// `typical_s - elapsed_s`, floored at zero — omitted with no history.
    #[deser(default, skip_serializing_if = Option::is_none)]
    pub eta_s: Option<u64>,
    #[deser(default)]
    pub schema: u32,
}

/// Discriminator value of [`HeartbeatEvent::event`].
pub const HEARTBEAT_EVENT_TAG: &str = "heartbeat";

/// Current [`HeartbeatEvent::schema`] version.
pub const HEARTBEAT_SCHEMA: u32 = 1;

/// One parsed line of the event log, for the rotation tests' tail reader.
/// Existing [`BuildEvent`]-only readers keep their narrow view and skip
/// heartbeat lines by parse failure.
#[derive(Debug, Clone)]
#[cfg(test)]
pub enum EventRecord {
    // Boxed: BuildEvent is ~350 bytes vs the heartbeat's ~140 (clippy
    // large_enum_variant), and records are consumed one at a time.
    Build(Box<BuildEvent>),
    Heartbeat(HeartbeatEvent),
}

/// Parse one event-log line into whichever record type it is. Heartbeats are
/// tried first: a heartbeat line can never parse as a `BuildEvent` (missing
/// required fields), but the reverse must also never happen, which the
/// required `event` tag guarantees.
#[cfg(test)]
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

/// Append one serialized JSON line under the exclusive sidecar lock — the
/// shared tail of [`log_event_for_build`] and [`log_heartbeat`], so every writer has the
/// same interleaving guarantee across concurrent wrapper processes.
fn append_log_line(event_log_path: &Path, line: String, lock_mode: LogLock) -> Result<()> {
    if let Some(parent) = event_log_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let lock = open_log_lock(event_log_path).context("opening event log lock")?;
    lock_mode.exclusive(&lock).context("locking event log")?;

    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(event_log_path)
        .context("opening event log")?;

    let write_result = (|| -> Result<()> {
        // A writer can die after a short write, leaving an unterminated JSON
        // fragment at EOF. Appending the next event straight onto it would
        // merge two records into one unparseable line, losing the VALID event
        // too. Terminate the abandoned fragment as its own (invalid, skipped)
        // record first (#528, cross-family review finding).
        if file.metadata().context("statting event log")?.len() != 0 {
            file.seek(SeekFrom::End(-1))
                .context("seeking to event log tail")?;
            let mut last = [0u8; 1];
            std::io::Read::read_exact(&mut file, &mut last)
                .context("reading event log tail byte")?;
            if last[0] != b'\n' {
                file.write_all(b"\n")
                    .context("terminating abandoned event fragment")?;
            }
        }

        let mut bytes = line.into_bytes();
        bytes.push(b'\n');
        file.write_all(&bytes).context("writing event to log")
    })();
    lock.unlock().context("unlocking event log")?;
    write_result
}

/// Append one JSON record to a JSONL log under the same exclusive sidecar lock
/// as the event log, for logs outside the event, summary and transfer set such
/// as the machine-level session records in the cache dir.
pub fn append_json_line<T: Serialize>(log_path: &Path, record: &T) -> Result<()> {
    let line = deser_json::to_string(record).context("serializing log record")?;
    append_log_line(log_path, line, LogLock::Wait)
}

/// Append a build event to the event log file.
/// Uses an exclusive sidecar file lock so concurrent wrapper processes cannot
/// interleave JSON lines.
#[cfg(test)]
pub fn log_event(event_log_path: &Path, event: &BuildEvent) -> Result<()> {
    append_log_line(
        event_log_path,
        deser_json::to_string(event).context("serializing event")?,
        LogLock::Wait,
    )
}

/// Append optional build telemetry with a bounded wait for the sidecar lock.
pub(crate) fn log_event_for_build(event_log_path: &Path, event: &BuildEvent) -> Result<()> {
    append_log_line(
        event_log_path,
        deser_json::to_string(event).context("serializing event")?,
        LogLock::Build,
    )
}

/// Append a heartbeat line to the event log (kunobi-ninja/kache#131).
pub fn log_heartbeat(event_log_path: &Path, event: &HeartbeatEvent) -> Result<()> {
    append_log_line(
        event_log_path,
        deser_json::to_string(event).context("serializing heartbeat")?,
        LogLock::Build,
    )
}

/// Number of most-recent samples the typical-time median is computed over.
const TYPICAL_WINDOW: usize = 20;

/// Median compile cost (ms) for `crate_name` from the recent event log — the
/// "typical: 7m51s" / ETA input for heartbeats (kunobi-ninja/kache#131).
///
/// Reads at most 256 KiB of recent complete records, parsing outside the lock.
/// Callers invoke this lazily on the
/// FIRST heartbeat tick, never at spawn: only compiles already running longer
/// than one cadence (default 30 s) pay the read, so a cold build with hundreds
/// of fast misses performs no scans at all. Uses the last [`TYPICAL_WINDOW`]
/// events with a recorded compile cost for the crate, dropping samples more
/// than 3σ from the window median (a one-off `-j1` or thermally-throttled
/// build must not wreck the estimate).
pub fn typical_compile_ms(event_log_path: &Path, crate_name: &str, root: &str) -> Option<u64> {
    let events = recent_events_for_build(event_log_path).ok()?;
    let samples: Vec<u64> = events
        .iter()
        // Only real compiles in the SAME build tree: hits merely repeat the
        // stored cost (biasing the median toward one old measurement), and a
        // same-named crate in another workspace is different code entirely
        // (cross-family review finding).
        .filter(|e| {
            e.crate_name == crate_name
                && e.root == root
                && e.compile_time_ms > 0
                && matches!(e.result, EventResult::Miss | EventResult::Dup)
        })
        .map(|e| e.compile_time_ms)
        .collect();
    let window = &samples[samples.len().saturating_sub(TYPICAL_WINDOW)..];
    let center = median(window)?;
    let n = window.len() as f64;
    let mean = window.iter().sum::<u64>() as f64 / n;
    let sigma = (window
        .iter()
        .map(|&s| {
            let d = s as f64 - mean;
            d * d
        })
        .sum::<f64>()
        / n)
        .sqrt();
    let kept: Vec<u64> = window
        .iter()
        .copied()
        .filter(|&s| sigma == 0.0 || (s as f64 - center as f64).abs() <= 3.0 * sigma)
        .collect();
    median(&kept)
}

/// Median of a non-empty slice (`None` when empty). Even-length slices take
/// the lower-middle element — stability over precision for ETA display.
fn median(samples: &[u64]) -> Option<u64> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    Some(sorted[(sorted.len() - 1) / 2])
}

/// Read all events from the event log.
pub fn read_events(event_log_path: &Path) -> Result<Vec<BuildEvent>> {
    Ok(read_events_and(event_log_path, || ())?.0)
}

/// Read all events from the event log, and call `also` under the same shared
/// lock. A rotation replaces the log under the exclusive lock before it folds
/// the dropped events into the savings ledger, so reading the ledger in
/// `also` never sees an event in both.
pub fn read_events_and<T>(
    event_log_path: &Path,
    also: impl FnOnce() -> T,
) -> Result<(Vec<BuildEvent>, T)> {
    if !event_log_path.exists() {
        return Ok((Vec::new(), also()));
    }

    let lock = open_log_lock(event_log_path).context("opening event log lock")?;
    lock.lock_shared().context("locking event log for read")?;

    let file = File::open(event_log_path).context("opening event log")?;
    let reader = BufReader::new(&file);
    let mut events = Vec::new();

    for line in reader.split(b'\n') {
        let line = line?;
        match deser_json::from_slice::<BuildEvent>(&line) {
            Ok(event) => events.push(event),
            Err(e) => {
                log::debug!("skipping invalid event line: {}", e);
            }
        }
    }

    let extra = also();
    lock.unlock().context("unlocking event log")?;
    Ok((events, extra))
}

/// Read events since a given timestamp: the archived segments a rotation
/// moved out of the log that reach `since` ([`archive_dropped_events`]),
/// then the log itself.
///
/// The archive is read first. A rotation drops lines from the log before it
/// archives them, so a rotation between the two reads can only leave its
/// lines out of this answer, never count them twice.
pub fn read_events_since(event_log_path: &Path, since: UtcTime) -> Result<Vec<BuildEvent>> {
    let mut events = Vec::new();
    for segment in archive_segments_since(event_log_path, since) {
        let before = events.len();
        let loaded = read_segment(&segment.path).and_then(|records| {
            for event in records {
                let event = event?;
                if event.ts >= since {
                    events.push(event);
                }
            }
            Ok(())
        });
        if let Err(error) = loaded {
            events.truncate(before);
            log::debug!(
                "skipping unreadable event archive {}: {error:#}",
                segment.path.display()
            );
        }
    }
    let all = read_events(event_log_path)?;
    events.extend(all.into_iter().filter(|e| e.ts >= since));
    let mut updates = Vec::new();
    events.retain(|event| {
        if event.publication_update {
            updates.push(event.clone());
            false
        } else {
            true
        }
    });
    if !updates.is_empty() {
        let indexes: std::collections::HashMap<_, _> = events.iter().enumerate().map(|(index, event)| {
            ((event.ts, event.publication_id.clone(), event.cache_key.clone(), event.crate_name.clone()), index)
        }).collect();
        for update in updates {
            let identity = (update.ts, update.publication_id.clone(), update.cache_key.clone(), update.crate_name.clone());
            if let Some(&index) = indexes.get(&identity) {
                let event = &mut events[index];
                if event.store_error.is_empty() && !event.publication_succeeded && event.store_output_blobs == 0 {
                    event.store_error = update.store_error;
                    event.store_output_blobs = update.store_output_blobs;
                    event.store_duplicate_blobs = update.store_duplicate_blobs;
                    event.store_new_blobs = update.store_new_blobs;
                    event.store_handed_off = update.store_handed_off;
                    event.daemon_store_ms = update.daemon_store_ms;
                }
                event.store_retries += update.store_retries;
            } else {
                events.push(update);
            }
        }
    }
    for event in &mut events {
        if event.result == EventResult::Miss && event.skip_reason == "peer-already-committed" {
            event.result = EventResult::Passthrough;
            event.passthrough_reason = event.skip_reason.clone();
        }
    }
    Ok(events)
}

/// [`compute_stats`] of [`read_events_since`], without reading again the
/// archived segments that lie wholly inside the window each time: their
/// stats are kept for recent windows (a busy day archives hundreds of MiB).
/// Segments never change
/// once written, so a total over the same segments is the same total; a new
/// segment is added to it, and when one leaves the window the total is made
/// again. The segment the window starts in, and the log, are read each time.
pub fn event_stats_since(event_log_path: &Path, since: UtcTime) -> Result<EventStats> {
    static MEMO: std::sync::Mutex<InsideStatsMemo> = std::sync::Mutex::new(Vec::new());
    event_stats_since_with_memo(event_log_path, since, &MEMO)
}

fn event_stats_since_with_memo(
    event_log_path: &Path,
    since: UtcTime,
    memo: &std::sync::Mutex<InsideStatsMemo>,
) -> Result<EventStats> {
    // A segment's times are whole seconds: one whose oldest event is in the
    // window's first second may still hold an event before `since`.
    let (inside, edge): (Vec<_>, Vec<_>) = archive_segments_since(event_log_path, since)
        .into_iter()
        .partition(|segment| segment.oldest > since.timestamp());
    let archive_dir = event_archive_dir(event_log_path);
    let (mut archive, names) = memoized_inside_stats(memo, archive_dir.clone(), &inside);
    let mut stats = archive.clone();
    let mut readable_edge = Vec::new();
    for segment in &edge {
        match segment_stats_onto(stats.clone(), &segment.path, Some(since)) {
            Ok(updated) => {
                stats = updated;
                readable_edge.push(segment);
            }
            Err(error) => log::debug!("skipping unreadable event archive {}: {error:#}", segment.path.display()),
        }
    }
    let live: Vec<_> = read_events(event_log_path)?.into_iter()
        .filter(|event| event.ts >= since).collect();
    stats = accumulate_stats_onto(stats, &live);
    archive.publication_events.retain(|key, publication| {
        !publication.updates.is_empty() || stats.publication_events.get(key)
            .is_some_and(|current| !current.updates.is_empty())
    });
    let missing: std::collections::HashSet<_> = stats.publication_events.iter()
        .filter(|(_, publication)| !publication.updates.is_empty() && publication.base.is_none())
        .map(|(key, _)| key.clone()).collect();
    if !missing.is_empty() {
        for segment in readable_edge {
            if missing.iter().all(|key| stats.publication_events[key].base.is_some()) { break; }
            let records = read_segment(&segment.path)
                .with_context(|| format!("resolving publication in {}", segment.path.display()))?;
            for record in records {
                let event = record.with_context(|| format!("resolving publication in {}", segment.path.display()))?;
                if event.ts >= since && !event.publication_update && !event.publication_id.is_empty() {
                    let key = publication_key(&event);
                    if missing.contains(&key) {
                        stats.publication_events.get_mut(&key).unwrap().base = Some(publication_base(&event));
                    }
                }
            }
        }
    }
    let unresolved: std::collections::HashSet<_> = missing.into_iter()
        .filter(|key| {
            let publication = &stats.publication_events[key];
            publication.base.is_none() && !publication.searched_inside
        }).collect();
    if !unresolved.is_empty() {
        for segment in &inside {
            if unresolved.iter().all(|key| stats.publication_events[key].base.is_some()) {
                break;
            }
            let records = read_segment(&segment.path)
                .with_context(|| format!("resolving publication in {}", segment.path.display()))?;
            for record in records {
                let event = record.with_context(|| format!("resolving publication in {}", segment.path.display()))?;
                if !event.publication_update && !event.publication_id.is_empty() {
                    let key = publication_key(&event);
                    if unresolved.contains(&key) {
                        stats.publication_events.get_mut(&key).unwrap().base = Some(publication_base(&event));
                    }
                }
            }
        }
        for key in unresolved {
            let resolved = stats.publication_events.get_mut(&key).unwrap();
            resolved.searched_inside = true;
            let cached = archive.publication_events.entry(key).or_default();
            cached.base = resolved.base;
            cached.searched_inside = resolved.searched_inside;
        }
    }
    let mut memo = memo.lock().unwrap_or_else(|p| p.into_inner());
    remember_stats(&mut memo, archive_dir, names, archive);
    Ok(finalize_publications(stats))
}

/// Recent archive/window totals. Keeping several windows prevents repeated
/// stats requests over different windows from evicting each other's totals.
type InsideStatsMemo = Vec<(PathBuf, Vec<String>, EventStats)>;
const EVENT_STATS_MEMO_WINDOWS: usize = 4;

/// Do file I/O outside the shared memo lock. Concurrent stats requests may
/// decode the same new segment, but cannot block each other's cached reads.
fn memoized_inside_stats(
    memo: &std::sync::Mutex<InsideStatsMemo>,
    dir: PathBuf,
    inside: &[ArchiveSegment],
) -> (EventStats, Vec<String>) {
    let mut snapshot = memo.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let stats = inside_segments_stats(&mut snapshot, dir, inside);
    let (dir, names, total) = snapshot.pop().expect("inside stats records its window");
    remember_stats(
        &mut memo.lock().unwrap_or_else(|p| p.into_inner()),
        dir,
        names.clone(),
        total,
    );
    (stats, names)
}

/// Reuse the largest cached subset, then read only the missing segments.
/// Failed reads never enter the cached name set, so the next call retries them.
fn inside_segments_stats(
    memo: &mut InsideStatsMemo,
    dir: PathBuf,
    inside: &[ArchiveSegment],
) -> EventStats {
    let wanted: std::collections::HashSet<&str> =
        inside.iter().map(|segment| segment.name.as_str()).collect();
    let (mut names, mut stats) = memo
        .iter()
        .filter(|(memo_dir, names, _)| {
            memo_dir == &dir && names.iter().all(|name| wanted.contains(name.as_str()))
        })
        .max_by_key(|(_, names, _)| names.len())
        .map(|(_, names, stats)| (names.clone(), stats.clone()))
        .unwrap_or_default();
    for segment in inside {
        if names.contains(&segment.name) {
            continue;
        }
        for publication in stats.publication_events.values_mut() {
            if publication.base.is_none() { publication.searched_inside = false; }
        }
        match segment_stats_onto(stats.clone(), &segment.path, None) {
            Ok(updated) => {
                stats = updated;
                names.push(segment.name.clone());
            }
            Err(error) => log::debug!(
                "skipping unreadable event archive {}: {error:#}",
                segment.path.display()
            ),
        }
    }
    names.sort();
    remember_stats(memo, dir, names, stats.clone());
    stats
}

fn remember_stats(memo: &mut InsideStatsMemo, dir: PathBuf, names: Vec<String>, stats: EventStats) {
    memo.retain(|(memo_dir, memo_names, _)| memo_dir != &dir || memo_names != &names);
    memo.push((dir, names, stats));
    if memo.len() > EVENT_STATS_MEMO_WINDOWS {
        memo.remove(0);
    }
}

fn segment_stats_onto(
    mut stats: EventStats,
    path: &Path,
    since: Option<UtcTime>,
) -> Result<EventStats> {
    for event in read_segment(path)? {
        let event = event?;
        if since.is_none_or(|since| event.ts >= since) {
            stats = accumulate_stats_onto(stats, std::slice::from_ref(&event));
        }
    }
    Ok(stats)
}

/// How long archived events are kept: past the 24 h every windowed command
/// uses by default, and a week for `--since 7d`.
const EVENT_ARCHIVE_MAX_AGE_SECS: i64 = 8 * 24 * 3600;

/// The most the archive holds, compressed. Build events compress about
/// tenfold, so a busy machine's week fits; past this the oldest segments go.
const EVENT_ARCHIVE_MAX_BYTES: u64 = 512 << 20;

/// The directory beside the event log that holds the events rotations moved
/// out of it: `events.jsonl` keeps them in `events.jsonl.archive/`.
pub fn event_archive_dir(event_log_path: &Path) -> PathBuf {
    let mut name = event_log_path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".archive");
    event_log_path.with_file_name(name)
}

/// One archived segment: `<newest>-<oldest>-<pid>-<nanos>.jsonl.zst`, the
/// unix seconds of its newest and oldest events first.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ArchiveSegment {
    newest: i64,
    oldest: i64,
    name: String,
    path: PathBuf,
}

/// The newest and oldest event times a segment's name records.
fn archive_segment_span(name: &str) -> Option<(i64, i64)> {
    let mut fields = name.strip_suffix(".jsonl.zst")?.split('-');
    let newest = fields.next()?.parse().ok()?;
    let oldest = fields.next()?.parse().ok()?;
    Some((newest, oldest))
}

/// The archive's segments, oldest first.
fn archive_segments(event_log_path: &Path) -> Vec<ArchiveSegment> {
    let Ok(entries) = fs::read_dir(event_archive_dir(event_log_path)) else {
        return Vec::new();
    };
    let mut segments: Vec<ArchiveSegment> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let (newest, oldest) = archive_segment_span(&name)?;
            Some(ArchiveSegment {
                newest,
                oldest,
                path: entry.path(),
                name,
            })
        })
        .collect();
    segments.sort();
    segments
}

/// The segments with an event at or after `since`, oldest first. The others
/// are never opened.
fn archive_segments_since(event_log_path: &Path, since: UtcTime) -> Vec<ArchiveSegment> {
    let mut segments = archive_segments(event_log_path);
    segments.retain(|segment| segment.newest >= since.timestamp());
    segments
}

/// Decode one JSON record at a time. I/O and frame errors remain visible so
/// callers can discard a partial segment and retry instead of caching zero.
fn read_segment(path: &Path) -> Result<impl Iterator<Item = Result<BuildEvent>>> {
    use std::io::BufRead;

    let file = std::fs::File::open(path).context("opening event archive")?;
    let decoder =
        zstd::stream::read::Decoder::new(file).context("opening event archive decoder")?;
    Ok(std::io::BufReader::new(decoder)
        .split(b'\n')
        .filter_map(|line| match line {
            Ok(line) => deser_json::from_slice::<BuildEvent>(&line).ok().map(Ok),
            Err(error) => Some(Err(error.into())),
        }))
}

/// Keep the event lines a rotation dropped (kache `stats --since` used to see
/// only what was left in the log: at 64 MiB, a busy machine's last few hours
/// of a 24 h window). One zstd segment per rotation, written whole and
/// renamed into place so readers never see half of one; then segments older
/// than [`EVENT_ARCHIVE_MAX_AGE_SECS`] go, and the oldest beyond
/// [`EVENT_ARCHIVE_MAX_BYTES`].
fn archive_dropped_events(
    event_log_path: &Path,
    dropped: &[&str],
    now: UtcTime,
) -> Result<()> {
    #[derive(Deserialize)]
    struct TsOnly {
        ts: UtcTime,
    }
    let times: Vec<i64> = dropped
        .iter()
        .filter_map(|line| deser_json::from_str::<TsOnly>(line.trim_end()).ok())
        .map(|event| event.ts.timestamp())
        .collect();
    let (Some(newest), Some(oldest)) = (times.iter().max(), times.iter().min()) else {
        return Ok(());
    };
    let dir = event_archive_dir(event_log_path);
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let compressed =
        zstd::encode_all(dropped.concat().as_bytes(), 3).context("compressing rotated events")?;
    let name = format!(
        "{newest:011}-{oldest:011}-{}-{}.jsonl.zst",
        std::process::id(),
        now.timestamp_nanos_opt().unwrap_or_default()
    );
    crate::atomic::atomic_replace(&dir.join(name), &compressed)
        .context("writing an event archive segment")?;
    prune_event_archive(
        event_log_path,
        now,
        EVENT_ARCHIVE_MAX_AGE_SECS,
        EVENT_ARCHIVE_MAX_BYTES,
    );
    Ok(())
}

/// Remove expired segments, then the oldest ones until the archive fits its
/// byte budget. A single oversized or expired segment is not an exception.
fn prune_event_archive(
    event_log_path: &Path,
    now: UtcTime,
    max_age_secs: i64,
    max_bytes: u64,
) {
    let segments: Vec<(ArchiveSegment, u64)> = archive_segments(event_log_path)
        .into_iter()
        .filter_map(|segment| {
            let len = fs::metadata(&segment.path).ok()?.len();
            Some((segment, len))
        })
        .collect();
    let cutoff = now.timestamp().saturating_sub(max_age_secs);
    let mut total: u64 = segments.iter().map(|(_, len)| len).sum();
    for (segment, len) in &segments {
        if (segment.newest < cutoff || total > max_bytes) && fs::remove_file(&segment.path).is_ok()
        {
            total -= len;
        }
    }
}

/// Rotation marker sidecar (kunobi-ninja/kache#528): written by
/// [`rotate_log_impl`] under the exclusive sidecar lock, read back under the
/// shared lock. A byte position alone cannot distinguish the retained old
/// lines at the head of a rotated file from newly appended ones; the marker
/// records enough to map an old cursor onto the new file exactly.
#[derive(Serialize, Deserialize)]
struct RotationMarker {
    /// Monotonic rotation count. The pre-marker state is generation 0.
    generation: u64,
    /// Byte length of the log at the moment it was rotated.
    prev_len: u64,
    /// Byte length of the retained tail the rotated log was replaced with.
    retained_len: u64,
    /// The build session this rotation had to cut into because the session
    /// alone outgrew the retention cap; reports on it are incomplete
    /// (kunobi-ninja/kache#1209). Absent when the whole session was kept.
    #[deser(default, skip_serializing_if = Option::is_none)]
    cut_session: Option<String>,
}

fn rotation_marker_path(log_path: &Path) -> PathBuf {
    let mut os = log_path.as_os_str().to_owned();
    os.push(".rotation");
    PathBuf::from(os)
}

fn read_rotation_marker(log_path: &Path) -> Option<RotationMarker> {
    let content = fs::read_to_string(rotation_marker_path(log_path)).ok()?;
    deser_json::from_str(&content).ok()
}

/// Tail the event log, returning new events since the last known position.
/// Only the rotation tests read through this; production readers use the
/// whole-log functions below.
#[cfg(test)]
pub struct EventTailer {
    path: PathBuf,
    position: u64,
    /// Last rotation-marker generation this tailer reconciled its cursor with.
    generation: u64,
    file: Option<File>,
}

#[cfg(test)]
impl EventTailer {
    /// Start from the beginning.
    #[cfg(test)]
    pub fn from_start(path: PathBuf) -> Self {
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
    #[cfg(test)]
    pub fn poll(&mut self) -> Result<Vec<BuildEvent>> {
        Ok(self
            .poll_records()?
            .into_iter()
            .filter_map(|r| match r {
                EventRecord::Build(e) => Some(*e),
                EventRecord::Heartbeat(_) => None,
            })
            .collect())
    }

    /// Read all new records since last poll — build events AND heartbeats
    /// (kunobi-ninja/kache#131).
    #[cfg(test)]
    pub fn poll_records(&mut self) -> Result<Vec<EventRecord>> {
        // Nothing was ever logged: don't create the lock sidecar in a
        // directory that doesn't exist yet.
        if let Some(parent) = self.path.parent()
            && !parent.exists()
        {
            return Ok(Vec::new());
        }

        // Hold the shared sidecar lock across the whole rotation-check → read
        // → cursor-update transaction (kunobi-ninja/kache#528): it excludes a
        // writer's in-progress append (a torn final line) and a rotation
        // landing between the rotation check and the read.
        let lock = open_log_lock(&self.path).context("opening event log lock")?;
        lock.lock_shared().context("locking event log for poll")?;
        let res = self.poll_records_locked();
        let _ = lock.unlock();
        res
    }

    #[cfg(test)]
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

/// Where a rotated log's retained suffix starts, and the build session it
/// had to cut into, if any.
#[derive(Debug, PartialEq, Eq)]
struct RetainedSuffix {
    start: usize,
    cut_session: Option<String>,
}

/// The most a rotation keeps for the build in progress beyond its usual
/// `keep_lines`: half the size that triggers rotation. Keeping less than
/// the trigger means the next writes append instead of rotating again, so a
/// large build does not reread and rewrite the whole log on every event.
fn retention_cap(max_size: u64) -> u64 {
    max_size / 2
}

/// Choose the suffix of `lines` a rotation keeps (kunobi-ninja/kache#1209).
///
/// The usual rule first: the last `keep_lines` lines, trimmed from the
/// front until they fit in `max_size`. Then, if the newest line's build
/// session started earlier than that, the suffix reaches back to its first
/// line, as far as [`retention_cap`] allows, so a report on the build in
/// progress sees all of it. It is always a suffix: the tailer maps its
/// cursor onto the rotated file assuming the kept bytes are the old file's
/// last bytes (#528). When the cap stops it short of the session's start,
/// the session is named so the report can say it is incomplete.
fn retained_suffix(lines: &[&str], keep_lines: usize, max_size: u64) -> RetainedSuffix {
    // `suffix[i]` is the byte length of `lines[i..]`, computed once so both
    // searches below stay linear in the size of the log.
    let mut suffix = vec![0u64; lines.len() + 1];
    for (i, line) in lines.iter().enumerate().rev() {
        suffix[i] = suffix[i + 1] + line.len() as u64;
    }
    let bytes_from = |start: usize| suffix[start];
    // The last `keep_lines` lines, trimmed from the front to fit; the newest
    // line stays even when it alone is over the size.
    let by_count = lines.len().saturating_sub(keep_lines);
    let newest = lines.len().saturating_sub(1);
    let mut start = (by_count..newest)
        .find(|&from| bytes_from(from) <= max_size)
        .unwrap_or(newest.max(by_count));
    let session = lines.last().and_then(|line| line_session(line));
    let session_start = session.as_deref().and_then(|session| {
        let needle = session_needle(session);
        lines.iter().position(|line| line.contains(&needle))
    });
    if let Some(first) = session_start {
        // The earliest line from the session's start that keeps the suffix
        // within the cap; an empty range (session already inside) keeps it.
        let cap = retention_cap(max_size);
        start = (first..start)
            .find(|&from| bytes_from(from) <= cap)
            .unwrap_or(start);
    }
    let cut_session = match (session, session_start) {
        (Some(session), Some(first)) if first < start => Some(session),
        _ => None,
    };
    RetainedSuffix { start, cut_session }
}

/// The build session an event log line belongs to, when it names one.
fn line_session(line: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct SessionOnly {
        #[deser(default)]
        session_id: String,
    }
    let parsed: SessionOnly = deser_json::from_str(line.trim_end()).ok()?;
    (!parsed.session_id.is_empty()).then_some(parsed.session_id)
}

/// The exact JSON text of a `session_id` field, for a substring scan that
/// skips parsing every line of a large log.
fn session_needle(session: &str) -> String {
    format!(
        "\"session_id\":{}",
        deser_json::to_string(session).unwrap_or_default()
    )
}

/// The build session the log's last rotation cut into, if it did.
pub fn session_cut_by_rotation(event_log_path: &Path) -> Option<String> {
    read_rotation_marker(event_log_path)?.cut_session
}

/// Rotate the event log if it exceeds the max size, keeping the build in
/// progress (see [`retained_suffix`]).
///
/// `fold` receives the complete lines the rotation drops, after the log has
/// been replaced and its lock released, so concurrent appends do not wait on
/// the fold. A failed fold is logged; the rotation stands.
fn rotate_log_impl(
    log_path: &Path,
    max_size: u64,
    keep_lines: usize,
    log_label: &str,
    lock_mode: LogLock,
    fold: impl FnOnce(&[&str]) -> Result<()>,
) -> Result<()> {
    if !log_path.exists() {
        return Ok(());
    }

    // Lock-free stat gate to keep the hot path cheap when rotation is not needed.
    if let Ok(meta) = fs::metadata(log_path)
        && meta.len() <= max_size
    {
        return Ok(());
    }

    // 1. Acquire the lock before querying metadata or reading
    let lock = open_log_lock(log_path).context("opening log lock")?;
    lock_mode
        .exclusive(&lock)
        .context("locking log for rotation")?;

    // The dropped lines, for the fold after the lock is released.
    let res = (|| -> Result<Option<String>> {
        let meta = fs::metadata(log_path)?;
        if meta.len() <= max_size {
            return Ok(None);
        }

        // Clean up stale temp files in the same directory (older than 5 minutes)
        if let Some(parent) = log_path.parent()
            && let Some(file_prefix) = log_path.file_name().and_then(|n| n.to_str())
        {
            let _ = crate::atomic::cleanup_temp_files(
                parent,
                file_prefix,
                std::time::Duration::from_secs(300),
            );
        }

        let content = fs::read_to_string(log_path)?;
        // Only complete (newline-terminated) records participate in rotation,
        // and their raw bytes are preserved verbatim: the tailer's cursor
        // mapping assumes the retained tail is a byte-exact suffix of the
        // first `prev_len` bytes, which `lines()` + rejoin would break for an
        // unterminated final fragment or CRLF content (#528, cross-family
        // review finding). An abandoned fragment is unrecoverable either way
        // and must not perturb the offsets of complete records.
        let complete_len = content.rfind('\n').map_or(0, |i| i + 1);
        let lines: Vec<&str> = content[..complete_len].split_inclusive('\n').collect();
        let retained = retained_suffix(&lines, keep_lines, max_size);
        let kept = &lines[retained.start..];

        let output = kept.concat();
        crate::atomic::atomic_replace(log_path, output.as_bytes())
            .context("writing and replacing log file atomically")?;
        let dropped = lines[..retained.start].concat();

        // Record the rotation so tailers can map their cursor onto the new
        // file instead of re-delivering the retained tail (#528). Written
        // after the replace: if we crash in between, tailers fall back to
        // the identity check (duplicates at worst, never loss). `prev_len`
        // counts only the complete records, matching the cursor's maximum —
        // the tailer never consumes an unterminated tail.
        let marker = RotationMarker {
            generation: read_rotation_marker(log_path)
                .map(|m| m.generation)
                .unwrap_or(0)
                + 1,
            prev_len: complete_len as u64,
            retained_len: output.len() as u64,
            cut_session: retained.cut_session,
        };
        if let Ok(json) = deser_json::to_string(&marker) {
            let _ = crate::atomic::atomic_replace(&rotation_marker_path(log_path), json.as_bytes());
        }

        log::info!(
            "rotated {}: kept {} of {} lines",
            log_label,
            kept.len(),
            lines.len()
        );
        Ok(Some(dropped))
    })();

    let _ = lock.unlock();
    // After the replace: a crash before the fold loses these lines from the
    // ledger rather than counting them twice. A reader between the two sees
    // them in neither, briefly, never in both.
    if let Some(dropped) = res? {
        let lines: Vec<&str> = dropped.split_inclusive('\n').collect();
        if let Err(e) = fold(&lines) {
            log::warn!("folding rotated {log_label} lines: {e:#}");
        }
    }
    Ok(())
}

/// Rotate the event log if it exceeds the max size, keeping at least the
/// last `keep_lines` lines and the build session in progress.
pub fn rotate_if_needed(event_log_path: &Path, max_size: u64, keep_lines: usize) -> Result<()> {
    rotate_log_impl(
        event_log_path,
        max_size,
        keep_lines,
        "event log",
        LogLock::Wait,
        |_| Ok(()),
    )
}

/// [`rotate_if_needed`] for the build event log: the events a rotation drops
/// are added to the savings ledger in `cache_dir`, so lifetime totals
/// outlive the log.
pub fn rotate_events_if_needed(
    event_log_path: &Path,
    max_size: u64,
    keep_lines: usize,
    cache_dir: &Path,
) -> Result<()> {
    if !matches!(fs::metadata(event_log_path), Ok(meta) if meta.len() > max_size) {
        return Ok(());
    }
    // Acquire the ledger before removing any events. If bookkeeping is busy,
    // leave the log intact and let a later wrapper retry the rotation.
    let fold = crate::savings::prepare_rotation_fold(cache_dir)?;
    rotate_log_impl(
        event_log_path,
        max_size,
        keep_lines,
        "event log",
        LogLock::Build,
        |dropped| {
            if let Err(e) = archive_dropped_events(event_log_path, dropped, UtcTime::now()) {
                log::warn!("archiving rotated events: {e:#}");
            }
            fold(dropped)
        },
    )
}

// ── Transfer log ────────────────────────────────────────────────────────────

use crate::daemon::TransferEvent;

/// Read all transfer events from the transfer log.
pub fn read_transfers(transfer_log_path: &Path) -> Result<Vec<TransferEvent>> {
    if !transfer_log_path.exists() {
        return Ok(Vec::new());
    }
    let lock = open_log_lock(transfer_log_path).context("opening transfer log lock")?;
    lock.lock_shared()
        .context("locking transfer log for read")?;

    let file = File::open(transfer_log_path).context("opening transfer log")?;
    let reader = BufReader::new(&file);
    let mut events = Vec::new();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        match deser_json::from_str::<TransferEvent>(&line) {
            Ok(event) => events.push(event),
            Err(e) => {
                log::debug!("skipping invalid transfer line: {}", e);
            }
        }
    }
    lock.unlock().context("unlocking transfer log")?;
    Ok(events)
}

fn open_log_lock(log_path: &Path) -> Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(sidecar_lock_path(log_path))
        .context("opening log lock")
}

fn sidecar_lock_path(log_path: &Path) -> PathBuf {
    let mut path = log_path.as_os_str().to_owned();
    path.push(".lock");
    PathBuf::from(path)
}

/// Read transfer events since a given unix timestamp (seconds).
pub fn read_transfers_since(transfer_log_path: &Path, since_ts: u64) -> Result<Vec<TransferEvent>> {
    let all = read_transfers(transfer_log_path)?;
    Ok(all
        .into_iter()
        .filter(|e| e.timestamp >= since_ts)
        .collect())
}

/// Rotate the transfer log if it exceeds the max size.
/// Keeps the last `keep_lines` lines.
pub fn rotate_transfers_if_needed(
    transfer_log_path: &Path,
    max_size: u64,
    keep_lines: usize,
) -> Result<()> {
    rotate_log_impl(
        transfer_log_path,
        max_size,
        keep_lines,
        "transfer log",
        LogLock::Build,
        |_| Ok(()),
    )
}

/// Clear the event log.
#[cfg(test)]
pub fn clear_events(event_log_path: &Path) -> Result<()> {
    if !event_log_path.exists() {
        return Ok(());
    }
    let lock = open_log_lock(event_log_path).context("opening event log lock")?;
    lock.lock().context("locking event log for clearing")?;
    let res = fs::write(event_log_path, "");
    let archive = event_archive_dir(event_log_path);
    let archive_res = match fs::remove_dir_all(&archive) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    let _ = lock.unlock();
    res.context("clearing event log")?;
    archive_res.with_context(|| format!("clearing {}", archive.display()))
}

/// Get event statistics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventStats {
    pub local_hits: usize,
    pub dups: usize,
    pub misses: usize,
    pub errors: usize,
    pub total_size: u64,
    pub total_elapsed_ms: u64,
    pub hit_elapsed_ms: u64,
    pub miss_elapsed_ms: u64,
    pub hit_compile_time_ms: u64,
    pub miss_compile_time_ms: u64,
    pub total_key_ms: u64,
    pub total_lookup_ms: u64,
    pub total_restore_ms: u64,
    pub total_store_ms: u64,
    /// Process start to wrapper entry, summed over cacheable outcomes.
    pub total_startup_ms: u64,
    /// Dep-info pre-pass time (inside `total_key_ms`) and spawn count.
    pub total_dep_info_ms: u64,
    pub total_dep_info_runs: u64,
    /// Sampled verifications that disagreed with the pre-pass. See
    /// [`BuildEvent::prediction_mismatches`].
    pub total_prediction_mismatches: u64,
    /// Scheduler waits, kept apart so a saturated pool and a shared flight
    /// stay distinguishable.
    pub total_flight_wait_ms: u64,
    pub total_permit_wait_ms: u64,
    /// Wrapper overhead no phase accounts for (see
    /// [`BuildEvent::unattributed_ms`]).
    pub total_unattributed_ms: u64,
    pub store_output_blobs: u32,
    pub store_duplicate_blobs: u32,
    pub store_new_blobs: u32,
    /// Bytes restored from cache by CoW reflink (physically zero-copy).
    pub reflinked_bytes: u64,
    /// Bytes restored by hardlink (zero-copy via a shared inode).
    pub hardlinked_bytes: u64,
    /// Bytes restored by a full physical copy.
    pub copied_bytes: u64,
    /// Bytes ingested into the store by a CoW reflink (shares blocks with the
    /// build's output — not a second physical copy).
    pub store_reflinked_bytes: u64,
    /// Bytes ingested into the store by a hardlink (shares an inode with the
    /// build's output — not a second physical copy).
    pub store_hardlinked_bytes: u64,
    /// Bytes ingested into the store by a full physical copy (a real second copy).
    pub store_copied_bytes: u64,
    /// Copy-fallback reasons (#835), still as bytes so the report can show
    /// *why* zero-copy did not happen. All `deser(default)` on the event, so
    /// old readers stay compatible.
    pub store_copy_cross_device_bytes: u64,
    pub store_copy_permission_bytes: u64,
    pub store_copy_ineligible_bytes: u64,
    pub store_copy_other_bytes: u64,
    pub restore_copy_cross_device_bytes: u64,
    pub restore_copy_permission_bytes: u64,
    pub restore_copy_exclusive_bytes: u64,
    pub restore_copy_other_bytes: u64,
    /// Compiles whose outputs were produced but not cached, because
    /// `Store::put` failed (kunobi-ninja/kache#629). A subset of `misses` —
    /// a failed put leaves the blob counters at zero, which resolves to `Miss`,
    /// never `Dup` — counted separately because an ordinary miss becomes a hit
    /// next build and one of these misses again every time.
    ///
    /// Covers the local store only. A local put that succeeded and a remote
    /// upload that then failed is a different condition (cacheable here, likely
    /// a miss on a fresh CI worker) and is not counted here.
    pub store_failures: usize,
    pub passthrough_store_failures: usize,
    publication_events: std::collections::HashMap<(UtcTime, String, String, String), PublicationAggregate>,
    pub store_retries: u64,
    pub passthroughs: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PublicationAggregate {
    base: Option<(bool, bool, bool, u32)>,
    updates: Vec<(bool, u64, u32, u32, u32)>,
    searched_inside: bool,
}

fn publication_key(event: &BuildEvent) -> (UtcTime, String, String, String) {
    (event.ts, event.publication_id.clone(), event.cache_key.clone(), event.crate_name.clone())
}

fn publication_base(event: &BuildEvent) -> (bool, bool, bool, u32) {
    (matches!(event.result, EventResult::Miss | EventResult::Dup),
        event.publication_succeeded, !event.store_error.is_empty(), event.store_output_blobs)
}

fn finalize_publications(mut stats: EventStats) -> EventStats {
    for (_, publication) in std::mem::take(&mut stats.publication_events) {
        for (failed, retries, outputs, duplicates, new_blobs) in publication.updates {
            stats.store_retries += retries;
            match publication.base {
                None => stats.store_failures += usize::from(failed),
                Some((is_miss, succeeded, had_error, existing_outputs))
                    if is_miss && !succeeded && !had_error && existing_outputs == 0 => {
                        stats.store_failures += usize::from(failed);
                        stats.store_output_blobs += outputs;
                        stats.store_duplicate_blobs += duplicates;
                        stats.store_new_blobs += new_blobs;
                    }
                _ => {}
            }
        }
    }
    stats
}

pub fn compute_stats(events: &[BuildEvent]) -> EventStats {
    compute_stats_onto(EventStats::default(), events)
}

/// [`compute_stats`], adding `events` to `stats`.
pub fn compute_stats_onto(stats: EventStats, events: &[BuildEvent]) -> EventStats {
    finalize_publications(accumulate_stats_onto(stats, events))
}

fn accumulate_stats_onto(mut stats: EventStats, events: &[BuildEvent]) -> EventStats {
    for event in events.iter().filter(|event| event.publication_update) {
        stats.publication_events.entry(publication_key(event)).or_default();
    }
    for event in events {
        if event.publication_update {
            stats.publication_events.entry(publication_key(event)).or_default().updates.push((
                !event.store_error.is_empty(), u64::from(event.store_retries),
                event.store_output_blobs, event.store_duplicate_blobs, event.store_new_blobs,
            ));
            continue;
        }
        if !event.publication_id.is_empty() && !stats.publication_events.is_empty()
            && let Some(publication) = stats.publication_events.get_mut(&publication_key(event))
        {
            publication.base = Some(publication_base(event));
        }
        if event.result == EventResult::Miss && event.skip_reason == "peer-already-committed" {
            stats.passthroughs += 1;
            continue;
        }
        match event.result {
            EventResult::LocalHit => {
                stats.local_hits += 1;
                stats.hit_elapsed_ms += event.elapsed_ms;
                stats.hit_compile_time_ms += event.compile_time_ms;
            }
            EventResult::Dup => {
                stats.dups += 1;
                stats.miss_elapsed_ms += event.elapsed_ms;
                stats.miss_compile_time_ms += if event.compile_time_ms > 0 {
                    event.compile_time_ms
                } else {
                    event.elapsed_ms
                };
            }
            EventResult::Miss => {
                stats.misses += 1;
                stats.miss_elapsed_ms += event.elapsed_ms;
                stats.miss_compile_time_ms += if event.compile_time_ms > 0 {
                    event.compile_time_ms
                } else {
                    event.elapsed_ms
                };
            }
            EventResult::Error => stats.errors += 1,
            EventResult::Passthrough => {
                stats.passthroughs += 1;
                if !event.store_error.is_empty() { stats.passthrough_store_failures += 1; }
                stats.store_retries += u64::from(event.store_retries);
                continue;
            }
            EventResult::Skipped => { stats.skipped += 1; continue; },
        }
        // Counted on top of the outcome above, not instead of it: the compile
        // is a real miss, and this says it will be one again next build (#629).
        // Gated on a compiled outcome so the counter cannot be inflated by a
        // malformed or future event that carries the field on a hit or an error.
        if matches!(event.result, EventResult::Miss | EventResult::Dup)
            && !event.store_error.is_empty()
        {
            stats.store_failures += 1;
        }
        stats.store_retries += u64::from(event.store_retries);
        stats.total_size += event.size;
        stats.total_elapsed_ms += event.elapsed_ms;
        stats.total_key_ms += event.key_ms;
        stats.total_lookup_ms += event.lookup_ms;
        stats.total_restore_ms += event.restore_ms;
        stats.total_store_ms += event.store_ms;
        stats.total_startup_ms += event.startup_ms;
        stats.total_dep_info_ms += event.dep_info_ms;
        stats.total_dep_info_runs += u64::from(event.dep_info_runs);
        stats.total_prediction_mismatches += u64::from(event.prediction_mismatches);
        stats.total_flight_wait_ms += event.flight_wait_ms;
        stats.total_permit_wait_ms += event.permit_wait_ms;
        stats.total_unattributed_ms += event.unattributed_ms();
        stats.store_output_blobs += event.store_output_blobs;
        stats.store_duplicate_blobs += event.store_duplicate_blobs;
        stats.store_new_blobs += event.store_new_blobs;
        stats.reflinked_bytes += event.reflinked_bytes;
        stats.hardlinked_bytes += event.hardlinked_bytes;
        stats.copied_bytes += event.copied_bytes;
        stats.store_reflinked_bytes += event.store_reflinked_bytes;
        stats.store_hardlinked_bytes += event.store_hardlinked_bytes;
        stats.store_copied_bytes += event.store_copied_bytes;
        stats.store_copy_cross_device_bytes += event.store_copy_cross_device_bytes;
        stats.store_copy_permission_bytes += event.store_copy_permission_bytes;
        stats.store_copy_ineligible_bytes += event.store_copy_ineligible_bytes;
        stats.store_copy_other_bytes += event.store_copy_other_bytes;
        stats.restore_copy_cross_device_bytes += event.restore_copy_cross_device_bytes;
        stats.restore_copy_permission_bytes += event.restore_copy_permission_bytes;
        stats.restore_copy_exclusive_bytes += event.restore_copy_exclusive_bytes;
        stats.restore_copy_other_bytes += event.restore_copy_other_bytes;
    }

    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_event(
        crate_name: &str,
        result: EventResult,
        elapsed_ms: u64,
        compile_time_ms: u64,
        size: u64,
        cache_key: &str,
    ) -> BuildEvent {
        BuildEvent::test_event(
            crate_name,
            result,
            elapsed_ms,
            compile_time_ms,
            size,
            cache_key,
        )
    }

    #[test]
    fn test_log_and_read_events() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        let event = BuildEvent {
            ts: UtcTime::now(),
            crate_name: "serde".to_string(),
            root: "/work/tree".to_string(),
            version: "1.0.210".to_string(),
            session_id: String::new(),
            demands: Vec::new(),
            result: EventResult::LocalHit,
            elapsed_ms: 2,
            compile_time_ms: 250,
            size: 3145728,
            cache_key: "abc123".to_string(),
            rebuilt_package: None,
            rebuilt_fingerprint: None,
            rebuilt_path: None,
            rebuilt_paths: Vec::new(),
            schema: 8,
            key_ms: 0,
            key_hash_hits: 0,
            key_hash_misses: 0,
            key_hash_bytes: 0,
            lookup_ms: 0,
            restore_ms: 0,
            store_ms: 0,
            startup_ms: 0,
            dep_info_ms: 0,
            dep_info_runs: 0,
            prediction_mismatches: 0,
            flight_wait_ms: 0,
            permit_wait_ms: 0,
            store_output_blobs: 0,
            store_duplicate_blobs: 0,
            store_new_blobs: 0,
            compiler_runs: 0,
            preprocessor_runs: 0,
            probe_runs: 0,
            reflinked_bytes: 0,
            hardlinked_bytes: 0,
            copied_bytes: 0,
            store_reflinked_bytes: 0,
            store_hardlinked_bytes: 0,
            store_copied_bytes: 0,
            store_copy_cross_device_bytes: 0,
            store_copy_permission_bytes: 0,
            store_copy_ineligible_bytes: 0,
            store_copy_other_bytes: 0,
            restore_copy_cross_device_bytes: 0,
            restore_copy_permission_bytes: 0,
            restore_copy_exclusive_bytes: 0,
            restore_copy_other_bytes: 0,
            passthrough_reason: String::new(),
            skip_reason: String::new(),
            store_error: String::new(),
            store_retries: 0,
            publication_update: false,
            publication_succeeded: false,
            publication_id: String::new(),
            store_handed_off: false,
            daemon_store_ms: 0,
            lookup_rejection: String::new(),
            verify_compare: String::new(),
            fallback: false,
            fallback_attempt: None,
            exit_code: None,
            key_fields: Default::default(),
            key_diff: Vec::new(),
            key_externs: Default::default(),
            key_env_deps: None,
            key_externs_recorded: false,
            unit_id: String::new(),
            extern_units: Default::default(),
            miss_reason: MissReason::None,
            object_output: String::new(),
            package: String::new(),
        };

        log_event(&log_path, &event).unwrap();
        log_event(&log_path, &event).unwrap();

        let events = read_events(&log_path).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].crate_name, "serde");
        assert_eq!(events[0].result, EventResult::LocalHit);
    }

    #[test]
    fn miss_reason_classifies_each_arm_and_old_logs_omit_none() {
        assert_eq!(MissReason::classify(""), MissReason::None);
        assert_eq!(MissReason::classify("   "), MissReason::None);
        assert_eq!(
            MissReason::classify(" not-a-compile| "),
            MissReason::NotACompile
        );
        assert_eq!(
            MissReason::classify("unsupported|link mode"),
            MissReason::Unsupported
        );
        assert_eq!(
            MissReason::classify("refused: linker invocation"),
            MissReason::Refused
        );
        assert_eq!(
            MissReason::classify("refused|linker invocation"),
            MissReason::Refused
        );
        assert_eq!(
            MissReason::classify("compiler spawn failed"),
            MissReason::Other
        );

        let none = BuildEvent::new_for_test("a", EventResult::LocalHit);
        let json = deser_value::to_value(&none).unwrap();
        assert!(json.get("miss_reason").is_none());
        assert!(json.get("object_output").is_none());

        let mut other = BuildEvent::new_for_test("a", EventResult::Passthrough);
        other.miss_reason = MissReason::Other;
        other.passthrough_reason = "compiler spawn failed".to_string();
        other.object_output = "a.o".to_string();
        let json = deser_value::to_value(&other).unwrap();
        assert_eq!(json["miss_reason"], "other");
        assert_eq!(json["object_output"], "a.o");

        let parsed: BuildEvent = deser_value::from_value(&deser_value::value!({
            "ts": "2026-01-01T00:00:00Z",
            "crate_name": "a",
            "result": "miss",
            "elapsed_ms": 1,
            "size": 1
        }))
        .unwrap();
        assert_eq!(parsed.miss_reason, MissReason::None);
        assert_eq!(parsed.object_output, "");
    }

    /// Phase arithmetic for the report and the trace: overhead excludes a
    /// compile this process ran but keeps a hit's stored compile cost; the
    /// dep-info pass is inside key time; the remainder never goes negative.
    #[test]
    fn phase_arithmetic_attributes_overhead_and_clamps_the_remainder() {
        // Powers of two, so any swapped operator changes the sum.
        let mut miss = BuildEvent::new_for_test("m", EventResult::Miss);
        miss.elapsed_ms = 300;
        miss.compile_time_ms = 100;
        miss.startup_ms = 1;
        miss.key_ms = 2;
        miss.dep_info_ms = 2;
        miss.dep_info_runs = 1;
        miss.lookup_ms = 4;
        miss.flight_wait_ms = 8;
        miss.permit_wait_ms = 16;
        miss.restore_ms = 32;
        miss.store_ms = 64;
        assert!(!miss.is_hit());
        assert_eq!(miss.overhead_ms(), 200);
        assert_eq!(miss.wait_ms(), 24);
        assert_eq!(miss.attributed_ms(), 127);
        assert_eq!(miss.unattributed_ms(), 73);

        let mut hit = miss.clone();
        hit.result = EventResult::LocalHit;
        assert_eq!(
            hit.overhead_ms(),
            300,
            "a hit's compile cost was not spent here"
        );
        assert_eq!(hit.unattributed_ms(), 173);

        let mut dup = miss.clone();
        dup.result = EventResult::Dup;
        assert!(!dup.is_hit());
        assert_eq!(dup.overhead_ms(), 200);

        let mut overlapping = miss.clone();
        overlapping.elapsed_ms = 120;
        assert_eq!(overlapping.overhead_ms(), 20);
        assert_eq!(
            overlapping.unattributed_ms(),
            0,
            "phases summing past the overhead clamp at zero"
        );

        let mut short = miss.clone();
        short.elapsed_ms = 50;
        assert_eq!(short.overhead_ms(), 0, "compile longer than elapsed clamps");
    }

    #[test]
    fn compute_stats_totals_the_wrapper_phases_of_cacheable_outcomes() {
        let mut hit = BuildEvent::new_for_test("h", EventResult::LocalHit);
        hit.elapsed_ms = 40;
        hit.startup_ms = 3;
        hit.key_ms = 10;
        hit.dep_info_ms = 6;
        hit.dep_info_runs = 1;
        hit.prediction_mismatches = 2;
        hit.lookup_ms = 2;
        hit.restore_ms = 5;
        // 40 - (3 + 10 + 2 + 5) = 20
        let mut miss = BuildEvent::new_for_test("m", EventResult::Miss);
        miss.elapsed_ms = 500;
        miss.compile_time_ms = 400;
        miss.startup_ms = 4;
        miss.key_ms = 20;
        miss.dep_info_ms = 9;
        miss.dep_info_runs = 1;
        miss.prediction_mismatches = 3;
        miss.lookup_ms = 1;
        miss.flight_wait_ms = 7;
        miss.permit_wait_ms = 11;
        miss.store_ms = 30;
        // 100 - (4 + 20 + 1 + 18 + 30) = 27
        let mut passthrough = BuildEvent::new_for_test("p", EventResult::Passthrough);
        passthrough.elapsed_ms = 1000;
        passthrough.startup_ms = 100;
        passthrough.dep_info_ms = 100;
        passthrough.dep_info_runs = 100;
        passthrough.prediction_mismatches = 100;
        passthrough.flight_wait_ms = 100;
        passthrough.permit_wait_ms = 100;

        let stats = compute_stats(&[hit, miss, passthrough]);
        assert_eq!(stats.total_startup_ms, 7);
        assert_eq!(stats.total_dep_info_ms, 15);
        assert_eq!(stats.total_dep_info_runs, 2);
        // Deliberately different from the run counts above, so a total that
        // sums the wrong field fails. Cacheable outcomes only: the
        // passthrough's 100 must stay out.
        assert_eq!(stats.total_prediction_mismatches, 5);
        assert_eq!(stats.total_flight_wait_ms, 7);
        assert_eq!(stats.total_permit_wait_ms, 11);
        assert_eq!(stats.total_unattributed_ms, 47);
    }

    #[test]
    fn event_stats_retries_an_unreadable_inside_segment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let since = now - std::time::Duration::from_secs(60);
        let memo = std::sync::Mutex::new(Vec::new());
        let mut event = BuildEvent::new_for_test("cc", EventResult::Miss);
        event.ts = now;
        let line = format!("{}\n", deser_json::to_string(&event).unwrap());
        archive_dropped_events(&path, &[&line], now).unwrap();
        let segments = archive_segments_since(&path, since);
        let bytes = fs::read(&segments[0].path).unwrap();
        fs::write(&segments[0].path, b"unreadable").unwrap();
        assert_eq!(event_stats_since_with_memo(&path, since, &memo).unwrap().misses, 0);
        fs::write(&segments[0].path, bytes).unwrap();
        assert_eq!(event_stats_since_with_memo(&path, since, &memo).unwrap().misses, 1);
    }

    #[test]
    fn archive_memo_does_not_retain_update_free_publications() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let mut event = BuildEvent::new_for_test("cc", EventResult::Miss);
        event.ts = now;
        event.publication_succeeded = true;
        let mut lines = Vec::new();
        for i in 0..10_000 {
            event.publication_id = format!("publication-{i}");
            lines.push(format!("{}\n", deser_json::to_string(&event).unwrap()));
        }
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        archive_dropped_events(&path, &refs, now).unwrap();
        let segments = archive_segments_since(&path, now - std::time::Duration::from_secs(60));
        let mut memo = Vec::new();
        let stats = inside_segments_stats(&mut memo, event_archive_dir(&path), &segments);
        assert_eq!(stats.misses, 10_000);
        assert_eq!(stats.publication_events.len(), 0);
        assert_eq!(memo[0].2.publication_events.len(), 0);
        let memo = std::sync::Mutex::new(memo);
        event.publication_id = "publication-5000".into();
        event.publication_update = true;
        event.publication_succeeded = false;
        event.result = EventResult::Skipped;
        event.store_error = "failed earlier".into();
        event.store_retries = 5;
        log_event(&path, &event).unwrap();
        let since = now - std::time::Duration::from_secs(60);
        let stats = event_stats_since_with_memo(&path, since, &memo).unwrap();
        assert_eq!(stats.misses, 10_000);
        assert_eq!(stats.store_failures, 0);
        assert_eq!(stats.store_retries, 5);
        assert_eq!(memo.lock().unwrap()[0].2.publication_events.len(), 1);
    }

    #[test]
    fn late_update_reconciles_with_cached_archived_base_without_rereading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let mut event = BuildEvent::new_for_test("cc", EventResult::Miss);
        event.ts = now;
        event.publication_id = "late".into();
        event.publication_succeeded = true;
        let line = format!("{}\n", deser_json::to_string(&event).unwrap());
        archive_dropped_events(&path, &[&line], now).unwrap();
        let since = now - std::time::Duration::from_secs(60);
        let memo = std::sync::Mutex::new(Vec::new());
        assert_eq!(event_stats_since_with_memo(&path, since, &memo).unwrap().misses, 1);
        let mut update = event.clone();
        update.publication_update = true;
        update.publication_succeeded = false;
        update.result = EventResult::Skipped;
        update.store_error = "failed earlier".into();
        update.store_retries = 5;
        log_event(&path, &update).unwrap();
        let before = event_stats_since_with_memo(&path, since, &memo).unwrap();
        assert_eq!(before.misses, 1);
        assert_eq!(before.store_failures, 0);
        assert_eq!(before.store_retries, 5);
        let segments = archive_segments_since(&path, since);
        fs::write(&segments[0].path, b"unreadable").unwrap();
        assert_eq!(event_stats_since_with_memo(&path, since, &memo).unwrap(), before);
        fs::write(&path, b"").unwrap();
        let after = event_stats_since_with_memo(&path, since, &memo).unwrap();
        assert_eq!(after.misses, 1);
        assert_eq!(after.store_retries, 0);
        assert_eq!(memo.lock().unwrap()[0].2.publication_events.len(), 0);
        log_event(&path, &update).unwrap();
        assert!(event_stats_since_with_memo(&path, since, &memo).is_err());
    }

    #[test]
    fn live_update_reconciles_with_base_in_window_edge_segment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let memo = std::sync::Mutex::new(Vec::new());
        let mut event = BuildEvent::new_for_test("cc", EventResult::Miss);
        event.ts = now;
        event.publication_id = "edge".into();
        event.publication_succeeded = true;
        let line = format!("{}\n", deser_json::to_string(&event).unwrap());
        archive_dropped_events(&path, &[&line], now).unwrap();
        let mut update = event.clone();
        update.result = EventResult::Skipped;
        update.publication_update = true;
        update.publication_succeeded = false;
        update.store_error = "failed earlier".into();
        update.store_retries = 5;
        log_event(&path, &update).unwrap();
        let stats = event_stats_since_with_memo(&path, now, &memo).unwrap();
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.store_failures, 0);
        assert_eq!(stats.store_retries, 5);
        assert_eq!(memo.lock().unwrap()[0].2.publication_events.len(), 0);
    }

    #[test]
    fn archived_publication_updates_reconcile_across_new_segments_in_both_orders() {
        for update_first in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("events.jsonl");
            let now = UtcTime::now();
            let since = now - std::time::Duration::from_secs(60);
            let memo = std::sync::Mutex::new(Vec::new());
            let mut event = BuildEvent::new_for_test("cc", EventResult::Miss);
            event.ts = now;
            event.publication_id = "cross-segment".into();
            event.publication_succeeded = true;
            let mut update = event.clone();
            update.publication_succeeded = false;
            update.publication_update = true;
            update.result = EventResult::Skipped;
            update.store_error = "failed earlier".into();
            update.store_retries = 5;
            let (first, second) = if update_first { (&update, &event) } else { (&event, &update) };
            let first = format!("{}\n", deser_json::to_string(first).unwrap());
            archive_dropped_events(&path, &[&first], now).unwrap();
            event_stats_since_with_memo(&path, since, &memo).unwrap();
            let second = format!("{}\n", deser_json::to_string(second).unwrap());
            archive_dropped_events(&path, &[&second], now + std::time::Duration::from_secs(1)).unwrap();
            let stats = event_stats_since_with_memo(&path, since, &memo).unwrap();
            assert_eq!(stats.misses, 1, "update_first={update_first}");
            assert_eq!(stats.store_failures, 0, "update_first={update_first}");
            assert_eq!(stats.store_retries, 5, "update_first={update_first}");
            for segment in archive_segments_since(&path, since) {
                fs::write(segment.path, b"unreadable").unwrap();
            }
            assert_eq!(event_stats_since_with_memo(&path, since, &memo).unwrap(), stats);
        }
    }

    #[test]
    fn stats_reuses_archives_with_publication_updates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let mut event = BuildEvent::new_for_test("cc", EventResult::Miss);
        event.ts = now;
        event.cache_key = "key".into();
        event.publication_id = "id".into();
        let mut update = event.clone();
        update.result = EventResult::Skipped;
        update.publication_update = true;
        update.store_error = "sqlite busy".into();
        update.store_retries = 5;
        let first = format!("{}\n", deser_json::to_string(&event).unwrap());
        let second = format!("{}\n", deser_json::to_string(&update).unwrap());
        archive_dropped_events(&path, &[&first, &second], now).unwrap();
        let since = now - std::time::Duration::from_secs(60);
        let before = event_stats_since(&path, since).unwrap();
        assert_eq!(before.misses, 1);
        assert_eq!(before.store_failures, 1);
        assert_eq!(before.store_retries, 5);
        let segments = archive_segments_since(&path, since);
        assert_eq!(segments.len(), 1);
        fs::write(&segments[0].path, b"unreadable").unwrap();
        assert_eq!(event_stats_since(&path, since).unwrap(), before);
    }

    #[test]
    fn publication_updates_reconcile_across_rotations_by_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let mut first = BuildEvent::new_for_test("cc", EventResult::Miss);
        first.ts = now;
        first.cache_key = "same-key".into();
        first.publication_id = "first".into();
        let mut second = first.clone();
        second.publication_id = "second".into();
        let mut update = first.clone();
        update.result = EventResult::Skipped;
        update.publication_update = true;
        update.store_error = "sqlite busy".into();
        update.store_retries = 5;
        let line = format!("{}\n", deser_json::to_string(&update).unwrap());
        archive_dropped_events(&path, &[&line], now).unwrap();
        log_event(&path, &first).unwrap();
        log_event(&path, &second).unwrap();
        let since = now - std::time::Duration::from_secs(60);
        let records = read_events_since(&path, since).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].store_error, "sqlite busy");
        assert_eq!(records[0].store_retries, 5);
        assert!(records[1].store_error.is_empty());
        let stats = event_stats_since(&path, since).unwrap();
        assert_eq!(stats, compute_stats(&records));
        assert_eq!(stats.misses, 2);
        assert_eq!(stats.store_failures, 1);
        assert_eq!(stats.store_retries, 5);
    }

    #[test]
    fn legacy_publication_supersedes_daemon_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut event = BuildEvent::new_for_test("cc", EventResult::Miss);
        event.publication_id = "legacy".into();
        event.store_output_blobs = 1;
        event.store_new_blobs = 1;
        event.store_retries = 2;
        let mut update = event.clone();
        update.result = EventResult::Skipped;
        update.publication_update = true;
        update.store_error = "sqlite busy".into();
        update.store_retries = 5;
        log_event(&path, &update).unwrap();
        log_event(&path, &event).unwrap();
        let since = event.ts - std::time::Duration::from_secs(60);
        let events = read_events_since(&path, since).unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].store_error.is_empty());
        assert_eq!(events[0].store_retries, 7);
        let stats = event_stats_since(&path, since).unwrap();
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.store_failures, 0);
        assert_eq!(stats.store_retries, 7);
    }

    #[test]
    fn successful_empty_publication_supersedes_daemon_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut event = BuildEvent::new_for_test("cc", EventResult::Miss);
        event.publication_id = "id".into();
        event.publication_succeeded = true;
        let mut update = event.clone();
        update.result = EventResult::Skipped;
        update.publication_succeeded = false;
        update.publication_update = true;
        update.store_error = "failed earlier".into();
        update.store_retries = 5;
        log_event(&path, &update).unwrap();
        log_event(&path, &event).unwrap();
        let since = event.ts - std::time::Duration::from_secs(60);
        let events = read_events_since(&path, since).unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].store_error.is_empty());
        assert_eq!(events[0].store_retries, 5);
        let stats = event_stats_since(&path, since).unwrap();
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.store_failures, 0);
        assert_eq!(stats.store_retries, 5);
    }

    #[test]
    fn peer_committed_compile_is_a_passthrough_for_publication_accounting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut event = BuildEvent::new_for_test("cc", EventResult::Miss);
        event.skip_reason = "peer-already-committed".into();
        log_event(&path, &event).unwrap();
        let stats = compute_stats(&[event.clone()]);
        assert_eq!(stats.misses, 0);
        assert_eq!(stats.passthroughs, 1);
        let since = event.ts - std::time::Duration::from_secs(60);
        let normalized = read_events_since(&path, since).unwrap();
        assert_eq!(normalized[0].result, EventResult::Passthrough);
        assert_eq!(event_stats_since(&path, since).unwrap(), compute_stats(&normalized));
    }

    #[test]
    fn publication_retry_counts_include_failed_passthroughs_and_legacy_events() {
        let mut failed = BuildEvent::new_for_test("failed", EventResult::Miss);
        failed.store_error = "write failure".into();
        failed.store_retries = 5;
        let mut passthrough = BuildEvent::new_for_test("script", EventResult::Passthrough);
        passthrough.store_error = "write failure".into();
        passthrough.store_retries = 2;
        let mut legacy = deser_value::to_value(&failed).unwrap();
        legacy.as_map_mut().unwrap().remove("store_retries");
        let legacy: BuildEvent = deser_value::from_value(&legacy).unwrap();
        assert_eq!(legacy.store_retries, 0);
        let stats = compute_stats(&[failed, passthrough, legacy]);
        assert_eq!(stats.store_failures, 2);
        assert_eq!(stats.passthrough_store_failures, 1);
        assert_eq!(stats.store_retries, 7);
        assert_eq!(stats.passthroughs, 1);
    }

    #[test]
    fn phase_fields_round_trip_and_default_for_older_events() {
        let mut event = BuildEvent::new_for_test("foo", EventResult::Miss);
        event.startup_ms = 5;
        event.dep_info_ms = 6;
        event.dep_info_runs = 1;
        event.flight_wait_ms = 7;
        event.permit_wait_ms = 8;

        let mut value = deser_value::to_value(&event).unwrap();
        assert_eq!(value["startup_ms"], 5);
        assert_eq!(value["dep_info_ms"], 6);
        assert_eq!(value["dep_info_runs"], 1);
        assert_eq!(value["flight_wait_ms"], 7);
        assert_eq!(value["permit_wait_ms"], 8);
        let round_trip: BuildEvent = deser_value::from_value(&value.clone()).unwrap();
        assert_eq!(round_trip.startup_ms, 5);
        assert_eq!(round_trip.dep_info_ms, 6);
        assert_eq!(round_trip.dep_info_runs, 1);
        assert_eq!(round_trip.flight_wait_ms, 7);
        assert_eq!(round_trip.permit_wait_ms, 8);

        let object = value.as_map_mut().unwrap();
        for field in [
            "startup_ms",
            "dep_info_ms",
            "dep_info_runs",
            "flight_wait_ms",
            "permit_wait_ms",
        ] {
            object.remove(field);
        }
        let legacy: BuildEvent = deser_value::from_value(&value).unwrap();
        assert_eq!(legacy.startup_ms, 0);
        assert_eq!(legacy.dep_info_ms, 0);
        assert_eq!(legacy.dep_info_runs, 0);
        assert_eq!(legacy.flight_wait_ms, 0);
        assert_eq!(legacy.permit_wait_ms, 0);
        assert_eq!(legacy.wait_ms(), 0);
    }

    #[test]
    fn skip_reason_round_trips_and_defaults_for_older_events() {
        let mut event = BuildEvent::new_for_test("lib", EventResult::Skipped);
        event.skip_reason = "peer-already-committed".into();
        let mut value = deser_value::to_value(&event).unwrap();
        let current: BuildEvent = deser_value::from_value(&value.clone()).unwrap();
        assert_eq!(current.skip_reason, "peer-already-committed");
        value.as_map_mut().unwrap().remove("skip_reason");
        let legacy: BuildEvent = deser_value::from_value(&value).unwrap();
        assert!(legacy.skip_reason.is_empty());
        assert!(
            deser_value::to_value(&legacy)
                .unwrap()
                .get("skip_reason")
                .is_none()
        );
    }

    #[test]
    fn lookup_rejection_round_trips_and_defaults_for_older_events() {
        let mut event = BuildEvent::new_for_test("foo.c", EventResult::Miss);
        event.lookup_rejection =
            "matching entry lacks dep-info required by this invocation".to_string();

        let mut value = deser_value::to_value(&event).unwrap();
        assert_eq!(
            value["lookup_rejection"],
            "matching entry lacks dep-info required by this invocation"
        );
        let round_trip: BuildEvent = deser_value::from_value(&value.clone()).unwrap();
        assert_eq!(round_trip.lookup_rejection, event.lookup_rejection);

        value.as_map_mut().unwrap().remove("lookup_rejection");
        let legacy: BuildEvent = deser_value::from_value(&value).unwrap();
        assert!(legacy.lookup_rejection.is_empty());
    }

    #[test]
    fn verify_compare_round_trips_and_defaults_for_older_events() {
        let mut event = BuildEvent::new_for_test("foo", EventResult::LocalHit);
        event.verify_compare = "content: libfoo.rlib (byte mismatch)".to_string();

        let mut value = deser_value::to_value(&event).unwrap();
        assert_eq!(
            value["verify_compare"],
            "content: libfoo.rlib (byte mismatch)"
        );
        let round_trip: BuildEvent = deser_value::from_value(&value.clone()).unwrap();
        assert_eq!(round_trip.verify_compare, event.verify_compare);

        value.as_map_mut().unwrap().remove("verify_compare");
        let legacy: BuildEvent = deser_value::from_value(&value).unwrap();
        assert!(legacy.verify_compare.is_empty());
    }

    fn test_heartbeat(crate_name: &str, elapsed_s: u64) -> HeartbeatEvent {
        HeartbeatEvent {
            event: HEARTBEAT_EVENT_TAG.to_string(),
            ts: UtcTime::now(),
            crate_name: crate_name.to_string(),
            root: "/work/tree".to_string(),
            pid: 4242,
            elapsed_s,
            typical_s: Some(471),
            eta_s: Some(211),
            schema: HEARTBEAT_SCHEMA,
        }
    }

    /// #131 wire-compat invariant: a heartbeat line must be INVISIBLE to
    /// BuildEvent-only readers (skipped by parse failure, never mis-parsed as
    /// a degenerate BuildEvent) — and a BuildEvent line must never parse as a
    /// heartbeat.
    #[test]
    fn heartbeat_lines_are_invisible_to_build_event_readers() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        log_event(
            &log_path,
            &test_event("gkrust", EventResult::Miss, 471_000, 471_000, 1024, "k1"),
        )
        .unwrap();
        log_heartbeat(&log_path, &test_heartbeat("gkrust", 260)).unwrap();
        log_event(
            &log_path,
            &test_event("serde", EventResult::LocalHit, 2, 250, 64, "k2"),
        )
        .unwrap();

        let builds = read_events(&log_path).unwrap();
        assert_eq!(
            builds.len(),
            2,
            "BuildEvent readers must skip the heartbeat line"
        );

        let hb_line = deser_json::to_string(&test_heartbeat("gkrust", 260)).unwrap();
        assert!(
            deser_json::from_str::<BuildEvent>(&hb_line).is_err(),
            "heartbeat must not deserialize as BuildEvent"
        );
        let build_line =
            deser_json::to_string(&test_event("gkrust", EventResult::Miss, 1, 1, 1, "k")).unwrap();
        assert!(
            deser_json::from_str::<HeartbeatEvent>(&build_line).is_err(),
            "BuildEvent must not deserialize as heartbeat"
        );
    }

    /// #609: `key_externs` is additive. A schema-11 line written before it
    /// existed must still read, with an empty map rather than a parse error
    /// that would drop the whole event from `report` / `why-miss`.
    #[test]
    fn pre_609_events_deserialize_without_extern_digests() {
        let line = r#"{"ts":"2026-07-01T00:00:00Z","crate_name":"serde",
            "result":"miss","elapsed_ms":1,"size":2,"cache_key":"k","schema":11,
            "key_fields":{"externs":"aaaa"}}"#;
        let event: BuildEvent = deser_json::from_str(line).expect("schema 11 must still parse");
        assert_eq!(event.schema, 11);
        assert!(event.key_externs.is_empty());
        assert_eq!(
            event.key_fields.get("externs").map(String::as_str),
            Some("aaaa")
        );
    }

    /// The map is skipped when empty, so events from builds without
    /// `explain_miss` do not grow by an empty object.
    #[test]
    fn empty_extern_digests_are_not_serialized() {
        let event = test_event("serde", EventResult::Miss, 1, 1, 1, "k");
        let line = deser_json::to_string(&event).unwrap();
        assert!(
            !line.contains("key_externs"),
            "empty key_externs must not be written: {line}"
        );
    }

    /// #131: the mixed-stream tailer yields both record kinds in order, while
    /// the legacy `poll` keeps its builds-only view.
    #[test]
    fn tailer_poll_records_yields_heartbeats_and_builds() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let mut tailer = EventTailer::from_start(log_path.clone());

        log_heartbeat(&log_path, &test_heartbeat("gkrust", 30)).unwrap();
        log_event(
            &log_path,
            &test_event("gkrust", EventResult::Miss, 60_000, 60_000, 1024, "k1"),
        )
        .unwrap();

        let records = tailer.poll_records().unwrap();
        assert_eq!(records.len(), 2);
        assert!(matches!(&records[0], EventRecord::Heartbeat(h) if h.elapsed_s == 30));
        assert!(matches!(&records[1], EventRecord::Build(e) if e.result == EventResult::Miss));

        log_heartbeat(&log_path, &test_heartbeat("gkrust", 60)).unwrap();
        assert!(
            tailer.poll().unwrap().is_empty(),
            "builds-only poll must skip a heartbeat-only append"
        );
    }

    /// #131 ETA source: median over the recent window for the crate, ignoring
    /// other crates, zero compile costs, and extreme outliers.
    #[test]
    fn typical_compile_ms_is_a_robust_per_crate_median() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        assert_eq!(
            typical_compile_ms(&log_path, "gkrust", "/work/tree"),
            None,
            "no history → no estimate"
        );

        // Tight cluster + one extreme outlier + noise from other crates and
        // hit events with no compile cost recorded.
        for ms in [100_000u64, 101_000, 99_000, 100_500, 100_200] {
            log_event(
                &log_path,
                &test_event("gkrust", EventResult::Miss, ms, ms, 1024, "k"),
            )
            .unwrap();
        }
        log_event(
            &log_path,
            &test_event("gkrust", EventResult::Miss, 900_000, 900_000, 1024, "k"),
        )
        .unwrap();
        log_event(
            &log_path,
            &test_event("serde", EventResult::Miss, 2_000, 2_000, 64, "k"),
        )
        .unwrap();
        log_event(
            &log_path,
            &test_event("gkrust", EventResult::LocalHit, 5, 0, 1024, "k"),
        )
        .unwrap();

        let typical = typical_compile_ms(&log_path, "gkrust", "/work/tree").unwrap();
        assert!(
            (99_000..=101_000).contains(&typical),
            "median must sit in the cluster and shed the 900s outlier, got {typical}"
        );

        assert_eq!(
            typical_compile_ms(&log_path, "serde", "/work/tree"),
            Some(2_000)
        );
    }

    #[test]
    fn test_event_tailer() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        let mut tailer = EventTailer::from_start(log_path.clone());

        // No file yet
        assert_eq!(tailer.poll().unwrap().len(), 0);

        // Write an event
        let event = test_event("tokio", EventResult::Miss, 5000, 4800, 8388608, "def456");
        log_event(&log_path, &event).unwrap();

        // Should read the new event
        let new_events = tailer.poll().unwrap();
        assert_eq!(new_events.len(), 1);

        // No new events
        assert_eq!(tailer.poll().unwrap().len(), 0);

        // Write another
        log_event(&log_path, &event).unwrap();
        let new_events = tailer.poll().unwrap();
        assert_eq!(new_events.len(), 1);
    }

    #[test]
    fn test_event_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        // Write many events
        for i in 0..100 {
            let event = test_event(
                &format!("crate_{i}"),
                EventResult::LocalHit,
                1,
                25,
                1024,
                &format!("key_{i}"),
            );
            log_event(&log_path, &event).unwrap();
        }

        // Rotate with small max size (10000 bytes), keep 10 lines
        rotate_if_needed(&log_path, 10000, 10).unwrap();

        let events = read_events(&log_path).unwrap();
        assert_eq!(events.len(), 10);
        // Should keep the last 10
        assert_eq!(events[0].crate_name, "crate_90");

        // Now, if we rotate with a very small max size (e.g. 200 bytes), it should trim down to 1 line
        // because 2 lines would exceed 200 bytes.
        rotate_if_needed(&log_path, 200, 10).unwrap();
        let events = read_events(&log_path).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].crate_name, "crate_99");
    }

    #[test]
    fn test_event_result_display() {
        assert_eq!(EventResult::LocalHit.to_string(), "local_hit");
        assert_eq!(EventResult::Dup.to_string(), "dup");
        assert_eq!(EventResult::Miss.to_string(), "miss");
        assert_eq!(EventResult::Error.to_string(), "error");
        assert_eq!(EventResult::Passthrough.to_string(), "passthrough");
        assert_eq!(EventResult::Skipped.to_string(), "skipped");
    }

    #[test]
    fn test_read_events_nonexistent_file() {
        let events = read_events(Path::new("/nonexistent/events.jsonl")).unwrap();
        assert!(events.is_empty());
    }

    #[test]
    fn test_read_events_with_invalid_lines() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        let event = test_event("valid", EventResult::Miss, 100, 90, 1024, "key");
        log_event(&log_path, &event).unwrap();

        // Append invalid JSON
        use std::io::Write;
        let mut f = OpenOptions::new().append(true).open(&log_path).unwrap();
        writeln!(f, "this is not json").unwrap();
        writeln!(f, "{{}}").unwrap(); // valid JSON but missing fields

        let events = read_events(&log_path).unwrap();
        // Only the first valid event should be parsed
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].crate_name, "valid");
    }

    #[test]
    fn read_events_preserves_valid_records_around_an_interrupted_utf8_record() {
        for append_next in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let log_path = dir.path().join("events.jsonl");
            let mut first = test_event("first", EventResult::Miss, 100, 80, 1024, "first-key");
            first.root = "/work/日本語".to_string();
            log_event(&log_path, &first).unwrap();

            let mut abandoned = test_event("abandoned", EventResult::Miss, 90, 70, 512, "lost");
            abandoned.root = "/work/€".to_string();
            let serialized = deser_json::to_string(&abandoned).map(String::into_bytes).unwrap();
            let split_at = serialized.iter().position(|&byte| byte == 0xe2).unwrap();
            OpenOptions::new()
                .append(true)
                .open(&log_path)
                .unwrap()
                .write_all(&serialized[..=split_at])
                .unwrap();

            let next = test_event("next", EventResult::LocalHit, 10, 80, 1024, "next-key");
            let expected = if append_next {
                log_event(&log_path, &next).unwrap();
                vec![first, next]
            } else {
                vec![first]
            };
            assert_eq!(
                read_events(&log_path)
                    .expect("an interrupted UTF-8 record must not poison valid event records"),
                expected,
                "valid events before and after the interrupted record must survive"
            );
        }
    }

    #[test]
    fn test_read_events_since() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        let mut old_event = test_event("old", EventResult::Miss, 100, 80, 1024, "key1");
        old_event.ts = UtcTime::now() - std::time::Duration::from_secs(2 * 3600);
        let new_event = test_event("new", EventResult::LocalHit, 10, 250, 512, "key2");

        log_event(&log_path, &old_event).unwrap();
        log_event(&log_path, &new_event).unwrap();

        let since = UtcTime::now() - std::time::Duration::from_secs(3600);
        let events = read_events_since(&log_path, since).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].crate_name, "new");
    }

    /// A rotation moves its dropped lines to the archive, so a window that
    /// reaches past the live log still sees them, once each, while the live
    /// log keeps only its tail.
    #[test]
    fn read_events_since_reaches_past_rotations() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let start = UtcTime::now() - std::time::Duration::from_secs(10 * 3600);
        for i in 0..40 {
            let mut event = test_event(&format!("c{i}"), EventResult::Miss, 1, 1, 1, "k");
            event.ts = start + std::time::Duration::from_secs(i * 15 * 60);
            log_event(&log_path, &event).unwrap();
            rotate_events_if_needed(&log_path, 2048, 3, dir.path()).unwrap();
        }
        let live = read_events(&log_path).unwrap();
        assert!(
            live.len() < 40,
            "the log rotated: {} lines left",
            live.len()
        );

        let all = read_events_since(&log_path, start).unwrap();
        let names: Vec<_> = all.iter().map(|e| e.crate_name.clone()).collect();
        let expected: Vec<_> = (0..40).map(|i| format!("c{i}")).collect();
        assert_eq!(names, expected, "every event once, oldest first");

        // A window that starts later leaves the older events out, archived
        // or not.
        let recent =
            read_events_since(&log_path, start + std::time::Duration::from_secs(15 * 30 * 60)).unwrap();
        assert_eq!(recent.len(), 10);
        assert_eq!(recent[0].crate_name, "c30");

        clear_events(&log_path).unwrap();
        assert!(read_events_since(&log_path, start).unwrap().is_empty());
        assert!(!event_archive_dir(&log_path).exists());
    }

    /// Segments whose newest event is older than the window are never
    /// opened, and one that cannot be decoded is skipped, not an error.
    #[test]
    fn archived_segments_outside_the_window_are_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let archive = event_archive_dir(&log_path);
        assert_eq!(archive, dir.path().join("events.jsonl.archive"));
        std::fs::create_dir_all(&archive).unwrap();
        let now = UtcTime::now();
        let old = (now - std::time::Duration::from_secs(30 * 3600)).timestamp();
        std::fs::write(
            archive.join(format!("{old:011}-{old:011}-1-1.jsonl.zst")),
            b"garbage",
        )
        .unwrap();
        let recent = now.timestamp();
        std::fs::write(
            archive.join(format!("{recent:011}-{recent:011}-1-2.jsonl.zst")),
            b"garbage",
        )
        .unwrap();

        let mut event = test_event("kept", EventResult::Miss, 1, 1, 1, "k");
        event.ts = now - std::time::Duration::from_secs(2 * 3600);
        let line = deser_json::to_string(&event).unwrap() + "\n";
        archive_dropped_events(&log_path, &[line.as_str()], now).unwrap();

        let events = read_events_since(&log_path, now - std::time::Duration::from_secs(24 * 3600)).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].crate_name, "kept");
        let names: Vec<_> = archive_segments_since(&log_path, now - std::time::Duration::from_secs(24 * 3600))
            .into_iter()
            .map(|s| s.newest)
            .collect();
        assert_eq!(names.len(), 2, "the old segment is not listed: {names:?}");
        assert!(names.iter().all(|&newest| newest > old));
        assert!(
            read_events_since(&log_path, now - std::time::Duration::from_secs(3600))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn archive_segment_names_carry_their_span() {
        assert_eq!(
            archive_segment_span("00000000042-00000000040-7-9.jsonl.zst"),
            Some((42, 40))
        );
        assert_eq!(
            archive_segment_span("00000000042-00000000040-7-9.jsonl"),
            None
        );
        assert_eq!(archive_segment_span("x-00000000040-7-9.jsonl.zst"), None);
        assert_eq!(archive_segment_span("00000000042-y-7-9.jsonl.zst"), None);
    }

    /// Lines with no event time leave nothing to archive.
    #[test]
    fn archiving_lines_without_events_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        archive_dropped_events(&log_path, &["not json\n"], UtcTime::now()).unwrap();
        assert!(!event_archive_dir(&log_path).exists());
    }

    /// A segment's name records its newest and oldest events.
    #[test]
    fn archived_segment_is_named_by_its_events() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let lines: Vec<String> = [5, 1, 3]
            .iter()
            .map(|h| {
                let mut event = test_event("c", EventResult::Miss, 1, 1, 1, "k");
                event.ts = now - std::time::Duration::from_secs(*h * 3600);
                deser_json::to_string(&event).unwrap() + "\n"
            })
            .collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        archive_dropped_events(&log_path, &refs, now).unwrap();
        let segments = archive_segments(&log_path);
        assert_eq!(segments.len(), 1);
        assert_eq!(
            segments[0].newest,
            (now - std::time::Duration::from_secs(3600)).timestamp()
        );
        assert_eq!(
            segments[0].oldest,
            (now - std::time::Duration::from_secs(5 * 3600)).timestamp()
        );
    }

    /// Pruning drops expired segments, then enough old segments to fit.
    #[test]
    fn event_archive_prunes_by_age_then_size() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let archive = event_archive_dir(&log_path);
        std::fs::create_dir_all(&archive).unwrap();
        let now = UtcTime::now();
        let t = now.timestamp();
        let write = |newest: i64, len: usize| {
            let name = format!("{newest:011}-{newest:011}-1-{len}.jsonl.zst");
            std::fs::write(archive.join(&name), vec![0u8; len]).unwrap();
            name
        };
        let ancient = write(t - 100, 10);
        let older = write(t - 50, 11);
        let old = write(t - 40, 12);
        let new = write(t - 1, 13);
        let present = |name: &str| archive.join(name).exists();

        prune_event_archive(&log_path, now, 60, 1 << 20);
        assert!(!present(&ancient), "older than the age");
        assert!(present(&older) && present(&old) && present(&new));

        prune_event_archive(&log_path, now, 60, 25);
        assert!(!present(&older), "the oldest goes first");
        assert!(present(&old) && present(&new), "25 bytes left fit");

        prune_event_archive(&log_path, now, 0, 0);
        assert!(!present(&old));
        assert!(!present(&new), "a zero byte budget keeps no segments");
    }

    /// Past the size, the oldest segments go one by one until the rest fit.
    #[test]
    fn event_archive_prunes_the_oldest_until_the_rest_fit() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let archive = event_archive_dir(&log_path);
        std::fs::create_dir_all(&archive).unwrap();
        let now = UtcTime::now();
        let t = now.timestamp();
        let paths: Vec<_> = [(4, 10), (3, 11), (2, 12), (1, 13)]
            .iter()
            .map(|&(age, len): &(i64, usize)| {
                let newest = t - age;
                let path = archive.join(format!("{newest:011}-{newest:011}-1-{len}.jsonl.zst"));
                std::fs::write(&path, vec![0u8; len]).unwrap();
                path
            })
            .collect();
        prune_event_archive(&log_path, now, 3600, 25);
        let kept: Vec<bool> = paths.iter().map(|path| path.exists()).collect();
        assert_eq!(kept, [false, false, true, true]);
    }

    /// The archive keeps eight days of segments, a week for `--since 7d`
    /// and a day to spare, and drops what is older.
    #[test]
    fn event_archive_keeps_eight_days() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let archive = event_archive_dir(&log_path);
        std::fs::create_dir_all(&archive).unwrap();
        let now = UtcTime::now();
        let write = |age: std::time::Duration| {
            let newest = (now - age).timestamp();
            let name = format!("{newest:011}-{newest:011}-1-1.jsonl.zst");
            std::fs::write(archive.join(&name), b"x").unwrap();
            archive.join(name)
        };
        let nine_days = write(std::time::Duration::from_secs(9 * 86400));
        let week = write(std::time::Duration::from_secs(7 * 86400));
        let eight_days = write(std::time::Duration::from_secs(8 * 86400));
        let hour = write(std::time::Duration::from_secs(3600));
        prune_event_archive(
            &log_path,
            now,
            EVENT_ARCHIVE_MAX_AGE_SECS,
            EVENT_ARCHIVE_MAX_BYTES,
        );
        assert!(!nine_days.exists());
        assert!(eight_days.exists() && week.exists() && hour.exists());
    }

    /// The windowed stats count every event in the window once, archived or
    /// not, whatever segments an earlier call kept: the same as
    /// compute_stats over read_events_since.
    #[test]
    fn event_stats_since_matches_the_events_across_calls() {
        let _lock = crate::test_support::process_state_test_lock();
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let start = UtcTime::now() - std::time::Duration::from_secs(20 * 3600);
        let log = |from: i64, to: i64| {
            for i in from..to {
                let mut event =
                    test_event(&format!("c{i}"), EventResult::Miss, 1, 2, i as u64, "k");
                event.ts = start + std::time::Duration::from_secs(i as u64 * 10 * 60);
                log_event(&log_path, &event).unwrap();
                rotate_events_if_needed(&log_path, 2048, 2, dir.path()).unwrap();
            }
        };
        let check = |since: UtcTime| {
            let stats = event_stats_since(&log_path, since).unwrap();
            let expected = compute_stats(&read_events_since(&log_path, since).unwrap());
            assert_eq!(stats, expected, "since {since}");
            stats
        };
        log(0, 60);
        assert!(archive_segments(&log_path).len() > 3);
        assert_eq!(check(start).misses, 60);
        // New segments since the last call are added to what it kept.
        log(60, 90);
        assert_eq!(check(start).misses, 90);
        // A window that drops segments makes the total again.
        let later = start + std::time::Duration::from_secs(10 * 45 * 60);
        assert_eq!(check(later).misses, 45);
        assert_eq!(check(start).misses, 90);
        // Another log's archive is not this one's.
        let other = tempfile::tempdir().unwrap();
        let other_log = other.path().join("events.jsonl");
        assert_eq!(event_stats_since(&other_log, start).unwrap().misses, 0);
        assert_eq!(check(start).misses, 90);
    }

    /// A segment the window starts in counts only its events inside the
    /// window, also when its oldest event is in the window's first second.
    #[test]
    fn event_stats_since_counts_only_the_window_of_a_segment_it_starts_in() {
        let _lock = crate::test_support::process_state_test_lock();
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let since =
            UtcTime::from_timestamp((now - std::time::Duration::from_secs(2 * 3600)).timestamp(), 500_000_000)
                .unwrap();
        let line = |result: EventResult, ts: UtcTime| {
            let mut event = test_event("c", result, 1, 1, 1, "k");
            event.ts = ts;
            deser_json::to_string(&event).unwrap() + "\n"
        };
        // Hits before the window, misses inside it.
        for before in [
            since - std::time::Duration::from_secs(3600),
            since - std::time::Duration::from_millis(200),
        ] {
            let lines = [
                line(EventResult::LocalHit, before),
                line(EventResult::Miss, since + std::time::Duration::from_secs(30 * 60)),
            ];
            let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
            archive_dropped_events(&log_path, &refs, now).unwrap();
        }
        assert_eq!(archive_segments(&log_path).len(), 2);
        let stats = event_stats_since(&log_path, since).unwrap();
        assert_eq!((stats.misses, stats.local_hits), (2, 0));
    }

    /// A segment wholly inside the window is read once: later calls over the
    /// same archive take its stats from the memo, and read only new segments.
    #[test]
    fn inside_segments_are_read_once_per_archive() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let archive = event_archive_dir(&log_path);
        let now = UtcTime::now();
        let archive_misses = |count: i64| {
            let lines: Vec<String> = (0..count)
                .map(|i| {
                    let mut event = test_event("c", EventResult::Miss, 1, 1, 1, "k");
                    event.ts = now - std::time::Duration::from_secs(10_u64 * count as u64 + i as u64 * 60);
                    deser_json::to_string(&event).unwrap() + "\n"
                })
                .collect();
            let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
            archive_dropped_events(&log_path, &refs, now).unwrap();
        };
        let mut memo = Vec::new();
        archive_misses(1);
        let first = archive_segments(&log_path);
        assert_eq!(
            inside_segments_stats(&mut memo, archive.clone(), &first).misses,
            1
        );

        // The first segment is not read again: its stats come from the memo.
        std::fs::write(&first[0].path, b"garbage").unwrap();
        archive_misses(2);
        let both = archive_segments(&log_path);
        assert_eq!(both.len(), 2);
        assert_eq!(
            inside_segments_stats(&mut memo, archive.clone(), &both).misses,
            3
        );

        // Another archive's memo is not used.
        let mut other_memo = memo.clone();
        let other = dir.path().join("other.archive");
        assert_eq!(
            inside_segments_stats(&mut other_memo, other, &both).misses,
            2
        );

        // A window that drops a segment makes the total again.
        let newer: Vec<_> = both
            .into_iter()
            .filter(|s| s.name != first[0].name)
            .collect();
        assert_eq!(inside_segments_stats(&mut memo, archive, &newer).misses, 2);
    }

    #[test]
    fn alternating_stats_windows_reuse_their_own_complete_totals() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        for age in [2, 1] {
            let mut event = test_event("archived", EventResult::Miss, 1, 2, 3, "k");
            event.ts = now - std::time::Duration::from_secs(age * 3600);
            let line = deser_json::to_string(&event).unwrap() + "\n";
            archive_dropped_events(&log, &[&line], now).unwrap();
        }
        let segments = archive_segments(&log);
        assert_eq!(segments.len(), 2);
        let archive = event_archive_dir(&log);
        let mut memo = Vec::new();
        assert_eq!(
            inside_segments_stats(&mut memo, archive.clone(), &segments[1..]).misses,
            1
        );
        assert_eq!(
            inside_segments_stats(&mut memo, archive.clone(), &segments).misses,
            2
        );
        // Reading either segment again would lose its events. Both cached
        // windows must survive alternating narrow and wide stats requests.
        for segment in &segments {
            fs::write(&segment.path, b"not a zstd frame").unwrap();
        }
        for _ in 0..3 {
            assert_eq!(
                inside_segments_stats(&mut memo, archive.clone(), &segments[1..]).misses,
                1
            );
            assert_eq!(
                inside_segments_stats(&mut memo, archive.clone(), &segments).misses,
                2
            );
        }
    }

    #[test]
    fn a_shared_stats_memo_reuses_a_completed_window() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let mut event = test_event("memo", EventResult::Miss, 1, 2, 3, "k");
        event.ts = now - std::time::Duration::from_secs(3600);
        let line = deser_json::to_string(&event).unwrap() + "\n";
        archive_dropped_events(&log, &[&line], now).unwrap();
        let segments = archive_segments(&log);
        let memo = std::sync::Mutex::new(Vec::new());
        assert_eq!(
            memoized_inside_stats(&memo, event_archive_dir(&log), &segments).0.misses,
            1
        );
        fs::write(&segments[0].path, b"not a frame").unwrap();
        assert_eq!(
            memoized_inside_stats(&memo, event_archive_dir(&log), &segments).0.misses,
            1
        );
    }

    #[test]
    fn a_broken_edge_segment_cannot_add_its_decoded_prefix_to_stats() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let since = now - std::time::Duration::from_secs(3600);
        let mut event = test_event("edge", EventResult::Miss, 1, 2, 3, "k");
        event.ts = since + std::time::Duration::from_secs(10 * 60);
        event.crate_name = "long_edge_".repeat(2048);
        let line = deser_json::to_string(&event).unwrap() + "\n";
        let mut frame = zstd::encode_all(line.repeat(4).as_bytes(), 3).unwrap();
        let mut tail = zstd::encode_all(line.as_bytes(), 3).unwrap();
        tail.truncate(tail.len() - 1);
        frame.extend(tail);
        let archive = event_archive_dir(&log);
        fs::create_dir_all(&archive).unwrap();
        let path = archive.join(format!(
            "{:011}-{:011}-1-1.jsonl.zst",
            event.ts.timestamp(),
            since.timestamp()
        ));
        fs::write(&path, frame).unwrap();
        // Prove that the decoder delivered records before its frame error.
        let decoded = read_segment(&path).unwrap().take(8).collect::<Vec<_>>();
        assert!(decoded.iter().any(Result::is_ok));
        assert!(decoded.iter().any(Result::is_err));
        let live = test_event("live", EventResult::LocalHit, 1, 2, 3, "k");
        log_event(&log, &live).unwrap();
        let stats = event_stats_since(&log, since).unwrap();
        assert_eq!(stats.local_hits, 1);
        assert_eq!(stats.misses, 0);
        let segments = archive_segments_since(&log, event.ts);
        assert_eq!(segments.len(), 1, "the exact newest timestamp is included");
        assert!(archive_segments_since(&log, event.ts + std::time::Duration::from_secs(1)).is_empty());
    }

    #[test]
    fn a_failed_segment_is_retried_instead_of_becoming_a_cached_zero() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let mut event = test_event("retry", EventResult::Miss, 1, 2, 3, "k");
        event.ts = now - std::time::Duration::from_secs(3600);
        let line = deser_json::to_string(&event).unwrap() + "\n";
        archive_dropped_events(&log, &[&line], now).unwrap();
        let segments = archive_segments(&log);
        let path = &segments[0].path;
        let complete = fs::read(path).unwrap();
        fs::write(path, b"temporarily unreadable frame").unwrap();
        let mut memo = Vec::new();
        let archive = event_archive_dir(&log);
        assert_eq!(
            inside_segments_stats(&mut memo, archive.clone(), &segments).misses,
            0
        );
        fs::write(path, complete).unwrap();
        assert_eq!(
            inside_segments_stats(&mut memo, archive, &segments).misses,
            1
        );
    }

    #[test]
    fn streaming_a_broken_segment_discards_its_already_decoded_records() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let now = UtcTime::now();
        let mut archived = test_event("large_record", EventResult::Miss, 1, 2, 3, "k");
        archived.crate_name = "large_record_".repeat(2048);
        archived.ts = now - std::time::Duration::from_secs(3600);
        let line = deser_json::to_string(&archived).unwrap() + "\n";
        let mut frame = zstd::encode_all(line.repeat(4).as_bytes(), 3).unwrap();
        let mut broken = zstd::encode_all(line.as_bytes(), 3).unwrap();
        broken.truncate(broken.len() - 1);
        frame.extend(broken);
        let archive = event_archive_dir(&log);
        fs::create_dir_all(&archive).unwrap();
        let second = archived.ts.timestamp();
        fs::write(
            archive.join(format!("{second:011}-{second:011}-1-1.jsonl.zst")),
            frame,
        )
        .unwrap();
        let mut live = test_event("live", EventResult::LocalHit, 1, 2, 3, "k");
        live.ts = now;
        log_event(&log, &live).unwrap();
        let segment = archive_segments(&log);
        let decoded = read_segment(&segment[0].path)
            .unwrap()
            .take(8)
            .collect::<Vec<_>>();
        assert!(decoded.iter().any(Result::is_ok));
        assert!(decoded.iter().any(Result::is_err));
        let events = read_events_since(&log, now - std::time::Duration::from_secs(86400)).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].crate_name, "live");
    }

    #[test]
    fn the_stats_memo_stays_bounded_across_many_archives() {
        let dir = tempfile::tempdir().unwrap();
        let now = UtcTime::now();
        let mut memo = Vec::new();
        for i in 0..12 {
            let log = dir.path().join(format!("events-{i}.jsonl"));
            let mut event = test_event("bounded", EventResult::Miss, 1, 2, 3, "k");
            event.ts = now - std::time::Duration::from_secs(3600);
            let line = deser_json::to_string(&event).unwrap() + "\n";
            archive_dropped_events(&log, &[&line], now).unwrap();
            assert_eq!(
                inside_segments_stats(&mut memo, event_archive_dir(&log), &archive_segments(&log))
                    .misses,
                1
            );
            assert!(memo.len() <= 4);
        }
        assert_eq!(memo.len(), 4);
    }

    #[test]
    fn a_single_archive_segment_still_obeys_the_retention_limits() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let archive = event_archive_dir(&log);
        fs::create_dir_all(&archive).unwrap();
        let now = UtcTime::now();
        let old = now.timestamp() - 11;
        let path = archive.join(format!("{old:011}-{old:011}-1-1.jsonl.zst"));
        fs::write(&path, b"1234").unwrap();
        prune_event_archive(&log, now, 10, 100);
        assert!(!path.exists());
        let current = now.timestamp();
        let path = archive.join(format!("{current:011}-{current:011}-1-1.jsonl.zst"));
        fs::write(&path, b"1234").unwrap();
        prune_event_archive(&log, now, 10, 3);
        assert!(!path.exists());
        assert_eq!(EVENT_ARCHIVE_MAX_BYTES, 536_870_912);
    }

    #[test]
    fn test_compute_stats() {
        let events = vec![
            test_event("a", EventResult::LocalHit, 10, 300, 100, "k1"),
            test_event("b", EventResult::LocalHit, 5, 250, 150, "k1b"),
            test_event("c", EventResult::LocalHit, 50, 900, 200, "k2"),
            test_event("dup", EventResult::Dup, 700, 650, 400, "kdup"),
            test_event("d", EventResult::Miss, 1000, 950, 500, "k3"),
            test_event("e", EventResult::Error, 5, 0, 0, "k4"),
            test_event("f", EventResult::Skipped, 0, 0, 0, "k5"),
            test_event("g", EventResult::Passthrough, 25, 0, 0, ""),
        ];

        let stats = compute_stats(&events);
        assert_eq!(stats.local_hits, 3);
        assert_eq!(stats.dups, 1);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.errors, 1);
        assert_eq!(stats.total_size, 1350);
        assert_eq!(stats.total_elapsed_ms, 1770);
        assert_eq!(stats.hit_elapsed_ms, 65);
        assert_eq!(stats.miss_elapsed_ms, 1700);
        assert_eq!(stats.hit_compile_time_ms, 1450);
        assert_eq!(stats.miss_compile_time_ms, 1600);
    }

    #[test]
    fn test_compute_stats_empty() {
        let stats = compute_stats(&[]);
        assert_eq!(stats.local_hits, 0);
    }

    #[test]
    fn compute_stats_aggregates_copy_reasons() {
        // Distinct powers of two so any swapped operator or field still
        // changes the sum.
        let mut event = BuildEvent::new_for_test("a", EventResult::Miss);
        event.store_copy_cross_device_bytes = 1;
        event.store_copy_permission_bytes = 2;
        event.store_copy_ineligible_bytes = 4;
        event.store_copy_other_bytes = 8;
        event.restore_copy_cross_device_bytes = 16;
        event.restore_copy_permission_bytes = 32;
        event.restore_copy_exclusive_bytes = 64;
        event.restore_copy_other_bytes = 128;
        let stats = compute_stats(&[event]);
        assert_eq!(stats.store_copy_cross_device_bytes, 1);
        assert_eq!(stats.store_copy_permission_bytes, 2);
        assert_eq!(stats.store_copy_ineligible_bytes, 4);
        assert_eq!(stats.store_copy_other_bytes, 8);
        assert_eq!(stats.restore_copy_cross_device_bytes, 16);
        assert_eq!(stats.restore_copy_permission_bytes, 32);
        assert_eq!(stats.restore_copy_exclusive_bytes, 64);
        assert_eq!(stats.restore_copy_other_bytes, 128);
    }

    #[test]
    fn test_clear_events() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        let event = test_event("test", EventResult::Miss, 100, 80, 1024, "key");
        log_event(&log_path, &event).unwrap();

        assert!(!read_events(&log_path).unwrap().is_empty());
        clear_events(&log_path).unwrap();
        assert!(read_events(&log_path).unwrap().is_empty());
    }

    #[test]
    fn test_clear_events_nonexistent() {
        clear_events(Path::new("/nonexistent/events.jsonl")).unwrap();
    }

    #[test]
    fn test_rotate_skips_small_file() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        let event = test_event("test", EventResult::Miss, 100, 80, 1024, "key");
        log_event(&log_path, &event).unwrap();

        let size_before = fs::metadata(&log_path).unwrap().len();
        // max_size is larger than the file — should not rotate
        rotate_if_needed(&log_path, 1_000_000, 10).unwrap();
        let size_after = fs::metadata(&log_path).unwrap().len();
        assert_eq!(size_before, size_after);
    }

    /// One event log line in `session`, padded to `bytes`.
    fn session_line(session: &str, bytes: usize) -> String {
        let head = format!("{{\"session_id\":\"{session}\",\"pad\":\"");
        let tail = "\"}\n";
        let pad = bytes.saturating_sub(head.len() + tail.len());
        format!("{head}{}{tail}", "x".repeat(pad))
    }

    #[test]
    fn rotation_keeps_the_whole_build_in_progress() {
        // Five lines of an old build, then eight of the current one: more
        // than `keep_lines` (3), all under the cap.
        let owned: Vec<String> = (0..5)
            .map(|_| session_line("old", 50))
            .chain((0..8).map(|_| session_line("now", 50)))
            .collect();
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        assert_eq!(
            retained_suffix(&lines, 3, 10_000),
            RetainedSuffix {
                start: 5,
                cut_session: None
            }
        );
        // `keep_lines` still wins when it reaches further back.
        assert_eq!(retained_suffix(&lines, 10, 10_000).start, 3);
    }

    #[test]
    fn a_build_larger_than_the_cap_is_cut_and_named() {
        let owned: Vec<String> = (0..2)
            .map(|_| session_line("old", 100))
            .chain((0..6).map(|_| session_line("now", 100)))
            .collect();
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        // Half of max_size holds four 100-byte lines: two of the build go.
        assert_eq!(
            retained_suffix(&lines, 1, 800),
            RetainedSuffix {
                start: 4,
                cut_session: Some("now".to_string())
            }
        );
        // Exactly the whole build fits in half of max_size: nothing is cut.
        assert_eq!(
            retained_suffix(&lines, 1, 1200),
            RetainedSuffix {
                start: 2,
                cut_session: None
            }
        );
        // The newest line always stays, even over the cap.
        assert_eq!(retained_suffix(&lines, 1, 20).start, 7);
    }

    #[test]
    fn lines_without_a_session_rotate_by_count() {
        let lines = ["a\n", "b\n", "c\n", "d\n"];
        assert_eq!(
            retained_suffix(&lines, 2, 1_000),
            RetainedSuffix {
                start: 2,
                cut_session: None
            }
        );
        let unnamed = session_line("", 20);
        assert_eq!(line_session(&unnamed), None);
        assert_eq!(
            line_session(&session_line("s1", 40)),
            Some("s1".to_string())
        );
    }

    #[test]
    fn choosing_what_to_keep_stays_linear_in_the_log() {
        // A 64 MiB log of short events is about 46,000 lines. Summing the
        // tail afresh for every candidate start took seconds here.
        let owned: Vec<String> = (0..50_000)
            .map(|i| session_line(if i < 25_000 { "old" } else { "now" }, 60))
            .collect();
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let started = std::time::Instant::now();
        let kept = retained_suffix(&lines, 10, 60 * 1_000);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
        assert_eq!(kept.start, 50_000 - 500);
        assert_eq!(kept.cut_session.as_deref(), Some("now"));
    }

    #[test]
    fn rotation_keeps_half_the_size_that_triggers_it() {
        assert_eq!(retention_cap(64), 32);
        assert_eq!(retention_cap(65), 32);
    }

    #[test]
    fn a_rotated_log_still_holds_every_event_of_the_build_in_progress() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let mut event = test_event("old", EventResult::Miss, 100, 80, 1024, "key");
        event.session_id = "earlier".to_string();
        for _ in 0..60 {
            log_event(&log_path, &event).unwrap();
        }
        event.session_id = "current".to_string();
        for _ in 0..30 {
            log_event(&log_path, &event).unwrap();
        }
        let line_len = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .len() as u64
            + 1;
        // 90 lines against a 64-line trigger; the 30-line build fits in half
        // of it, and keep_lines is far smaller than the build.
        rotate_if_needed(&log_path, line_len * 64, 5).unwrap();

        let kept = read_events(&log_path).unwrap();
        assert_eq!(
            kept.iter().filter(|e| e.session_id == "current").count(),
            30
        );
        assert!(kept.iter().all(|e| e.session_id == "current"));
        assert_eq!(session_cut_by_rotation(&log_path), None);

        // A build too large for the cap is cut, and the log says which.
        for _ in 0..40 {
            log_event(&log_path, &event).unwrap();
        }
        rotate_if_needed(&log_path, line_len * 20, 5).unwrap();
        assert_eq!(
            session_cut_by_rotation(&log_path).as_deref(),
            Some("current")
        );
    }

    #[test]
    fn test_rotate_nonexistent() {
        rotate_if_needed(Path::new("/nonexistent/events.jsonl"), 100, 10).unwrap();
    }

    #[test]
    fn test_rotate_transfers_trims_to_keep_lines_when_oversized() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("transfers.jsonl");
        // 100 lines, well over a 100-byte cap.
        let body: String = (0..100).map(|i| format!("line {i}\n")).collect();
        fs::write(&log_path, body).unwrap();

        rotate_transfers_if_needed(&log_path, 100, 10).unwrap();

        let kept = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = kept.lines().collect();
        assert_eq!(lines.len(), 10, "should keep the last 10 lines");
        assert_eq!(lines[0], "line 90", "keeps the tail");
        assert_eq!(lines[9], "line 99");
    }

    /// The size-cap re-trim inside rotation removes lines from the front
    /// until the retained bytes fit `max_size` — and stops exactly there,
    /// keeping everything that fits. Pins the byte accounting the #528
    /// cursor contract depends on: a drifting counter would either gut the
    /// retained window or leave it over the cap.
    #[test]
    fn rotation_size_cap_trims_to_exactly_what_fits() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        // 100 fixed-width 9-byte lines.
        let body: String = (0..100).map(|i| format!("line {i:03}\n")).collect();
        fs::write(&log_path, body).unwrap();

        // keep_lines retains 50 lines (450 bytes); the 180-byte cap must trim
        // the front down to exactly the last 20.
        rotate_if_needed(&log_path, 180, 50).unwrap();

        let kept = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = kept.lines().collect();
        assert_eq!(lines.len(), 20, "exactly the lines that fit are retained");
        assert_eq!(lines[0], "line 080");
        assert_eq!(lines[19], "line 099");
    }

    #[test]
    fn test_rotate_transfers_skips_small_and_nonexistent() {
        // Nonexistent file: no-op.
        rotate_transfers_if_needed(Path::new("/nonexistent/transfers.jsonl"), 100, 10).unwrap();
        // Under the cap: left untouched.
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("transfers.jsonl");
        fs::write(&log_path, "a\nb\n").unwrap();
        rotate_transfers_if_needed(&log_path, 1_000_000, 1).unwrap();
        assert_eq!(fs::read_to_string(&log_path).unwrap(), "a\nb\n");
    }

    #[test]
    fn test_event_tailer_handles_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        let event = test_event("test", EventResult::Miss, 100, 80, 1024, "key");

        // Write several events and advance tailer position
        for _ in 0..10 {
            log_event(&log_path, &event).unwrap();
        }
        let mut tailer = EventTailer::from_start(log_path.clone());
        assert_eq!(tailer.poll().unwrap().len(), 10);

        // Truncate (simulate rotation)
        fs::write(&log_path, "").unwrap();
        log_event(&log_path, &event).unwrap();

        // Tailer should detect truncation and reset
        let events = tailer.poll().unwrap();
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn test_read_transfers_missing_file_is_empty() {
        let got = read_transfers(Path::new("/nonexistent/transfers.jsonl")).unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn test_read_transfers_skips_blank_and_invalid_lines() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("transfers.jsonl");
        // A blank line and a non-JSON line are both skipped, not fatal.
        fs::write(&log, "\n   \nnot json at all\n{ partial: \n").unwrap();
        let got = read_transfers(&log).unwrap();
        assert!(got.is_empty(), "invalid transfer lines are skipped");
    }

    #[test]
    fn test_event_tailer_handles_rename_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        let event = test_event("test", EventResult::Miss, 100, 80, 1024, "key");

        // Write several events
        for _ in 0..5 {
            log_event(&log_path, &event).unwrap();
        }

        // Start tailing from start
        let mut tailer = EventTailer::from_start(log_path.clone());
        assert_eq!(tailer.poll().unwrap().len(), 5);

        rotate_if_needed(&log_path, 1500, 2).unwrap();

        // Write 10 more events to the newly rotated log (new file will have 2 kept + 10 new = 12 events).
        // This ensures the replacement file is larger than the tailer's previous byte offset (5 events),
        // exercising rotation reconciliation instead of the file_len < position fallback.
        for _ in 0..10 {
            log_event(&log_path, &event).unwrap();
        }

        // Exactly-once across rotation (#528): the 2 retained events were
        // already delivered before the rotation and must NOT be re-delivered;
        // only the 10 new events appear.
        let events = tailer.poll().unwrap();
        assert_eq!(events.len(), 10);
    }

    /// kunobi-ninja/kache#528: a tailer that lags behind a rotation must
    /// receive retained-but-never-delivered events exactly once — the marker
    /// maps its cursor onto the rotated file rather than resetting to 0
    /// (duplicates) or to the end (loss).
    #[test]
    fn lagging_tailer_gets_retained_undelivered_events_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        for i in 0..10 {
            let event = test_event(&format!("c{i}"), EventResult::Miss, 100, 80, 1024, "key");
            log_event(&log_path, &event).unwrap();
        }
        let mut tailer = EventTailer::from_start(log_path.clone());
        assert_eq!(tailer.poll().unwrap().len(), 10);

        // Two more events the tailer has NOT polled yet, then a rotation
        // that keeps the last 4 lines: c8, c9, c10, c11.
        for i in 10..12 {
            let event = test_event(&format!("c{i}"), EventResult::Miss, 100, 80, 1024, "key");
            log_event(&log_path, &event).unwrap();
        }
        // Cap chosen to trigger rotation (12 lines exceed half the file) while
        // comfortably fitting the 4 retained lines, so the size-cap re-trim
        // inside rotation does not eat them.
        let max_size = fs::metadata(&log_path).unwrap().len() / 2;
        rotate_if_needed(&log_path, max_size, 4).unwrap();

        let names: Vec<String> = tailer
            .poll()
            .unwrap()
            .into_iter()
            .map(|e| e.crate_name)
            .collect();
        assert_eq!(
            names,
            vec!["c10".to_string(), "c11".to_string()],
            "undelivered retained events arrive exactly once; delivered ones are not repeated"
        );
        assert!(
            tailer.poll().unwrap().is_empty(),
            "cursor lands exactly at the retained end — nothing re-delivered"
        );
    }

    /// kunobi-ninja/kache#528: a writer that dies after a short write leaves
    /// an unterminated fragment; the NEXT event's append must not merge onto
    /// it into one unparseable line (which would lose the valid event too).
    /// The appender terminates the abandoned fragment first.
    #[test]
    fn abandoned_torn_line_does_not_poison_the_next_event() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        let first = test_event("first", EventResult::Miss, 100, 80, 1024, "key");
        log_event(&log_path, &first).unwrap();

        // Simulate a writer dying after a short write, lock released.
        {
            let mut file = OpenOptions::new().append(true).open(&log_path).unwrap();
            file.write_all(br#"{"crate_name":"abandoned"#).unwrap();
        }

        let next = test_event("next", EventResult::Miss, 100, 80, 1024, "key");
        log_event(&log_path, &next).unwrap();

        let mut tailer = EventTailer::from_start(log_path);
        let names: Vec<String> = tailer
            .poll()
            .unwrap()
            .into_iter()
            .map(|e| e.crate_name)
            .collect();
        assert_eq!(
            names,
            vec!["first".to_string(), "next".to_string()],
            "the abandoned fragment is skipped alone; the valid event survives"
        );
        assert!(tailer.poll().unwrap().is_empty());
    }

    /// kunobi-ninja/kache#528: an unterminated final line (short write) must
    /// not be consumed — the cursor stays before it so the event is delivered
    /// once the newline lands, instead of being silently lost.
    #[test]
    fn torn_final_line_is_not_consumed_until_terminated() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        let whole = test_event("whole", EventResult::Miss, 100, 80, 1024, "key");
        log_event(&log_path, &whole).unwrap();

        let torn = test_event("torn", EventResult::Miss, 100, 80, 1024, "key");
        let torn_line = deser_json::to_string(&torn).unwrap();
        let (head, tail) = torn_line.split_at(torn_line.len() / 2);
        {
            let mut f = OpenOptions::new().append(true).open(&log_path).unwrap();
            f.write_all(head.as_bytes()).unwrap();
        }

        let mut tailer = EventTailer::from_start(log_path.clone());
        let first = tailer.poll().unwrap();
        assert_eq!(
            first.len(),
            1,
            "only the newline-terminated line is consumed"
        );
        assert_eq!(first[0].crate_name, "whole");

        // Writer completes the line: the event must surface, not vanish.
        {
            let mut f = OpenOptions::new().append(true).open(&log_path).unwrap();
            f.write_all(tail.as_bytes()).unwrap();
            f.write_all(b"\n").unwrap();
        }
        let second = tailer.poll().unwrap();
        assert_eq!(second.len(), 1, "completed line is delivered exactly once");
        assert_eq!(second[0].crate_name, "torn");
        assert!(tailer.poll().unwrap().is_empty());
    }

    #[test]
    fn test_concurrent_log_append_and_rotate() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("events.jsonl");

        // Seed with a first event to ensure the file exists
        let first_event = test_event("0", EventResult::LocalHit, 10, 10, 100, "key0");
        log_event(&log_path, &first_event).unwrap();

        let running = Arc::new(AtomicBool::new(true));
        let appender_done = Arc::new(AtomicBool::new(false));

        // Spawn a background rotator thread
        let log_path_clone = log_path.clone();
        let running_clone = running.clone();
        let rotator = std::thread::spawn(move || {
            // Keep 100 lines, max_size 65536 to trigger rotation.
            // A larger cap reduces scheduler-dependent flakiness while keeping rotation behavior.
            while running_clone.load(Ordering::Relaxed) {
                let _ = rotate_if_needed(&log_path_clone, 65536, 100);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });

        // Spawn appender thread
        let log_path_clone2 = log_path.clone();
        let appender_done_clone = appender_done.clone();
        let appender = std::thread::spawn(move || {
            for i in 1..=200 {
                let event = test_event(&i.to_string(), EventResult::LocalHit, 10, 10, 100, "key");
                log_event(&log_path_clone2, &event).expect("log_event failed");
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            appender_done_clone.store(true, Ordering::Relaxed);
        });

        // Spawn tailer thread
        let log_path_clone3 = log_path.clone();
        let running_clone3 = running.clone();
        let appender_done_clone2 = appender_done.clone();
        let tailer_thread = std::thread::spawn(move || {
            let mut tailer = EventTailer::from_start(log_path_clone3);
            let mut polled_ids = std::collections::HashSet::new();

            while running_clone3.load(Ordering::Relaxed)
                || !appender_done_clone2.load(Ordering::Relaxed)
            {
                if let Ok(events) = tailer.poll() {
                    for event in events {
                        if let Ok(id) = event.crate_name.parse::<usize>() {
                            polled_ids.insert(id);
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }

            // Final drain
            if let Ok(events) = tailer.poll() {
                for event in events {
                    if let Ok(id) = event.crate_name.parse::<usize>() {
                        polled_ids.insert(id);
                    }
                }
            }
            polled_ids
        });

        appender.join().unwrap();
        running.store(false, Ordering::Relaxed);
        rotator.join().unwrap();
        let polled_ids = tailer_thread.join().unwrap();

        // Verify the final log file contents
        let content = fs::read_to_string(&log_path).unwrap();

        // 1. Assert trailing newline is preserved exactly
        assert!(content.ends_with("\n"), "log must end with a newline");
        assert!(
            !content.ends_with("\n\n"),
            "log must not end with double newlines"
        );

        // 2. Parse surviving events
        let mut ids = Vec::new();
        for line in content.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let event: BuildEvent =
                deser_json::from_str(line).expect("each line must be valid JSON");
            let id: usize = event
                .crate_name
                .parse()
                .expect("crate name must be parsed as id");
            ids.push(id);
        }

        // 3. Verify no gaps in the surviving sequence in the log file
        assert!(!ids.is_empty(), "at least some events must survive");
        assert!(ids.len() > 1, "multiple events must survive");
        let start = ids[0];
        let end = ids[ids.len() - 1];
        let expected: Vec<usize> = (start..=end).collect();
        assert_eq!(
            ids, expected,
            "there must be no missing events or gaps in the surviving log: got {:?}",
            ids
        );

        // 4. The tailer must still be following the log after rotations — i.e. it
        // observed the final event.
        //
        // It may legitimately miss earlier events: the rotator trims to `keep_lines`
        // concurrently, so an event appended and then rotated away before the tailer
        // next polled was never observable. That is rotation working, not event loss —
        // asserting the tailer sees *every* id makes this test a race it can only win
        // when the tailer happens to outrun the rotator (it flaked on Windows CI).
        //
        // What must hold is that rotation never leaves the tailer stranded on the old
        // inode (kunobi-ninja/kache#518): if it did, it would stop seeing new events
        // entirely and never reach the last one. The deterministic inode-swap guard is
        // `test_event_tailer_handles_rename_rotation`; this is its concurrent analogue.
        //
        // In addition, we verify that the events observed by the tailer form a gap-free
        // sequence (excluding any missed events rotated away before the tailer could poll).
        let mut actual_polled: Vec<usize> = polled_ids.into_iter().collect();
        actual_polled.sort();
        assert!(
            !actual_polled.is_empty(),
            "EventTailer must have observed some events"
        );

        let start_id = actual_polled[0];
        let end_id = *actual_polled.last().unwrap();
        let expected_sequence: Vec<usize> = (start_id..=end_id).collect();
        assert_eq!(
            actual_polled, expected_sequence,
            "EventTailer must not miss any events in its observed sequence: got {:?}",
            actual_polled
        );

        assert_eq!(
            end_id,
            200,
            "EventTailer stopped following the log across rotation: never observed the \
             final event (saw {} ids, max {:?})",
            actual_polled.len(),
            actual_polled.last()
        );
    }
}

#[cfg(test)]
mod cleanup_and_rebuild_tests {
    use super::*;

    #[test]
    fn legacy_build_event_omits_rebuilt_claims_and_new_fields_round_trip() {
        let event = BuildEvent::new_for_test("example", EventResult::Miss);
        let legacy = deser_value::to_value(&event).unwrap();
        for field in [
            "rebuilt_package",
            "rebuilt_fingerprint",
            "rebuilt_path",
            "rebuilt_paths",
        ] {
            assert!(legacy.get(field).is_none());
        }
        let restored: BuildEvent = deser_value::from_value(&legacy).unwrap();
        assert!(restored.rebuilt_package.is_none());
        assert!(restored.rebuilt_fingerprint.is_none());
        assert!(restored.rebuilt_path.is_none());
        assert!(restored.rebuilt_paths.is_empty());
        let mut rebuilt = event;
        rebuilt.schema = 26;
        rebuilt.rebuilt_package = Some("package-name".into());
        rebuilt.rebuilt_fingerprint = Some("input-key".into());
        rebuilt.rebuilt_path = Some("/target/example".into());
        rebuilt.rebuilt_paths = vec!["/target/example".into(), "/target/example.d".into()];
        let raw = deser_json::to_string(&rebuilt).unwrap();
        assert_eq!(deser_json::from_str::<BuildEvent>(&raw).unwrap(), rebuilt);
    }
}
