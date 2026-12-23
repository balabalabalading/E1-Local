use e1_desktop_core::{Client, Error, RecordingStat};
use e1_tls::{OwnedTlsStream, ServerIdentity};
use hmac::{Hmac, Mac};
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::thread;
use std::time::Duration;

const TOKEN: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const NAME: &str = "paired-e1.test";
struct Fixture {
    ca: Vec<u8>,
    identity: ServerIdentity,
}
impl Fixture {
    fn new() -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate().unwrap();
        let ca = params.self_signed(&key).unwrap();
        let mut leaf = CertificateParams::new(vec![NAME.into()]).unwrap();
        leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = leaf.signed_by(&leaf_key, &ca, &key).unwrap();
        Self {
            ca: ca.der().to_vec(),
            identity: ServerIdentity::new(vec![leaf.der().to_vec()], leaf_key.serialize_der())
                .unwrap(),
        }
    }
}
fn line<S: Read>(stream: &mut S) -> String {
    let mut bytes = Vec::new();
    loop {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        if byte[0] == b'\n' {
            break;
        }
        bytes.push(byte[0]);
        assert!(bytes.len() < 4096);
    }
    String::from_utf8(bytes).unwrap()
}
fn proof(role: &str, client: &str, server: &str) -> String {
    let mut h = Hmac::<sha2::Sha256>::new_from_slice(&[0x11; 32]).unwrap();
    h.update(format!("{role}\n{client}\n{server}\n").as_bytes());
    h.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn authenticate(stream: &mut OwnedTlsStream, command: &str) {
    let hello = line(stream);
    let nonce = hello.strip_prefix("HELLO2 ").unwrap();
    assert_eq!(nonce.len(), 64);
    let server = "22".repeat(32);
    writeln!(
        stream,
        "CHALLENGE2 {server} {}",
        proof("server", nonce, &server)
    )
    .unwrap();
    stream.flush().unwrap();
    assert_eq!(
        line(stream),
        format!("AUTH2 {}", proof("client", nonce, &server))
    );
    assert_eq!(line(stream), command);
}
fn listener() -> (TcpListener, SocketAddr) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = l.local_addr().unwrap();
    (l, a)
}
#[test]
fn clock_write_requires_tls_and_an_exact_receipt() {
    let fixture = Fixture::new();
    let (l, address) = listener();
    let client =
        Client::new_secure(address, TOKEN, Duration::from_secs(2), &fixture.ca, NAME).unwrap();
    let plain = Client::new(address, TOKEN, Duration::from_secs(1)).unwrap();
    assert!(matches!(
        plain.change_clock(1780000000, 1780000060, false, || true),
        Err(Error::InvalidInput(_))
    ));
    let server = thread::spawn(move || {
        for response in [
            "OK CLOCK 1780000060",
            "OK CLOCK 1780000061",
            "ERR CLOCK BUSY",
        ] {
            let (socket, _) = l.accept().unwrap();
            let mut stream = fixture
                .identity
                .accept(socket, Duration::from_secs(2))
                .unwrap();
            authenticate(&mut stream, "CLOCK 1780000000 1780000060");
            writeln!(stream, "{response}").unwrap();
            stream.flush().unwrap();
        }
    });
    let write = || client.change_clock(1780000000, 1780000060, false, || true);
    write().unwrap();
    assert!(matches!(write(), Err(Error::Protocol(_))));
    assert!(matches!(write(), Err(Error::Remote(_))));
    server.join().unwrap();
}

#[test]
fn secure_clone_and_readdress_preserve_trust_hmac_and_complete_stream_bytes() {
    let fixture = Fixture::new();
    let (l, address) = listener();
    let server = thread::spawn(move || {
        for command in ["PING", "LIST", "STAT 56", "GET_RANGE 56 4", "MIC"] {
            let (socket, _) = l.accept().unwrap();
            let mut stream = fixture
                .identity
                .accept(socket, Duration::from_secs(2))
                .unwrap();
            let hash = "ab".repeat(32);
            let expected = if command == "GET_RANGE 56 4" {
                format!("{command} {hash}")
            } else {
                command.into()
            };
            authenticate(&mut stream, &expected);
            match command {
                "PING" => stream.write_all(b"OK E1-WIFI/tls\n").unwrap(),
                "LIST" => {
                    let body=br#"{"count":1,"completed":1,"local":1,"items":[{"id":56,"filename":"record.mp3","created":"today","durationSeconds":2,"completed":true,"local":true,"selectable":true,"sizeBytes":9}]}"#;
                    writeln!(stream, "OK {}", body.len()).unwrap();
                    stream.write_all(body).unwrap();
                }
                "STAT 56" => writeln!(stream, "OK 9 {hash}").unwrap(),
                "GET_RANGE 56 4" => {
                    writeln!(stream, "OK 9 {hash} 4").unwrap();
                    stream.write_all(b"rding").unwrap();
                }
                "MIC" => {
                    stream
                        .write_all(b"OK PCM S16_LE 16000 1\n\x01\x02\x03\x04")
                        .unwrap();
                    stream.flush().unwrap();
                    assert!(matches!(stream.read(&mut [0]), Ok(0) | Err(_)));
                }
                _ => unreachable!(),
            }
            if command != "MIC" {
                stream.flush().unwrap();
            }
        }
    });
    let secure = Client::new_secure(
        "127.0.0.1:1".parse().unwrap(),
        TOKEN,
        Duration::from_secs(2),
        &fixture.ca,
        NAME,
    )
    .unwrap();
    let client = secure.clone().with_address(address);
    assert_eq!(client.address(), address);
    assert!(!format!("{client:?}").contains(TOKEN));
    assert_eq!(client.ping().unwrap(), "E1-WIFI/tls");
    assert_eq!(client.list_recordings().unwrap().items[0].id, 56);
    let stat = client.stat(56).unwrap();
    assert_eq!(
        stat,
        RecordingStat {
            size: 9,
            sha256: "ab".repeat(32)
        }
    );
    let mut range = client.open_range(56, &stat, 4).unwrap();
    let mut bytes = vec![];
    range.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"rding");
    let mut mic = client.open_microphone().unwrap();
    let mut pcm = [0; 4];
    mic.read_exact(&mut pcm).unwrap();
    assert_eq!(pcm, [1, 2, 3, 4]);
    let control = mic.control().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        tx.send(mic.read(&mut [0; 2])).unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
    control.close().unwrap();
    assert!(rx.recv_timeout(Duration::from_secs(1)).unwrap().is_err());
    reader.join().unwrap();
    server.join().unwrap();
}
#[test]
fn wrong_ca_and_name_are_identity_errors_before_hmac_or_business() {
    for wrong_ca in [true, false] {
        let fixture = Fixture::new();
        let other = Fixture::new();
        let ca = if wrong_ca { other.ca } else { fixture.ca };
        let (l, address) = listener();
        let server = thread::spawn(move || {
            let (socket, _) = l.accept().unwrap();
            assert!(
                fixture
                    .identity
                    .accept(socket, Duration::from_secs(1))
                    .is_err()
            );
            l.set_nonblocking(true).unwrap();
            assert!(l.accept().is_err());
        });
        let client = Client::new_secure(
            address,
            TOKEN,
            Duration::from_secs(1),
            &ca,
            if wrong_ca { NAME } else { "other-e1.test" },
        )
        .unwrap();
        assert!(matches!(client.ping(), Err(Error::Authentication)));
        server.join().unwrap();
    }
}
#[test]
fn plaintext_peer_never_receives_plain_hmac_or_a_fallback_connection() {
    let fixture = Fixture::new();
    let (l, address) = listener();
    let server = thread::spawn(move || {
        let (mut socket, _) = l.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut bytes = [0; 4096];
        let n = socket.read(&mut bytes).unwrap();
        assert!(n > 5 && bytes[0] == 22);
        assert!(
            !bytes[..n]
                .windows(b"HELLO2 ".len())
                .any(|v| v == b"HELLO2 ")
        );
        socket.write_all(b"OK E1-WIFI/plaintext\n").unwrap();
        let _ = socket.shutdown(std::net::Shutdown::Write);
        loop {
            match socket.read(&mut bytes) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    assert!(
                        !bytes[..n]
                            .windows(b"HELLO2 ".len())
                            .any(|v| v == b"HELLO2 ")
                    );
                }
            }
        }
        l.set_nonblocking(true).unwrap();
        assert!(l.accept().is_err());
    });
    let client =
        Client::new_secure(address, TOKEN, Duration::from_secs(1), &fixture.ca, NAME).unwrap();
    assert!(matches!(client.ping(), Err(Error::Protocol(_))));
    server.join().unwrap();
}
#[test]
fn secure_connection_errors_keep_io_and_invalid_trust_is_local_input() {
    let fixture = Fixture::new();
    let (l, address) = listener();
    drop(l);
    let client = Client::new_secure(
        address,
        TOKEN,
        Duration::from_millis(200),
        &fixture.ca,
        NAME,
    )
    .unwrap();
    assert!(matches!(client.ping(), Err(Error::Io(_))));
    assert!(matches!(
        Client::new_secure(address, TOKEN, Duration::from_secs(1), b"invalid", NAME),
        Err(Error::InvalidInput(_))
    ));
}
#[test]
fn hmac_identity_is_still_verified_inside_tls() {
    let fixture = Fixture::new();
    let (l, address) = listener();
    let server = thread::spawn(move || {
        let (socket, _) = l.accept().unwrap();
        let mut stream = fixture
            .identity
            .accept(socket, Duration::from_secs(1))
            .unwrap();
        assert!(line(&mut stream).starts_with("HELLO2 "));
        writeln!(stream, "CHALLENGE2 {} {}", "22".repeat(32), "00".repeat(32)).unwrap();
        stream.flush().unwrap();
        assert!(matches!(stream.read(&mut [0]), Ok(0) | Err(_)));
    });
    let client =
        Client::new_secure(address, TOKEN, Duration::from_secs(1), &fixture.ca, NAME).unwrap();
    assert!(matches!(client.ping(), Err(Error::Authentication)));
    server.join().unwrap();
}

#[test]
fn secure_file_preparation_timeout_waits_for_headers_and_restores_body_timeout() {
    let fixture = Fixture::new();
    let (listener, address) = listener();
    let server = thread::spawn(move || {
        for command in ["STAT 56", "GET_RANGE 56 4"] {
            let (socket, _) = listener.accept().unwrap();
            let mut stream = fixture
                .identity
                .accept(socket, Duration::from_secs(2))
                .unwrap();
            let hash = "ab".repeat(32);
            let expected = if command == "STAT 56" {
                command.into()
            } else {
                format!("{command} {hash}")
            };
            authenticate(&mut stream, &expected);
            thread::sleep(Duration::from_millis(400));
            if command == "STAT 56" {
                writeln!(stream, "OK 9 {hash}").unwrap();
                stream.flush().unwrap();
            } else {
                writeln!(stream, "OK 9 {hash} 4").unwrap();
                stream.flush().unwrap();
                thread::sleep(Duration::from_millis(400));
            }
        }
    });
    let client = Client::new_secure(
        "127.0.0.1:1".parse().unwrap(),
        TOKEN,
        Duration::from_millis(200),
        &fixture.ca,
        NAME,
    )
    .unwrap()
    .with_file_preparation_timeout(Duration::from_secs(2))
    .unwrap()
    .clone()
    .with_address(address);
    assert!(client.is_secure());
    let stat = client.stat(56).unwrap();
    let mut range = client.open_range(56, &stat, 4).unwrap();
    assert!(
        matches!(range.read(&mut [0; 5]), Err(error) if matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock))
    );
    server.join().unwrap();
}

#[test]
fn established_wifi_mic_survives_a_delayed_packet_on_the_same_tls_socket() {
    let fixture = Fixture::new();
    let (l, address) = listener();
    let server = thread::spawn(move || {
        let (socket, _) = l.accept().unwrap();
        let mut stream = fixture
            .identity
            .accept(socket, Duration::from_secs(3))
            .unwrap();
        authenticate(&mut stream, "PREPARE_MIC");
        stream.write_all(b"OK READY\n").unwrap();
        stream.flush().unwrap();
        assert_eq!(line(&mut stream), "MIC");
        stream
            .write_all(b"OK PCM S16_LE 16000 1\n\x01\x02")
            .unwrap();
        stream.flush().unwrap();
        thread::sleep(Duration::from_millis(1300));
        stream.write_all(&[3, 4]).unwrap();
        stream.flush().unwrap();
        assert!(matches!(stream.read(&mut [0]), Ok(0) | Err(_)));
        l.set_nonblocking(true).unwrap();
        assert_eq!(
            l.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    });
    let client =
        Client::new_secure(address, TOKEN, Duration::from_secs(1), &fixture.ca, NAME).unwrap();
    assert!(client.microphone_reservation_left().is_zero());
    let prepared = client.prepare_microphone().unwrap();
    let remaining = prepared.microphone_reservation_left();
    assert!(remaining > Duration::from_secs(20) && remaining <= Duration::from_secs(25));
    let mut mic = prepared.clone().open_microphone().unwrap();
    assert!(prepared.microphone_reservation_left().is_zero());
    let mut bytes = [0; 4];
    mic.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, [1, 2, 3, 4]);
    mic.close().unwrap();
    server.join().unwrap();
}

#[cfg(unix)]
#[test]
fn closing_an_unavailable_direct_channel_is_a_reachability_failure() {
    use std::os::unix::net::UnixStream;
    let fixture = Fixture::new();
    let client = Client::new_secure(
        "192.0.2.11:10001".parse().unwrap(),
        TOKEN,
        Duration::from_secs(1),
        &fixture.ca,
        NAME,
    )
    .unwrap()
    .with_direct_link(std::sync::Arc::new(|| {
        let (local, peer) = UnixStream::pair()?;
        drop(peer);
        Ok(local)
    }))
    .unwrap();
    let error = client.ping().unwrap_err();
    assert!(e1_desktop_core::link_unreachable(&error), "{error:?}");
}

#[cfg(unix)]
#[test]
fn bad_direct_link_input_cannot_trigger_a_transport_switch() {
    use std::io;
    let fixture = Fixture::new();
    let client = Client::new_secure(
        "192.0.2.11:10001".parse().unwrap(),
        TOKEN,
        Duration::from_secs(1),
        &fixture.ca,
        NAME,
    )
    .unwrap()
    .with_direct_link(std::sync::Arc::new(|| {
        Err(io::ErrorKind::InvalidInput.into())
    }))
    .unwrap();
    let error = client.ping().unwrap_err();
    assert!(!e1_desktop_core::link_unreachable(&error), "{error:?}");
}

#[test]
fn trash_capability_defaults_to_off_for_older_services() {
    let omitted = r#"{"count":0,"completed":0,"local":0,"items":[]}"#;
    let supported = r#"{"count":0,"completed":0,"local":0,"items":[],"trashSupported":true}"#;
    let old: e1_desktop_core::RecordingList = serde_json::from_str(omitted).unwrap();
    let current: e1_desktop_core::RecordingList = serde_json::from_str(supported).unwrap();
    assert!(!old.trash_supported);
    assert!(current.trash_supported);
    assert_eq!(
        serde_json::to_value(current).unwrap()["trashSupported"],
        true
    );
}

#[test]
fn trash_rejects_plaintext_and_invalid_versions_without_contacting_the_peer() {
    let fixture = Fixture::new();
    let (listener, address) = listener();
    let legacy = Client::new(address, TOKEN, Duration::from_secs(1)).unwrap();
    let secure =
        Client::new_secure(address, TOKEN, Duration::from_secs(1), &fixture.ca, NAME).unwrap();
    let version = RecordingStat {
        size: 20,
        sha256: "ab".repeat(32),
    };
    assert!(matches!(
        legacy.trash_recording(56, &version),
        Err(Error::InvalidInput(_))
    ));
    for (id, size, sha256) in [
        (0, version.size, version.sha256.clone()),
        (u64::MAX, version.size, version.sha256.clone()),
        (56, 0, version.sha256.clone()),
        (
            56,
            e1_desktop_core::MAX_RECORDING_BYTES + 1,
            version.sha256.clone(),
        ),
        (56, version.size, "AB".repeat(32)),
        (56, version.size, format!("{}\nTRASH 57", version.sha256)),
    ] {
        assert!(matches!(
            secure.trash_recording(id, &RecordingStat { size, sha256 }),
            Err(Error::InvalidInput(_))
        ));
    }
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn trash_requires_an_exact_acknowledgement_and_is_never_retried() {
    let hash = "ab".repeat(32);
    for (response, success) in [
        (Some(format!("OK TRASHED 56 20 {hash}")), true),
        (Some(format!("OK TRASHED 57 20 {hash}")), false),
        (Some(format!("OK TRASHED 56 21 {hash}")), false),
        (Some(format!("OK TRASHED 56 20 {}", "bb".repeat(32))), false),
        (Some(format!("OK TRASHED 056 20 {hash}")), false),
        (Some(format!("OK TRASHED 56 20 {hash} ")), false),
        (Some("ERR fixture-private-path".into()), false),
        (None, false),
    ] {
        let fixture = Fixture::new();
        let (listener, address) = listener();
        let client =
            Client::new_secure(address, TOKEN, Duration::from_secs(1), &fixture.ca, NAME).unwrap();
        let incoming = listener.try_clone().unwrap();
        let command = format!("TRASH 56 20 {hash}");
        let server = thread::spawn(move || {
            let (socket, _) = incoming.accept().unwrap();
            let mut stream = fixture
                .identity
                .accept(socket, Duration::from_secs(1))
                .unwrap();
            authenticate(&mut stream, &command);
            if let Some(response) = response {
                writeln!(stream, "{response}").unwrap();
                stream.flush().unwrap();
            }
        });
        let result = client.trash_recording(
            56,
            &RecordingStat {
                size: 20,
                sha256: hash.clone(),
            },
        );
        assert_eq!(result.is_ok(), success, "{result:?}");
        assert!(!format!("{result:?}").contains("fixture-private-path"));
        server.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
