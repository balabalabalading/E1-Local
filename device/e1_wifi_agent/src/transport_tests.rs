use super::*;

#[cfg(unix)]
fn capture_fixture(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    // Keep first-launch checks outside the real 800 ms first-sample deadline.
    // The intentionally stalled capture must still exercise that deadline.
    if matches!(name, "pcm.sh" | "pcm-open.sh" | "silence.sh") {
        let check = Command::new(&path).arg("--fixture-check").output().unwrap();
        assert!(check.status.success() && check.stdout.is_empty(), "{name}");
    }
    path
}

fn args(extra: &[&str]) -> Vec<String> {
    [
        "--bind",
        "127.0.0.1:0",
        "--token-file",
        "/token",
        "--database",
        "/db",
        "--recording-root",
        "/recordings",
    ]
    .into_iter()
    .chain(extra.iter().copied())
    .map(str::to_owned)
    .collect()
}

#[test]
fn transport_arguments_require_explicit_consistent_tls_credentials() {
    assert_eq!(
        parse_args_from(args(&[])).unwrap().transport,
        TransportMode::LegacyV2
    );
    assert_eq!(
        parse_args_from(args(&["--transport", "legacy-v2"]))
            .unwrap()
            .transport,
        TransportMode::LegacyV2
    );
    let config = parse_args_from(args(&[
        "--transport",
        "tls",
        "--tls-cert",
        "/cert.der",
        "--tls-key",
        "/key.der",
    ]))
    .unwrap();
    assert_eq!(config.transport, TransportMode::Tls);
    for extra in [
        vec!["--transport", "tls"],
        vec!["--transport", "tls", "--tls-cert", "/cert.der"],
        vec!["--transport", "tls", "--tls-key", "/key.der"],
        vec!["--tls-cert", "/cert.der", "--tls-key", "/key.der"],
        vec![
            "--transport",
            "legacy-v2",
            "--tls-cert",
            "/cert.der",
            "--tls-key",
            "/key.der",
        ],
        vec!["--transport", "auto"],
    ] {
        assert!(parse_args_from(args(&extra)).is_err());
    }
}

fn certificate_fixture() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    use rcgen::{
        BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair,
        KeyUsagePurpose,
    };
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca_key = KeyPair::generate().unwrap();
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let key = KeyPair::generate().unwrap();
    let mut leaf = CertificateParams::new(vec!["paired-e1.test".into()]).unwrap();
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let cert = leaf.signed_by(&key, &ca, &ca_key).unwrap();
    let der = cert.der().to_vec();
    let pkcs8 = key.serialize_der();
    (der, pkcs8, ca.der().to_vec())
}

fn identity_fixture() -> (ServerIdentity, e1_tls::ClientTrust, Vec<u8>, Vec<u8>) {
    let (der, pkcs8, ca) = certificate_fixture();
    (
        ServerIdentity::new(vec![der.clone()], pkcs8.clone()).unwrap(),
        e1_tls::ClientTrust::new(&ca, "paired-e1.test").unwrap(),
        der,
        pkcs8,
    )
}

fn tls_pair(
    config: Config,
    identity: ServerIdentity,
) -> (std::net::SocketAddr, thread::JoinHandle<()>, Arc<State>) {
    tls_pair_with_state(config, identity, protocol_tests::test_state())
}

fn tls_pair_with_state(
    config: Config,
    identity: ServerIdentity,
    state: Arc<State>,
) -> (std::net::SocketAddr, thread::JoinHandle<()>, Arc<State>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server_state = state.clone();
    let task = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        handle_client(
            socket,
            &config,
            protocol_tests::TOKEN,
            &server_state,
            Some(&identity),
        );
    });
    (address, task, state)
}

fn tls_config() -> Config {
    let mut config = protocol_tests::test_config();
    config.transport = TransportMode::Tls;
    config
}

fn authenticate_client<T: Read + Write>(stream: T, command: &str) -> BufReader<T> {
    let mut reader = BufReader::new(stream);
    let c = "01".repeat(32);
    writeln!(reader.get_mut(), "HELLO2 {c}").unwrap();
    reader.get_mut().flush().unwrap();
    let challenge = read_line_limited(&mut reader).unwrap();
    let fields: Vec<_> = challenge.split_whitespace().collect();
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[0], "CHALLENGE2");
    let key = protocol::decode_hex(protocol_tests::TOKEN).unwrap();
    assert!(protocol::verify(
        &key,
        &format!("server\n{c}\n{}\n", fields[1]),
        fields[2]
    ));
    writeln!(
        reader.get_mut(),
        "AUTH2 {}\n{command}",
        protocol::proof(&key, &format!("client\n{c}\n{}\n", fields[1]))
    )
    .unwrap();
    reader.get_mut().flush().unwrap();
    reader
}

#[test]
fn tls_authenticated_ping_and_list_use_the_real_application_handler() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("recordings.db");
    assert!(Command::new("/usr/bin/sqlite3").arg(&db).arg("CREATE TABLE record_table (id,createTime,playbackPath,waveFormDuration,newState,storageType,downloadState,titleName);").status().unwrap().success());
    for command in ["PING", "LIST"] {
        let (identity, trust, _, _) = identity_fixture();
        let mut config = tls_config();
        config.database = db.clone();
        let (address, task, _) = tls_pair(config, identity);
        let stream = trust.connect(address, Duration::from_secs(2)).unwrap();
        let mut reader = authenticate_client(stream, command);
        let line = read_line_limited(&mut reader).unwrap();
        if command == "PING" {
            assert!(line.starts_with("OK E1-WIFI/"));
        } else {
            let length: usize = line.strip_prefix("OK ").unwrap().trim().parse().unwrap();
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body = String::from_utf8(body).unwrap();
            assert!(body.starts_with(r#"{"count":0,"completed":0,"local":0,"#));
            assert!(body.ends_with(r#""items":[]}"#));
            assert_eq!(body.contains(r#""trashSupported":true"#), cfg!(unix));
        }
        task.join().unwrap();
    }
}

#[cfg(unix)]
#[test]
fn tls_trash_rejects_extra_parameters_and_active_microphone() {
    for (command, busy, expected) in [
        (
            "TRASH 17 22 not-a-hash".to_owned(),
            false,
            "ERR TRASH_REJECTED INVALID_REQUEST",
        ),
        (
            format!("TRASH 17 22 {} path", "0".repeat(64)),
            false,
            "ERR TRASH_REJECTED INVALID_REQUEST",
        ),
        (
            format!("TRASH 17 0 {}", "0".repeat(64)),
            false,
            "ERR TRASH_REJECTED INVALID_REQUEST",
        ),
        (
            format!("TRASH 0 22 {}", "0".repeat(64)),
            false,
            "ERR TRASH_REJECTED INVALID_REQUEST",
        ),
        (
            format!("TRASH 9223372036854775808 22 {}", "0".repeat(64)),
            false,
            "ERR TRASH_REJECTED INVALID_REQUEST",
        ),
        (
            format!("TRASH 17 {} {}", MAX_TRASH_BYTES + 1, "0".repeat(64)),
            false,
            "ERR TRASH_REJECTED INVALID_REQUEST",
        ),
        (
            format!("TRASH 17 22 {}", "0".repeat(64)),
            true,
            "ERR TRASH_REJECTED BUSY",
        ),
    ] {
        let (identity, trust, _, _) = identity_fixture();
        let (address, task, state) = tls_pair(tls_config(), identity);
        state.mic_running.store(busy, Ordering::Release);
        let stream = trust.connect(address, Duration::from_secs(2)).unwrap();
        let mut reader = authenticate_client(stream, &command);
        assert_eq!(read_line_limited(&mut reader).unwrap().trim(), expected);
        task.join().unwrap();
        assert_eq!(state.mic_running.load(Ordering::Acquire), busy);
    }
}

#[cfg(unix)]
#[test]
fn tls_client_trash_checks_source_version_and_removes_only_the_list_item() {
    use e1_desktop_core::{Client, Error, RecordingStat};

    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().canonicalize().unwrap();
    let mut config = tls_config();
    config.database = home.join("recordings.db");
    config.recording_root = home.join("sdcard");
    let source = config.recording_root.join("user/2026.12/spoken.mp3");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    let bytes = b"recording test sample";
    fs::write(&source, bytes).unwrap();
    let sql = format!(
        "{} INSERT INTO record_table
          (id,userId,createTime,titleName,playbackPath,waveFormPath,waveFormDuration,storageType,newState)
          VALUES(1,'user','2026-12-01','Recording','/sdcard/user/2026.12/spoken.mp3','',3,0,1);",
        trash::fixture_schema()
    );
    assert!(
        Command::new("/usr/bin/sqlite3")
            .args(["-batch", "-bail", "-init", "/dev/null"])
            .arg(&config.database)
            .arg(sql)
            .status()
            .unwrap()
            .success()
    );

    let (der, key, ca) = certificate_fixture();
    let identity = ServerIdentity::new(vec![der], key).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new_secure(
        listener.local_addr().unwrap(),
        protocol_tests::TOKEN,
        Duration::from_secs(3),
        &ca,
        "paired-e1.test",
    )
    .unwrap();
    let state = protocol_tests::test_state();
    let worker = thread::spawn(move || {
        for _ in 0..6 {
            let (stream, _) = listener.accept().unwrap();
            handle_client(
                stream,
                &config,
                protocol_tests::TOKEN,
                &state,
                Some(&identity),
            );
        }
    });

    let list = client.list_recordings().unwrap();
    assert!(list.trash_supported);
    assert_eq!(list.items[0].id, 1);
    let version = client.stat(1).unwrap();
    let wrong_version = RecordingStat {
        size: version.size,
        sha256: "00".repeat(32),
    };
    assert!(
        matches!(client.trash_recording(1, &wrong_version), Err(Error::Remote(message))
            if message == "TRASH_REJECTED VERSION_CHANGED")
    );
    assert_eq!(fs::read(&source).unwrap(), bytes);
    assert_eq!(client.list_recordings().unwrap().count, 1);

    client.trash_recording(1, &version).unwrap();
    assert_eq!(client.list_recordings().unwrap().count, 0);
    assert!(!source.exists());
    let quarantined = home
        .join("sdcard/.e1-local-trash")
        .join(format!("1-{}", version.sha256))
        .join("record.mp3");
    assert_eq!(fs::read(quarantined).unwrap(), bytes);
    worker.join().unwrap();
}

#[cfg(unix)]
#[test]
fn recording_mutation_gate_refuses_new_capture_and_trash() {
    let state = protocol_tests::test_state();
    let gate = state.recording_io.lock().unwrap();
    let digest = "00".repeat(32);
    for (command, expected) in [
        (format!("TRASH 1 22 {digest}"), "ERR TRASH_REJECTED BUSY"),
        ("MIC".to_owned(), "ERR recording maintenance is in progress"),
    ] {
        let (identity, trust, _, _) = identity_fixture();
        let (address, task, _) = tls_pair_with_state(tls_config(), identity, state.clone());
        let socket = trust.connect(address, Duration::from_secs(2)).unwrap();
        let mut reply = authenticate_client(socket, &command);
        assert_eq!(read_line_limited(&mut reply).unwrap().trim(), expected);
        task.join().unwrap();
        assert!(!state.mic_running.load(Ordering::Acquire));
    }
    drop(gate);
}

#[test]
fn legacy_authenticated_transport_cannot_trash_recordings() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut response = BufReader::new(socket);
    let worker = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        handle_client(
            socket,
            &protocol_tests::test_config(),
            protocol_tests::TOKEN,
            &protocol_tests::test_state(),
            None,
        );
    });
    writeln!(
        response.get_mut(),
        "AUTH {}\nTRASH 1 22 {}",
        protocol_tests::TOKEN,
        "00".repeat(32),
    )
    .unwrap();
    assert_eq!(
        read_line_limited(&mut response).unwrap(),
        "ERR unsupported command\n"
    );
    worker.join().unwrap();
}

#[cfg(unix)]
#[test]
fn tls_microphone_waits_for_the_short_clock_transaction() {
    let (identity, trust, _, _) = identity_fixture();
    let mut config = tls_config();
    config.arecord = capture_fixture("pcm.sh");
    let (address, task, state) = tls_pair(config, identity);
    let correction = state.correction.lock().unwrap();
    let transaction = state.recording_io.lock().unwrap();
    let stream = trust.connect(address, Duration::from_secs(2)).unwrap();
    let mut reader = authenticate_client(stream, "MIC");
    thread::sleep(Duration::from_millis(30));
    drop(transaction);
    drop(correction);
    assert_eq!(
        read_line_limited(&mut reader).unwrap(),
        "OK PCM S16_LE 16000 1\n"
    );
    task.join().unwrap();
}

#[cfg(unix)]
#[test]
fn tls_microphone_stream_flushes_header_and_simulated_pcm() {
    let capture = capture_fixture("pcm.sh");
    let (identity, trust, _, _) = identity_fixture();
    let mut config = tls_config();
    config.arecord = capture;
    let (address, task, state) = tls_pair(config, identity);
    let stream = trust.connect(address, Duration::from_secs(2)).unwrap();
    let mut reader = authenticate_client(stream, "MIC");
    assert_eq!(
        read_line_limited(&mut reader).unwrap(),
        "OK PCM S16_LE 16000 1\n"
    );
    let mut pcm = [0; 8];
    reader.read_exact(&mut pcm).unwrap();
    assert_eq!(pcm, [1, 2, 3, 4, 5, 6, 7, 8]);
    task.join().unwrap();
    assert!(!state.mic_running.load(Ordering::Acquire));
    assert_eq!(state.mic_pid.load(Ordering::Acquire), 0);
}

#[test]
fn plaintext_hello_and_untrusted_tls_cannot_execute_stop() {
    let (identity, _, _, _) = identity_fixture();
    let (address, task, state) = tls_pair(tls_config(), identity);
    let mut raw = TcpStream::connect(address).unwrap();
    raw.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    // The TLS listener may close as soon as it sees the first plaintext
    // bytes. Format the entire fixture before writing to the socket.
    let request = format!(
        "HELLO2 {}\nAUTH {}\nSTOP\n",
        "01".repeat(32),
        protocol_tests::TOKEN
    );
    raw.write_all(request.as_bytes()).unwrap();
    raw.shutdown(std::net::Shutdown::Write).unwrap();
    let mut response = Vec::new();
    let _ = raw.read_to_end(&mut response);
    task.join().unwrap();
    assert!(state.running.load(Ordering::Acquire));
    assert!(!response.windows(10).any(|bytes| bytes == b"CHALLENGE2"));
    assert!(!response.windows(3).any(|bytes| bytes == b"OK "));

    let (identity, _, _, _) = identity_fixture();
    let (_, unrelated_trust, _, _) = identity_fixture();
    let (address, task, state) = tls_pair(tls_config(), identity);
    assert!(
        unrelated_trust
            .connect(address, Duration::from_secs(2))
            .is_err()
    );
    task.join().unwrap();
    assert!(state.running.load(Ordering::Acquire));
}

#[test]
fn tls_rejects_legacy_auth_and_wrong_v2_proof_before_stop() {
    for wrong_v2 in [false, true] {
        let (identity, trust, _, _) = identity_fixture();
        let (address, task, state) = tls_pair(tls_config(), identity);
        let stream = trust.connect(address, Duration::from_secs(2)).unwrap();
        let mut reader = BufReader::new(stream);
        if wrong_v2 {
            writeln!(reader.get_mut(), "HELLO2 {}", "01".repeat(32)).unwrap();
            reader.get_mut().flush().unwrap();
            assert!(
                read_line_limited(&mut reader)
                    .unwrap()
                    .starts_with("CHALLENGE2 ")
            );
            writeln!(reader.get_mut(), "AUTH2 {}\nSTOP", "00".repeat(32)).unwrap();
        } else {
            writeln!(reader.get_mut(), "AUTH {}\nSTOP", protocol_tests::TOKEN).unwrap();
        }
        reader.get_mut().flush().unwrap();
        assert_eq!(
            read_line_limited(&mut reader).unwrap(),
            "ERR unauthorized\n"
        );
        task.join().unwrap();
        assert!(state.running.load(Ordering::Acquire));
    }
}

#[test]
fn installed_der_identity_is_loaded_once_and_errors_hide_key_and_path() {
    let temp = tempfile::tempdir().unwrap();
    let (_, trust, cert, key) = identity_fixture();
    let cert_path = temp.path().join("cert.der");
    let key_path = temp.path().join("private.der");
    fs::write(&cert_path, cert).unwrap();
    fs::write(&key_path, key).unwrap();
    let mut config = tls_config();
    config.tls_cert = Some(cert_path.clone());
    config.tls_key = Some(key_path.clone());
    let identity = load_tls_identity(&config).unwrap().unwrap();
    fs::remove_file(&cert_path).unwrap();
    fs::remove_file(&key_path).unwrap();
    // The already loaded identity remains usable without rereading disk.
    let (address, task, state) = tls_pair(config.clone(), identity);
    let stream = trust.connect(address, Duration::from_secs(2)).unwrap();
    let mut reader = authenticate_client(stream, "PING");
    assert!(
        read_line_limited(&mut reader)
            .unwrap()
            .starts_with("OK E1-WIFI/")
    );
    task.join().unwrap();
    assert!(state.running.load(Ordering::Acquire));
    let error = load_tls_identity(&config).err().unwrap();
    assert_eq!(error, "cannot read TLS certificate");
    fs::write(&cert_path, b"invalid certificate").unwrap();
    fs::write(&key_path, b"SECRET KEY FIXTURE").unwrap();
    assert_eq!(
        load_tls_identity(&config).err().unwrap(),
        "invalid TLS certificate or private key"
    );
}

#[cfg(unix)]
#[test]
fn tls_mic_stop_interrupts_underlying_socket_and_reaps_capture() {
    let capture = capture_fixture("pcm-open.sh");
    let (identity, trust, _, _) = identity_fixture();
    let mut config = tls_config();
    config.arecord = capture;
    let (address, mic_task, state) = tls_pair(config.clone(), identity);
    let mut mic = authenticate_client(
        trust.connect(address, Duration::from_secs(2)).unwrap(),
        "MIC",
    );
    assert_eq!(
        read_line_limited(&mut mic).unwrap(),
        "OK PCM S16_LE 16000 1\n"
    );
    assert!(state.mic_running.load(Ordering::Acquire));
    let mut initial = [0; 8];
    mic.read_exact(&mut initial).unwrap();
    assert_eq!(initial, [1, 2, 3, 4, 5, 6, 7, 8]);

    let (identity, trust, _, _) = identity_fixture();
    let (address, stop_task, _) = tls_pair_with_state(config, identity, state.clone());
    let mut stop = authenticate_client(
        trust.connect(address, Duration::from_secs(2)).unwrap(),
        "MIC_STOP",
    );
    assert_eq!(
        read_line_limited(&mut stop).unwrap(),
        "OK microphone stopped\n"
    );
    let mut byte = [0];
    assert!(!matches!(mic.read(&mut byte), Ok(n) if n > 0));
    stop_task.join().unwrap();
    mic_task.join().unwrap();
    assert!(!state.mic_running.load(Ordering::Acquire));
    assert_eq!(state.mic_pid.load(Ordering::Acquire), 0);
    assert!(state.mic_socket.lock().unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn actual_secure_core_client_interoperates_with_device_ping_list_pcm_and_stop() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("recordings.db");
    assert!(Command::new("/usr/bin/sqlite3").arg(&db).arg("CREATE TABLE record_table (id,createTime,playbackPath,waveFormDuration,newState,storageType,downloadState,titleName); INSERT INTO record_table VALUES (1,'fixture-date','/sdcard/fixture.pcm',1,1,0,0,'会议标题');").status().unwrap().success());
    let capture = capture_fixture("pcm-open.sh");
    let mut config = tls_config();
    config.database = db;
    config.recording_root = temp.path().to_owned();
    fs::write(temp.path().join("fixture.pcm"), b"sample").unwrap();
    config.arecord = capture;
    let (cert, key, ca) = certificate_fixture();
    let identity = Arc::new(ServerIdentity::new(vec![cert], key).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let state = protocol_tests::test_state();
    let server_state = state.clone();
    let server = thread::spawn(move || {
        let mut workers = Vec::new();
        // Each actual core API call opens one independently authenticated TLS connection.
        for _ in 0..4 {
            let (socket, _) = listener.accept().unwrap();
            let identity = identity.clone();
            let config = config.clone();
            let state = server_state.clone();
            workers.push(thread::spawn(move || {
                handle_client(
                    socket,
                    &config,
                    protocol_tests::TOKEN,
                    &state,
                    Some(&identity),
                )
            }));
        }
        for worker in workers {
            worker.join().unwrap();
        }
    });
    let client = e1_desktop_core::Client::new_secure(
        address,
        protocol_tests::TOKEN,
        Duration::from_secs(2),
        &ca,
        "paired-e1.test",
    )
    .unwrap();
    assert!(client.is_secure());
    assert_eq!(client.ping().unwrap(), format!("E1-WIFI/{VERSION}"));
    let list = client.list_recordings().unwrap();
    assert_eq!((list.count, list.completed, list.local), (1, 1, 1));
    assert_eq!(list.items[0].id, 1);
    assert_eq!(list.items[0].filename, "会议标题.pcm");
    assert!(list.items[0].selectable);
    assert_eq!(list.items[0].size_bytes, 6);
    let mut mic = client.open_microphone().unwrap();
    assert_eq!(mic.format(), e1_desktop_core::MICROPHONE_FORMAT);
    let mut pcm = [0; 8];
    mic.read_exact(&mut pcm).unwrap();
    assert_eq!(pcm, [1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(state.mic_running.load(Ordering::Acquire));
    client.stop_microphone().unwrap();
    assert!(mic.read(&mut [0]).is_err());
    server.join().unwrap();
    assert!(!state.mic_running.load(Ordering::Acquire));
    assert_eq!(state.mic_pid.load(Ordering::Acquire), 0);
    assert!(state.mic_socket.lock().unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn direct_link_enforces_paired_tls_without_tcp_or_plaintext_fallback() {
    use e1_desktop_core::Client;
    use std::os::unix::net::UnixStream;
    let address = "192.0.2.1:47437".parse().unwrap();
    let (cert, key, ca) = certificate_fixture();
    let identity = ServerIdentity::new(vec![cert], key).unwrap();
    let timeout = Duration::from_secs(2);
    let legacy = Client::new(address, protocol_tests::TOKEN, timeout).unwrap();
    assert!(
        legacy
            .with_direct_link(Arc::new(|| unreachable!()))
            .is_err()
    );
    let state = protocol_tests::test_state();
    let open = Arc::new(move || {
        let (host, device) = UnixStream::pair()?;
        let i = identity.clone();
        let s = state.clone();
        thread::spawn(move || {
            handle_secure_link(
                std::os::fd::OwnedFd::from(device).into(),
                &tls_config(),
                protocol_tests::TOKEN,
                &s,
                &i,
                true,
            )
        });
        Ok(host)
    });
    let tls = Client::new_secure(
        address,
        protocol_tests::TOKEN,
        timeout,
        &ca,
        "paired-e1.test",
    )
    .unwrap()
    .with_direct_link(open.clone())
    .unwrap();
    assert!(tls.is_direct());
    assert!(tls.ping().unwrap().starts_with("E1-WIFI/"));
    let mismatched = Client::new_secure(
        address,
        protocol_tests::TOKEN,
        timeout,
        &ca,
        "different.test",
    )
    .unwrap()
    .with_direct_link(open)
    .unwrap();
    assert!(matches!(
        mismatched.ping(),
        Err(e1_desktop_core::Error::Authentication)
    ));
}

#[test]
fn bluetooth_listener_requires_pinned_tls_and_never_opens_in_legacy_mode() {
    let mut cfg = protocol_tests::test_config();
    cfg.bind = "bluetooth".into();
    assert!(validate_interface_config(&cfg).is_err());
    cfg.transport = TransportMode::Tls;
    assert!(validate_interface_config(&cfg).is_ok());
    cfg.interface = Some("wlan0".into());
    assert!(validate_interface_config(&cfg).is_err());
}

#[test]
fn unavailable_recordings_are_not_offered_for_import() {
    let temp = tempfile::tempdir().unwrap();
    let mut cfg = tls_config();
    cfg.database = temp.path().join("records.db");
    cfg.recording_root = temp.path().to_owned();
    assert!(Command::new("/usr/bin/sqlite3").arg(&cfg.database).arg("CREATE TABLE record_table (id,createTime,playbackPath,waveFormDuration,newState,storageType,downloadState,titleName); INSERT INTO record_table VALUES(1,'','/etc/sogou/welcome.mp3',5,1,0,0,'intro');").status().unwrap().success());
    assert!(
        list_json(&cfg, &State::new())
            .unwrap()
            .contains("\"selectable\":false")
    );
}

#[cfg(unix)]
#[test]
fn mic_does_not_announce_ready_before_first_samples_or_leak_a_stalled_capture() {
    let capture = capture_fixture("stall.sh");
    let (identity, trust, _, _) = identity_fixture();
    let mut config = tls_config();
    config.arecord = capture;
    let (address, task, state) = tls_pair(config, identity);
    let mut mic = authenticate_client(
        trust.connect(address, Duration::from_secs(2)).unwrap(),
        "MIC",
    );
    let reply = read_line_limited(&mut mic).unwrap();
    assert!(reply.starts_with("ERR "), "{reply}");
    task.join().unwrap();
    assert!(!state.mic_running.load(Ordering::Acquire));
    assert_eq!(state.mic_pid.load(Ordering::Acquire), 0);
}

#[cfg(unix)]
#[test]
fn telemetry_uses_only_available_blocks_on_the_recording_mount() {
    assert_eq!(super::telemetry::capacity(0, 4096), Some(0));
    assert_eq!(super::telemetry::capacity(3, 4096), Some(12288));
    assert_eq!(super::telemetry::capacity(3, 0), None);
    assert_eq!(super::telemetry::capacity(u64::MAX, 4096), None);
    assert_eq!(super::telemetry::available_bytes(Path::new("/")), None);
}

#[cfg(unix)]
#[test]
fn tls_clock_rejects_malformed_or_busy_requests_without_writing_time() {
    for (command, busy, reason) in [
        ("CLOCK 1780000000 1780000020 extra", false, "INVALID"),
        ("CLOCK 1780000000 1780000020", true, "BUSY"),
        ("CLOCK 0 0", false, "INVALID"),
        ("CLOCK_UNDO", false, "INVALID"),
    ] {
        let (identity, trust, _, _) = identity_fixture();
        let state = protocol_tests::test_state();
        state.mic_running.store(busy, Ordering::Release);
        let (address, task, _) = tls_pair_with_state(tls_config(), identity, state);
        let mut reader = authenticate_client(
            trust.connect(address, Duration::from_secs(2)).unwrap(),
            command,
        );
        assert_eq!(
            read_line_limited(&mut reader).unwrap().trim(),
            format!("ERR CLOCK {reason}")
        );
        task.join().unwrap();
    }
}

#[test]
fn only_valid_recorder_status_is_included_in_authenticated_list() {
    assert_eq!(
        recorder_status("AA:bb:CC:00:11:22\n", "95\n"),
        r#""bluetoothAddress":"AA:BB:CC:00:11:22","battery":95,"#
    );
    assert_eq!(recorder_status("", "0"), r#""battery":0,"#);
    assert_eq!(recorder_status("00:00:00:00:00:00", "105"), "");
    assert_eq!(recorder_status("de:ad:be:ef:00:ff\"", "-1"), "");
}

#[cfg(unix)]
#[test]
fn direct_reply_keeps_channel_until_the_desktop_has_consumed_its_bytes() {
    use std::os::{fd::OwnedFd, unix::net::UnixStream};
    let (server, client) = UnixStream::pair().unwrap();
    let (identity, trust, _, _) = identity_fixture();
    let t = thread::spawn(move || {
        handle_secure_link(
            OwnedFd::from(server).into(),
            &tls_config(),
            protocol_tests::TOKEN,
            &protocol_tests::test_state(),
            &identity,
            true,
        )
    });
    let stream = trust
        .connect_stream(OwnedFd::from(client).into(), Duration::from_secs(2))
        .unwrap();
    let mut peer = authenticate_client(stream, "PING");
    assert!(
        read_line_limited(&mut peer)
            .unwrap()
            .starts_with("OK E1-WIFI/")
    );
    thread::sleep(Duration::from_millis(75));
    assert!(
        !t.is_finished(),
        "Linux would discard the RFCOMM transmit queue"
    );
    drop(peer);
    t.join().unwrap();
}

#[cfg(unix)]
#[test]
fn standby_never_opens_capture_until_explicit_start_and_is_one_shot() {
    let capture = capture_fixture("pcm.sh");
    let (cert, key, ca) = certificate_fixture();
    let mut config = tls_config();
    config.arecord = capture;
    for activate in [false, true] {
        let (addr, task, state) = tls_pair(
            config.clone(),
            ServerIdentity::new(vec![cert.clone()], key.clone()).unwrap(),
        );
        let normal = e1_desktop_core::Client::new_secure(
            addr,
            protocol_tests::TOKEN,
            Duration::from_secs(2),
            &ca,
            "paired-e1.test",
        )
        .unwrap();
        let ready = normal.prepare_microphone().unwrap();
        assert!(ready.microphone_prepared());
        assert!(!state.mic_running.load(Ordering::Acquire));
        assert_eq!(state.mic_pid.load(Ordering::Acquire), 0);
        if activate {
            let mut mic = ready.clone().open_microphone().unwrap();
            let mut pair = [0; 2];
            mic.read_exact(&mut pair).unwrap();
            assert_eq!(pair, [1, 2]);
            assert!(!ready.microphone_prepared());
        }
        drop(ready);
        task.join().unwrap();
        assert!(!state.mic_running.load(Ordering::Acquire));
    }
}

#[cfg(unix)]
#[test]
fn compact_voice_sends_complete_blocks_only_and_preserves_standby() {
    let mut cfg = tls_config();
    cfg.arecord = capture_fixture("silence.sh");
    for prepare in [false, true] {
        let (identity, trust, _, _) = identity_fixture();
        let (address, task, state) = tls_pair(cfg.clone(), identity);
        let stream = trust.connect(address, Duration::from_secs(2)).unwrap();
        let mut reader =
            authenticate_client(stream, if prepare { "PREPARE_MIC" } else { "MIC_DVI4" });
        if prepare {
            assert_eq!(read_line_limited(&mut reader).unwrap(), "OK READY\n");
            assert!(!state.mic_running.load(Ordering::Acquire));
            reader.get_mut().write_all(b"MIC_DVI4\n").unwrap();
            reader.get_mut().flush().unwrap();
        }
        assert_eq!(
            read_line_limited(&mut reader).unwrap(),
            "OK DVI4 16000 1 320\n"
        );
        let mut bytes = [1; 328];
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [0; 328]);
        assert!(!matches!(reader.read(&mut [0]), Ok(1)));
        task.join().unwrap();
        assert!(!state.mic_running.load(Ordering::Acquire));
    }
}

#[cfg(unix)]
#[test]
fn direct_client_requests_compact_voice_and_decodes_pcm() {
    use std::os::unix::net::UnixStream;
    let (cert, key, ca) = certificate_fixture();
    let id = ServerIdentity::new(vec![cert], key).unwrap();
    let mut config = tls_config();
    config.arecord = capture_fixture("silence.sh");
    let open = Arc::new(move || {
        let (host, device) = UnixStream::pair()?;
        let mut config = config.clone();
        let id = id.clone();
        thread::spawn(move || {
            config.bind = "bluetooth".into();
            handle_secure_link(
                std::os::fd::OwnedFd::from(device).into(),
                &config,
                protocol_tests::TOKEN,
                &protocol_tests::test_state(),
                &id,
                true,
            );
        });
        Ok(host)
    });
    let direct = e1_desktop_core::Client::new_secure(
        "192.0.2.1:47437".parse().unwrap(),
        protocol_tests::TOKEN,
        Duration::from_secs(2),
        &ca,
        "paired-e1.test",
    )
    .unwrap()
    .with_direct_link(open)
    .unwrap();
    for prepared in [false, true] {
        let c = if prepared {
            direct.prepare_microphone().unwrap()
        } else {
            direct.clone()
        };
        let mut mic = c.open_microphone().unwrap();
        let mut pcm = [1; 1280];
        mic.read_exact(&mut pcm).unwrap();
        assert_eq!(pcm, [0; 1280]);
        assert!(mic.read(&mut [0]).is_err());
        assert!(!c.microphone_prepared());
    }
}

#[cfg(unix)]
#[test]
fn direct_radio_pause_is_bounded_and_never_reopens_the_microphone() {
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::AtomicUsize;
    let opened = Arc::new(AtomicUsize::new(0));
    let count = opened.clone();
    let (cert, key, ca) = certificate_fixture();
    let id = ServerIdentity::new(vec![cert], key).unwrap();
    let open = Arc::new(move || {
        assert_eq!(count.fetch_add(1, Ordering::Relaxed), 0);
        let (host, device) = UnixStream::pair()?;
        let id = id.clone();
        thread::spawn(move || {
            // Delay the transport, not the capture device. Keep the same TLS
            // connection and do not send another MIC after a missed deadline.
            let mut stream = id
                .accept_stream(
                    std::os::fd::OwnedFd::from(device).into(),
                    Duration::from_secs(3),
                )
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let hello = read_line_limited(&mut reader).unwrap();
            assert!(authenticate(
                &hello,
                &mut reader,
                protocol_tests::TOKEN,
                false
            ));
            assert_eq!(read_line_limited(&mut reader).unwrap(), "MIC_DVI4\n");
            stream.write_all(b"OK DVI4 16000 1 320\n").unwrap();
            stream.write_all(&[0; 164]).unwrap();
            stream.flush().unwrap();
            thread::sleep(Duration::from_secs(2));
            let _ = stream.write_all(&[0; 492]);
            let _ = stream.flush();
            let _ = stream.read(&mut [0]);
        });
        Ok(host)
    });
    let client = e1_desktop_core::Client::new_secure(
        "192.0.2.1:47437".parse().unwrap(),
        protocol_tests::TOKEN,
        Duration::from_secs(5),
        &ca,
        "paired-e1.test",
    )
    .unwrap()
    .with_direct_link(open)
    .unwrap();
    let mut mic = client.open_microphone().unwrap();
    let mut bytes = [1u8; 2560];
    // Read the first block and just half of the next one. The rest of
    // the 60 ms group is already in the decoder or authenticated TLS record.
    mic.read_exact(&mut bytes[..960]).unwrap();
    mic.control().unwrap().close().unwrap();
    let mut cursor = 960;
    while cursor < bytes.len() {
        let n = mic.read_buffered(&mut bytes[cursor..cursor + 320]).unwrap();
        assert!(n > 0, "already received audio was lost on stop at {cursor}");
        cursor += n;
    }
    assert_eq!(mic.read_buffered(&mut [0; 320]).unwrap(), 0);
    assert_eq!(bytes, [0; 2560]);
    assert_eq!(opened.load(Ordering::Relaxed), 1);
}

#[test]
fn lan_accept_failure_leaves_a_bluetooth_session_running() {
    let state = protocol_tests::test_state();
    state.mic_running.store(true, Ordering::Release);
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let discovery = socket.local_addr().unwrap();
    let result = run_wifi_listener(
        &tls_config(),
        protocol_tests::TOKEN,
        &state,
        None,
        move || socket.try_clone(),
        47437,
        || Err(io::ErrorKind::NetworkDown.into()),
    );
    assert!(result.is_err());
    assert!(
        state.running.load(Ordering::Acquire),
        "Wi-Fi stopped the entire agent"
    );
    assert!(state.mic_running.load(Ordering::Acquire));
    assert!(
        UdpSocket::bind(discovery).is_ok(),
        "discovery was not stopped for retry"
    );
}

#[test]
fn discovery_recovers_after_bind_failure_without_stopping_wifi_or_audio() {
    use std::sync::atomic::AtomicUsize;
    let state = protocol_tests::test_state();
    state.mic_running.store(true, Ordering::Release);
    let count = Arc::new(AtomicUsize::new(0));
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let listener_state = state.clone();
    let count_worker = count.clone();
    let wifi = thread::spawn(move || {
        run_wifi_listener(
            &tls_config(),
            protocol_tests::TOKEN,
            &listener_state,
            None,
            move || {
                if count_worker.fetch_add(1, Ordering::AcqRel) == 0 {
                    return Err(io::ErrorKind::AddrInUse.into());
                }
                server.try_clone()
            },
            47437,
            || Err(io::ErrorKind::WouldBlock.into()),
        )
    });
    let start = std::time::Instant::now();
    while count.load(Ordering::Acquire) < 2 && start.elapsed() < Duration::from_secs(3) {
        thread::sleep(Duration::from_millis(20));
    }
    let nonce = "01".repeat(32);
    let query = format!("E1DISCOVER/1 {nonce}\n");
    client.send_to(query.as_bytes(), address).unwrap();
    let mut reply = [0; 256];
    let packet = client.recv(&mut reply);
    let active = state.running.swap(false, Ordering::AcqRel);
    let audio_still_on = state.mic_running.load(Ordering::Acquire);
    assert!(wifi.join().unwrap().is_ok());
    assert_eq!(count.load(Ordering::Acquire), 2);
    assert!(active && audio_still_on);
    let expected = protocol::discovery_reply(
        query.as_bytes(),
        &protocol::decode_hex(protocol_tests::TOKEN).unwrap(),
        47437,
    )
    .unwrap();
    assert_eq!(&reply[..packet.unwrap()], expected.as_bytes());
    UdpSocket::bind(address).expect("discovery socket must be released on shutdown");
}
