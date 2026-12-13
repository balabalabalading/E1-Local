use super::*;
use std::net::UdpSocket;

pub(super) const TOKEN: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

#[test]
fn hmac_vectors_match_python_hashlib() {
    let key = protocol::decode_hex(TOKEN).unwrap();
    let c = "01".repeat(32);
    let s = "02".repeat(32);
    assert_eq!(
        protocol::proof(&key, &format!("server\n{c}\n{s}\n")),
        "ab964eb4b3dbc3c8090bd75e8dc7c06feec5c721e88bed2e4c4690b0c46d1537"
    );
    assert_eq!(
        protocol::proof(&key, &format!("client\n{c}\n{s}\n")),
        "0f25c63cd6e778f2fa24525f599bbe8d918e129ad8b0e2705d0989b52cd000c6"
    );
    assert_eq!(
        protocol::discovery_reply(format!("E1DISCOVER/1 {c}\n").as_bytes(), &key, 47437).unwrap(),
        format!(
            "E1HERE/1 {c} 47437 7817f046e7b2967ae200420aed2ad5baa4a42da457073f6ddb621db9a5868f6c\n"
        )
    );
}

#[test]
fn malformed_discovery_and_hex_are_rejected() {
    let key = protocol::decode_hex(TOKEN).unwrap();
    for query in [
        b"E1DISCOVER/1 bad\n".as_slice(),
        b"E1DISCOVER/1\n",
        b"E1DISCOVER/1 bad extra\n",
    ] {
        assert!(protocol::discovery_reply(query, &key, 47437).is_none());
    }
    assert!(protocol::decode_hex(&"AB".repeat(32)).is_none());
    assert!(protocol::decode_hex(&"0".repeat(63)).is_none());
    let valid = protocol::proof(&key, "message");
    assert!(protocol::verify(&key, "message", &valid));
    assert!(!protocol::verify(&key, "other", &valid));
}

pub(super) fn test_config() -> Config {
    Config {
        bind: "127.0.0.1:0".into(),
        token_file: "/missing".into(),
        database: "/missing".into(),
        recording_root: "/missing".into(),
        arecord: "/missing".into(),
        mic_device: "unused".into(),
        lifecycle: Lifecycle::Temporary,
        interface: None,
        transport: TransportMode::LegacyV2,
        tls_cert: None,
        tls_key: None,
    }
}
pub(super) fn test_state() -> Arc<State> {
    Arc::new(State::new())
}
fn tcp_pair() -> (TcpStream, std::thread::JoinHandle<()>, Arc<State>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let state = test_state();
    let state2 = Arc::clone(&state);
    let task = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket.set_nonblocking(true).unwrap();
        handle_client(socket, &test_config(), TOKEN, &state2, None);
    });
    (stream, task, state)
}
#[test]
fn real_tcp_v2_authentication_then_ping() {
    let (mut stream, task, _) = tcp_pair();
    let c = "01".repeat(32);
    writeln!(stream, "HELLO2 {c}").unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let reply = read_line_limited(&mut reader).unwrap();
    let fields: Vec<_> = reply.split_whitespace().collect();
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[0], "CHALLENGE2");
    let key = protocol::decode_hex(TOKEN).unwrap();
    let s = fields[1];
    assert!(protocol::verify(
        &key,
        &format!("server\n{c}\n{s}\n"),
        fields[2]
    ));
    writeln!(
        stream,
        "AUTH2 {}\nPING",
        protocol::proof(&key, &format!("client\n{c}\n{s}\n"))
    )
    .unwrap();
    assert!(
        read_line_limited(&mut reader)
            .unwrap()
            .starts_with("OK E1-WIFI/")
    );
    task.join().unwrap();
}
#[test]
fn wrong_proof_cannot_execute_stop_command() {
    let (mut stream, task, state) = tcp_pair();
    let c = "01".repeat(32);
    writeln!(stream, "HELLO2 {c}").unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    assert!(
        read_line_limited(&mut reader)
            .unwrap()
            .starts_with("CHALLENGE2 ")
    );
    writeln!(stream, "AUTH2 {}\nSTOP", "00".repeat(32)).unwrap();
    assert_eq!(
        read_line_limited(&mut reader).unwrap(),
        "ERR unauthorized\n"
    );
    task.join().unwrap();
    assert!(state.running.load(Ordering::Acquire));
}
#[test]
fn real_udp_discovery_and_shutdown() {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let state = test_state();
    let state2 = Arc::clone(&state);
    let key = protocol::decode_hex(TOKEN).unwrap();
    let task =
        thread::spawn(move || protocol::serve_discovery(socket, &key, 47437, &state2.running));
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let c = "01".repeat(32);
    client
        .send_to(format!("E1DISCOVER/1 {c}\n").as_bytes(), address)
        .unwrap();
    let mut buf = [0u8; 512];
    let (size, _) = client.recv_from(&mut buf).unwrap();
    assert!(
        std::str::from_utf8(&buf[..size])
            .unwrap()
            .starts_with("E1HERE/1 ")
    );
    state.running.store(false, Ordering::Release);
    task.join().unwrap();
}

#[test]
fn legacy_auth_still_supports_existing_clients() {
    let (mut stream, task, _) = tcp_pair();
    writeln!(stream, "AUTH {TOKEN}\nPING").unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    assert!(
        read_line_limited(&mut reader)
            .unwrap()
            .starts_with("OK E1-WIFI/")
    );
    task.join().unwrap();
}

#[test]
fn malformed_hello_cannot_execute_stop() {
    let (mut stream, task, state) = tcp_pair();
    writeln!(stream, "HELLO2 invalid\nSTOP").unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    assert_eq!(
        read_line_limited(&mut reader).unwrap(),
        "ERR unauthorized\n"
    );
    task.join().unwrap();
    assert!(state.running.load(Ordering::Acquire));
}
