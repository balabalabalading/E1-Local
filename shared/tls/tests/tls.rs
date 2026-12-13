use e1_tls::{ClientTrust, Error, ServerIdentity};
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
    date_time_ymd,
};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const NAME: &str = "paired-e1.test";
struct Fixture {
    ca: Vec<u8>,
    chain: Vec<Vec<u8>>,
    key: Vec<u8>,
}
impl Fixture {
    fn new(expired: bool) -> Self {
        let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca_key = KeyPair::generate().unwrap();
        let ca = ca.self_signed(&ca_key).unwrap();
        let mut leaf = CertificateParams::new(vec![NAME.into()]).unwrap();
        leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        if expired {
            leaf.not_before = date_time_ymd(2000, 1, 1);
            leaf.not_after = date_time_ymd(2001, 1, 1);
        }
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = leaf.signed_by(&leaf_key, &ca, &ca_key).unwrap();
        Self {
            ca: ca.der().to_vec(),
            chain: vec![leaf.der().to_vec()],
            key: leaf_key.serialize_der(),
        }
    }
    fn identity(&self) -> ServerIdentity {
        ServerIdentity::new(self.chain.clone(), self.key.clone()).unwrap()
    }
    fn trust(&self) -> ClientTrust {
        ClientTrust::new(&self.ca, NAME).unwrap()
    }
}
fn bind_listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    (listener, address)
}
#[test]
fn trusted_dns_tls13_exchanges_complete_bytes_in_both_directions() {
    let fixture = Fixture::new(false);
    let identity = fixture.identity();
    let trust = fixture.trust();
    let request: Vec<_> = (0..65539).map(|i| (i % 251) as u8).collect();
    let response: Vec<_> = request.iter().rev().copied().collect();
    let (listener, address) = bind_listener();
    let server_request = request.clone();
    let server_response = response.clone();
    let server = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut stream = identity.accept(socket, Duration::from_secs(2)).unwrap();
        let mut bytes = vec![0; server_request.len()];
        stream.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, server_request);
        stream.write_all(&server_response).unwrap();
        stream.flush().unwrap();
    });
    let mut stream = trust.connect(address, Duration::from_secs(2)).unwrap();
    stream.write_all(&request).unwrap();
    stream.flush().unwrap();
    let mut bytes = vec![0; response.len()];
    stream.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, response);
    server.join().unwrap();
}
#[test]
fn wrong_ca_wrong_dns_and_expired_leaf_are_rejected() {
    for condition in 0..3 {
        let fixture = Fixture::new(condition == 2);
        let identity = fixture.identity();
        let wrong = Fixture::new(false);
        let trust = ClientTrust::new(
            if condition == 0 {
                &wrong.ca
            } else {
                &fixture.ca
            },
            if condition == 1 {
                "another-e1.test"
            } else {
                NAME
            },
        )
        .unwrap();
        let (listener, address) = bind_listener();
        let server = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            assert!(identity.accept(socket, Duration::from_secs(1)).is_err());
        });
        let error = trust
            .connect(address, Duration::from_secs(1))
            .err()
            .unwrap();
        assert!(error.is_identity_failure());
        server.join().unwrap();
    }
}
#[test]
fn plaintext_is_rejected_by_client_and_server_without_fallback() {
    let fixture = Fixture::new(false);
    let trust = fixture.trust();
    let (listener, address) = bind_listener();
    let peer = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.write_all(b"OK E1-WIFI/0.1.0\n").unwrap();
        thread::sleep(Duration::from_millis(50));
    });
    assert!(trust.connect(address, Duration::from_secs(1)).is_err());
    peer.join().unwrap();
    let identity = fixture.identity();
    let (listener, address) = bind_listener();
    let server = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        assert!(identity.accept(socket, Duration::from_secs(1)).is_err());
    });
    let mut socket = TcpStream::connect(address).unwrap();
    socket.write_all(b"PING\n").unwrap();
    socket.shutdown(Shutdown::Write).unwrap();
    server.join().unwrap();
}
fn trickle(mut socket: TcpStream) {
    socket
        .set_write_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut bytes = vec![22, 3, 3, 0, 128];
    bytes.extend_from_slice(&[0; 20]);
    for byte in bytes {
        if socket.write_all(&[byte]).is_err() {
            break;
        }
        thread::sleep(Duration::from_millis(35));
    }
}
fn timed_out(error: Error) {
    assert!(matches!(error,Error::Io(e) if e.kind()==std::io::ErrorKind::TimedOut));
}
#[test]
fn trickled_handshake_has_a_total_deadline_for_both_roles() {
    let fixture = Fixture::new(false);
    let trust = fixture.trust();
    let (listener, address) = bind_listener();
    let peer = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        trickle(socket);
    });
    let start = Instant::now();
    timed_out(
        trust
            .connect(address, Duration::from_millis(120))
            .err()
            .unwrap(),
    );
    assert!(start.elapsed() < Duration::from_millis(500));
    peer.join().unwrap();
    let identity = fixture.identity();
    let (listener, address) = bind_listener();
    let server = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let start = Instant::now();
        timed_out(
            identity
                .accept(socket, Duration::from_millis(120))
                .err()
                .unwrap(),
        );
        assert!(start.elapsed() < Duration::from_millis(500));
    });
    trickle(TcpStream::connect(address).unwrap());
    server.join().unwrap();
}
#[test]
fn handshake_deadline_is_cleared_but_normal_io_timeout_is_retained() {
    let fixture = Fixture::new(false);
    let identity = fixture.identity();
    let trust = fixture.trust();
    let (listener, address) = bind_listener();
    let (ready, wait) = mpsc::channel();
    let server = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut stream = identity.accept(socket, Duration::from_secs(2)).unwrap();
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
        stream.write_all(b"after deadline").unwrap();
        stream.flush().unwrap();
        thread::sleep(Duration::from_millis(300));
    });
    let mut stream = trust.connect(address, Duration::from_millis(100)).unwrap();
    assert_eq!(
        stream.shutdown_handle().unwrap().read_timeout().unwrap(),
        Some(Duration::from_millis(100))
    );
    thread::sleep(Duration::from_millis(150));
    ready.send(()).unwrap();
    let mut bytes = [0; 14];
    stream.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"after deadline");
    assert!(
        matches!(stream.read(&mut[0]),Err(e) if matches!(e.kind(),std::io::ErrorKind::TimedOut|std::io::ErrorKind::WouldBlock))
    );
    server.join().unwrap();
}
#[test]
fn shutdown_handle_interrupts_a_blocked_tls_read() {
    let fixture = Fixture::new(false);
    let identity = fixture.identity();
    let trust = fixture.trust();
    let (listener, address) = bind_listener();
    let (release, wait) = mpsc::channel();
    let server = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let _stream = identity.accept(socket, Duration::from_secs(2)).unwrap();
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
    });
    let mut stream = trust.connect(address, Duration::from_secs(2)).unwrap();
    let control = stream.shutdown_handle().unwrap();
    let (started, begin) = mpsc::channel();
    let reader = thread::spawn(move || {
        started.send(()).unwrap();
        assert!(stream.read_exact(&mut [0]).is_err());
    });
    begin.recv().unwrap();
    thread::sleep(Duration::from_millis(20));
    let start = Instant::now();
    control.shutdown(Shutdown::Both).unwrap();
    reader.join().unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    release.send(()).unwrap();
    server.join().unwrap();
}
#[test]
fn invalid_dns_or_empty_trust_or_zero_timeout_fails_closed() {
    let fixture = Fixture::new(false);
    assert!(ClientTrust::new(&fixture.ca, "127.0.0.1").is_err());
    assert!(ClientTrust::new(&fixture.ca, "bad name").is_err());
    assert!(ClientTrust::new(&[], NAME).is_err());
    assert!(ServerIdentity::new(Vec::new(), vec![]).is_err());
    let trust = fixture.trust();
    assert!(
        trust
            .connect("127.0.0.1:1".parse().unwrap(), Duration::ZERO)
            .is_err()
    );
}
