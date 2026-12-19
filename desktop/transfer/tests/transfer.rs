use e1_desktop_core::{Client, Recording};
use e1_transfer::{
    Disposition, Error, ProgressStage, TransferOptions, TransferRequest, import_recording,
};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tempfile::TempDir;

const TOKEN: &str = "1111111111111111111111111111111111111111111111111111111111111111";
fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn line(socket: &mut TcpStream) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    let mut byte = [0];
    loop {
        socket.read_exact(&mut byte)?;
        if byte[0] == b'\n' {
            break;
        }
        bytes.push(byte[0]);
    }
    Ok(String::from_utf8(bytes).unwrap())
}
fn proof(role: &str, client: &str, server: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(&[0x11; 32]).unwrap();
    mac.update(format!("{role}\n{client}\n{server}\n").as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect()
}
#[derive(Default)]
struct Behavior {
    drop_once: bool,
    change: Option<Vec<u8>>,
    corrupt: bool,
    reject_ranges: bool,
}
struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    commands: Arc<Mutex<Vec<String>>>,
    join: Option<JoinHandle<()>>,
}
impl Server {
    fn new(data: &[u8], mut behavior: Behavior) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let thread_stop = stop.clone();
        let thread_commands = commands.clone();
        let mut data = data.to_vec();
        let join = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                let (mut socket, _) = match listener.accept() {
                    Ok(s) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(_) => break,
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let Ok(hello) = line(&mut socket) else {
                    continue;
                };
                let nonce = hello.strip_prefix("HELLO2 ").unwrap();
                let server = "22".repeat(32);
                writeln!(
                    socket,
                    "CHALLENGE2 {server} {}",
                    proof("server", nonce, &server)
                )
                .unwrap();
                assert_eq!(
                    line(&mut socket).unwrap(),
                    format!("AUTH2 {}", proof("client", nonce, &server))
                );
                let command = line(&mut socket).unwrap();
                thread_commands.lock().unwrap().push(command.clone());
                if command == "STAT 56" {
                    writeln!(socket, "OK {} {}", data.len(), hash(&data)).unwrap();
                } else if command.starts_with("GET_RANGE 56 ") {
                    let parts: Vec<_> = command.split(' ').collect();
                    let offset: usize = parts[2].parse().unwrap();
                    if behavior.reject_ranges {
                        writeln!(socket, "ERR unsupported command").unwrap();
                        continue;
                    }
                    if parts[3] != hash(&data) {
                        writeln!(socket, "ERR recording version changed").unwrap();
                        continue;
                    }
                    writeln!(socket, "OK {} {} {offset}", data.len(), hash(&data)).unwrap();
                    if behavior.corrupt {
                        socket.write_all(&vec![b'X'; data.len() - offset]).unwrap();
                    } else if behavior.drop_once {
                        socket
                            .write_all(&data[offset..(offset + 4).min(data.len())])
                            .unwrap();
                        behavior.drop_once = false;
                        if let Some(next) = behavior.change.take() {
                            data = next;
                        }
                    } else {
                        socket.write_all(&data[offset..]).unwrap();
                    }
                } else {
                    panic!("unexpected command {command}");
                }
            }
        });
        Self {
            address,
            stop,
            commands,
            join: Some(join),
        }
    }
    fn client(&self) -> Client {
        Client::new(self.address, TOKEN, Duration::from_secs(1)).unwrap()
    }
    fn offsets(&self) -> Vec<u64> {
        self.commands
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("GET_RANGE"))
            .map(|c| c.split(' ').nth(2).unwrap().parse().unwrap())
            .collect()
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.join.take().unwrap().join().unwrap();
    }
}
fn recording() -> Recording {
    Recording {
        id: 56,
        filename: "录音.mp3".into(),
        created: "today".into(),
        duration_seconds: 11,
        completed: true,
        local: true,
        selectable: true,
        size_bytes: 10,
    }
}
fn options() -> TransferOptions {
    TransferOptions {
        max_attempts: 3,
        retry_delay: Duration::ZERO,
        reconnect_timeout: Duration::from_millis(400),
    }
}

#[test]
fn interrupted_socket_resumes_and_atomically_publishes_verified_file() {
    let server = Server::new(
        b"abcdefghij",
        Behavior {
            drop_once: true,
            ..Default::default()
        },
    );
    let dir = TempDir::new().unwrap();
    let recording = recording();
    let cancel = AtomicBool::new(false);
    let mut stages = Vec::new();
    let outcome = import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &recording,
            directory: dir.path(),
        },
        options(),
        &cancel,
        |p| stages.push(p.stage),
    )
    .unwrap();
    assert_eq!(server.offsets(), vec![0, 4]);
    assert_eq!(std::fs::read(&outcome.path).unwrap(), b"abcdefghij");
    assert_eq!(outcome.sha256, hash(b"abcdefghij"));
    assert_eq!(outcome.disposition, Disposition::Imported);
    assert!(stages.contains(&ProgressStage::Retrying));
    assert_eq!(stages.last(), Some(&ProgressStage::Complete));
}
#[test]
fn source_change_discards_owned_old_prefix() {
    let server = Server::new(
        b"abcdefghij",
        Behavior {
            drop_once: true,
            change: Some(b"NEW VERSION!".to_vec()),
            ..Default::default()
        },
    );
    let dir = TempDir::new().unwrap();
    let rec = recording();
    let result = import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_eq!(server.offsets(), vec![0, 0]);
    assert_eq!(std::fs::read(result.path).unwrap(), b"NEW VERSION!");
}
#[test]
fn partial_survives_exhaustion_and_resumes_on_next_run() {
    let server = Server::new(
        b"abcdefghij",
        Behavior {
            drop_once: true,
            ..Default::default()
        },
    );
    let dir = TempDir::new().unwrap();
    let rec = recording();
    let cancel = AtomicBool::new(false);
    assert!(matches!(
        import_recording(
            &server.client(),
            TransferRequest {
                fingerprint: "paired",
                recording: &rec,
                directory: dir.path()
            },
            TransferOptions {
                max_attempts: 1,
                ..options()
            },
            &cancel,
            |_| {}
        ),
        Err(Error::RetryExhausted { .. })
    ));
    assert!(!dir.path().join(&rec.filename).exists());
    import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(server.offsets(), vec![0, 4]);
}
#[test]
fn same_current_directory_skips_body_but_new_directory_downloads() {
    let server = Server::new(b"abcdefghij", Behavior::default());
    let first = TempDir::new().unwrap();
    let other = TempDir::new().unwrap();
    let rec = recording();
    let cancel = AtomicBool::new(false);
    std::fs::write(first.path().join(&rec.filename), b"abcdefghij").unwrap();
    let result = import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: first.path(),
        },
        options(),
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(result.disposition, Disposition::AlreadyPresent);
    assert!(server.offsets().is_empty());
    import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: other.path(),
        },
        options(),
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(server.offsets(), vec![0]);
}
#[test]
fn existing_different_content_is_preserved() {
    let server = Server::new(b"abcdefghij", Behavior::default());
    let dir = TempDir::new().unwrap();
    let rec = recording();
    std::fs::write(dir.path().join(&rec.filename), b"old original").unwrap();
    let result = import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_ne!(result.path, dir.path().join(&rec.filename));
    assert_eq!(
        std::fs::read(dir.path().join(&rec.filename)).unwrap(),
        b"old original"
    );
    assert_eq!(std::fs::read(result.path).unwrap(), b"abcdefghij");
}
#[test]
fn bad_digest_never_publishes_archive() {
    let server = Server::new(
        b"abcdefghij",
        Behavior {
            corrupt: true,
            ..Default::default()
        },
    );
    let dir = TempDir::new().unwrap();
    let rec = recording();
    assert!(matches!(
        import_recording(
            &server.client(),
            TransferRequest {
                fingerprint: "paired",
                recording: &rec,
                directory: dir.path()
            },
            options(),
            &AtomicBool::new(false),
            |_| {}
        ),
        Err(Error::ChecksumMismatch)
    ));
    assert!(!dir.path().join(&rec.filename).exists());
    assert_eq!(server.offsets(), vec![0]);
}
#[test]
fn cancellation_before_start_sends_no_network_command() {
    let server = Server::new(b"abcdefghij", Behavior::default());
    let dir = TempDir::new().unwrap();
    let rec = recording();
    assert!(matches!(
        import_recording(
            &server.client(),
            TransferRequest {
                fingerprint: "paired",
                recording: &rec,
                directory: dir.path()
            },
            options(),
            &AtomicBool::new(true),
            |_| {}
        ),
        Err(Error::Cancelled)
    ));
    assert!(server.commands.lock().unwrap().is_empty());
}
#[test]
fn another_process_lock_is_refused_during_transfer_and_commit() {
    use std::process::{Command, Stdio};
    let server = Server::new(b"abcdefghij", Behavior::default());
    let dir = TempDir::new().unwrap();
    let rec = recording();
    let cancel = AtomicBool::new(false);
    let mut checked = false;
    import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &cancel,
        |p| {
            if p.stage == ProgressStage::Verifying && !checked {
                checked = true;
                let status = Command::new(std::env::current_exe().unwrap())
                    .arg("lock_child")
                    .arg("--ignored")
                    .arg("--exact")
                    .env("E1_TRANSFER_LOCK_TEST", dir.path())
                    .stdout(Stdio::null())
                    .status()
                    .unwrap();
                assert!(status.success());
            }
        },
    )
    .unwrap();
    assert!(checked);
}
#[test]
#[ignore]
fn lock_child() {
    let dir = std::env::var_os("E1_TRANSFER_LOCK_TEST").unwrap();
    let rec = recording();
    let client = Client::new(
        "127.0.0.1:1".parse().unwrap(),
        TOKEN,
        Duration::from_millis(10),
    )
    .unwrap();
    assert!(matches!(
        import_recording(
            &client,
            TransferRequest {
                fingerprint: "paired",
                recording: &rec,
                directory: std::path::Path::new(&dir)
            },
            options(),
            &AtomicBool::new(false),
            |_| {}
        ),
        Err(Error::Busy)
    ));
}
#[test]
fn explicit_device_error_is_not_replayed() {
    let server = Server::new(
        b"abcdefghij",
        Behavior {
            reject_ranges: true,
            ..Default::default()
        },
    );
    let dir = TempDir::new().unwrap();
    let rec = recording();
    assert!(matches!(
        import_recording(
            &server.client(),
            TransferRequest {
                fingerprint: "paired",
                recording: &rec,
                directory: dir.path()
            },
            options(),
            &AtomicBool::new(false),
            |_| {}
        ),
        Err(Error::Core(_))
    ));
    assert_eq!(server.offsets(), vec![0]);
}

#[test]
fn cancelled_after_receiving_bytes_retains_partial_without_publishing() {
    let server = Server::new(b"abcdefghij", Behavior::default());
    let dir = TempDir::new().unwrap();
    let rec = recording();
    let cancel = AtomicBool::new(false);
    let result = import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &cancel,
        |p| {
            if p.stage == ProgressStage::Transferring && p.copied > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    );
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(!dir.path().join(&rec.filename).exists());
    assert_eq!(server.offsets(), vec![0]);
    cancel.store(false, Ordering::Relaxed);
    import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(server.offsets(), vec![0]);
}

#[test]
fn concurrently_created_destination_is_never_replaced() {
    let server = Server::new(b"abcdefghij", Behavior::default());
    let dir = TempDir::new().unwrap();
    let rec = recording();
    let target = dir.path().join(&rec.filename);
    let result = import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &AtomicBool::new(false),
        |p| {
            if p.stage == ProgressStage::Verifying {
                std::fs::write(&target, b"foreign file").unwrap();
            }
        },
    );
    assert!(matches!(result, Err(Error::AtomicPublish(_))));
    assert_eq!(std::fs::read(&target).unwrap(), b"foreign file");
    let retry = import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_ne!(retry.path, target);
    assert_eq!(std::fs::read(retry.path).unwrap(), b"abcdefghij");
    assert_eq!(server.offsets(), vec![0]);
}

#[test]
fn unregistered_partial_is_preserved() {
    let server = Server::new(b"abcdefghij", Behavior::default());
    let dir = TempDir::new().unwrap();
    let rec = recording();
    let partial = dir
        .path()
        .join(format!(".e1-wifi-{}-56.partial", hash(b"paired")));
    std::fs::write(&partial, b"user owned").unwrap();
    let result = import_recording(
        &server.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &AtomicBool::new(false),
        |_| {},
    );
    assert!(matches!(result, Err(Error::PartialConflict(_))));
    assert_eq!(std::fs::read(partial).unwrap(), b"user owned");
    assert!(server.offsets().is_empty());
}

#[test]
fn retry_resolver_can_move_same_pairing_to_another_endpoint() {
    let first = Server::new(
        b"abcdefghij",
        Behavior {
            drop_once: true,
            ..Default::default()
        },
    );
    let next = Server::new(b"abcdefghij", Behavior::default());
    let dir = TempDir::new().unwrap();
    let rec = recording();
    let mut resolutions = 0;
    let result = e1_transfer::import_recording_with_resolver(
        &first.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &AtomicBool::new(false),
        |_| {},
        |_| {
            resolutions += 1;
            Ok(next.client())
        },
    )
    .unwrap();
    assert_eq!(first.offsets(), vec![0]);
    assert_eq!(next.offsets(), vec![4]);
    assert_eq!(resolutions, 1);
    assert_eq!(std::fs::read(result.path).unwrap(), b"abcdefghij");
}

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
        // Allow five real sleeps on a loaded runner. The deadline tests below
        // exercise expiry separately; this case checks probe and file attempts.
        TransferOptions {
            reconnect_timeout: Duration::from_secs(3),
            ..options()
        },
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
            // Keep the same 4.4 intervals, with room for runner scheduling
            // before the first probe. Still enforce the two-second upper bound.
            retry_delay: Duration::from_millis(200),
            reconnect_timeout: Duration::from_millis(880),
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
fn cancellation_while_waiting_preserves_progress_and_starts_no_late_request() {
    let first = Server::new(
        b"abcdefghij",
        Behavior {
            drop_once: true,
            ..Default::default()
        },
    );
    let dir = TempDir::new().unwrap();
    let rec = recording();
    let cancel = AtomicBool::new(false);
    let mut probes = 0;
    let mut retained = Vec::new();
    let result = e1_transfer::import_recording_with_resolver(
        &first.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &cancel,
        |p| {
            if p.stage == ProgressStage::Retrying {
                retained.push((p.copied, p.total));
            }
        },
        |_| {
            probes += 1;
            cancel.store(true, Ordering::Relaxed);
            Err(std::io::Error::from(std::io::ErrorKind::NotConnected).into())
        },
    );
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(probes, 1);
    assert_eq!(retained, vec![(4, 10)]);
    assert_eq!(first.offsets(), vec![0]);
    assert!(!dir.path().join(&rec.filename).exists());
}

#[test]
fn identity_failure_is_terminal_instead_of_waiting_out_recovery_window() {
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
    let result = e1_transfer::import_recording_with_resolver(
        &first.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        options(),
        &AtomicBool::new(false),
        |_| {},
        |_| {
            probes += 1;
            Err(e1_desktop_core::Error::Authentication)
        },
    );
    assert!(matches!(
        result,
        Err(Error::Core(e1_desktop_core::Error::Authentication))
    ));
    assert_eq!(probes, 1);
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

#[test]
fn zero_recovery_budget_allows_one_probe_and_invalid_budget_sends_nothing() {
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
    let result = e1_transfer::import_recording_with_resolver(
        &first.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        TransferOptions {
            reconnect_timeout: Duration::ZERO,
            ..options()
        },
        &AtomicBool::new(false),
        |_| {},
        |_| {
            probes += 1;
            Err(std::io::Error::from(std::io::ErrorKind::NotConnected).into())
        },
    );
    assert!(matches!(
        result,
        Err(Error::RetryExhausted { attempts: 1, .. })
    ));
    assert_eq!(probes, 1);
    let untouched = Server::new(b"abcdefghij", Behavior::default());
    let result = import_recording(
        &untouched.client(),
        TransferRequest {
            fingerprint: "paired",
            recording: &rec,
            directory: dir.path(),
        },
        TransferOptions {
            reconnect_timeout: Duration::from_secs(121),
            ..options()
        },
        &AtomicBool::new(false),
        |_| {},
    );
    assert!(matches!(result, Err(Error::InvalidInput(_))));
    assert!(untouched.commands.lock().unwrap().is_empty());
}
