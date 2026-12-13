//! Explicit manual probe for an authenticated, verified recording download.
use e1_desktop_core::{Client, Recording};
use e1_transfer::{TransferOptions, TransferRequest, import_recording};
use serde::Deserialize;
use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const USAGE: &str = "Usage: download_probe <absolute-session.json> <recording-id> <absolute-temporary-output-directory>";
struct Args {
    config: PathBuf,
    recording_id: u64,
    output: PathBuf,
}
impl Args {
    // Pure validation happens before config reads, connections, or file writes.
    fn parse(values: impl IntoIterator<Item = OsString>) -> Result<Self, &'static str> {
        let mut values = values.into_iter();
        let config = PathBuf::from(values.next().ok_or(USAGE)?);
        let raw_id = values.next().ok_or(USAGE)?;
        let output = PathBuf::from(values.next().ok_or(USAGE)?);
        if values.next().is_some() || !config.is_absolute() || !output.is_absolute() {
            return Err(USAGE);
        }
        let raw_id = raw_id
            .to_str()
            .ok_or("Recording ID must be a positive integer")?;
        if raw_id.is_empty() || !raw_id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("Recording ID must be a positive integer");
        }
        let recording_id = raw_id
            .parse::<u64>()
            .map_err(|_| "Recording ID out of range")?;
        if recording_id == 0 || recording_id > i64::MAX as u64 {
            return Err("Recording ID out of range");
        }
        Ok(Self {
            config,
            recording_id,
            output,
        })
    }
}
#[derive(Deserialize)]
struct Settings {
    host: Ipv4Addr,
    port: u16,
    token: String,
    fingerprint: String,
    #[serde(rename = "protocolVersion")]
    protocol_version: u8,
}
impl Settings {
    fn validate(&self) -> Result<(), &'static str> {
        if self.protocol_version != 2 || self.port != 47437 || !self.host.is_private() {
            return Err("An explicit private-LAN protocol v2 pairing is required");
        }
        if self.fingerprint.len() != 64
            || !self
                .fingerprint
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err("Pairing fingerprint must be 64 lowercase hexadecimal characters");
        }
        Ok(())
    }
}
fn select_recording(rows: &[Recording], id: u64) -> Result<&Recording, &'static str> {
    let mut matching = rows.iter().filter(|recording| recording.id == id);
    let recording = matching
        .next()
        .ok_or("The requested recording ID is not in the authenticated LIST")?;
    if matching.next().is_some() {
        return Err("The authenticated LIST contains duplicate requested IDs");
    }
    if !recording.selectable || !recording.completed || !recording.local {
        return Err("The requested recording must be selectable, completed, and locally stored");
    }
    Ok(recording)
}
fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let settings: Settings = serde_json::from_slice(&std::fs::read(&args.config)?)?;
    settings.validate()?;
    if let Ok(metadata) = std::fs::symlink_metadata(&args.output) {
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err("Output must be an explicit directory, not a file or symbolic link".into());
        }
    }
    let client = Client::new(
        SocketAddr::new(settings.host.into(), settings.port),
        &settings.token,
        Duration::from_secs(10),
    )?;
    let list = client.list_recordings()?;
    let recording = select_recording(&list.items, args.recording_id)?;
    println!("Selected recording ID: {}", recording.id);
    let outcome = import_recording(
        &client,
        TransferRequest {
            fingerprint: &settings.fingerprint,
            recording,
            directory: &args.output,
        },
        TransferOptions::default(),
        &AtomicBool::new(false),
        |progress| {
            println!(
                "progress stage={:?} copied={} total={} attempt={}",
                progress.stage, progress.copied, progress.total, progress.attempt
            )
        },
    )?;
    println!("result {}", serde_json::to_string(&outcome)?);
    Ok(())
}
fn main() {
    let result = Args::parse(std::env::args_os().skip(1))
        .map_err(|error| -> Box<dyn std::error::Error> { error.into() })
        .and_then(run);
    if let Err(error) = result {
        eprintln!("Download probe failed: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    fn values(id: &str) -> Vec<OsString> {
        let root = std::env::temp_dir();
        vec![
            root.join("session.json").into_os_string(),
            id.into(),
            root.join("e1-download-probe").into_os_string(),
        ]
    }
    fn recording(id: u64) -> e1_desktop_core::Recording {
        e1_desktop_core::Recording {
            id,
            filename: "recording.mp3".into(),
            created: "today".into(),
            duration_seconds: 1,
            completed: true,
            local: true,
            selectable: true,
            size_bytes: 4,
        }
    }
    #[test]
    fn arguments_require_all_explicit_absolute_paths_and_positive_id() {
        assert!(Args::parse(Vec::<OsString>::new()).is_err());
        let args = Args::parse(values("56")).unwrap();
        assert_eq!(args.recording_id, 56);
        assert!(args.config.is_absolute());
        assert!(args.output.is_absolute());
        for id in ["0", "-1", "+1", "x", "9223372036854775808"] {
            assert!(Args::parse(values(id)).is_err());
        }
        let mut relative = values("56");
        relative[0] = "session.json".into();
        assert!(Args::parse(relative).is_err());
        let mut relative = values("56");
        relative[2] = "output".into();
        assert!(Args::parse(relative).is_err());
        let mut extra = values("56");
        extra.push("extra".into());
        assert!(Args::parse(extra).is_err());
    }
    #[test]
    fn selection_requires_exact_unique_completed_local_selectable_recording() {
        let rows = vec![recording(55), recording(56)];
        assert_eq!(select_recording(&rows, 56).unwrap().id, 56);
        assert!(select_recording(&rows, 57).is_err());
        assert!(select_recording(&[recording(56), recording(56)], 56).is_err());
        for field in 0..3 {
            let mut row = recording(56);
            match field {
                0 => row.completed = false,
                1 => row.local = false,
                _ => row.selectable = false,
            };
            assert!(select_recording(&[row], 56).is_err());
        }
    }
}
