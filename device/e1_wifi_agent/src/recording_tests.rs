use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

const CONTENT: &[u8] = b"abcdefghij";
const HASH: &str = "72399361da6a7754fec986dca5b7cbaf1c810a28ded4abaf56b2106d06cb78b0";
fn source() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("e1-range-{}-{stamp}", std::process::id()));
    fs::write(&path, CONTENT).unwrap();
    path
}
fn transfer(path: &Path, range: Option<(u64, &str)>) -> Vec<u8> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let path = path.to_owned();
    let range = range.map(|(n, h)| (n, h.to_owned()));
    let worker = thread::spawn(move || {
        let (mut server, _) = listener.accept().unwrap();
        if let Err(error) = send_recording_source(
            &mut server,
            &path,
            range.as_ref().map(|(n, h)| (*n, h.as_str())),
        ) {
            writeln!(server, "ERR {}", safe_wire_error(&error)).unwrap();
        }
    });
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).unwrap();
    worker.join().unwrap();
    bytes
}
#[test]
fn resumed_range_sends_only_bytes_from_offset() {
    let path = source();
    let wire = transfer(&path, Some((4, HASH)));
    assert_eq!(
        wire,
        [format!("OK 10 {HASH} 4\n").as_bytes(), b"efghij"].concat()
    );
    fs::remove_file(path).unwrap();
}
#[test]
fn changed_source_version_is_rejected_before_body() {
    let path = source();
    fs::write(&path, b"0123456789").unwrap();
    assert_eq!(
        transfer(&path, Some((4, HASH))),
        b"ERR recording version changed\n"
    );
    fs::remove_file(path).unwrap();
}
#[test]
fn invalid_offset_rejected_and_eof_offset_is_empty_success() {
    let path = source();
    assert_eq!(
        transfer(&path, Some((11, HASH))),
        b"ERR invalid recording range\n"
    );
    assert_eq!(
        transfer(&path, Some((10, HASH))),
        format!("OK 10 {HASH} 10\n").as_bytes()
    );
    fs::remove_file(path).unwrap();
}
#[test]
fn old_get_header_and_full_body_stay_compatible() {
    let path = source();
    assert_eq!(
        transfer(&path, None),
        [format!("OK 10 {HASH}\n").as_bytes(), CONTENT].concat()
    );
    fs::remove_file(path).unwrap();
}
#[test]
fn stat_snapshot_reports_full_content_size_and_digest() {
    let path = source();
    assert_eq!(recording_snapshot(&path).unwrap(), (10, HASH.to_owned()));
    fs::remove_file(path).unwrap();
}
#[test]
fn malformed_range_fields_reject_negative_bad_hash_and_extras() {
    assert!(parse_range_args(["1", "-1", HASH].into_iter()).is_none());
    assert!(parse_range_args(["1", "0", "invalid"].into_iter()).is_none());
    assert!(parse_range_args(["1", "0", HASH, "extra"].into_iter()).is_none());
    assert!(parse_range_args(["1", "0", HASH].into_iter()).is_some());
}

#[test]
fn authenticated_wire_rejects_extra_stat_and_range_parameters_before_lookup() {
    for command in [
        "STAT 1 extra".to_owned(),
        format!("GET_RANGE 1 0 {HASH} extra"),
        format!("GET_RANGE 1 -1 {HASH}"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let worker = thread::spawn(move || {
            let (server, _) = listener.accept().unwrap();
            let config = Config {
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
            };
            let state = State::new();
            handle_client(server, &config, "test-token", &state, None);
        });
        writeln!(client, "AUTH test-token\n{command}").unwrap();
        let mut wire = String::new();
        client.read_to_string(&mut wire).unwrap();
        worker.join().unwrap();
        assert_eq!(
            wire,
            if command.starts_with("STAT") {
                "ERR invalid recording id\n"
            } else {
                "ERR invalid recording range\n"
            }
        );
    }
}
