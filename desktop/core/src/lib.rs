//! Portable, synchronous E1 TCP v2 client.
//!
//! Every operation creates one connection, verifies server possession of the
//! pairing key, and sends its command once. This crate does not store credentials,
//! retry operations or commit downloaded files. Signed discovery is available in
//! the `discovery` module. `Client::new_secure` adds pairing-scoped TLS; the
//! explicit legacy `Client::new` interface remains unencrypted.
use e1_tls::{ClientTrust, OwnedTlsStream};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::time::Instant;

pub const MAX_LIST_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_RECORDING_BYTES: u64 = 20 * 1024 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 4096;
type HmacSha256 = Hmac<Sha256>;
pub type Result<T> = std::result::Result<T, Error>;

/// Errors contain no pairing key or authentication messages.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    InvalidInput(&'static str),
    Protocol(&'static str),
    Authentication,
    Remote(String),
    Random,
}
/// A trusted recorder refusal that guarantees this request made no change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrashRejection {
    InvalidRequest,
    Busy,
    VersionChanged,
    NotReady,
    LinkedTranscript,
    UnsupportedIndex,
    UnsupportedStorage,
    Unavailable,
}

impl TrashRejection {
    pub fn from_response(message: &str) -> Option<Self> {
        Some(match message {
            "TRASH_REJECTED INVALID_REQUEST" => Self::InvalidRequest,
            "TRASH_REJECTED BUSY" => Self::Busy,
            "TRASH_REJECTED VERSION_CHANGED" => Self::VersionChanged,
            "TRASH_REJECTED NOT_READY" => Self::NotReady,
            "TRASH_REJECTED LINKED_TRANSCRIPT" => Self::LinkedTranscript,
            "TRASH_REJECTED UNSUPPORTED_INDEX" => Self::UnsupportedIndex,
            "TRASH_REJECTED UNSUPPORTED_STORAGE" => Self::UnsupportedStorage,
            "TRASH_REJECTED UNAVAILABLE" => Self::Unavailable,
            _ => return None,
        })
    }
}

/// Safe to select another transport only for an uncommitted connectivity
/// probe. Never replay a user action or retry peer identity failures.
pub fn link_unreachable(error: &Error) -> bool {
    matches!(error,Error::Io(e) if !matches!(e.kind(),io::ErrorKind::Interrupted|io::ErrorKind::InvalidData|io::ErrorKind::InvalidInput))
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "E1 connection: {e}"),
            Self::InvalidInput(e) => write!(f, "Invalid E1 request: {e}"),
            Self::Protocol(e) => write!(f, "Invalid E1 response: {e}"),
            Self::Authentication => f.write_str("E1 server identity verification failed"),
            Self::Remote(e) => write!(f, "E1 rejected request: {e}"),
            Self::Random => f.write_str("Could not generate authentication nonce"),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        tls_error(e1_tls::Error::from(e))
    }
}

fn tls_error(error: e1_tls::Error) -> Error {
    if error.is_identity_failure() {
        return Error::Authentication;
    }
    match error {
        e1_tls::Error::Io(error) => Error::Io(error),
        e1_tls::Error::InvalidInput(_) => Error::InvalidInput("invalid TLS configuration"),
        e1_tls::Error::Tls(_) => Error::Protocol("TLS handshake or record rejected"),
    }
}

#[derive(Debug)]
enum Connection {
    Plain(e1_tls::TransportSocket),
    Tls(Box<OwnedTlsStream>),
}
impl Connection {
    fn set_read_timeout(&self, timeout: Duration) -> io::Result<()> {
        // TLS stays the application stream; its TCP clone is used only for the
        // socket option, never for plaintext reads or writes.
        self.shutdown_handle()?.set_read_timeout(Some(timeout))
    }
    fn shutdown_handle(&self) -> io::Result<e1_tls::TransportSocket> {
        match self {
            Self::Plain(socket) => socket.try_clone(),
            Self::Tls(stream) => stream.shutdown_handle(),
        }
    }
    fn shutdown(&self) -> io::Result<()> {
        self.shutdown_handle()?.shutdown(std::net::Shutdown::Both)
    }
}
impl Read for Connection {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(socket) => socket.read(bytes),
            Self::Tls(stream) => stream.read(bytes),
        }
    }
}
impl Write for Connection {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(socket) => socket.write(bytes),
            Self::Tls(stream) => stream.write(bytes),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(socket) => socket.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recording {
    pub id: u64,
    pub filename: String,
    pub created: String,
    pub duration_seconds: u64,
    pub completed: bool,
    pub local: bool,
    pub selectable: bool,
    pub size_bytes: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingList {
    pub count: usize,
    pub completed: usize,
    pub local: usize,
    pub items: Vec<Recording>,
    #[serde(default, rename = "trashSupported")]
    pub trash_supported: bool,
    #[serde(default, skip_serializing, rename = "bluetoothAddress")]
    pub bluetooth_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery: Option<u8>,
    #[serde(
        default,
        rename = "availableBytes",
        deserialize_with = "available_bytes",
        skip_serializing_if = "Option::is_none"
    )]
    pub available_bytes: Option<u64>,
    #[serde(default, rename = "clockUnixSeconds", skip_serializing)]
    pub clock_unix_seconds: Option<u64>,
    #[serde(default, rename = "clockUndo", skip_serializing_if = "Option::is_none")]
    pub clock_undo: Option<u64>,
}

fn available_bytes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<u64>, D::Error> {
    Ok(serde_json::Value::deserialize(d)?
        .as_u64()
        .filter(|v| *v <= (1 << 50)))
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingStat {
    pub size: u64,
    pub sha256: String,
}

#[cfg(unix)]
pub type DirectLink = Arc<dyn Fn() -> io::Result<std::os::unix::net::UnixStream> + Send + Sync>;

const STANDBY_TTL: Duration = Duration::from_secs(25);

struct Standby {
    opened: Instant,
    socket: Mutex<Option<Connection>>,
}

/// A configured endpoint. Debug deliberately excludes the secret key.
#[derive(Clone)]
pub struct Client {
    address: SocketAddr,
    key: [u8; 32],
    timeout: Duration,
    file_preparation_timeout: Duration,
    trust: Option<Arc<ClientTrust>>,
    standby: Option<Arc<Standby>>,
    #[cfg(unix)]
    direct: Option<DirectLink>,
}
impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("address", &self.address)
            .field("timeout", &self.timeout)
            .field("file_preparation_timeout", &self.file_preparation_timeout)
            .field("secure", &self.trust.is_some())
            .finish_non_exhaustive()
    }
}
impl Client {
    /// Explicit legacy development transport. This does not attempt TLS.
    pub fn new(address: SocketAddr, token: &str, timeout: Duration) -> Result<Self> {
        let key = decode_hex(token).ok_or(Error::InvalidInput(
            "pairing key must be 64 lowercase hexadecimal characters",
        ))?;
        if timeout.is_zero() {
            return Err(Error::InvalidInput("timeout must be positive"));
        }
        Ok(Self {
            address,
            key,
            timeout,
            file_preparation_timeout: timeout,
            trust: None,
            standby: None,
            #[cfg(unix)]
            direct: None,
        })
    }
    /// Authenticate the standard certificate chain, validity and stable DNS
    /// name against only this pairing CA before sending any HMAC/application
    /// message. Failure never selects the legacy transport.
    pub fn new_secure(
        address: SocketAddr,
        token: &str,
        timeout: Duration,
        ca_der: &[u8],
        stable_dns_name: &str,
    ) -> Result<Self> {
        let mut client = Self::new(address, token, timeout)?;
        let trust = ClientTrust::new(ca_der, stable_dns_name)
            .map_err(|_| Error::InvalidInput("invalid pairing CA or stable DNS name"))?;
        client.trust = Some(Arc::new(trust));
        Ok(client)
    }
    /// Change only the candidate network address. Pairing key, timeout, TLS CA
    /// and stable DNS identity remain unchanged across discovery/reconnection.
    pub fn with_address(&self, address: SocketAddr) -> Self {
        let mut client = self.clone();
        client.address = address;
        client.standby = None;
        client
    }
    /// Allow a bounded per-read wait for STAT/range response headers while the
    /// device computes the recording checksum. Other I/O keeps `timeout`.
    pub fn with_file_preparation_timeout(&self, timeout: Duration) -> Result<Self> {
        if timeout.is_zero() || timeout > Duration::from_secs(60) {
            return Err(Error::InvalidInput(
                "file preparation timeout must be positive and at most 60 seconds",
            ));
        }
        let mut client = self.clone();
        client.file_preparation_timeout = timeout;
        Ok(client)
    }
    #[cfg(unix)]
    pub fn with_direct_link(mut self, link: DirectLink) -> Result<Self> {
        if self.trust.is_none() {
            return Err(Error::InvalidInput("direct link requires TLS"));
        }
        self.standby = None;
        self.direct = Some(link);
        Ok(self)
    }
    pub fn is_direct(&self) -> bool {
        #[cfg(unix)]
        {
            self.direct.is_some()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
    fn connect_tls(&self, trust: &ClientTrust) -> Result<OwnedTlsStream> {
        #[cfg(unix)]
        if let Some(open) = &self.direct {
            let link = open()?;
            #[cfg(target_os = "macos")]
            let probe = link.try_clone()?;
            let result = trust
                .connect_stream(std::os::fd::OwnedFd::from(link).into(), self.timeout)
                .map_err(tls_error);
            // Darwin can report EINVAL if the Bluetooth bridge closes a socket
            // pair before the TLS client hello. Only reclassify that OS error
            // when the local peer is gone. Configuration and TLS errors stand.
            #[cfg(target_os = "macos")]
            if matches!(&result, Err(Error::Io(e)) if e.kind() == io::ErrorKind::InvalidInput
                && e.raw_os_error().is_some() && probe.peer_addr().is_err())
            {
                return Err(Error::Io(io::ErrorKind::NotConnected.into()));
            }
            return result;
        }
        // A Bluetooth-only pairing has no LAN destination. Never let the
        // platform interpret the unspecified address as localhost.
        if self.address.ip().is_unspecified() {
            return Err(Error::Io(std::io::ErrorKind::NotConnected.into()));
        }
        trust.connect(self.address, self.timeout).map_err(tls_error)
    }
    pub fn is_secure(&self) -> bool {
        self.trust.is_some()
    }
    pub fn address(&self) -> SocketAddr {
        self.address
    }
    pub fn ping(&self) -> Result<String> {
        let (_, payload) = self.request("PING")?;
        if !payload.starts_with("E1-WIFI/") || payload.len() == 8 {
            return Err(Error::Protocol("unexpected PING response"));
        }
        Ok(payload)
    }
    pub fn list_recordings(&self) -> Result<RecordingList> {
        let (mut socket, payload) = self.request("LIST")?;
        let size = decimal(&payload).ok_or(Error::Protocol("invalid LIST length"))?;
        if !(2..=MAX_LIST_BYTES as u64).contains(&size) {
            return Err(Error::Protocol("LIST length exceeds bounds"));
        }
        let mut body = vec![0; size as usize];
        socket.read_exact(&mut body)?;
        let list: RecordingList =
            serde_json::from_slice(&body).map_err(|_| Error::Protocol("invalid recording JSON"))?;
        if list.battery.is_some_and(|v| v > 100)
            || list.count != list.items.len()
            || list.completed > list.count
            || list.local > list.count
            || list.items.iter().any(|r| r.id == 0)
        {
            return Err(Error::Protocol("invalid recording metadata"));
        }
        Ok(list)
    }
    /// Send a single clock change over the same paired TLS transport as LIST.
    /// Recheck permission after authentication, before writing any command.
    pub fn change_clock(
        &self,
        observed: u64,
        requested: u64,
        undo: bool,
        permitted: impl FnOnce() -> bool,
    ) -> Result<()> {
        if !self.is_secure()
            || ![observed, requested]
                .into_iter()
                .all(|t| (1_577_836_800..4_102_444_800).contains(&t))
            || (!undo && !(5..=86400).contains(&observed.abs_diff(requested)))
        {
            return Err(Error::InvalidInput("invalid clock change"));
        }
        let verb = if undo { "CLOCK_UNDO" } else { "CLOCK" };
        let socket = self.authenticate_request()?;
        if !permitted() {
            return Err(Error::InvalidInput("stale clock change"));
        }
        let (_, payload) = self.send_once(
            socket,
            &format!("{verb} {observed} {requested}"),
            &mut false,
            self.timeout,
        )?;
        if payload != format!("{verb} {requested}") {
            return Err(Error::Protocol("unexpected clock receipt"));
        }
        Ok(())
    }
    pub fn stat(&self, id: u64) -> Result<RecordingStat> {
        validate_id(id)?;
        let (_, payload) =
            self.request_with_header_timeout(&format!("STAT {id}"), self.file_preparation_timeout)?;
        parse_stat(&payload)
    }
    /// Move one exact recording version to the E1 trash over TLS. This command
    /// is sent at most once. An error can leave the result uncertain.
    pub fn trash_recording(&self, id: u64, expected: &RecordingStat) -> Result<()> {
        self.trash_recording_checked(id, expected, || Ok(()))
    }

    /// Recheck the local backup after authentication and before sending TRASH.
    pub fn trash_recording_checked(
        &self,
        id: u64,
        expected: &RecordingStat,
        before_send: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if !self.is_secure() {
            return Err(Error::InvalidInput("trash requires TLS"));
        }
        validate_id(id)?;
        if !valid_stat(expected) {
            return Err(Error::InvalidInput("invalid recording version"));
        }
        let version = format!("{id} {} {}", expected.size, expected.sha256);
        let socket = self.authenticate_request()?;
        before_send()?;
        let (_, response) = self
            .send_once(
                socket,
                &format!("TRASH {version}"),
                &mut false,
                self.file_preparation_timeout,
            )
            .map_err(|error| match error {
                Error::Remote(message) if TrashRejection::from_response(&message).is_none() => {
                    Error::Remote("trash response unrecognized".into())
                }
                other => other,
            })?;
        if response != format!("TRASHED {version}") {
            return Err(Error::Protocol("invalid trash acknowledgement"));
        }
        Ok(())
    }
    /// Open a version-bound suffix stream. The caller must hash the complete
    /// assembled file before atomic commit, including bytes retained from earlier
    /// connections. No retry or output-file mutation occurs here.
    pub fn open_range(
        &self,
        id: u64,
        expected: &RecordingStat,
        offset: u64,
    ) -> Result<RangeDownload> {
        validate_id(id)?;
        if !valid_stat(expected) || offset > expected.size {
            return Err(Error::InvalidInput("invalid recording version or offset"));
        }
        let (socket, payload) = self.request_with_header_timeout(
            &format!("GET_RANGE {id} {offset} {}", expected.sha256),
            self.file_preparation_timeout,
        )?;
        let parts: Vec<_> = payload.split(' ').collect();
        if parts.len() != 3 {
            return Err(Error::Protocol("invalid range header"));
        }
        let stat = parse_stat(&format!("{} {}", parts[0], parts[1]))?;
        if &stat != expected || decimal(parts[2]) != Some(offset) {
            return Err(Error::Protocol("range version or offset mismatch"));
        }
        Ok(RangeDownload {
            socket,
            remaining: stat.size - offset,
            stat,
            offset,
        })
    }
    /// Authenticate a single-use MIC channel without starting capture. The
    /// recorder expires it at 30 s. Clones consume the same reservation.
    pub fn prepare_microphone(&self) -> Result<Self> {
        if !self.is_secure() {
            return Err(Error::InvalidInput("standby requires TLS"));
        }
        let opened = Instant::now();
        let (socket, reply) = self.request("PREPARE_MIC")?;
        if reply != "READY" {
            return Err(Error::Protocol("unrecognized standby response"));
        }
        let mut next = self.clone();
        next.standby = Some(Arc::new(Standby {
            opened,
            socket: Mutex::new(Some(socket)),
        }));
        Ok(next)
    }
    pub fn microphone_prepared(&self) -> bool {
        !self.microphone_reservation_left().is_zero()
    }
    /// Local single-use deadline, with a five-second margin before the
    /// recorder times out. Do not extend the lifetime when a client is cloned.
    pub fn microphone_reservation_left(&self) -> Duration {
        self.standby
            .as_ref()
            .filter(|slot| slot.socket.lock().unwrap().is_some())
            .map_or(Duration::ZERO, |slot| {
                STANDBY_TTL.saturating_sub(slot.opened.elapsed())
            })
    }
    /// Start exactly one authenticated microphone capture connection. The data
    /// socket allows brief wireless stalls after the authenticated header.
    /// The caller owns explicit `stop_microphone` on stop/exit.
    pub fn open_microphone(&self) -> Result<MicStream> {
        self.open_microphone_claimed()
            .map_err(|failure| failure.error)
    }
    /// Retains whether MIC may have reached the device, so a controller can
    /// clean up an uncertain start without stopping another rejected session.
    pub fn open_microphone_claimed(&self) -> std::result::Result<MicStream, MicOpenError> {
        let mut attempted = false;
        let reserved = self.standby.as_ref().and_then(|slot| {
            slot.socket
                .lock()
                .unwrap()
                .take()
                .filter(|_| slot.opened.elapsed() < STANDBY_TTL)
        });
        let direct = self.is_direct();
        let command = if direct { "MIC_DVI4" } else { "MIC" };
        let (socket, payload) = match reserved {
            Some(socket) => self.send_once(socket, command, &mut attempted, self.timeout),
            None => self.request_observed(command, &mut attempted, self.timeout),
        }
        .map_err(|error| {
            let may_have_started = attempted && !matches!(error, Error::Remote(_));
            MicOpenError {
                error,
                may_have_started,
            }
        })?;
        let required = if direct {
            "DVI4 16000 1 320"
        } else {
            "PCM S16_LE 16000 1"
        };
        if payload != required {
            return Err(MicOpenError {
                error: Error::Protocol("unsupported microphone PCM format"),
                may_have_started: true,
            });
        }
        if self.is_secure() {
            // Only an established stream gets a longer read deadline. Keep the
            // short Wi-Fi start and stop deadlines. Never reconnect or replay MIC.
            // User stop interrupts a blocked read through shutdown().
            let stream_timeout = if direct {
                self.timeout.min(Duration::from_secs(5))
            } else {
                self.timeout.max(Duration::from_secs(3))
            };
            socket
                .set_read_timeout(stream_timeout)
                .map_err(|e| MicOpenError {
                    error: Error::Io(e),
                    may_have_started: true,
                })?;
        }
        Ok(MicStream {
            socket,
            decoder: direct.then(|| Box::new(e1_voice::Decoder::default())),
            closed: false,
        })
    }
    /// Explicit, bounded microphone stop command, sent once. The ACK confirms
    /// the device accepted stop, not that capture child reaping has completed.
    pub fn stop_microphone(&self) -> Result<()> {
        let (_, payload) = self.request("MIC_STOP")?;
        if payload != "microphone stopped" {
            return Err(Error::Protocol(
                "unexpected microphone stop acknowledgement",
            ));
        }
        Ok(())
    }
    /// Explicit remote-key mode. The E1 temporarily captures its adc buttons
    /// exclusively; dropping this stream restores their factory behavior.
    pub fn open_keys(&self) -> Result<KeyStream> {
        let (socket, header) = self.request("KEYS")?;
        if header != "KEYS/1" {
            return Err(Error::Protocol("unsupported remote key stream"));
        }
        // The device deliberately holds an idle poll for 400ms. Use a
        // dedicated bounded read wait so Wi-Fi jitter does not inherit the
        // short endpoint-probe timeout. Never retry/replay a key command.
        socket.set_read_timeout(Duration::from_secs(3))?;
        Ok(KeyStream { socket })
    }
    fn request(&self, command: &str) -> Result<(Connection, String)> {
        self.request_with_header_timeout(command, self.timeout)
    }
    fn request_with_header_timeout(
        &self,
        command: &str,
        header_timeout: Duration,
    ) -> Result<(Connection, String)> {
        self.request_observed(command, &mut false, header_timeout)
    }
    fn request_observed(
        &self,
        command: &str,
        attempted: &mut bool,
        header_timeout: Duration,
    ) -> Result<(Connection, String)> {
        let socket = self.authenticate_request()?;
        self.send_once(socket, command, attempted, header_timeout)
    }
    fn authenticate_request(&self) -> Result<Connection> {
        let mut socket = if let Some(trust) = &self.trust {
            Connection::Tls(Box::new(self.connect_tls(trust)?))
        } else {
            let socket = TcpStream::connect_timeout(&self.address, self.timeout)?;
            socket.set_read_timeout(Some(self.timeout))?;
            socket.set_write_timeout(Some(self.timeout))?;
            Connection::Plain(e1_tls::Socket::from(socket).into())
        };
        let mut nonce = [0; 32];
        getrandom::fill(&mut nonce).map_err(|_| Error::Random)?;
        let client_nonce = hex(&nonce);
        write_line(&mut socket, format_args!("HELLO2 {client_nonce}"))?;
        socket.flush()?;
        let challenge = read_line(&mut socket)?;
        let parts: Vec<_> = challenge.split(' ').collect();
        if parts.len() != 3 || parts[0] != "CHALLENGE2" || decode_hex(parts[1]).is_none() {
            return Err(Error::Protocol("invalid v2 challenge"));
        }
        let signature = decode_hex(parts[2]).ok_or(Error::Protocol("invalid v2 signature"))?;
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("fixed-size HMAC key");
        mac.update(format!("server\n{client_nonce}\n{}\n", parts[1]).as_bytes());
        mac.verify_slice(&signature)
            .map_err(|_| Error::Authentication)?;
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("fixed-size HMAC key");
        mac.update(format!("client\n{client_nonce}\n{}\n", parts[1]).as_bytes());
        write_line(
            &mut socket,
            format_args!("AUTH2 {}", hex(&mac.finalize().into_bytes())),
        )?;
        Ok(socket)
    }
    fn send_once(
        &self,
        mut socket: Connection,
        command: &str,
        attempted: &mut bool,
        header_timeout: Duration,
    ) -> Result<(Connection, String)> {
        // Once sent, commands are never replayed, including after response errors.
        *attempted = true;
        write_line(&mut socket, format_args!("{command}"))?;
        socket.flush()?;
        if header_timeout != self.timeout {
            socket.set_read_timeout(header_timeout)?;
        }
        let header = read_line(&mut socket);
        if header_timeout != self.timeout {
            socket.set_read_timeout(self.timeout)?;
        }
        let header = header?;
        if let Some(message) = header.strip_prefix("ERR ") {
            return Err(Error::Remote(message.to_owned()));
        }
        let payload = header
            .strip_prefix("OK ")
            .ok_or(Error::Protocol("expected OK or ERR response"))?
            .to_owned();
        Ok((socket, payload))
    }
}

/// Authenticated remote-key connection. Polling maintains the device-side
/// input lease; dropping the stream releases it without reconnecting.
pub struct KeyStream {
    socket: Connection,
}
impl KeyStream {
    pub fn control(&self) -> io::Result<MicControl> {
        Ok(MicControl(Arc::new(self.socket.shutdown_handle()?)))
    }
    pub fn next_event(&mut self) -> Result<Option<(u16, i32)>> {
        self.socket.write_all(b"NEXT\n")?;
        self.socket.flush()?;
        let line = read_line(&mut self.socket)?;
        if line == "IDLE" {
            return Ok(None);
        }
        let fields: Vec<_> = line.split(' ').collect();
        if fields.len() != 3 || fields[0] != "KEY" {
            return Err(Error::Protocol("invalid remote key event"));
        }
        let code = fields[1]
            .parse::<u16>()
            .ok()
            .filter(|code| (2..=6).contains(code));
        let value = fields[2]
            .parse::<i32>()
            .ok()
            .filter(|value| (0..=2).contains(value));
        match (code, value) {
            (Some(code), Some(value)) => Ok(Some((code, value))),
            _ => Err(Error::Protocol("invalid remote key value")),
        }
    }
}
impl Drop for KeyStream {
    fn drop(&mut self) {
        let _ = self.socket.shutdown();
    }
}

/// The only currently supported E1 microphone sample encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum PcmSampleFormat {
    #[serde(rename = "S16_LE")]
    S16Le,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PcmFormat {
    pub sample_format: PcmSampleFormat,
    pub sample_rate: u32,
    pub channels: u16,
}
pub const MICROPHONE_FORMAT: PcmFormat = PcmFormat {
    sample_format: PcmSampleFormat::S16Le,
    sample_rate: 16000,
    channels: 1,
};

/// Continuous raw PCM bytes. Arbitrary TCP reads can split a 16-bit sample;
/// the audio consumer must assemble complete little-endian samples.
///
/// An unrequested EOF is `UnexpectedEof`; socket errors retain their I/O kind.
/// No error retries MIC or reopens capture. Explicit close and Drop only shut
/// down this data socket and never perform another network request. Device-side
/// cleanup normally follows its next failed audio write; callers must explicitly
/// use `Client::stop_microphone` for stop/exit to handle a stalled capture child.
#[derive(Debug)]
pub struct MicStream {
    socket: Connection,
    decoder: Option<Box<e1_voice::Decoder>>,
    closed: bool,
}
impl MicStream {
    /// A local shutdown-only handle for a control thread. It cannot send data,
    /// authenticate, or open a new connection.
    pub fn control(&self) -> io::Result<MicControl> {
        Ok(MicControl(Arc::new(self.socket.shutdown_handle()?)))
    }
    /// Complete audio already in this process at an ordinary stop. Never
    /// requests another record, reads the radio, or restarts capture.
    pub fn read_buffered(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let Connection::Tls(stream) = &mut self.socket else {
            return Ok(0);
        };
        let mut ready = stream.buffered_plaintext();
        let result = match self.decoder.as_mut() {
            Some(decoder) => decoder.read(&mut ready, out),
            None => ready.read(out),
        };
        match result {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::UnexpectedEof
                ) =>
            {
                Ok(0)
            }
            value => value,
        }
    }
    pub fn format(&self) -> PcmFormat {
        MICROPHONE_FORMAT
    }
    /// Idempotently close only the existing PCM socket. This does not wait for
    /// device acknowledgement or send MIC_STOP on another connection.
    pub fn close(&mut self) -> io::Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.socket.shutdown()
    }
}

#[derive(Debug)]
pub struct MicOpenError {
    pub error: Error,
    pub may_have_started: bool,
}
impl fmt::Display for MicOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}
impl std::error::Error for MicOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

#[derive(Clone, Debug)]
pub struct MicControl(std::sync::Arc<e1_tls::TransportSocket>);
impl MicControl {
    pub fn close(&self) -> io::Result<()> {
        match self.0.shutdown(std::net::Shutdown::Both) {
            Err(error) if error.kind() == io::ErrorKind::NotConnected => Ok(()),
            result => result,
        }
    }
}
impl Read for MicStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.closed || buffer.is_empty() {
            return Ok(0);
        }
        let result = match &mut self.decoder {
            Some(decoder) => decoder.read(&mut self.socket, buffer),
            None => self.socket.read(buffer),
        };
        match result {
            Ok(0) => {
                let _ = self.close();
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "E1 microphone stream disconnected",
                ))
            }
            Ok(size) => Ok(size),
            Err(error) => {
                if error.kind() != io::ErrorKind::Interrupted {
                    let _ = self.close();
                }
                Err(error)
            }
        }
    }
}
impl Drop for MicStream {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// Reads at most the declared suffix length. An early connection close is an
/// error, so `read_to_end` cannot mistake a partial transfer for completion.
#[derive(Debug)]
pub struct RangeDownload {
    socket: Connection,
    remaining: u64,
    stat: RecordingStat,
    offset: u64,
}
impl RangeDownload {
    pub fn stat(&self) -> &RecordingStat {
        &self.stat
    }
    pub fn offset(&self) -> u64 {
        self.offset
    }
    pub fn remaining(&self) -> u64 {
        self.remaining
    }
}
impl Read for RangeDownload {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.remaining == 0 {
            return Ok(0);
        }
        let count = (buffer.len() as u64).min(self.remaining) as usize;
        let read = self.socket.read(&mut buffer[..count])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "E1 range transfer interrupted",
            ));
        }
        self.remaining -= read as u64;
        Ok(read)
    }
}
fn validate_id(id: u64) -> Result<()> {
    // The device SQLite parser accepts a positive signed 64-bit integer.
    if id == 0 || id > i64::MAX as u64 {
        Err(Error::InvalidInput("recording id out of range"))
    } else {
        Ok(())
    }
}
fn decimal(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|v| v.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}
fn valid_stat(stat: &RecordingStat) -> bool {
    stat.size > 0 && stat.size <= MAX_RECORDING_BYTES && decode_hex(&stat.sha256).is_some()
}
fn parse_stat(payload: &str) -> Result<RecordingStat> {
    let parts: Vec<_> = payload.split(' ').collect();
    if parts.len() != 2 {
        return Err(Error::Protocol("invalid recording stat header"));
    }
    let stat = RecordingStat {
        size: decimal(parts[0]).ok_or(Error::Protocol("invalid recording size"))?,
        sha256: parts[1].to_owned(),
    };
    if !valid_stat(&stat) {
        return Err(Error::Protocol("invalid recording size or SHA-256"));
    }
    Ok(stat)
}
fn read_line(socket: &mut impl Read) -> Result<String> {
    let mut bytes = Vec::new();
    let mut next = [0];
    loop {
        socket.read_exact(&mut next)?;
        if next[0] == b'\n' {
            return String::from_utf8(bytes)
                .map_err(|_| Error::Protocol("response line is not UTF-8"));
        }
        if bytes.len() == MAX_LINE_BYTES {
            return Err(Error::Protocol("response line exceeds bounds"));
        }
        bytes.push(next[0]);
    }
}
fn decode_hex(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
    {
        return None;
    }
    let mut bytes = [0; 32];
    for (index, out) in bytes.iter_mut().enumerate() {
        *out = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}
fn hex(value: &[u8]) -> String {
    value.iter().map(|v| format!("{v:02x}")).collect()
}

fn write_line(out: &mut impl Write, line: fmt::Arguments<'_>) -> io::Result<()> {
    // Format once so the prefix, payload and newline don't each become
    // separate TLS records and Bluetooth writes. Never replay a command.
    out.write_all(format!("{line}\n").as_bytes())
}

#[cfg(test)]
mod command_tests {
    use super::*;
    #[derive(Default)]
    struct Sink(Vec<Vec<u8>>);
    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.push(bytes.to_vec());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn complete_control_lines_reach_the_tls_writer_in_one_piece() {
        let mut out = Sink::default();
        let nonce = "a1".repeat(32);
        let command = String::from("MIC_DVI4");
        write_line(&mut out, format_args!("HELLO2 {nonce}")).unwrap();
        write_line(&mut out, format_args!("AUTH2 {nonce}")).unwrap();
        write_line(&mut out, format_args!("{command}")).unwrap();
        assert_eq!(out.0.len(), 3);
        assert_eq!(
            out.0.concat(),
            format!("HELLO2 {nonce}\nAUTH2 {nonce}\nMIC_DVI4\n").as_bytes()
        );
    }
}

pub mod discovery;
