// Run on the local Mac: these cases compare real sleeps with short deadlines.
use super::*;

#[test]
fn network_reassociation_can_outlast_three_short_probes_without_manual_retry() {
    let first = Server::new(
        b"abcdefghij",
        Behavior {
            drop_once: true,
            ..Default::default()
        },
    );
    let restored = Server::new(b"abcdefghij", Behavior::default());
    let dir = TempDir::new().unwrap();
    let rec = recording();
    let mut probes = 0;
    let mut states = Vec::new();
    let result = e1_transfer::import_recording_with_resolver(
        &first.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &AtomicBool::new(false),
        |progress| states.push(progress),
        |_| {
            probes += 1;
            if probes <= 4 {
                Err(std::io::Error::from(std::io::ErrorKind::ConnectionRefused).into())
            } else {
                Ok(restored.client())
            }
        },
    );
    let outcome = result.expect("temporary reconnect probes must not exhaust file attempts");
    assert_eq!(probes, 5);
    assert!(
        states
            .iter()
            .filter(|p| p.stage == ProgressStage::Retrying)
            .all(|p| (p.copied, p.total) == (4, 10))
    );
    assert!(states.iter().any(|p| p.stage == ProgressStage::Preparing
        && p.attempt == 2
        && (p.copied, p.total) == (4, 10)));
    assert_eq!(first.offsets(), vec![0]);
    assert_eq!(restored.offsets(), vec![4]);
    assert_eq!(std::fs::read(outcome.path).unwrap(), b"abcdefghij");
}

#[test]
fn offline_recovery_deadline_preserves_partial_and_does_not_spin() {
    let first = Server::new(
        b"abcdefghij",
        Behavior {
            drop_once: true,
            ..Default::default()
        },
    );
    let dir = TempDir::new().unwrap();
    let rec = recording();
    let mut probes = 0;
    let started = std::time::Instant::now();
    let result = e1_transfer::import_recording_with_resolver(
        &first.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        TransferOptions {
            reconnect_timeout: Duration::from_millis(110),
            ..options()
        },
        &AtomicBool::new(false),
        |_| {},
        |_| {
            probes += 1;
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionRefused).into())
        },
    );
    assert!(matches!(result, Err(Error::RetryExhausted { .. })));
    assert!((1..=4).contains(&probes));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!dir.path().join(&rec.filename).exists());
    let partial = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| e.path().extension().is_some_and(|v| v == "partial"))
        .unwrap();
    assert_eq!(std::fs::read(partial.path()).unwrap(), b"abcd");
    assert_eq!(first.offsets(), vec![0]);
}

#[test]
fn a_probe_returning_after_deadline_cannot_start_stat_or_range() {
    let first = Server::new(
        b"abcdefghij",
        Behavior {
            drop_once: true,
            ..Default::default()
        },
    );
    let restored = Server::new(b"abcdefghij", Behavior::default());
    let dir = TempDir::new().unwrap();
    let rec = recording();
    let result = e1_transfer::import_recording_with_resolver(
        &first.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        TransferOptions {
            reconnect_timeout: Duration::from_millis(80),
            ..options()
        },
        &AtomicBool::new(false),
        |_| {},
        |_| {
            thread::sleep(Duration::from_millis(100));
            Ok(restored.client())
        },
    );
    assert!(matches!(result, Err(Error::RetryExhausted { .. })));
    assert!(restored.commands.lock().unwrap().is_empty());
    assert!(!dir.path().join(&rec.filename).exists());
}
