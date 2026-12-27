use e1_desktop_core::{Client, Error, RecordingStat};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const TOKEN: &str = "1111111111111111111111111111111111111111111111111111111111111111";
fn proof(role: &str, client: &str, server: &str) -> String {
    let mut h = Hmac::<Sha256>::new_from_slice(&[0x11; 32]).unwrap();
    h.update(format!("{role}\n{client}\n{server}\n").as_bytes());
    h.finalize()
        .into_bytes()
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect()
}
fn line(s: &mut TcpStream) -> String {
    let mut out = Vec::new();
    let mut b = [0];
    loop {
        s.read_exact(&mut b).unwrap();
        if b[0] == b'\n' {
            break;
        }
        out.push(b[0]);
    }
    String::from_utf8(out).unwrap()
}
fn server(f: impl FnOnce(&mut TcpStream) + Send + 'static) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let join = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        f(&mut s);
    });
    (address, join)
}
fn authenticate(s: &mut TcpStream, command: &str) {
    let hello = line(s);
    let client = hello.strip_prefix("HELLO2 ").unwrap();
    assert_eq!(client.len(), 64);
    assert!(
        client
            .bytes()
            .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
    );
    // Before identity proof the client must not send AUTH2 or any command.
    s.set_nonblocking(true).unwrap();
    let mut b = [0];
    assert_eq!(
        s.peek(&mut b).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    s.set_nonblocking(false).unwrap();
    let nonce = "22".repeat(32);
    writeln!(s, "CHALLENGE2 {nonce} {}", proof("server", client, &nonce)).unwrap();
    assert_eq!(
        line(s),
        format!("AUTH2 {}", proof("client", client, &nonce))
    );
    assert_eq!(line(s), command);
}
fn client(address: SocketAddr) -> Client {
    Client::new(address, TOKEN, Duration::from_millis(300)).unwrap()
}
#[test]
fn mutual_authentication_before_ping() {
    let (a, j) = server(|s| {
        authenticate(s, "PING");
        s.write_all(b"OK E1-WIFI/0.1.0\n").unwrap();
    });
    assert_eq!(client(a).ping().unwrap(), "E1-WIFI/0.1.0");
    j.join().unwrap();
}
#[test]
fn wrong_server_proof_sends_no_secret_or_command_or_legacy_auth() {
    let (a, j) = server(|s| {
        assert!(line(s).starts_with("HELLO2 "));
        writeln!(s, "CHALLENGE2 {} {}", "22".repeat(32), "00".repeat(32)).unwrap();
        let mut b = [0; 128];
        assert_eq!(s.read(&mut b).unwrap(), 0);
    });
    assert!(matches!(client(a).ping(), Err(Error::Authentication)));
    j.join().unwrap();
}
#[test]
fn optional_recorder_telemetry_is_bounded_and_old_lists_still_load() {
    for (extra, available) in [
        ("", None),
        (r#","availableBytes":0"#, Some(0)),
        (r#","availableBytes":9100000000"#, Some(9_100_000_000)),
        (r#","availableBytes":-1"#, None),
        (r#","availableBytes":"bad""#, None),
        (r#","availableBytes":18446744073709551615"#, None),
    ] {
        let (a, j) = server(move |s| {
            authenticate(s, "LIST");
            let body = format!(
                r#"{{"count":0,"completed":0,"local":0,"items":[]{} }}"#,
                extra
            );
            writeln!(s, "OK {}", body.len()).unwrap();
            s.write_all(body.as_bytes()).unwrap();
        });
        let list = client(a).list_recordings().unwrap();
        assert_eq!(list.available_bytes, available);
        assert!(list.clock_unix_seconds.is_none());
        j.join().unwrap();
    }
}

#[test]
fn list_decodes_device_json_and_has_bounded_length() {
    let (a, j) = server(|s| {
        authenticate(s, "LIST");
        let body = r#"{"count":1,"completed":1,"local":1,"items":[{"id":56,"filename":"录音.mp3","created":"2026-10-26","durationSeconds":11,"completed":true,"local":true,"selectable":true,"sizeBytes":228000,"sourcePath":"/sdcard/record/a.mp3","recordingState":"已结束"}]}"#;
        writeln!(s, "OK {}", body.len()).unwrap();
        s.write_all(body.as_bytes()).unwrap();
    });
    let list = client(a).list_recordings().unwrap();
    assert_eq!(list.items[0].id, 56);
    assert_eq!(list.items[0].filename, "录音.mp3");
    j.join().unwrap();
    let (a, j) = server(|s| {
        authenticate(s, "LIST");
        s.write_all(b"OK 2097153\n").unwrap();
    });
    assert!(matches!(
        client(a).list_recordings(),
        Err(Error::Protocol(_))
    ));
    j.join().unwrap();
}
#[test]
fn stat_and_range_preserve_version_offset_and_body() {
    let digest = format!("{:x}", Sha256::digest(b"recording"));
    let hash = digest.clone();
    let (a, j) = server(move |s| {
        authenticate(s, "STAT 56");
        writeln!(s, "OK 9 {hash}").unwrap();
    });
    let stat = client(a).stat(56).unwrap();
    assert_eq!(
        stat,
        RecordingStat {
            size: 9,
            sha256: digest.clone()
        }
    );
    j.join().unwrap();
    let hash = digest.clone();
    let (a, j) = server(move |s| {
        authenticate(s, &format!("GET_RANGE 56 4 {hash}"));
        writeln!(s, "OK 9 {hash} 4").unwrap();
        s.write_all(b"rding").unwrap();
    });
    let mut range = client(a).open_range(56, &stat, 4).unwrap();
    assert_eq!(range.offset(), 4);
    assert_eq!(range.stat(), &stat);
    let mut bytes = Vec::new();
    range.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"rding");
    j.join().unwrap();
}
#[test]
fn malformed_stat_and_range_headers_are_rejected() {
    for header in [
        "0 ".to_owned() + &"11".repeat(32),
        "9 ".to_owned() + &"AA".repeat(32),
        "9 ".to_owned() + &"11".repeat(32) + " extra",
    ] {
        let (a, j) = server(move |s| {
            authenticate(s, "STAT 1");
            writeln!(s, "OK {header}").unwrap();
        });
        assert!(matches!(client(a).stat(1), Err(Error::Protocol(_))));
        j.join().unwrap();
    }
    let stat = RecordingStat {
        size: 9,
        sha256: "11".repeat(32),
    };
    for header in [
        format!("9 {} 3", stat.sha256),
        format!("10 {} 4", stat.sha256),
        format!("9 {} 4", "22".repeat(32)),
        format!("9 {} 4 extra", stat.sha256),
    ] {
        let (a, j) = server(move |s| {
            authenticate(s, &format!("GET_RANGE 1 4 {}", "11".repeat(32)));
            writeln!(s, "OK {header}").unwrap();
        });
        assert!(matches!(
            client(a).open_range(1, &stat, 4),
            Err(Error::Protocol(_))
        ));
        j.join().unwrap();
    }
}
#[test]
fn truncated_range_is_error_and_remote_version_change_is_typed() {
    let stat = RecordingStat {
        size: 9,
        sha256: "11".repeat(32),
    };
    let (a, j) = server(|s| {
        authenticate(s, &format!("GET_RANGE 1 4 {}", "11".repeat(32)));
        writeln!(s, "OK 9 {} 4", "11".repeat(32)).unwrap();
        s.write_all(b"r").unwrap();
    });
    let mut range = client(a).open_range(1, &stat, 4).unwrap();
    let mut bytes = Vec::new();
    assert_eq!(
        range.read_to_end(&mut bytes).unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert_eq!(bytes, b"r");
    j.join().unwrap();
    let (a, j) = server(|s| {
        authenticate(s, "STAT 1");
        s.write_all(b"ERR recording version changed\n").unwrap();
    });
    assert!(matches!(client(a).stat(1),Err(Error::Remote(m)) if m=="recording version changed"));
    j.join().unwrap();
}
#[test]
fn stalled_response_has_timeout_without_retry() {
    let (a, j) = server(|s| {
        authenticate(s, "PING");
        thread::sleep(Duration::from_millis(150));
    });
    let c = Client::new(a, TOKEN, Duration::from_millis(40)).unwrap();
    assert!(
        matches!(c.ping(),Err(Error::Io(e)) if matches!(e.kind(),std::io::ErrorKind::TimedOut|std::io::ErrorKind::WouldBlock))
    );
    j.join().unwrap();
}

#[test]
fn microphone_preserves_first_and_last_pcm_bytes_across_arbitrary_reads() {
    let (address, server) = server(|socket| {
        authenticate(socket, "MIC");
        let mut bytes = b"OK PCM S16_LE 16000 1\n".to_vec();
        bytes.extend_from_slice(&[0x01, 0x80, 0x02]);
        socket.write_all(&bytes).unwrap();
        socket.write_all(&[0x7f, 0xfe, 0xff, 0x00, 0x01]).unwrap();
    });
    let mut stream = client(address).open_microphone().unwrap();
    assert_eq!(stream.format().sample_rate, 16000);
    assert_eq!(stream.format().channels, 1);
    assert_eq!(
        stream.format().sample_format,
        e1_desktop_core::PcmSampleFormat::S16Le
    );
    let mut first = [0; 3];
    stream.read_exact(&mut first).unwrap();
    let mut last = [0; 5];
    stream.read_exact(&mut last).unwrap();
    assert_eq!(first, [0x01, 0x80, 0x02]);
    assert_eq!(last, [0x7f, 0xfe, 0xff, 0x00, 0x01]);
    assert_eq!(
        stream.read(&mut [0; 2]).unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    server.join().unwrap();
}

#[test]
fn microphone_rejects_unsupported_ack_and_remote_capture_failure() {
    for header in [
        "PCM S16_LE 48000 1",
        "PCM S16_LE 16000 2",
        "PCM S16_BE 16000 1",
        "PCM S16_LE 16000 1 extra",
    ] {
        let (address, server) = server(move |socket| {
            authenticate(socket, "MIC");
            writeln!(socket, "OK {header}").unwrap();
        });
        assert!(matches!(
            client(address).open_microphone(),
            Err(Error::Protocol(_))
        ));
        server.join().unwrap();
    }
    let (address, server) = server(|socket| {
        authenticate(socket, "MIC");
        socket
            .write_all(b"ERR microphone is already running\n")
            .unwrap();
    });
    assert!(
        matches!(client(address).open_microphone(), Err(Error::Remote(message)) if message=="microphone is already running")
    );
    server.join().unwrap();
}

#[test]
fn microphone_drop_closes_data_connection_without_stop_or_reconnect() {
    let (address, server) = server(|socket| {
        authenticate(socket, "MIC");
        socket.write_all(b"OK PCM S16_LE 16000 1\n").unwrap();
        assert_eq!(socket.read(&mut [0; 32]).unwrap(), 0);
    });
    let stream = client(address).open_microphone().unwrap();
    drop(stream);
    server.join().unwrap();
}

#[test]
fn microphone_close_is_local_idempotent_and_does_not_network_block() {
    let (address, server) = server(|socket| {
        authenticate(socket, "MIC");
        socket.write_all(b"OK PCM S16_LE 16000 1\n").unwrap();
        assert_eq!(socket.read(&mut [0; 32]).unwrap(), 0);
    });
    let mut stream = client(address).open_microphone().unwrap();
    stream.close().unwrap();
    stream.close().unwrap();
    assert_eq!(stream.read(&mut [0; 2]).unwrap(), 0);
    server.join().unwrap();
}

#[test]
fn microphone_wrong_server_proof_never_sends_mic_or_legacy_auth() {
    let (address, server) = server(|socket| {
        assert!(line(socket).starts_with("HELLO2 "));
        writeln!(socket, "CHALLENGE2 {} {}", "22".repeat(32), "00".repeat(32)).unwrap();
        assert_eq!(socket.read(&mut [0; 128]).unwrap(), 0);
    });
    assert!(matches!(
        client(address).open_microphone(),
        Err(Error::Authentication)
    ));
    server.join().unwrap();
}

#[test]
fn stop_microphone_validates_ack_and_never_replays_after_lost_ack() {
    for ack in [Some("microphone stopped"), Some("service stopping"), None] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (finished, done) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            authenticate(&mut socket, "MIC_STOP");
            if let Some(ack) = ack {
                writeln!(socket, "OK {ack}").unwrap();
            }
            drop(socket);
            done.recv_timeout(Duration::from_secs(2)).unwrap();
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        });
        let result = client(address).stop_microphone();
        match ack {
            Some("microphone stopped") => result.unwrap(),
            Some(_) => assert!(matches!(result, Err(Error::Protocol(_)))),
            None => assert!(matches!(result, Err(Error::Io(_)))),
        }
        finished.send(()).unwrap();
        server.join().unwrap();
    }
}

#[test]
fn interrupted_microphone_is_not_automatically_reopened() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (finished, done) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        authenticate(&mut socket, "MIC");
        socket
            .write_all(b"OK PCM S16_LE 16000 1\n\x01\x02")
            .unwrap();
        drop(socket);
        done.recv_timeout(Duration::from_secs(2)).unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    });
    let mut stream = client(address).open_microphone().unwrap();
    let mut first = [0; 2];
    stream.read_exact(&mut first).unwrap();
    assert_eq!(first, [1, 2]);
    assert_eq!(
        stream.read(&mut [0; 2]).unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    finished.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn microphone_control_shutdown_wakes_a_concurrent_blocked_read() {
    let (address, server) = server(|socket| {
        authenticate(socket, "MIC");
        socket.write_all(b"OK PCM S16_LE 16000 1\n").unwrap();
        assert_eq!(socket.read(&mut [0]).unwrap(), 0);
    });
    let mut stream = Client::new(address, TOKEN, Duration::from_secs(5))
        .unwrap()
        .open_microphone()
        .unwrap();
    let control = stream.control().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        entered_tx.send(()).unwrap();
        tx.send(stream.read(&mut [0; 8])).unwrap();
    });
    entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(matches!(
        rx.recv_timeout(Duration::from_millis(30)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    let before = std::time::Instant::now();
    control.close().unwrap();
    let result = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(result.is_err());
    assert!(before.elapsed() < Duration::from_secs(1));
    control.close().unwrap();
    reader.join().unwrap();
    server.join().unwrap();
}

#[test]
fn microphone_open_ownership_distinguishes_rejection_and_uncertain_ack() {
    for (ack, claimed) in [
        (Some("ERR microphone is already running\n"), false),
        (Some("OK PCM FLOAT 48000 2\n"), true),
        (None, true),
    ] {
        let (address, server) = server(move |socket| {
            authenticate(socket, "MIC");
            if let Some(ack) = ack {
                socket.write_all(ack.as_bytes()).unwrap();
            }
        });
        let failure = client(address).open_microphone_claimed().unwrap_err();
        assert_eq!(failure.may_have_started, claimed);
        server.join().unwrap();
    }
    let (address, server) = server(|socket| {
        assert!(line(socket).starts_with("HELLO2 "));
        writeln!(socket, "CHALLENGE2 {} {}", "22".repeat(32), "00".repeat(32)).unwrap();
        assert_eq!(socket.read(&mut [0]).unwrap(), 0);
    });
    let failure = client(address).open_microphone_claimed().unwrap_err();
    assert!(!failure.may_have_started);
    assert!(matches!(failure.error, Error::Authentication));
    server.join().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    assert!(
        !client(address)
            .open_microphone_claimed()
            .unwrap_err()
            .may_have_started
    );
}

#[test]
fn file_preparation_timeout_allows_slow_headers_then_restores_body_timeout() {
    let hash = "ab".repeat(32);
    let stat = RecordingStat {
        size: 9,
        sha256: hash.clone(),
    };
    let (address, worker) = server(move |socket| {
        authenticate(socket, "STAT 56");
        thread::sleep(Duration::from_millis(350));
        writeln!(socket, "OK 9 {hash}").unwrap();
    });
    let prepared = Client::new(
        "127.0.0.1:1".parse().unwrap(),
        TOKEN,
        Duration::from_millis(120),
    )
    .unwrap()
    .with_file_preparation_timeout(Duration::from_secs(1))
    .unwrap()
    .clone()
    .with_address(address);
    assert_eq!(prepared.stat(56).unwrap(), stat);
    worker.join().unwrap();

    let expected = stat.clone();
    let (address, worker) = server(move |socket| {
        authenticate(socket, &format!("GET_RANGE 56 4 {}", expected.sha256));
        thread::sleep(Duration::from_millis(350));
        writeln!(socket, "OK 9 {} 4", expected.sha256).unwrap();
        socket.flush().unwrap();
        // A long checksum wait must not also become the body-stall timeout.
        thread::sleep(Duration::from_millis(350));
    });
    let mut range = prepared
        .with_address(address)
        .open_range(56, &stat, 4)
        .unwrap();
    assert!(
        matches!(range.read(&mut [0; 5]), Err(error) if matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock))
    );
    worker.join().unwrap();
}

#[test]
fn file_preparation_timeout_does_not_extend_auth_or_microphone_controls() {
    for command in ["PING", "MIC", "MIC_STOP"] {
        let (address, worker) = server(move |socket| {
            authenticate(socket, command);
            thread::sleep(Duration::from_millis(350));
        });
        let prepared = Client::new(address, TOKEN, Duration::from_millis(120))
            .unwrap()
            .with_file_preparation_timeout(Duration::from_secs(1))
            .unwrap();
        let error = match command {
            "PING" => prepared.ping().unwrap_err(),
            "MIC" => prepared.open_microphone().unwrap_err(),
            "MIC_STOP" => prepared.stop_microphone().unwrap_err(),
            _ => unreachable!(),
        };
        assert!(
            matches!(error, Error::Io(error) if matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock))
        );
        worker.join().unwrap();
    }
    let (address, worker) = server(|socket| {
        assert!(line(socket).starts_with("HELLO2 "));
        thread::sleep(Duration::from_millis(350));
    });
    let prepared = Client::new(address, TOKEN, Duration::from_millis(120))
        .unwrap()
        .with_file_preparation_timeout(Duration::from_secs(1))
        .unwrap();
    assert!(
        matches!(prepared.stat(56), Err(Error::Io(error)) if matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock))
    );
    worker.join().unwrap();
}

#[test]
fn file_preparation_timeout_is_explicit_positive_and_bounded() {
    let client = client("127.0.0.1:1".parse().unwrap());
    assert!(matches!(
        client.with_file_preparation_timeout(Duration::ZERO),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        client.with_file_preparation_timeout(Duration::from_secs(61)),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn remote_keys_authenticate_poll_and_close_without_replay() {
    let (address, worker) = server(|socket| {
        authenticate(socket, "KEYS");
        socket.write_all(b"OK KEYS/1\n").unwrap();
        for response in ["IDLE\n", "KEY 4 1\n", "KEY 4 0\n"] {
            assert_eq!(line(socket), "NEXT");
            socket.write_all(response.as_bytes()).unwrap();
        }
        let mut byte = [0];
        assert_eq!(socket.read(&mut byte).unwrap(), 0);
    });
    let mut keys = client(address).open_keys().unwrap();
    assert_eq!(keys.next_event().unwrap(), None);
    assert_eq!(keys.next_event().unwrap(), Some((4, 1)));
    assert_eq!(keys.next_event().unwrap(), Some((4, 0)));
    drop(keys);
    worker.join().unwrap();
}

#[test]
fn remote_keys_reject_unknown_codes_and_old_service() {
    for response in ["KEY 116 1\n", "KEY 4 9\n", "KEY 4 1 extra\n"] {
        let (address, worker) = server(move |socket| {
            authenticate(socket, "KEYS");
            socket.write_all(b"OK KEYS/1\n").unwrap();
            assert_eq!(line(socket), "NEXT");
            socket.write_all(response.as_bytes()).unwrap();
        });
        assert!(client(address).open_keys().unwrap().next_event().is_err());
        worker.join().unwrap();
    }
    let (address, worker) = server(|socket| {
        authenticate(socket, "KEYS");
        socket.write_all(b"ERR unsupported command\n").unwrap();
    });
    assert!(matches!(client(address).open_keys(), Err(Error::Remote(_))));
    worker.join().unwrap();
}

#[test]
fn remote_key_idle_response_can_outlive_probe_timeout_and_cancel_promptly() {
    let (address, worker) = server(|socket| {
        authenticate(socket, "KEYS");
        socket.write_all(b"OK KEYS/1\n").unwrap();
        assert_eq!(line(socket), "NEXT");
        thread::sleep(Duration::from_millis(600));
        socket.write_all(b"IDLE\n").unwrap();
        assert_eq!(line(socket), "NEXT");
        let mut byte = [0];
        assert_eq!(socket.read(&mut byte).unwrap(), 0);
    });
    let mut keys = client(address).open_keys().unwrap();
    assert_eq!(keys.next_event().unwrap(), None);
    let control = keys.control().unwrap();
    let reader = thread::spawn(move || keys.next_event());
    thread::sleep(Duration::from_millis(100));
    let stop = std::time::Instant::now();
    control.close().unwrap();
    assert!(reader.join().unwrap().is_err());
    assert!(stop.elapsed() < Duration::from_secs(1));
    worker.join().unwrap();
}
