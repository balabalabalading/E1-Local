//! Explicit manual hardware probe. No arguments only print usage. Supplying all
//! three parameters intentionally opens the selected sink and starts E1 capture.
use e1_desktop_core::Client;
use e1_microphone::{Microphone, Options, Phase, RemoteStop, Snapshot, StopMode};
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const USAGE: &str =
    "Usage: probe <absolute-existing-config.json> <explicit-output-device-id> <seconds:1..10>";
struct Arguments {
    path: PathBuf,
    output: String,
    seconds: u64,
}
fn arguments(args: Vec<OsString>) -> Result<Option<Arguments>, &'static str> {
    if args.is_empty() || (args.len() == 1 && args[0] == "--help") {
        return Ok(None);
    }
    if args.len() != 3 {
        return Err(USAGE);
    }
    let path = PathBuf::from(&args[0]);
    let output = args[1].to_str().ok_or(USAGE)?.to_owned();
    let seconds = args[2]
        .to_str()
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or(USAGE)?;
    if !path.is_absolute() || output.is_empty() || !(1..=10).contains(&seconds) {
        return Err(USAGE);
    }
    Ok(Some(Arguments {
        path,
        output,
        seconds,
    }))
}
fn client(path: &PathBuf) -> Result<Client, &'static str> {
    let file = File::open(path)
        .map_err(|_| "Cannot read the explicitly selected existing pairing file")?;
    let mut bytes = Vec::new();
    file.take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read pairing file")?;
    if bytes.len() > 65536 {
        return Err("Pairing file exceeds size limit");
    }
    let config: e1_service::PairingConfig =
        serde_json::from_slice(&bytes).map_err(|_| "Invalid pairing JSON")?;
    config
        .client()
        .map_err(|_| "Probe requires a valid existing v2 or v3 pairing")
}
fn print_snapshot(snapshot: &Snapshot) {
    let remote = match snapshot.remote_stop {
        RemoteStop::NotRequired => "not-required",
        RemoteStop::Pending => "pending",
        RemoteStop::Acknowledged => "acknowledged",
        RemoteStop::Failed(_) => "failed",
    };
    println!("Phase: {:?}; remote stop: {remote}", snapshot.phase);
    if let Some(audio) = &snapshot.audio {
        println!(
            "Audio: inputFrames={} queuedFrames={} droppedFrames={} underrunFrames={} streamErrors={} peak={:.4} rms={:.4}",
            audio.input_frames,
            audio.queued_frames,
            audio.dropped_frames,
            audio.underrun_frames,
            audio.stream_errors,
            audio.peak,
            audio.rms
        );
    }
}
fn run() -> Result<(), &'static str> {
    let Some(args) = arguments(std::env::args_os().skip(1).collect())? else {
        println!("{USAGE}");
        return Ok(());
    };
    let microphone = Microphone::native(client(&args.path)?, args.output, 120, Options::default())
        .map_err(|_| "Cannot prepare explicit microphone session")?;
    microphone
        .start()
        .map_err(|_| "Cannot start microphone worker")?;
    let startup_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let snapshot = microphone.snapshot();
        if snapshot.phase == Phase::Running {
            print_snapshot(&snapshot);
            break;
        }
        if snapshot.phase != Phase::Starting || Instant::now() >= startup_deadline {
            let _ = microphone.stop(StopMode::Immediate, Duration::from_secs(2));
            print_snapshot(&microphone.snapshot());
            return Err("Microphone did not become ready within startup limit");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let end = Instant::now() + Duration::from_secs(args.seconds);
    while Instant::now() < end {
        if microphone.snapshot().phase != Phase::Running {
            let _ = microphone.stop(StopMode::Immediate, Duration::from_secs(2));
            print_snapshot(&microphone.snapshot());
            return Err("Microphone ended before the selected duration");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // Capture live levels before stop deliberately resets/mutes the meter.
    print_snapshot(&microphone.snapshot());
    let snapshot = microphone
        .stop(
            StopMode::Drain(Duration::from_millis(500)),
            Duration::from_secs(3),
        )
        .map_err(|_| {
            print_snapshot(&microphone.snapshot());
            "Stop deadline expired; cleanup is still pending"
        })?;
    print_snapshot(&snapshot);
    if snapshot.phase != Phase::Stopped {
        return Err("Microphone cleanup or playback completion failed");
    }
    Ok(())
}
fn main() {
    if let Err(message) = run() {
        eprintln!("Probe failed: {message}");
        std::process::exit(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn values(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }
    #[test]
    fn no_arguments_are_usage_only() {
        assert!(arguments(vec![]).unwrap().is_none());
        assert!(arguments(values(&["--help"])).unwrap().is_none());
    }
    #[test]
    fn explicit_path_endpoint_and_bounded_duration_are_required() {
        for args in [
            vec!["relative.json", "output", "1"],
            vec!["/nonexistent.json", "", "1"],
            vec!["/nonexistent.json", "output", "0"],
            vec!["/nonexistent.json", "output", "11"],
            vec!["/nonexistent.json", "output"],
        ] {
            assert!(arguments(values(&args)).is_err());
        }
        let path = std::env::temp_dir().join("e1-probe-nonexistent.json");
        let args = arguments(vec![
            path.into_os_string(),
            OsString::from("selected-id"),
            OsString::from("10"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(args.output, "selected-id");
        assert_eq!(args.seconds, 10);
    }
    fn legacy_config() -> serde_json::Value {
        serde_json::json!({
            "host": "172.22.44.61", "port": 47437, "token": "ab".repeat(32),
            "fingerprint": "cd".repeat(32),
            "remoteDir": "/userdata/.e1-local-agent-0123456789abcdef",
            "protocolVersion": 2, "lifecycle": "persistent"
        })
    }
    fn secure_config() -> serde_json::Value {
        let mut config = legacy_config();
        let material = e1_pairing::issue(&"cd".repeat(32), std::time::SystemTime::now()).unwrap();
        config["protocolVersion"] = 3.into();
        config["tlsCaDer"] = e1_pairing::encode_ca(&material.ca_der).into();
        config["tlsServerName"] = material.server_name.into();
        config
    }
    fn configured_client(config: &serde_json::Value) -> Result<Client, &'static str> {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&serde_json::to_vec(config).unwrap())
            .unwrap();
        client(&file.path().to_path_buf())
    }
    #[test]
    fn explicit_v3_uses_secure_client_and_v2_stays_legacy_without_connecting() {
        assert!(configured_client(&secure_config()).unwrap().is_secure());
        assert!(!configured_client(&legacy_config()).unwrap().is_secure());
    }
    #[test]
    fn invalid_or_missing_tls_and_mixed_v2_fields_are_rejected_without_fallback() {
        let secure = secure_config();
        let mut cases = Vec::new();
        for key in ["tlsCaDer", "tlsServerName"] {
            let mut missing = secure.clone();
            missing.as_object_mut().unwrap().remove(key);
            cases.push(missing);
            let mut null = secure.clone();
            null[key] = serde_json::Value::Null;
            cases.push(null);
            let mut mixed = legacy_config();
            mixed[key] = secure[key].clone();
            cases.push(mixed);
            let mut mixed_null = legacy_config();
            mixed_null[key] = serde_json::Value::Null;
            cases.push(mixed_null);
        }
        let mut bad_ca = secure.clone();
        bad_ca["tlsCaDer"] = "not-a-valid-certificate".into();
        cases.push(bad_ca);
        let mut wrong_name = secure;
        wrong_name["tlsServerName"] = "other.local".into();
        cases.push(wrong_name);
        for config in cases {
            assert!(configured_client(&config).is_err());
        }
    }
    #[test]
    fn pairing_read_remains_bounded_and_errors_do_not_expose_credentials() {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&vec![b'a'; 65537]).unwrap();
        assert_eq!(
            client(&file.path().to_path_buf()).err(),
            Some("Pairing file exceeds size limit")
        );
        let mut invalid = legacy_config();
        invalid["token"] = "PRIVATE-PAIRING-SECRET".into();
        let error = configured_client(&invalid).unwrap_err();
        assert!(!error.contains("PRIVATE-PAIRING-SECRET"));
    }
}
