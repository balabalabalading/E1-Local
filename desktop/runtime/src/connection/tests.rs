use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;

#[test]
fn clock_request_is_pair_scoped_bounded_and_requires_a_live_undo_receipt() {
    let mut action = ClockRequest {
        setup_id: "paired".into(),
        undo: None,
    };
    let now = 1_780_000_000;
    assert_eq!(
        action.target("paired", Some(now - 12), None, now),
        Ok((now - 12, now))
    );
    assert!(action.target("another", Some(now - 12), None, now).is_err());
    assert!(action.target("paired", None, None, now).is_err());
    assert!(action.target("paired", Some(now + 4), None, now).is_err());
    assert!(action
        .target("paired", Some(now - 86401), None, now)
        .is_err());
    action.undo = Some(now - 40);
    assert!(action.target("paired", Some(now), None, now).is_err());
    assert!(action
        .target("paired", Some(now), Some(now - 41), now)
        .is_err());
    assert_eq!(
        action.target("paired", Some(now), Some(now - 40), now),
        Ok((now, now - 40))
    );
}

#[test]
fn clock_range_warning_reports_direction_only_for_the_consented_pair() {
    let request = ClockRequest {
        setup_id: "paired".into(),
        undo: None,
    };
    let now = 1_780_000_000;
    let mut snapshot = failed("offline");
    let passive = serde_json::to_value(&snapshot).unwrap();
    assert!(passive.get("clockMessage").is_none() && passive.get("clockOutOfRange").is_none());
    let mut note = |setup: &str, remote| {
        snapshot.clock = Some(request.target(setup, remote, None, now).unwrap_err());
        serde_json::to_value(&snapshot).unwrap()
    };
    for (remote, direction) in [(now + 86401, "快"), (now - 86401, "慢")] {
        let result = note("paired", Some(remote));
        assert_eq!(result["clockOutOfRange"], true);
        let message = result["clockMessage"].as_str().unwrap();
        assert!(message.contains(direction) && message.contains("24 小时"));
        assert_ne!(note("another", Some(remote))["clockOutOfRange"], true);
    }
    for value in [None, Some(now), Some(now + 4)] {
        assert_ne!(note("paired", value)["clockOutOfRange"], true);
    }
    for remote in [now + 86400, now - 86400] {
        assert_eq!(
            request.target("paired", Some(remote), None, now),
            Ok((remote, now))
        );
    }
}

#[test]
fn missing_and_invalid_pairing_have_recovery_states_without_secrets() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.json");
    assert_eq!(pairing_status(&path).state, "missing");
    std::fs::write(&path, br#"{"token":"PRIVATESECRET"}"#).unwrap();
    let status = pairing_status(&path);
    assert_eq!(status.state, "invalid");
    assert!(!serde_json::to_string(&status)
        .unwrap()
        .contains("PRIVATESECRET"));
}

#[test]
fn pairing_requires_private_ipv4_expected_port_and_v2() {
    for (host, port, version) in [
        ("8.8.8.8", 47437, 2),
        ("127.0.0.1", 47437, 2),
        ("10.33.7.19", 80, 2),
        ("10.33.7.19", 47437, 1),
    ] {
        let json = format!(
            r#"{{"host":"{host}","port":{port},"protocolVersion":{version},"token":"{}"}}"#,
            "11".repeat(32)
        );
        assert!(parse_pairing(json.as_bytes()).is_err());
    }
    let json = format!(
        r#"{{"host":"10.33.7.19","port":47437,"protocolVersion":2,"token":"{}"}}"#,
        "11".repeat(32)
    );
    assert!(parse_pairing(json.as_bytes()).is_ok());
}

// Same actual TCP/HMAC fixture protocol used by desktop/core/tests/tcp_client.rs.
fn line(stream: &mut impl Read) -> String {
    let mut bytes = Vec::new();
    let mut byte = [0];
    loop {
        stream.read_exact(&mut byte).unwrap();
        if byte[0] == b'\n' {
            break;
        }
        bytes.push(byte[0]);
    }
    String::from_utf8(bytes).unwrap()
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

pub(crate) fn authenticated_command(stream: &mut (impl Read + Write)) -> String {
    authenticate_fixture(stream, || {});
    line(stream)
}

pub(crate) fn authenticate_fixture(
    stream: &mut (impl Read + Write),
    before_challenge: impl FnOnce(),
) {
    let hello = line(stream);
    let nonce = hello.strip_prefix("HELLO2 ").unwrap();
    let server = "22".repeat(32);
    before_challenge();
    writeln!(
        stream,
        "CHALLENGE2 {server} {}",
        proof("server", nonce, &server)
    )
    .unwrap();
    assert_eq!(
        line(stream),
        format!("AUTH2 {}", proof("client", nonce, &server))
    );
}

fn authenticate(stream: &mut TcpStream, command: &str) {
    assert_eq!(authenticated_command(stream), command);
}

#[test]
fn actual_authenticated_ping_and_list_return_typed_recordings_without_pairing_secret() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        for command in ["PING", "LIST"] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            authenticate(&mut stream, command);
            if command == "PING" {
                writeln!(stream, "OK E1-WIFI/0.1.0").unwrap();
            } else {
                let body = r#"{"count":1,"completed":1,"local":1,"items":[{"id":56,"filename":"采访.mp3","created":"2026-10-26","durationSeconds":11,"completed":true,"local":true,"selectable":true,"sizeBytes":228000,"sourcePath":"/sdcard/record/a.mp3"}]}"#;
                writeln!(stream, "OK {}", body.len()).unwrap();
                stream.write_all(body.as_bytes()).unwrap();
            }
        }
    });
    let token = "11".repeat(32);
    let client = Client::new(address, &token, Duration::from_secs(2)).unwrap();
    let snapshot = query_device(&client);
    assert_eq!(snapshot.state, "connected");
    assert_eq!(snapshot.recordings.as_ref().unwrap().items[0].id, 56);
    assert_eq!(
        snapshot.recordings.as_ref().unwrap().items[0].filename,
        "采访.mp3"
    );
    let json = serde_json::to_string(&snapshot).unwrap();
    assert!(!json.contains(&token));
    assert!(!json.contains("sourcePath"));
    assert!(!json.contains("token"));
    worker.join().unwrap();
}

#[test]
fn connection_errors_clear_recordings_and_hide_device_supplied_details() {
    let token = "11".repeat(32);
    for error in [
        Error::Authentication,
        Error::Remote(token.clone()),
        Error::Io(std::io::Error::from(ErrorKind::ConnectionRefused)),
    ] {
        let snapshot = core_failure(error);
        assert_eq!(snapshot.state, "failed");
        assert!(snapshot.recordings.is_none());
        assert!(!serde_json::to_string(&snapshot).unwrap().contains(&token));
    }
}

#[test]
fn ready_pairing_summary_exposes_no_credential_or_endpoint() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.json");
    let token = "11".repeat(32);
    std::fs::write(
        &path,
        format!(r#"{{"host":"10.33.7.19","port":47437,"protocolVersion":2,"token":"{token}"}}"#),
    )
    .unwrap();
    let status = pairing_status(&path);
    assert_eq!(status.state, "ready");
    let json = serde_json::to_string(&status).unwrap();
    assert!(!json.contains(&token));
    assert!(!json.contains("10.33.7.19"));
}

#[test]
fn import_requires_the_saved_device_fingerprint_without_returning_the_token() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.json");
    let token = "11".repeat(32);
    let mut config =
        serde_json::json!({"host":"10.33.7.19","port":47437,"protocolVersion":2,"token":token});
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let message = import_context(&path).err().unwrap();
    assert!(!message.contains(&token));
    config["fingerprint"] = serde_json::Value::String("ab".repeat(32));
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let context = import_context(&path).unwrap();
    assert_eq!(context.fingerprint, "ab".repeat(32));
    assert_eq!(context.resolver.cached().to_string(), "10.33.7.19:47437");
}

pub(crate) fn tls_config(material: &e1_pairing::PairingMaterial) -> serde_json::Value {
    serde_json::json!({"host":"10.33.7.19","port":47437,"protocolVersion":3,"token":"11".repeat(32),"fingerprint":"ab".repeat(32),"tlsCaDer":e1_pairing::encode_ca(&material.ca_der),"tlsServerName":material.server_name})
}

pub(super) fn tls_pairing(address: SocketAddr, material: &e1_pairing::PairingMaterial) -> Pairing {
    let mut pairing = parse_pairing(&serde_json::to_vec(&tls_config(material)).unwrap())
        .ok()
        .unwrap();
    // Schema stays private-LAN/fixed-port. Only the fixture transport address is
    // replaced for localhost tests; no user config can bypass that validation.
    pairing.address = address;
    pairing
}

#[test]
fn tls_pairing_schema_is_complete_unmixed_and_safe_for_status_and_import() {
    let material = e1_pairing::issue(&"ab".repeat(32), std::time::SystemTime::now()).unwrap();
    let config = tls_config(&material);
    assert!(parse_pairing(&serde_json::to_vec(&config).unwrap()).is_ok());
    for field in ["fingerprint", "tlsCaDer", "tlsServerName"] {
        let mut missing = config.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(parse_pairing(&serde_json::to_vec(&missing).unwrap()).is_err());
        let mut null = config.clone();
        null[field] = serde_json::Value::Null;
        assert!(parse_pairing(&serde_json::to_vec(&null).unwrap()).is_err());
    }
    for (field, bad) in [
        ("fingerprint", "AB".repeat(32)),
        (
            "tlsCaDer",
            format!("{}\n", config["tlsCaDer"].as_str().unwrap()),
        ),
        ("tlsCaDer", e1_pairing::encode_ca(&vec![0; 16385])),
        ("tlsServerName", format!("{}.", material.server_name)),
    ] {
        let mut bad_config = config.clone();
        bad_config[field] = serde_json::Value::String(bad);
        assert!(parse_pairing(&serde_json::to_vec(&bad_config).unwrap()).is_err());
    }
    {
        for field in ["tlsCaDer", "tlsServerName"] {
            for value in [serde_json::Value::Null, serde_json::json!("anything")] {
                let mut config = serde_json::json!({"host":"10.33.7.19","port":47437,"protocolVersion":2,"token":"11".repeat(32)});
                config[field] = value;
                assert!(parse_pairing(&serde_json::to_vec(&config).unwrap()).is_err());
            }
        }
    }
    {
        let material = e1_pairing::issue(&"ab".repeat(32), std::time::SystemTime::now()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.json");
        let config = tls_config(&material);
        std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        let status = pairing_status(&path);
        assert_eq!(status.state, "ready");
        assert!(status.message.contains("加密"));
        let public = serde_json::to_string(&status).unwrap();
        assert!(!public.contains(&"11".repeat(32)));
        assert!(!public.contains(config["tlsCaDer"].as_str().unwrap()));
        assert_eq!(import_context(&path).unwrap().fingerprint, "ab".repeat(32));
    }
}

#[test]
fn import_initial_and_reconnect_allow_checksum_preparation_after_fast_identity_probe() {
    let _serial = resolution::tests::serial();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        for command in ["PING", "STAT 56", "PING", "STAT 56"] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            authenticate(&mut stream, command);
            if command == "PING" {
                writeln!(stream, "OK E1-WIFI/0.1.0").unwrap();
            } else {
                thread::sleep(Duration::from_millis(350));
                writeln!(stream, "OK 9 {}", "ab".repeat(32)).unwrap();
            }
        }
    });
    let context = ImportContext {
        fingerprint: "ab".repeat(32),
        resolver: resolution::EndpointResolver::new(
            Pairing {
                address,
                token: "11".repeat(32),
                fingerprint: Some("ab".repeat(32)),
                tls: None,
            },
            Duration::from_millis(120),
        ),
    };
    let initial = context.initial(&|| false).unwrap();
    assert_eq!(initial.stat(56).unwrap().size, 9);
    let recovered = context.reconnect(&initial, &|| false).unwrap();
    assert_eq!(recovered.stat(56).unwrap().size, 9);
    worker.join().unwrap();
}

#[test]
fn onboarding_identity_changes_with_pairing_not_network_address() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.json");
    let write = |host: &str, token: &str| {
        std::fs::write(
            &path,
            format!(r#"{{"host":"{host}","port":47437,"protocolVersion":2,"token":"{token}"}}"#),
        )
        .unwrap();
        pairing_status(&path)
    };
    let first = write("192.168.1.2", &"11".repeat(32));
    let moved = write("192.168.1.3", &"11".repeat(32));
    let replaced = write("192.168.1.3", &"22".repeat(32));
    assert_eq!(first.setup_id, moved.setup_id);
    assert_ne!(first.setup_id, replaced.setup_id);
    assert!(!serde_json::to_string(&first)
        .unwrap()
        .contains(&"11".repeat(32)));
}

#[test]
fn explicit_bluetooth_hint_is_only_valid_with_a_persistent_tls_pairing() {
    let material = e1_pairing::issue(&"ab".repeat(32), std::time::SystemTime::now()).unwrap();
    let mut config = tls_config(&material);
    config["host"] = "bluetooth".into();
    config["lifecycle"] = "persistent".into();
    let read = |value: &serde_json::Value| parse_pairing(&serde_json::to_vec(value).unwrap());
    assert!(read(&config).is_ok_and(|p| p.address.ip().is_unspecified() && p.tls.is_some()));
    for bad in [
        serde_json::Value::Null,
        "0.0.0.0".into(),
        "localhost".into(),
        "Bluetooth".into(),
    ] {
        let mut invalid = config.clone();
        invalid["host"] = bad;
        assert!(read(&invalid).is_err());
    }
    config["lifecycle"] = "temporary".into();
    assert!(read(&config).is_err());
    config["lifecycle"] = "persistent".into();
    config["protocolVersion"] = 2.into();
    config.as_object_mut().unwrap().remove("tlsCaDer");
    config.as_object_mut().unwrap().remove("tlsServerName");
    assert!(read(&config).is_err());
}
