//! Compiled only into the personal diagnostic build. No strings from the
//! device, OS, preferences or error messages cross this boundary.
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{mpsc, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Trace {
    id: u64,
    start: Instant,
}

impl Trace {
    pub(crate) fn new() -> Self {
        Self {
            id: getrandom::u64().unwrap_or_default(),
            start: Instant::now(),
        }
    }

    pub(crate) fn emit(self, event: &'static str, detail: &'static str) {
        let Some(row) = Record::new(self, event, detail) else {
            return;
        };
        #[cfg(test)]
        TEST_ROWS.lock().unwrap().push(row);
        #[cfg(not(test))]
        if let Some(tx) = WRITER.get_or_init(writer) {
            let _ = tx.try_send(Message::Row(row));
        }
    }
}

#[derive(serde::Serialize)]
struct Record {
    schema: &'static str,
    trace_id: String,
    at_ms: u128,
    elapsed_ms: u128,
    event: &'static str,
    detail: &'static str,
}

impl Record {
    fn new(trace: Trace, event: &'static str, detail: &'static str) -> Option<Self> {
        if trace.id == 0 || !allowed(event, detail) {
            return None;
        }
        static ORIGIN: OnceLock<(Instant, u128)> = OnceLock::new();
        let (origin, base) = ORIGIN.get_or_init(|| {
            (
                Instant::now(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis(),
            )
        });
        let now = Instant::now();
        Some(Self {
            schema: "E1_PRIVATE_VOICE_LOG_V1",
            trace_id: format!("{:016x}", trace.id),
            at_ms: base + now.duration_since(*origin).as_millis(),
            elapsed_ms: now.duration_since(trace.start).as_millis(),
            event,
            detail,
        })
    }
    fn line(&self) -> Vec<u8> {
        let mut line = serde_json::to_vec(self).unwrap_or_default();
        line.push(b'\n');
        line
    }
}

#[cfg_attr(test, allow(dead_code))]
enum Message {
    Row(Record),
    Flush(mpsc::Sender<()>),
}
static WRITER: OnceLock<Option<mpsc::SyncSender<Message>>> = OnceLock::new();

#[cfg(not(test))]
fn writer() -> Option<mpsc::SyncSender<Message>> {
    let (tx, rx) = mpsc::sync_channel(512);
    std::thread::Builder::new()
        .name("local-voice-log".into())
        .spawn(move || {
            let Some(home) = dirs::home_dir() else { return };
            let path = home.join("Library/Logs/E1LocalVoice");
            for msg in rx {
                match msg {
                    Message::Row(row) => {
                        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
                            continue;
                        };
                        let _ = append(&path, now.as_secs(), &row.line());
                    }
                    Message::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        })
        .ok()?;
    Some(tx)
}

// Called only after shutdown has drained the microphone and keyboard.
pub(crate) fn flush() {
    if let Some(Some(tx)) = WRITER.get() {
        let (done, rx) = mpsc::channel();
        if tx.try_send(Message::Flush(done)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_millis(150));
        }
    }
}

const AGE: u64 = 7 * 24 * 3600;
const SEGMENT: usize = 1_000_000;
const LIMIT: u64 = 10_000_000;

// Only touch our own regular files. Rotate before writing, never on the
// audio thread. An inaccessible directory or full disk drops this row.
fn append(path: &Path, now: u64, line: &[u8]) -> io::Result<()> {
    if !path.exists() {
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    if !path.symlink_metadata()?.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let directory = fs::File::open(path)?;
    directory.try_lock().map_err(io::Error::from)?;
    let mut files = Vec::new();
    let mut total = line.len() as u64;
    for item in fs::read_dir(path)? {
        let item = item?;
        let name = item.file_name();
        let Some(stamp) = name
            .to_str()
            .and_then(|s| s.strip_prefix("voice-"))
            .and_then(|s| s.strip_suffix(".jsonl"))
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        if name != format!("voice-{stamp}.jsonl").as_str() {
            continue;
        }
        let meta = item.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 {
            continue;
        }
        if now.saturating_sub(stamp) >= AGE {
            fs::remove_file(item.path())?;
        } else {
            total += meta.len();
            files.push((stamp, meta.len()));
        }
    }
    files.sort_unstable();
    let file = |stamp| path.join(format!("voice-{stamp}.jsonl"));
    let mut keep = files.as_slice();
    while total > LIMIT {
        let Some(((stamp, len), rest)) = keep.split_first() else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        fs::remove_file(file(*stamp))?;
        total -= len;
        keep = rest;
    }
    let mut options = fs::OpenOptions::new();
    options
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW);
    let mut output = match keep.last() {
        Some(&(stamp, len))
            if now / 3600 == stamp / 3600 && len + line.len() as u64 <= SEGMENT as u64 =>
        {
            options.open(file(stamp))?
        }
        _ => options.create_new(true).open(file(now))?,
    };
    output.write_all(line)
}

#[cfg(test)]
static TEST_ROWS: std::sync::Mutex<Vec<Record>> = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn events(trace: Trace) -> Vec<(&'static str, &'static str)> {
    TEST_ROWS
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.trace_id == format!("{:016x}", trace.id))
        .map(|r| (r.event, r.detail))
        .collect()
}

fn allowed(event: &str, detail: &str) -> bool {
    match event {
        "shortcut_stream" => detail == "disconnected",
        "shortcut_press" => matches!(detail, "hold" | "tap"),
        "shortcut_dispatch" => matches!(
            detail,
            "pressed"
                | "sent"
                | "permission_denied"
                | "missing_mapping"
                | "press_failed"
                | "release_failed"
                | "held_key_conflict"
        ),
        "shortcut_release" => matches!(
            detail,
            "released" | "release_failed" | "cleanup_released" | "cleanup_release_failed"
        ),
        "input_occupancy" | "input_demand_edge" => matches!(detail, "opened" | "closed"),
        "input_demand_skipped" => matches!(detail, "stale" | "inactive"),
        "mic_request" => matches!(detail, "manual" | "keys" | "consumer"),
        "mic_queued" => detail == "consumer",
        "mic_start" | "mic_first_frame" => detail == "accepted",
        "mic_prepare" => matches!(detail, "warm_hit" | "warm_miss"),
        "mic_transport" => matches!(detail, "bluetooth" | "wifi" | "unknown"),
        "mic_output" | "mic_running" => detail == "ready",
        "mic_stop" => matches!(detail, "immediate" | "drain"),
        "mic_local_finish" => detail == "released",
        "mic_remote_stop" => matches!(detail, "pending" | "acknowledged" | "failed"),
        "mic_end" => matches!(
            detail,
            "stopped"
                | "cancelled"
                | "output_failed"
                | "output_timed_out"
                | "connection_failed"
                | "stream_interrupted"
                | "remote_stop_failed"
                | "worker_failed"
                | "keys_active"
                | "output_unavailable"
                | "gate_busy"
                | "inputs_blocked"
                | "already_active"
                | "queue_revoked"
        ),
        _ => false,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn anonymous_structured_events_filter_sensitive_details() {
        let t = Trace::new();
        assert_ne!(t.id, Trace::new().id);
        t.emit("shortcut_press", "hold");
        t.emit("shortcut_press", "/private/secret");
        t.emit("personal-input", "tap");
        assert_eq!(events(t), [("shortcut_press", "hold")]);
        let row = Record::new(t, "shortcut_press", "hold").unwrap();
        let value: serde_json::Value = serde_json::from_slice(&row.line()).unwrap();
        assert_eq!(value["event"], "shortcut_press");
        assert!(value["elapsed_ms"].is_number());
        assert_eq!(value.as_object().unwrap().len(), 6);
    }
    #[test]
    fn recent_events_survive_expiry_of_the_oldest_segment() {
        let dir = tempfile::tempdir().unwrap();
        append(dir.path(), 100, b"old\n").unwrap();
        append(dir.path(), 100 + AGE - 60, b"recent\n").unwrap();
        append(dir.path(), 100 + AGE, b"new\n").unwrap();
        let rows = fs::read_dir(dir.path())
            .unwrap()
            .map(|item| fs::read_to_string(item.unwrap().path()).unwrap())
            .collect::<String>();
        assert!(rows.contains("recent") && !rows.contains("old"));
    }
    #[test]
    fn rotates_by_volume_and_age_and_preserves_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        std::fs::write(path.join("unrelated.jsonl"), b"keep").unwrap();
        for i in 0..12 {
            append(path, 100 + i, &vec![b'x'; SEGMENT]).unwrap();
        }
        assert!(!path.join("voice-100.jsonl").exists());
        assert!(path.join("voice-111.jsonl").exists());
        append(path, 111 + AGE, b"ok\n").unwrap();
        assert_eq!(std::fs::read_dir(path).unwrap().count(), 2);
        assert!(append(&path.join("unrelated.jsonl"), 120, b"bad").is_err());
        assert_eq!(
            std::fs::read(path.join("unrelated.jsonl")).unwrap(),
            b"keep"
        );
    }
}
