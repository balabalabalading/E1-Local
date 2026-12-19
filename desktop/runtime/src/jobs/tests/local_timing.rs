// Five real reconnect probes share the same 400 ms deadline as the transfer fixture.
use super::*;

#[test]
fn temporary_offline_job_stays_active_with_retained_progress_and_recovers_automatically() {
    let data = b"retained data after Wi-Fi reassociation".to_vec();
    let first = Fixture::with_drop(data.clone(), false, true);
    let restored = Fixture::new(data.clone(), false);
    let directory = tempfile::tempdir().unwrap();
    let manager = JobManager::new(directory.path().to_path_buf(), None);
    let run = manager.begin(vec![56]).unwrap();
    let mut probes = 0;
    run_batch_with_resolver(
        &manager,
        &run,
        &first.client(),
        "paired",
        options_with_recovery(),
        |_| {},
        |_| {
            probes += 1;
            let snapshot = manager.snapshot();
            assert!(snapshot.active && snapshot.device_busy);
            assert_eq!(snapshot.device_operation, Some("import"));
            assert_eq!(snapshot.state, "running");
            assert_eq!(snapshot.stage, ProgressStage::Retrying);
            assert_eq!((snapshot.copied, snapshot.total), (4, data.len() as u64));
            assert!(snapshot.message.contains("自动等待"));
            assert!(!snapshot.can_retry);
            assert!(manager.retry().is_err());
            // A stalled sync must not prevent an input request.
            let mic = manager.operation("microphone").unwrap();
            assert!(manager.operation("usb").is_err());
            drop(mic);
            if probes <= 4 {
                Err(std::io::Error::from(std::io::ErrorKind::ConnectionRefused).into())
            } else {
                Ok(restored.client())
            }
        },
    );
    drop(run);
    let snapshot = manager.snapshot();
    assert_eq!(snapshot.state, "complete");
    assert_eq!(snapshot.completed_count, 1);
    assert!(!snapshot.device_busy);
    assert_eq!(probes, 5);
    let digest = format!("{:x}", Sha256::digest(&data));
    assert!(restored
        .commands
        .lock()
        .unwrap()
        .contains(&format!("GET_RANGE 56 4 {digest}")));
    assert_eq!(fs::read(directory.path().join("56.mp3")).unwrap(), data);
}
