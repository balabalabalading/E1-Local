use super::*;
use std::net::TcpListener;
use std::sync::Mutex;
use std::thread;

static SERIAL: Mutex<()> = Mutex::new(());
pub(crate) fn serial() -> std::sync::MutexGuard<'static, ()> {
    // This lock only serializes fixtures. Preserve the original failure
    // without turning unrelated scenarios into secondary poison errors.
    SERIAL.lock().unwrap_or_else(|error| error.into_inner())
}
struct FakeDiscovery {
    addresses: Vec<SocketAddr>,
    calls: Arc<AtomicUsize>,
    delay: Duration,
}
impl Discovery for FakeDiscovery {
    fn candidates(&self, _: &str, _: Duration) -> e1_desktop_core::Result<Vec<SocketAddr>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        thread::sleep(self.delay);
        Ok(self.addresses.clone())
    }
}
pub(crate) fn resolver(
    cached: SocketAddr,
    candidates: Vec<SocketAddr>,
    total: Duration,
    delay: Duration,
) -> (EndpointResolver, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let pairing = super::super::Pairing {
        address: cached,
        token: "11".repeat(32),
        fingerprint: Some("ab".repeat(32)),
        tls: None,
    };
    (
        EndpointResolver::with_discovery(
            pairing,
            Duration::from_secs(1),
            Arc::new(FakeDiscovery {
                addresses: candidates,
                calls: calls.clone(),
                delay,
            }),
            total,
        ),
        calls,
    )
}
pub(crate) fn closed_address() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

#[test]
fn stale_cache_resolves_same_key_candidate_with_actual_tcp_identity_ping() {
    let _serial = serial();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        assert_eq!(
            crate::connection::tests::authenticated_command(&mut stream),
            "PING"
        );
        use std::io::Write;
        writeln!(stream, "OK E1-WIFI/0.1.0").unwrap();
    });
    let (resolver, calls) = resolver(
        closed_address(),
        vec![address],
        Duration::from_secs(2),
        Duration::ZERO,
    );
    assert_eq!(
        resolver
            .resolve(resolver.cached(), &|| false)
            .unwrap()
            .address(),
        address
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    worker.join().unwrap();
}

fn wrong_identity() -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    (
        address,
        thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut byte = [0];
            while stream.read_exact(&mut byte).is_ok() && byte[0] != b'\n' {}
            writeln!(stream, "CHALLENGE2 {} {}", "22".repeat(32), "00".repeat(32)).unwrap();
            assert_eq!(stream.read(&mut byte).unwrap(), 0); // no AUTH, LIST or MIC after bad proof
        }),
    )
}

#[test]
fn wrong_cached_identity_discovers_new_identity_and_bad_candidate_is_skipped() {
    let _serial = serial();
    for bad_cached in [true, false] {
        let (bad, wrong_worker) = wrong_identity();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let good = listener.local_addr().unwrap();
        let good_worker = thread::spawn(move || {
            use std::io::Write;
            let (mut stream, _) = listener.accept().unwrap();
            assert_eq!(
                crate::connection::tests::authenticated_command(&mut stream),
                "PING"
            );
            writeln!(stream, "OK E1-WIFI/0.1.0").unwrap();
        });
        let cached = if bad_cached { bad } else { closed_address() };
        let candidates = if bad_cached {
            vec![good]
        } else {
            vec![bad, good]
        };
        let (resolver, calls) =
            resolver(cached, candidates, Duration::from_secs(2), Duration::ZERO);
        assert_eq!(resolver.resolve(cached, &|| false).unwrap().address(), good);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        wrong_worker.join().unwrap();
        good_worker.join().unwrap();
    }
}

#[test]
fn wrong_identity_without_a_trusted_candidate_retains_authentication_error() {
    let _serial = serial();
    let (bad, worker) = wrong_identity();
    let (resolver, _) = resolver(
        bad,
        vec![closed_address()],
        Duration::from_secs(2),
        Duration::ZERO,
    );
    assert!(matches!(
        resolver.resolve(bad, &|| false),
        Err(Error::Authentication)
    ));
    worker.join().unwrap();
}

#[test]
fn total_deadline_and_cancel_return_without_waiting_for_read_only_probe() {
    let _serial = serial();
    // Start directly in the delayed discovery fixture. A refused TCP connect
    // can consume the entire deadline on Windows, freeing the slot before
    // discovery ever starts and failing to exercise the intended condition.
    let no_cache = SocketAddr::from(([0, 0, 0, 0], 47437));
    let (resolver, _) = resolver(
        no_cache,
        vec![],
        Duration::from_millis(25),
        Duration::from_millis(150),
    );
    let start = Instant::now();
    assert!(
        matches!(resolver.resolve(resolver.cached(), &|| false), Err(e1_desktop_core::Error::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut)
    );
    assert!(start.elapsed() < Duration::from_millis(120));
    wait_for_probe_slots();

    // Cancellation returns to the caller before the outstanding worker
    // releases its slot. Hold each worker until we have observed contention,
    // regardless of the scheduler's thread startup time or timer granularity.
    struct HeldDiscovery {
        started: std::sync::OnceLock<Instant>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    impl Discovery for HeldDiscovery {
        fn candidates(&self, _: &str, _: Duration) -> e1_desktop_core::Result<Vec<SocketAddr>> {
            self.started.get_or_init(Instant::now);
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
            Ok(vec![])
        }
    }
    let mut releases = vec![];
    for _ in 0..2 {
        let (send, receive) = mpsc::channel();
        releases.push(send);
        let held = Arc::new(HeldDiscovery {
            started: std::sync::OnceLock::new(),
            release: Mutex::new(receive),
        });
        let (mut other, _) =
            self::resolver(no_cache, vec![], Duration::from_secs(2), Duration::ZERO);
        other.discovery = held.clone();
        let result = other.resolve(no_cache, &|| held.started.get().is_some());
        assert!(
            matches!(result, Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::Interrupted)
        );
        assert!(held.started.get().unwrap().elapsed() < Duration::from_millis(120));
    }
    let (third, _) = self::resolver(no_cache, vec![], Duration::from_secs(1), Duration::ZERO);
    assert!(
        matches!(third.resolve(third.cached(), &|| false), Err(e1_desktop_core::Error::Io(error)) if error.kind() == std::io::ErrorKind::ResourceBusy)
    );
    drop(releases);
    wait_for_probe_slots();
}

fn wait_for_probe_slots() {
    let deadline = Instant::now() + Duration::from_secs(2);
    while IN_FLIGHT.load(Ordering::Acquire) != 0 {
        assert!(Instant::now() < deadline, "probe slots were not released");
        thread::sleep(Duration::from_millis(1));
    }
}

fn secure_resolver(
    cached: SocketAddr,
    candidates: Vec<SocketAddr>,
    material: &e1_pairing::PairingMaterial,
) -> EndpointResolver {
    EndpointResolver::with_discovery(
        crate::connection::tests::tls_pairing(cached, material),
        Duration::from_secs(1),
        Arc::new(FakeDiscovery {
            addresses: candidates,
            calls: Arc::new(AtomicUsize::new(0)),
            delay: Duration::ZERO,
        }),
        Duration::from_secs(3),
    )
}
fn tls_server(
    material: &e1_pairing::PairingMaterial,
    commands: &'static [&'static str],
) -> (SocketAddr, thread::JoinHandle<()>) {
    let identity = e1_tls::ServerIdentity::new(
        vec![material.leaf_der.clone()],
        material.server_pkcs8().to_vec(),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    (
        address,
        thread::spawn(move || {
            use std::io::Write;
            for command in commands {
                let (socket, _) = listener.accept().unwrap();
                let mut tls = identity.accept(socket, Duration::from_secs(1)).unwrap();
                assert_eq!(
                    crate::connection::tests::authenticated_command(&mut tls),
                    *command
                );
                match *command {
                    "PING" => writeln!(tls, "OK E1-WIFI/0.1.0").unwrap(),
                    "LIST" => {
                        let body = r#"{"count":0,"completed":0,"local":0,"items":[]}"#;
                        writeln!(tls, "OK {}", body.len()).unwrap();
                        tls.write_all(body.as_bytes()).unwrap();
                    }
                    "MIC" => tls.write_all(b"OK PCM S16_LE 16000 1\n\x01\x02").unwrap(),
                    "MIC_STOP" => writeln!(tls, "OK microphone stopped").unwrap(),
                    _ => unreachable!(),
                }
                tls.flush().unwrap();
            }
        }),
    )
}
#[test]
fn secure_discovery_and_business_connections_keep_pairing_trust() {
    let _serial = serial();
    let material = e1_pairing::issue(&"ab".repeat(32), std::time::SystemTime::now()).unwrap();
    let (address, server) = tls_server(&material, &["PING", "LIST"]);
    let resolver = secure_resolver(closed_address(), vec![address], &material);
    let client = resolver.resolve(resolver.cached(), &|| false).unwrap();
    assert!(client.is_secure());
    assert_eq!(client.address(), address);
    assert_eq!(client.list_recordings().unwrap().count, 0);
    server.join().unwrap();
}
#[test]
fn secure_import_reconnect_and_microphone_share_the_same_tls_resolver() {
    use std::io::Read;
    let _serial = serial();
    let material = e1_pairing::issue(&"ab".repeat(32), std::time::SystemTime::now()).unwrap();
    let (old, old_server) = tls_server(&material, &["PING"]);
    let (next, next_server) = tls_server(&material, &["PING", "MIC", "MIC_STOP"]);
    let resolver = secure_resolver(old, vec![next], &material);
    let context = crate::connection::ImportContext {
        fingerprint: "ab".repeat(32),
        resolver,
    };
    let first = context.initial(&|| false).unwrap();
    assert!(first.is_secure());
    old_server.join().unwrap();
    let recovered = context.reconnect(&first, &|| false).unwrap();
    assert!(recovered.is_secure());
    assert_eq!(recovered.address(), next);
    let mut pcm = recovered.open_microphone().unwrap();
    let mut bytes = [0; 2];
    pcm.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, [1, 2]);
    drop(pcm);
    recovered.stop_microphone().unwrap();
    next_server.join().unwrap();
}

#[test]
fn secure_candidates_reject_wrong_ca_and_plaintext_without_legacy_retry() {
    use std::io::{Read, Write};
    let _serial = serial();
    for plain in [false, true] {
        let material = e1_pairing::issue(&"ab".repeat(32), std::time::SystemTime::now()).unwrap();
        let wrong = e1_pairing::issue(&"ab".repeat(32), std::time::SystemTime::now()).unwrap();
        let wrong_identity = e1_tls::ServerIdentity::new(
            vec![wrong.leaf_der.clone()],
            wrong.server_pkcs8().to_vec(),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (finished, done) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let _keep_open = if plain {
                let mut prefix = [0; 5];
                socket.read_exact(&mut prefix).unwrap();
                assert_eq!(prefix[0], 22); // TLS record, never HELLO2/legacy AUTH
                // A close with an unread ClientHello payload can reset TCP on
                // Windows before the peer actually observes the invalid reply.
                let len = u16::from_be_bytes([prefix[3], prefix[4]]) as usize;
                let mut hello = vec![0; len];
                socket.read_exact(&mut hello).unwrap();
                socket.write_all(b"OK E1-WIFI/0.1.0\n").unwrap();
                Some(socket)
            } else {
                assert!(wrong_identity
                    .accept(socket, Duration::from_secs(1))
                    .is_err());
                None
            };
            done.recv_timeout(Duration::from_secs(2)).unwrap();
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            ); // no second plaintext connection
        });
        let resolver = secure_resolver(closed_address(), vec![address], &material);
        let error = resolver
            .resolve(resolver.cached(), &|| false)
            .err()
            .unwrap();
        assert!(
            matches!(error, Error::Authentication | Error::Protocol(_)),
            "unexpected rejection class for plaintext={plain}: {error:?}"
        );
        finished.send(()).unwrap();
        server.join().unwrap();
    }
}

#[test]
fn waking_recorder_may_take_over_400ms_to_answer_authenticated_ping() {
    let _guard = serial();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut remote, _) = listener.accept().unwrap();
        assert_eq!(
            crate::connection::tests::authenticated_command(&mut remote),
            "PING"
        );
        thread::sleep(Duration::from_millis(570));
        use std::io::Write;
        let _ = writeln!(remote, "OK E1-WIFI/0.2");
    });
    let (r, calls) = resolver(address, vec![], Duration::from_secs(3), Duration::ZERO);
    let result = r.resolve(address, &|| false);
    server.join().unwrap();
    assert!(result.is_ok());
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn a_sleeping_tls_peer_can_wake_on_the_same_address_without_broadcast_discovery() {
    use std::io::Write;
    let _serial = serial();
    let material = e1_pairing::issue(&"ab".repeat(32), std::time::SystemTime::now()).unwrap();
    let identity = e1_tls::ServerIdentity::new(
        vec![material.leaf_der.clone()],
        material.server_pkcs8().to_vec(),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let resolver = secure_resolver(address, vec![], &material);
    let worker = thread::spawn(move || {
        // Accept the first SYN without answering the TLS hello. Only the
        // second connection can succeed. No broadcast response is available.
        let (_asleep, _) = listener.accept().unwrap();
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let socket = loop {
            if let Ok((socket, _)) = listener.accept() {
                break socket;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        };
        socket.set_nonblocking(false).unwrap();
        let mut tls = identity.accept(socket, Duration::from_secs(1)).unwrap();
        assert_eq!(
            crate::connection::tests::authenticated_command(&mut tls),
            "PING"
        );
        writeln!(tls, "OK E1-WIFI/0.2.0").unwrap();
        tls.flush().unwrap();
    });
    let client = resolver.resolve(address, &|| false).unwrap();
    assert_eq!(client.address(), address);
    assert!(client.is_secure());
    worker.join().unwrap();
}

#[test]
fn stale_usb_hint_can_fall_back_to_the_original_signed_pairing_address() {
    let _serial = serial();
    let material = e1_pairing::issue(&"ab".repeat(32), std::time::SystemTime::now()).unwrap();
    let (good, worker) = tls_server(&material, &["PING"]);
    let stale = closed_address();
    let resolver = secure_resolver(good, Vec::new(), &material);
    let matched = resolver.resolve_wifi(stale, good, &|| false).unwrap();
    assert_eq!(matched.address(), good);
    assert!(matched.is_secure());
    worker.join().unwrap();
}
