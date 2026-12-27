use super::*;
use sha2::{Digest, Sha256};
use std::net::{SocketAddr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn queued_windows_cancel_cannot_cancel_the_next_recording_batch() {
    let folder = tempfile::tempdir().unwrap();
    let manager = JobManager::new(folder.path().to_owned(), None);
    let first = manager.begin(vec![1]).unwrap();
    manager.cancel_run(Some(first.id));
    assert!(first.cancelled.load(Ordering::Acquire));
    let old_id = first.id;
    manager.fail(old_id, "cancelled", true);
    drop(first);
    let second = manager.begin(vec![2]).unwrap();
    manager.cancel_run(Some(old_id));
    assert!(!second.cancelled.load(Ordering::Acquire));
}

#[test]
fn single_job_gate_and_cancel_keep_remaining_items_retryable() {
    let directory = tempfile::tempdir().unwrap();
    let manager = JobManager::new(directory.path().to_path_buf(), None);
    let run = manager.begin(vec![56, 57]).unwrap();
    assert!(manager.begin(vec![58]).is_err());
    assert!(manager
        .set_directory(directory.path().to_path_buf())
        .is_err());
    manager.cancel();
    assert!(run.cancelled.load(Ordering::Relaxed));
    manager.fail(run.id, "已取消；部分文件保留。", true);
    drop(run);
    let snapshot = manager.snapshot();
    assert!(!snapshot.active);
    assert_eq!(snapshot.state, "cancelled");
    assert_eq!(snapshot.completed_count, 0);
    assert!(snapshot.can_retry);
    assert_eq!(manager.retry().unwrap().ids, vec![56, 57]);
}

#[test]
fn selected_directory_is_saved_and_next_job_uses_current_directory() {
    let directory = tempfile::tempdir().unwrap();
    let a = directory.path().join("a");
    let b = directory.path().join("b");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let preferences = directory.path().join("settings.json");
    let manager = JobManager::new(a.clone(), Some(preferences.clone()));
    manager.set_directory(b.clone()).unwrap();
    assert_eq!(manager.begin(vec![56]).unwrap().directory, b);
    let reopened = JobManager::new(a, Some(preferences));
    assert_eq!(reopened.snapshot().directory, b.to_string_lossy());
}

#[test]
fn failed_job_never_reports_completed_success() {
    let directory = tempfile::tempdir().unwrap();
    let manager = JobManager::new(directory.path().to_path_buf(), None);
    let run = manager.begin(vec![56]).unwrap();
    manager.fail(run.id, "连接失败；可重试。", false);
    let snapshot = manager.snapshot();
    assert_eq!(snapshot.state, "failed");
    assert_eq!(snapshot.completed_count, 0);
    assert_eq!(snapshot.message, "连接失败；可重试。");
    assert!(snapshot.can_retry);
}

struct Fixture {
    address: SocketAddr,
    rejected_reconnect: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    commands: Arc<Mutex<Vec<String>>>,
    worker: Option<thread::JoinHandle<()>>,
}

#[test]
fn windows_sync_rejects_reused_ids_before_stat_or_writing_any_files() {
    let fixture = Fixture::new(b"fixture".to_vec(), false);
    let folder = tempfile::tempdir().unwrap();
    let manager = JobManager::new(folder.path().to_owned(), None);
    let mut selected = fixture.client().list_recordings().unwrap().items;
    selected[1].filename = "old.mp3".into();
    let run = manager
        .begin_selected(folder.path().to_owned(), selected)
        .unwrap();
    run_batch(
        &manager,
        &run,
        &fixture.client(),
        &"ab".repeat(32),
        options(),
    );
    assert_eq!(manager.snapshot().state, "failed");
    assert!(manager.snapshot().files.is_empty());
    assert!(fixture
        .commands
        .lock()
        .unwrap()
        .iter()
        .all(|cmd| cmd == "LIST"));
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
}

impl Fixture {
    fn new(data: Vec<u8>, slow: bool) -> Self {
        Self::with_drop(data, slow, false)
    }
    fn with_drop(data: Vec<u8>, slow: bool, drop_range: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let stop = stopped.clone();
        let rejected_reconnect = Arc::new(AtomicBool::new(false));
        let rejected = rejected_reconnect.clone();
        let observed = commands.clone();
        let worker = thread::spawn(move || {
            let digest = format!("{:x}", Sha256::digest(&data));
            let mut retired = false;
            while !stop.load(Ordering::Relaxed) {
                let (mut socket, _) = match listener.accept() {
                    Ok(value) => value,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(error) => panic!("fixture listener: {error}"),
                };
                // Reject reconnects explicitly after the simulated disconnect.
                // Windows may retry a closed TCP port for longer than this
                // fixture's 400 ms recovery budget before reporting refusal.
                if retired {
                    rejected.store(true, Ordering::Release);
                    drop(socket);
                    continue;
                }
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let command = crate::connection::tests::authenticated_command(&mut socket);
                observed.lock().unwrap().push(command.clone());
                if command == "PING" {
                    writeln!(socket, "OK E1-WIFI/0.1.0").unwrap();
                } else if command == "LIST" {
                    let items: Vec<_> = [56, 57].iter().map(|id| serde_json::json!({
                        "id": id, "filename": format!("{id}.mp3"), "created": "2026-10-26",
                        "durationSeconds": 11, "completed": true, "local": true, "selectable": true, "sizeBytes": data.len(),
                    })).collect();
                    let body = serde_json::to_vec(
                        &serde_json::json!({"count":2,"completed":2,"local":2,"items":items}),
                    )
                    .unwrap();
                    writeln!(socket, "OK {}", body.len()).unwrap();
                    socket.write_all(&body).unwrap();
                } else if command.starts_with("STAT ") {
                    writeln!(socket, "OK {} {digest}", data.len()).unwrap();
                } else if command.starts_with("GET_RANGE ") {
                    let parts: Vec<_> = command.split(' ').collect();
                    let offset: usize = parts[2].parse().unwrap();
                    assert_eq!(parts[3], digest);
                    writeln!(socket, "OK {} {digest} {offset}", data.len()).unwrap();
                    if drop_range {
                        socket.write_all(&data[offset..offset + 4]).unwrap();
                        retired = true;
                        continue;
                    }
                    for block in data[offset..].chunks(64 * 1024) {
                        if socket.write_all(block).is_err() {
                            break;
                        }
                        if slow {
                            thread::sleep(Duration::from_millis(20));
                        }
                    }
                } else {
                    panic!("unexpected fixture command");
                }
            }
        });
        Self {
            address,
            rejected_reconnect,
            stopped,
            commands,
            worker: Some(worker),
        }
    }

    fn client(&self) -> Client {
        Client::new(self.address, &"11".repeat(32), Duration::from_secs(1)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        self.worker.take().unwrap().join().unwrap();
    }
}

fn options() -> TransferOptions {
    TransferOptions {
        max_attempts: 1,
        retry_delay: Duration::ZERO,
        reconnect_timeout: Duration::from_millis(400),
    }
}

#[test]
fn actual_batch_import_counts_verified_files_and_respects_a_new_destination() {
    let fixture = Fixture::new(b"real recording fixture".to_vec(), false);
    let directory = tempfile::tempdir().unwrap();
    let a = directory.path().join("a");
    let b = directory.path().join("b");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let manager = JobManager::new(a.clone(), None);
    let run = manager.begin(vec![56, 57]).unwrap();
    run_batch(
        &manager,
        &run,
        &fixture.client(),
        &"ab".repeat(32),
        options(),
    );
    drop(run);
    let snapshot = manager.snapshot();
    assert_eq!(snapshot.state, "complete");
    assert_eq!(snapshot.completed_count, 2);
    assert!(!snapshot.can_retry);
    assert_eq!(
        fs::read(a.join("56.mp3")).unwrap(),
        b"real recording fixture"
    );
    assert!(a.join("57.mp3").is_file());
    assert_eq!(snapshot.files.len(), 2);
    assert!(snapshot.files.iter().all(|f| f.imported));
    assert_eq!(
        snapshot.files[0].path,
        a.join("56.mp3").canonicalize().unwrap()
    );
    let duplicate = manager.begin(vec![56]).unwrap();
    run_batch(
        &manager,
        &duplicate,
        &fixture.client(),
        &"ab".repeat(32),
        options(),
    );
    drop(duplicate);
    assert!(!manager.snapshot().files[0].imported);
    manager.set_directory(b.clone()).unwrap();
    assert_eq!(manager.snapshot().state, "idle");
    let run = manager.begin(vec![56]).unwrap();
    run_batch(
        &manager,
        &run,
        &fixture.client(),
        &"ab".repeat(32),
        options(),
    );
    assert_eq!(manager.snapshot().completed_count, 1);
    assert_eq!(
        fs::read(b.join("56.mp3")).unwrap(),
        b"real recording fixture"
    );
}

#[test]
fn refreshed_device_eligibility_rejects_forged_ids_before_file_requests() {
    let fixture = Fixture::new(b"recording".to_vec(), false);
    let directory = tempfile::tempdir().unwrap();
    let manager = JobManager::new(directory.path().to_path_buf(), None);
    let run = manager.begin(vec![999]).unwrap();
    run_batch(
        &manager,
        &run,
        &fixture.client(),
        &"ab".repeat(32),
        options(),
    );
    assert_eq!(manager.snapshot().state, "failed");
    assert_eq!(manager.snapshot().completed_count, 0);
    assert_eq!(*fixture.commands.lock().unwrap(), vec!["LIST"]);
}

#[test]
fn batch_cancel_reaches_transfer_and_preserves_owned_partial_for_retry() {
    let fixture = Fixture::new(vec![42; 1024 * 1024], true);
    let directory = tempfile::tempdir().unwrap();
    let manager = JobManager::new(directory.path().to_path_buf(), None);
    let run = manager.begin(vec![56, 57]).unwrap();
    let client = fixture.client();
    let worker_manager = manager.clone();
    let worker = thread::spawn(move || {
        run_batch(&worker_manager, &run, &client, &"ab".repeat(32), options())
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    while manager.snapshot().copied == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
    assert!(manager.snapshot().copied > 0);
    manager.cancel();
    worker.join().unwrap();
    let snapshot = manager.snapshot();
    assert_eq!(snapshot.state, "cancelled");
    assert_eq!(snapshot.completed_count, 0);
    assert!(snapshot.can_retry);
    assert!(!directory.path().join("56.mp3").exists());
    assert!(fs::read_dir(directory.path()).unwrap().any(|entry| entry
        .unwrap()
        .path()
        .extension()
        .is_some_and(|extension| extension == "partial")));
    assert_eq!(manager.retry().unwrap().ids, vec![56, 57]);
}

#[test]
fn usb_lease_and_actual_import_begin_contend_atomically() {
    let directory = tempfile::tempdir().unwrap();
    let manager = JobManager::new(directory.path().to_path_buf(), None);
    let gate = manager.gate();
    let start = Arc::new(std::sync::Barrier::new(3));
    let finish = Arc::new(std::sync::Barrier::new(3));
    let a = start.clone();
    let b = finish.clone();
    let usb = thread::spawn(move || {
        a.wait();
        let held = gate.acquire("usb");
        let won = held.is_ok();
        b.wait();
        drop(held);
        won
    });
    let a = start.clone();
    let b = finish.clone();
    let import = thread::spawn(move || {
        a.wait();
        let held = manager.begin(vec![56]);
        let won = held.is_ok();
        b.wait();
        drop(held);
        won
    });
    start.wait();
    finish.wait();
    assert_eq!(usb.join().unwrap() as u8 + import.join().unwrap() as u8, 1);
}

#[test]
fn batch_retry_resolves_new_address_and_resumes_same_device_and_source_version() {
    let _serial = crate::connection::resolution::tests::serial();
    let data = b"recording that survives an address change".to_vec();
    let first = Fixture::with_drop(data.clone(), false, true);
    let second = Fixture::new(data.clone(), false);
    let (resolver, calls) = crate::connection::resolution::tests::resolver(
        first.address,
        vec![second.address],
        Duration::from_secs(2),
        Duration::ZERO,
    );
    let directory = tempfile::tempdir().unwrap();
    let manager = JobManager::new(directory.path().to_path_buf(), None);
    let run = manager.begin(vec![56]).unwrap();
    let fingerprint = "ab".repeat(32);
    let digest = format!("{:x}", Sha256::digest(&data));
    run_batch_with_resolver(
        &manager,
        &run,
        &first.client(),
        &fingerprint,
        TransferOptions {
            max_attempts: 2,
            retry_delay: Duration::ZERO,
            reconnect_timeout: Duration::from_millis(400),
        },
        |_| {},
        |previous| {
            let metadata = fs::read_dir(directory.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.to_string_lossy().ends_with(".partial.json"))
                .unwrap();
            let partial: serde_json::Value =
                serde_json::from_slice(&fs::read(metadata).unwrap()).unwrap();
            assert_eq!(partial["fingerprint"], fingerprint);
            assert_eq!(partial["sha256"], digest);
            resolver.resolve(previous.address(), &|| {
                run.cancelled.load(Ordering::Acquire)
            })
        },
    );
    assert_eq!(manager.snapshot().state, "complete");
    assert_eq!(manager.snapshot().completed_count, 1);
    assert_eq!(fs::read(directory.path().join("56.mp3")).unwrap(), data);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(first.rejected_reconnect.load(Ordering::Acquire));
    assert!(second
        .commands
        .lock()
        .unwrap()
        .contains(&format!("GET_RANGE 56 4 {digest}")));
}

mod local_timing;

fn options_with_recovery() -> TransferOptions {
    TransferOptions {
        max_attempts: 3,
        reconnect_timeout: Duration::from_millis(400),
        ..options()
    }
}

#[test]
fn cancellation_during_recovery_keeps_cancel_message_and_releases_the_job() {
    let data = b"retained data".to_vec();
    let first = Fixture::with_drop(data.clone(), false, true);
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
            let snapshot = manager.cancel();
            assert_eq!(snapshot.state, "cancelling");
            assert!(snapshot.active);
            Err(std::io::Error::from(std::io::ErrorKind::NotConnected).into())
        },
    );
    drop(run);
    let snapshot = manager.snapshot();
    assert_eq!(snapshot.state, "cancelled");
    assert!(!snapshot.active && !snapshot.device_busy);
    assert!(snapshot.can_retry);
    assert_eq!(snapshot.copied, 4);
    assert_eq!(snapshot.total, data.len() as u64);
    assert_eq!(probes, 1);
    assert!(!directory.path().join("56.mp3").exists());
}

#[test]
fn cancel_and_directory_replies_keep_monotonic_snapshot_ids() {
    let directory = tempfile::tempdir().unwrap();
    let next = tempfile::tempdir().unwrap();
    let manager = JobManager::new(directory.path().to_path_buf(), None);
    let run = manager.begin(vec![56]).unwrap();
    let id = run.id;
    assert_eq!(manager.snapshot().run_id, id);
    assert_eq!(manager.cancel().run_id, id);
    manager.fail(id, "取消", true);
    drop(run);
    manager.begin_choosing().unwrap();
    let chosen = manager
        .finish_choosing(Some(next.path().to_path_buf()))
        .unwrap();
    assert!(chosen.run_id > id);
    assert_eq!(chosen.run_id, manager.snapshot().run_id);
    assert_eq!(chosen.directory, next.path().to_string_lossy());
    assert!(manager.begin(vec![56]).unwrap().id > chosen.run_id);
}
#[cfg(target_os = "macos")]
#[test]
fn unplugged_volume_keeps_destination_and_never_falls_back_to_local_disk() {
    let local = tempfile::tempdir().unwrap();
    let preferences = local.path().join("settings.json");
    let external = PathBuf::from("/Volumes/no-volume-e1-0f678a30-7c67-433b-9fb1-a67c44fca7bd/E1");
    assert!(!external.exists());
    save_preferences(&preferences, &external).unwrap();
    let manager = JobManager::new(local.path().to_path_buf(), Some(preferences));
    assert_eq!(manager.snapshot().directory, external.to_string_lossy());
    assert!(matches!(manager.begin(vec![1]), Err(reason) if reason.contains("磁盘")));
    assert!(!manager.busy() && !manager.snapshot().active);
    assert!(!external.exists());
}
