use e1_pairing::{Error, PairingMaterial, encode_ca, issue, validate_peer};
use e1_tls::{ClientTrust, ServerIdentity};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const FP: &str = "abababababababababababababababababababababababababababababababab";
fn identity(material: &PairingMaterial) -> ServerIdentity {
    ServerIdentity::new(
        vec![material.leaf_der.clone()],
        material.server_pkcs8().to_vec(),
    )
    .unwrap()
}
#[test]
fn issued_distinct_leaf_and_ca_interoperate_with_e1_tls() {
    let material = issue(FP, SystemTime::now()).unwrap();
    assert_eq!(
        material.server_name,
        "e1-abababababababababababababababab.local"
    );
    assert!(
        ServerIdentity::new(
            vec![material.ca_der.clone()],
            material.server_pkcs8().to_vec()
        )
        .is_err()
    );
    let server = identity(&material);
    let trust = ClientTrust::new(&material.ca_der, &material.server_name).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let peer = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut tls = server.accept(socket, Duration::from_secs(2)).unwrap();
        let mut bytes = [0; 4];
        tls.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"pair");
        tls.write_all(b"ok").unwrap();
        tls.flush().unwrap();
    });
    let mut tls = trust.connect(address, Duration::from_secs(2)).unwrap();
    tls.write_all(b"pair").unwrap();
    tls.flush().unwrap();
    let mut bytes = [0; 2];
    tls.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"ok");
    peer.join().unwrap();
}
#[test]
fn every_explicit_issue_is_a_new_pairing_but_name_is_stable() {
    let now = SystemTime::now();
    let first = issue(FP, now).unwrap();
    let second = issue(FP, now).unwrap();
    assert_eq!(first.server_name, second.server_name);
    assert_ne!(first.ca_der, second.ca_der);
    assert_ne!(first.leaf_der, second.leaf_der);
    assert!(first.server_pkcs8() != second.server_pkcs8());
    for wrong_name in [false, true] {
        let server = identity(&first);
        let trust = ClientTrust::new(
            if wrong_name {
                &first.ca_der
            } else {
                &second.ca_der
            },
            if wrong_name {
                "e1-cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd.local"
            } else {
                &first.server_name
            },
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let peer = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            assert!(server.accept(socket, Duration::from_secs(1)).is_err());
        });
        assert!(
            trust
                .connect(address, Duration::from_secs(1))
                .err()
                .unwrap()
                .is_identity_failure()
        );
        peer.join().unwrap();
    }
}
#[test]
fn invalid_fingerprint_and_unsound_clock_are_rejected() {
    for fp in [
        "",
        "abc",
        "ABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABAB",
        "abababababababababababababababababababababababababababababababa!",
        "abababababababababababababababababababababababababababababababab\n",
    ] {
        assert!(matches!(
            issue(fp, SystemTime::now()),
            Err(Error::InvalidFingerprint)
        ));
    }
    for now in [
        UNIX_EPOCH,
        UNIX_EPOCH + Duration::from_secs(1_577_836_799),
        UNIX_EPOCH + Duration::from_secs(4_102_444_801),
    ] {
        assert!(matches!(issue(FP, now), Err(Error::ClockOutOfRange)));
    }
    assert!(issue(FP, UNIX_EPOCH + Duration::from_secs(1_577_836_800)).is_ok());
    assert!(issue(FP, UNIX_EPOCH + Duration::from_secs(4_102_444_800)).is_ok());
}
#[derive(Debug)]
struct At(u64);
impl rustls::time_provider::TimeProvider for At {
    fn current_time(&self) -> Option<rustls::pki_types::UnixTime> {
        Some(rustls::pki_types::UnixTime::since_unix_epoch(
            Duration::from_secs(self.0),
        ))
    }
}
fn trusted_handshake_at(material: &PairingMaterial, now: u64) -> bool {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(
            material.ca_der.clone(),
        ))
        .unwrap();
    // Standard verifier with only a test clock; no custom certificate verifier.
    let config = rustls::ClientConfig::builder_with_details(
        Arc::new(rustls::crypto::ring::default_provider()),
        Arc::new(At(now)),
    )
    .with_protocol_versions(&[&rustls::version::TLS13])
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let server = identity(material);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let peer = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let _ = server.accept(socket, Duration::from_secs(1));
    });
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let name = rustls::pki_types::ServerName::try_from(material.server_name.clone()).unwrap();
    let mut connection = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
    let mut accepted = true;
    while connection.is_handshaking() {
        if connection.complete_io(&mut socket).is_err() {
            accepted = false;
            break;
        }
    }
    drop(socket);
    peer.join().unwrap();
    accepted
}
#[test]
fn generated_validity_boundaries_are_checked_by_standard_webpki() {
    let now = 1_767_225_600;
    let material = issue(FP, UNIX_EPOCH + Duration::from_secs(now)).unwrap();
    assert_eq!(material.not_before_unix, now - 300);
    assert_eq!(material.not_after_unix, now + 3650 * 86400);
    assert!(!trusted_handshake_at(
        &material,
        material.not_before_unix - 1
    ));
    assert!(trusted_handshake_at(&material, material.not_before_unix));
    assert!(trusted_handshake_at(&material, material.not_after_unix));
    assert!(!trusted_handshake_at(
        &material,
        material.not_after_unix + 1
    ));
}
#[test]
fn public_peer_schema_requires_canonical_encoding_and_exact_derived_name() {
    let material = issue(FP, SystemTime::now()).unwrap();
    let encoded = encode_ca(&material.ca_der);
    assert_eq!(
        validate_peer(FP, &encoded, &material.server_name).unwrap(),
        material.ca_der
    );
    for bad in ["!!!!", "AQ", "AQ==\n", "AR==", "YWJj"] {
        assert!(validate_peer(FP, bad, &material.server_name).is_err());
    }
    assert!(validate_peer(FP, &(encoded.clone() + "\n"), &material.server_name).is_err());
    assert!(matches!(
        validate_peer(FP, &encode_ca(&vec![0; 16385]), &material.server_name),
        Err(Error::InvalidPeer(_))
    ));
    assert!(validate_peer("bad", &encoded, &material.server_name).is_err());
    assert!(validate_peer(FP, &encoded, &material.server_name.to_uppercase()).is_err());
    assert!(validate_peer(FP, &encoded, &(material.server_name.clone() + ".")).is_err());
    assert!(validate_peer(FP, &encoded, "e1-cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd.local").is_err());
}
