//! Pairing-scoped TLS 1.3 transport with rustls's ring provider and standard
//! WebPKI certificate, validity, and DNS-name validation. No system roots,
//! custom verifier, plaintext fallback, or credential persistence lives here.
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
};
pub use socket2::Socket;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::TransportSocket;
#[cfg(not(windows))]
pub type TransportSocket = Socket;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug)]
pub enum Error {
    InvalidInput(&'static str),
    Tls(rustls::Error),
    Io(io::Error),
}
impl Error {
    /// Standard WebPKI certificate/name/validity failures. Callers can classify
    /// these as identity rejection without depending directly on rustls types.
    pub fn is_identity_failure(&self) -> bool {
        matches!(
            self,
            Self::Tls(
                rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented
            )
        )
    }
}
impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => write!(formatter, "Invalid TLS input: {message}"),
            Self::Tls(error) => write!(formatter, "TLS rejected: {error}"),
            Self::Io(error) => write!(formatter, "TLS socket: {error}"),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Tls(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}
impl From<rustls::Error> for Error {
    fn from(error: rustls::Error) -> Self {
        Self::Tls(error)
    }
}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        // complete_io embeds certificate/name/protocol failures as InvalidData
        // with a rustls::Error source. Preserve that distinction for callers:
        // these must never become a reason to retry on plaintext.
        if let Some(tls) = error
            .get_ref()
            .and_then(|source| source.downcast_ref::<rustls::Error>())
        {
            return Self::Tls(tls.clone());
        }
        Self::Io(error)
    }
}

/// Trust exactly the supplied pairing CA and one stable DNS name. This object
/// has no Debug or serialization implementation and never reads system roots.
#[derive(Clone)]
pub struct ClientTrust {
    config: Arc<ClientConfig>,
    name: ServerName<'static>,
}
impl ClientTrust {
    pub fn new(ca_der: &[u8], stable_dns_name: &str) -> Result<Self> {
        let name = ServerName::try_from(stable_dns_name.to_owned())
            .map_err(|_| Error::InvalidInput("a stable DNS server name is required"))?;
        if !matches!(name, ServerName::DnsName(_)) {
            return Err(Error::InvalidInput(
                "an IP address cannot replace the stable DNS server name",
            ));
        }
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ca_der.to_vec()))?;
        let config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])?
                .with_root_certificates(roots)
                .with_no_client_auth();
        Ok(Self {
            config: Arc::new(config),
            name,
        })
    }
    /// One deadline covers TCP connection plus the complete TLS handshake.
    /// After success, `timeout` becomes the ordinary per-I/O socket timeout.
    pub fn connect(&self, address: SocketAddr, timeout: Duration) -> Result<OwnedTlsStream> {
        let deadline = handshake_deadline(timeout)?;
        let socket = TcpStream::connect_timeout(&address, remaining(deadline)?)?;
        self.handshake(socket.into(), deadline, timeout)
    }

    /// Authenticate an already-open byte stream (a local channel to IOBluetooth).
    /// The caller cannot change the pinned CA or server name through this API.
    pub fn connect_stream(&self, socket: Socket, timeout: Duration) -> Result<OwnedTlsStream> {
        self.handshake(socket, handshake_deadline(timeout)?, timeout)
    }

    fn handshake(
        &self,
        socket: Socket,
        deadline: Instant,
        timeout: Duration,
    ) -> Result<OwnedTlsStream> {
        let mut socket = DeadlineSocket::new(socket, deadline)?;
        let mut connection = ClientConnection::new(self.config.clone(), self.name.clone())?;
        while connection.is_handshaking() {
            remaining(deadline)?;
            connection.complete_io(&mut socket)?;
        }
        socket.finish_handshake(timeout)?;
        Ok(OwnedTlsStream {
            inner: Stream::Client(StreamOwned::new(connection, socket)),
        })
    }
}

/// DER certificate chain (leaf first) and an owned PKCS#8 private key. No Debug
/// or serialization implementation is provided; rustls owns the parsed key.
#[derive(Clone)]
pub struct ServerIdentity {
    config: Arc<ServerConfig>,
}
impl ServerIdentity {
    pub fn new(chain_der: Vec<Vec<u8>>, pkcs8_der: Vec<u8>) -> Result<Self> {
        let certificates = chain_der.into_iter().map(CertificateDer::from).collect();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8_der));
        let config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])?
                .with_no_client_auth()
                .with_single_cert(certificates, key)?;
        Ok(Self {
            config: Arc::new(config),
        })
    }
    /// Accept an already established TCP socket, including sockets inherited
    /// from a nonblocking listener. No application bytes are exposed before the
    /// TLS handshake completes within one deadline.
    pub fn accept(&self, socket: TcpStream, timeout: Duration) -> Result<OwnedTlsStream> {
        self.accept_stream(socket.into(), timeout)
    }
    pub fn accept_stream(&self, socket: Socket, timeout: Duration) -> Result<OwnedTlsStream> {
        let deadline = handshake_deadline(timeout)?;
        let mut socket = DeadlineSocket::new(socket, deadline)?;
        let mut connection = ServerConnection::new(self.config.clone())?;
        while connection.is_handshaking() {
            remaining(deadline)?;
            connection.complete_io(&mut socket)?;
        }
        socket.finish_handshake(timeout)?;
        Ok(OwnedTlsStream {
            inner: Stream::Server(StreamOwned::new(connection, socket)),
        })
    }
}

enum Stream {
    Client(StreamOwned<ClientConnection, DeadlineSocket>),
    Server(StreamOwned<ServerConnection, DeadlineSocket>),
}
/// Owned TLS application stream. Debug reports only its role. Shutdown handles
/// are for cancellation and timeouts only. Never read/write plaintext on them.
/// Drop closes the transport socket without blocking to flush a TLS close-notify.
pub struct OwnedTlsStream {
    inner: Stream,
}
impl OwnedTlsStream {
    /// A view of plaintext already authenticated by rustls. Unlike StreamOwned
    /// this reader cannot perform transport I/O, even after socket shutdown.
    pub fn buffered_plaintext(&mut self) -> impl Read + '_ {
        match &mut self.inner {
            Stream::Client(stream) => stream.conn.reader(),
            Stream::Server(stream) => stream.conn.reader(),
        }
    }
    pub fn shutdown_handle(&self) -> io::Result<TransportSocket> {
        self.socket().try_clone()
    }
    fn socket(&self) -> &TransportSocket {
        match &self.inner {
            Stream::Client(stream) => &stream.sock.socket,
            Stream::Server(stream) => &stream.sock.socket,
        }
    }
}
impl fmt::Debug for OwnedTlsStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let role = match self.inner {
            Stream::Client(_) => "client",
            Stream::Server(_) => "server",
        };
        formatter
            .debug_struct("OwnedTlsStream")
            .field("role", &role)
            .finish_non_exhaustive()
    }
}
impl Read for OwnedTlsStream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match &mut self.inner {
            Stream::Client(stream) => stream.read(bytes),
            Stream::Server(stream) => stream.read(bytes),
        }
    }
}
impl Write for OwnedTlsStream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match &mut self.inner {
            Stream::Client(stream) => stream.write(bytes),
            Stream::Server(stream) => stream.write(bytes),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match &mut self.inner {
            Stream::Client(stream) => stream.flush(),
            Stream::Server(stream) => stream.flush(),
        }
    }
}
impl Drop for OwnedTlsStream {
    fn drop(&mut self) {
        let _ = self.socket().shutdown(Shutdown::Both);
    }
}

struct DeadlineSocket {
    socket: TransportSocket,
    deadline: Option<Instant>,
}
impl DeadlineSocket {
    fn new(socket: Socket, deadline: Instant) -> io::Result<Self> {
        socket.set_nonblocking(false)?;
        let left = remaining(deadline)?;
        socket.set_read_timeout(Some(left))?;
        socket.set_write_timeout(Some(left))?;
        Ok(Self {
            socket: socket.into(),
            deadline: Some(deadline),
        })
    }
    fn finish_handshake(&mut self, timeout: Duration) -> io::Result<()> {
        if let Some(deadline) = self.deadline {
            remaining(deadline)?;
        }
        self.socket.set_read_timeout(Some(timeout))?;
        self.socket.set_write_timeout(Some(timeout))?;
        self.deadline = None;
        Ok(())
    }
    fn normalize_handshake_timeout(&self, error: io::Error) -> io::Error {
        if self.deadline.is_some()
            && matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            )
        {
            return timeout_error();
        }
        error
    }
}
impl Read for DeadlineSocket {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if let Some(deadline) = self.deadline {
            self.socket.set_read_timeout(Some(remaining(deadline)?))?;
        }
        self.socket
            .read(bytes)
            .map_err(|error| self.normalize_handshake_timeout(error))
    }
}
impl Write for DeadlineSocket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(deadline) = self.deadline {
            self.socket.set_write_timeout(Some(remaining(deadline)?))?;
        }
        self.socket
            .write(bytes)
            .map_err(|error| self.normalize_handshake_timeout(error))
    }
    fn flush(&mut self) -> io::Result<()> {
        if let Some(deadline) = self.deadline {
            remaining(deadline)?;
        }
        self.socket
            .flush()
            .map_err(|error| self.normalize_handshake_timeout(error))
    }
}
fn handshake_deadline(timeout: Duration) -> Result<Instant> {
    if timeout.is_zero() {
        return Err(Error::InvalidInput("timeout must be positive"));
    }
    Instant::now()
        .checked_add(timeout)
        .ok_or(Error::InvalidInput("timeout out of range"))
}
fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(timeout_error)
}
fn timeout_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "TLS handshake total deadline exceeded",
    )
}
