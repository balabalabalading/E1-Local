mod bluetooth;
mod keys;
mod protocol;
mod recording_names;
#[cfg(any(target_os = "linux", all(unix, test)))]
mod telemetry;
#[cfg(any(target_os = "linux", all(unix, test)))]
mod trash;

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use e1_tls::ServerIdentity;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_LINE: usize = 4096;
#[cfg(any(target_os = "linux", all(unix, test)))]
const MAX_TRASH_BYTES: u64 = 20 * 1024 * 1024 * 1024;
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lifecycle {
    Temporary,
    Persistent,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TransportMode {
    LegacyV2,
    Tls,
}

#[derive(Clone)]
struct Config {
    bind: String,
    token_file: PathBuf,
    database: PathBuf,
    recording_root: PathBuf,
    arecord: PathBuf,
    mic_device: String,
    lifecycle: Lifecycle,
    interface: Option<String>,
    transport: TransportMode,
    tls_cert: Option<PathBuf>,
    tls_key: Option<PathBuf>,
}

struct State {
    running: AtomicBool,
    mic_running: AtomicBool,
    mic_pid: AtomicI32,
    mic_socket: Mutex<Option<e1_tls::Socket>>,
    recording_io: Mutex<()>,
    #[cfg(any(target_os = "linux", all(unix, test)))]
    correction: Mutex<Option<telemetry::Correction>>,
}

impl State {
    fn new() -> Self {
        Self {
            running: AtomicBool::new(true),
            mic_running: AtomicBool::new(false),
            mic_pid: AtomicI32::new(0),
            mic_socket: Mutex::new(None),
            recording_io: Mutex::new(()),
            #[cfg(any(target_os = "linux", all(unix, test)))]
            correction: Mutex::new(None),
        }
    }
}

#[derive(Clone, Debug)]
struct Recording {
    id: i64,
    title: String,
    created: String,
    path: String,
    duration: i64,
    new_state: i64,
    storage_type: i64,
}

fn usage() {
    eprintln!(
        "usage: e1-wifi-agent --bind IP:PORT|bluetooth --token-file PATH --database PATH --recording-root PATH [--arecord PATH] [--mic-device ALSA_DEVICE] [--lifecycle temporary|persistent] [--interface wlan0] [--transport legacy-v2|tls] [--tls-cert CERT_DER --tls-key PKCS8_DER]"
    );
}

fn parse_args() -> Result<Config, String> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from(arguments: impl IntoIterator<Item = String>) -> Result<Config, String> {
    let mut bind = None;
    let mut token_file = None;
    let mut database = None;
    let mut recording_root = None;
    let mut arecord = PathBuf::from("/usr/bin/arecord");
    let mut mic_device = "plughw:2,0".to_owned();
    let mut lifecycle = Lifecycle::Temporary;
    let mut interface = None;
    let mut transport = TransportMode::LegacyV2;
    let mut tls_cert = None;
    let mut tls_key = None;
    let mut args = arguments.into_iter();
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--bind" => bind = Some(value),
            "--token-file" => token_file = Some(PathBuf::from(value)),
            "--database" => database = Some(PathBuf::from(value)),
            "--recording-root" => recording_root = Some(PathBuf::from(value)),
            "--arecord" => arecord = PathBuf::from(value),
            "--mic-device" => mic_device = value,
            "--lifecycle" => {
                lifecycle = match value.as_str() {
                    "temporary" => Lifecycle::Temporary,
                    "persistent" => Lifecycle::Persistent,
                    _ => return Err("invalid lifecycle".into()),
                }
            }
            "--interface" => interface = Some(value),
            "--transport" => {
                transport = match value.as_str() {
                    "legacy-v2" => TransportMode::LegacyV2,
                    "tls" => TransportMode::Tls,
                    _ => return Err("invalid transport".into()),
                }
            }
            "--tls-cert" => tls_cert = Some(PathBuf::from(value)),
            "--tls-key" => tls_key = Some(PathBuf::from(value)),
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    match transport {
        TransportMode::Tls if tls_cert.is_none() || tls_key.is_none() => {
            return Err("TLS requires certificate and PKCS8 key files".into());
        }
        TransportMode::LegacyV2 if tls_cert.is_some() || tls_key.is_some() => {
            return Err("TLS files require --transport tls".into());
        }
        _ => {}
    }
    Ok(Config {
        bind: bind.ok_or("--bind is required")?,
        token_file: token_file.ok_or("--token-file is required")?,
        database: database.ok_or("--database is required")?,
        recording_root: recording_root.ok_or("--recording-root is required")?,
        arecord,
        mic_device,
        lifecycle,
        interface,
        transport,
        tls_cert,
        tls_key,
    })
}

fn main() {
    if let Err(error) = run() {
        eprintln!("E1 Wi-Fi agent: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let config = parse_args().inspect_err(|_| usage())?;
    validate_interface_config(&config)?;
    validate_lifecycle(&config)?;
    let tls_identity = load_tls_identity(&config)?.map(Arc::new);
    install_signal_handlers()?;
    let token = fs::read_to_string(&config.token_file)
        .map_err(|error| format!("cannot read token: {error}"))?
        .trim()
        .to_owned();
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("token must be 64 hexadecimal characters".into());
    }
    if !config.database.is_file() || !config.recording_root.is_dir() || !config.arecord.is_file() {
        return Err("recording database, root, or arecord program is unavailable".into());
    }
    let state = Arc::new(State::new());
    // Wi-Fi is independently restricted to wlan0. A missing adapter at boot
    // must not prevent direct links from working, nor cause a wildcard fallback.
    let direct_only = config.bind == "bluetooth";
    let bt = if direct_only || config.lifecycle == Lifecycle::Persistent {
        tls_identity
            .as_ref()
            .and_then(|id| bluetooth::launch(&config, &token, &state, id.clone()).ok())
    } else {
        None
    };
    if direct_only && bt.is_none() {
        return Err("Bluetooth listener unavailable".into());
    }
    while state.running.load(Ordering::Acquire) && !SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        if direct_only {
            thread::sleep(Duration::from_millis(250));
            continue;
        }
        match serve_wifi(&config, &token, &state, tls_identity.as_ref()) {
            Ok(()) => break,
            Err(err) if bt.is_none() => {
                state.running.store(false, Ordering::Release);
                stop_microphone(&state);
                return Err(err);
            }
            Err(_) => thread::sleep(Duration::from_secs(1)),
        }
    }
    state.running.store(false, Ordering::Release);
    stop_microphone(&state);
    if let Some(join) = bt {
        let _ = join.join();
    }
    for _ in 0..30 {
        if state.mic_pid.load(Ordering::Acquire) == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    cleanup_agent_files(&config);
    Ok(())
}

fn serve_wifi(
    config: &Config,
    token: &str,
    state: &Arc<State>,
    tls_identity: Option<&Arc<ServerIdentity>>,
) -> Result<(), String> {
    let listener =
        TcpListener::bind(&config.bind).map_err(|error| format!("bind failed: {error}"))?;
    bind_interface(&listener, config.interface.as_deref())?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("cannot configure listener: {error}"))?;
    let interface = config.interface.clone();
    let bind_discovery = move || {
        let socket = UdpSocket::bind("0.0.0.0:47438")?;
        bind_interface(&socket, interface.as_deref()).map_err(io::Error::other)?;
        Ok(socket)
    };
    let tcp_port = listener.local_addr().map_err(|e| e.to_string())?.port();
    run_wifi_listener(
        config,
        token,
        state,
        tls_identity,
        bind_discovery,
        tcp_port,
        || listener.accept().map(|(stream, _)| stream),
    )
}

fn run_wifi_listener(
    config: &Config,
    token: &str,
    state: &Arc<State>,
    tls_identity: Option<&Arc<ServerIdentity>>,
    mut bind_discovery: impl FnMut() -> io::Result<UdpSocket> + Send + 'static,
    tcp_port: u16,
    mut accept: impl FnMut() -> io::Result<TcpStream>,
) -> Result<(), String> {
    let discovery_key = protocol::decode_hex(token).ok_or("token must be lowercase hex")?;
    // A failed LAN listener owns only its discovery socket. Keep existing
    // Bluetooth sessions alive while the outer loop rebinds to wlan0.
    let scanning = Arc::new(AtomicBool::new(true));
    let discovery_state = Arc::clone(&scanning);
    let discovery_thread = thread::spawn(move || {
        // UDP can become unavailable while a working TCP listener still
        // accepts clients. Rebind only the failed discovery socket.
        while discovery_state.load(Ordering::Acquire) {
            if let Ok(socket) = bind_discovery() {
                protocol::serve_discovery(socket, &discovery_key, tcp_port, &discovery_state);
            }
            if discovery_state.load(Ordering::Acquire) {
                thread::park_timeout(Duration::from_secs(1));
            }
        }
    });
    let result = loop {
        if !state.running.load(Ordering::Acquire) || SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
            break Ok(());
        }
        match accept() {
            Ok(stream) => {
                let config = config.clone();
                let token = token.to_owned();
                let state = Arc::clone(state);
                let tls_identity = tls_identity.cloned();
                thread::spawn(move || {
                    handle_client(stream, &config, &token, &state, tls_identity.as_deref())
                });
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(80));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => break Err(format!("accept failed: {error}")),
        }
    };
    scanning.store(false, Ordering::Release);
    discovery_thread.thread().unpark();
    let _ = discovery_thread.join();
    result
}

fn validate_interface_config(config: &Config) -> Result<(), String> {
    if config.bind == "bluetooth" && config.transport != TransportMode::Tls {
        return Err("Bluetooth requires TLS".into());
    }
    if let Some(interface) = &config.interface {
        if interface != "wlan0" || config.bind != "0.0.0.0:47437" {
            return Err("interface binding requires wlan0 and 0.0.0.0:47437".into());
        }
    }
    Ok(())
}

fn validate_lifecycle(config: &Config) -> Result<(), String> {
    if config.lifecycle == Lifecycle::Persistent {
        let directory = config.token_file.parent().ok_or("token has no parent")?;
        let name = directory.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let suffix = name
            .strip_prefix(".e1-local-agent-")
            .ok_or("persistent directory is not owned")?;
        if suffix.len() != 16
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("persistent directory is not owned".into());
        }
        if !directory.join("enabled").is_file() {
            return Err("persistent service is disabled".into());
        }
    }
    Ok(())
}

fn request_stop(config: &Config, state: &State) -> Result<(), String> {
    if config.lifecycle == Lifecycle::Persistent {
        let directory = config.token_file.parent().ok_or("token has no parent")?;
        match fs::remove_file(directory.join("enabled")) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("cannot disable persistent service: {error}")),
        }
    }
    stop_microphone(state);
    state.running.store(false, Ordering::Release);
    Ok(())
}

extern "C" fn request_shutdown(_signal: i32) {
    SHUTDOWN_REQUESTED.store(true, Ordering::Release);
}

fn install_signal_handlers() -> Result<(), String> {
    SHUTDOWN_REQUESTED.store(false, Ordering::Release);
    #[cfg(unix)]
    for number in [1, 2, 15] {
        if unsafe { signal(number, request_shutdown as *const () as usize) } == usize::MAX {
            return Err("cannot install shutdown handler".into());
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn bind_interface(
    socket: &impl std::os::fd::AsRawFd,
    interface: Option<&str>,
) -> Result<(), String> {
    let Some(interface) = interface else {
        return Ok(());
    };
    let value = std::ffi::CString::new(interface).map_err(|_| "invalid interface")?;
    let result = unsafe {
        setsockopt(
            socket.as_raw_fd(),
            1,
            25,
            value.as_ptr().cast(),
            value.as_bytes_with_nul().len() as u32,
        )
    };
    if result != 0 {
        return Err(format!(
            "cannot restrict socket to wlan0: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn bind_interface(
    _socket: &impl std::os::fd::AsRawFd,
    interface: Option<&str>,
) -> Result<(), String> {
    if interface.is_some() {
        return Err("interface restriction requires Linux".into());
    }
    Ok(())
}

fn load_tls_identity(config: &Config) -> Result<Option<ServerIdentity>, String> {
    match config.transport {
        TransportMode::LegacyV2 if config.tls_cert.is_none() && config.tls_key.is_none() => {
            Ok(None)
        }
        TransportMode::Tls => {
            let cert = config
                .tls_cert
                .as_ref()
                .ok_or("TLS certificate is required")?;
            let key = config.tls_key.as_ref().ok_or("TLS PKCS8 key is required")?;
            let cert = fs::read(cert).map_err(|_| "cannot read TLS certificate")?;
            let key = fs::read(key).map_err(|_| "cannot read TLS private key")?;
            ServerIdentity::new(vec![cert], key)
                .map(Some)
                .map_err(|_| "invalid TLS certificate or private key".into())
        }
        _ => Err("TLS files require --transport tls".into()),
    }
}

fn handle_client(
    stream: TcpStream,
    config: &Config,
    token: &str,
    state: &State,
    identity: Option<&ServerIdentity>,
) {
    // BSD/macOS accepted sockets may inherit nonblocking mode.
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    match (config.transport, identity) {
        (TransportMode::Tls, Some(identity)) => {
            let _ = stream.set_nodelay(true);
            handle_secure_link(stream.into(), config, token, state, identity, false);
        }
        (TransportMode::LegacyV2, None) => {
            let Ok(control) = stream.try_clone() else {
                return;
            };
            handle_transport(stream, control.into(), config, token, state, true);
        }
        _ => {} // Never downgrade a TLS listener, even on configuration mismatch.
    }
}

fn handle_secure_link(
    socket: e1_tls::Socket,
    config: &Config,
    token: &str,
    state: &State,
    identity: &ServerIdentity,
    direct: bool,
) {
    if config.transport != TransportMode::Tls {
        return;
    }
    let Ok(mut transport) = identity.accept_stream(socket, Duration::from_secs(10)) else {
        return;
    };
    let Ok(control) = transport.shutdown_handle() else {
        return;
    };
    handle_transport(&mut transport, control, config, token, state, false);
    if direct {
        // On RFCOMM, shutdown(Both) can discard queued frames even after a
        // successful write. The client closes after consuming the declared
        // length. A bounded read waits for its close, never for a new command.
        if let Ok(socket) = transport.shutdown_handle() {
            if socket
                .set_read_timeout(Some(Duration::from_secs(4)))
                .is_ok()
            {
                let _ = transport.read(&mut [0_u8; 1]);
            }
        }
    }
}

fn handle_transport<T: Read + Write>(
    transport: T,
    control: e1_tls::Socket,
    config: &Config,
    token: &str,
    state: &State,
    allow_legacy: bool,
) {
    let mut reader = BufReader::new(transport);
    let auth = match read_line_limited(&mut reader) {
        Ok(line) => line,
        Err(_) => return,
    };
    if !authenticate(&auth, &mut reader, token, allow_legacy) {
        let _ = reader.get_mut().write_all(b"ERR unauthorized\n");
        let _ = reader.get_mut().flush();
        return;
    }
    let command = match read_line_limited(&mut reader) {
        Ok(line) => line,
        Err(_) => return,
    };
    let command = if !allow_legacy && command == "PREPARE_MIC\n" {
        // Authorize only a single future MIC. No capture handle or audio is
        // opened in standby. EOF, inactivity or any other command drops it.
        if control
            .set_read_timeout(Some(Duration::from_secs(30)))
            .is_err()
            || reader
                .get_mut()
                .write_all(b"OK READY\n")
                .and_then(|_| reader.get_mut().flush())
                .is_err()
        {
            return;
        }
        match read_line_limited(&mut reader) {
            Ok(line)
                if matches!(line.as_str(), "MIC\n" | "MIC_DVI4\n")
                    && state.running.load(Ordering::Acquire) =>
            {
                line
            }
            _ => return,
        }
    } else {
        command
    };
    let mut stream = reader.get_mut();
    let mut parts = command.split_whitespace();
    match parts.next().unwrap_or("") {
        "PING" if parts.next().is_none() => {
            let _ = writeln!(stream, "OK E1-WIFI/{VERSION}");
        }
        "LIST" if parts.next().is_none() => match list_json(config, state) {
            Ok(body) => {
                let _ = writeln!(stream, "OK {}", body.len());
                let _ = stream.write_all(body.as_bytes());
            }
            Err(error) => {
                let _ = writeln!(stream, "ERR {}", safe_wire_error(&error));
            }
        },
        #[cfg(any(target_os = "linux", all(unix, test)))]
        verb @ ("CLOCK" | "CLOCK_UNDO")
            if !allow_legacy && config.transport == TransportMode::Tls =>
        {
            match telemetry::change(config, state, verb, parts) {
                Ok(receipt) => {
                    let _ = writeln!(stream, "OK {verb} {receipt}");
                }
                Err(reason) => {
                    let _ = writeln!(stream, "ERR CLOCK {reason}");
                }
            }
        }
        "GET" => match parse_positive_id(parts.next()) {
            Some(id) if parts.next().is_none() => {
                if let Err(error) = send_recording(&mut stream, config, id) {
                    let _ = writeln!(stream, "ERR {}", safe_wire_error(&error));
                }
            }
            _ => {
                let _ = stream.write_all(b"ERR invalid recording id\n");
            }
        },
        "STAT" => match parse_positive_id(parts.next()) {
            Some(id) if parts.next().is_none() => {
                if let Err(error) = stat_recording(&mut stream, config, id) {
                    let _ = writeln!(stream, "ERR {}", safe_wire_error(&error));
                }
            }
            _ => {
                let _ = stream.write_all(b"ERR invalid recording id\n");
            }
        },
        "GET_RANGE" => match parse_range_args(parts) {
            Some((id, offset, digest)) => {
                if let Err(error) = send_recording_range(&mut stream, config, id, offset, digest) {
                    let _ = writeln!(stream, "ERR {}", safe_wire_error(&error));
                }
            }
            None => {
                let _ = stream.write_all(b"ERR invalid recording range\n");
            }
        },
        #[cfg(any(target_os = "linux", all(unix, test)))]
        "TRASH" if !allow_legacy && config.transport == TransportMode::Tls => {
            match parse_range_args(parts)
                .filter(|(_, size, _)| (1..=MAX_TRASH_BYTES).contains(size))
            {
                Some((id, size, digest)) => {
                    match trash_recording(config, state, id, size, digest) {
                        Ok(()) => {
                            let _ = writeln!(stream, "OK TRASHED {id} {size} {digest}");
                        }
                        Err(error) => {
                            let _ = writeln!(stream, "ERR {error}");
                        }
                    }
                }
                None => {
                    let _ = writeln!(
                        stream,
                        "ERR {}",
                        trash::TrashRejection::InvalidRequest.response()
                    );
                }
            }
        }
        mode @ ("MIC" | "MIC_DVI4")
            if parts.next().is_none() && (mode == "MIC" || !allow_legacy) =>
        {
            if let Err(error) =
                stream_microphone(&mut stream, &control, config, state, mode == "MIC_DVI4")
            {
                let _ = writeln!(stream, "ERR {}", safe_wire_error(&error));
            }
        }
        "MIC_STOP" if parts.next().is_none() => {
            stop_microphone(state);
            let _ = stream.write_all(b"OK microphone stopped\n");
        }
        "KEYS" if parts.next().is_none() => {
            let _ = control.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = control.set_write_timeout(Some(Duration::from_secs(2)));
            if let Err(error) = keys::serve(&mut stream, &state.running) {
                let _ = writeln!(stream, "ERR {}", safe_wire_error(&error));
            }
        }
        "STOP" if parts.next().is_none() => match request_stop(config, state) {
            Ok(()) => {
                let _ = stream.write_all(b"OK service stopping\n");
            }
            Err(error) => {
                let _ = writeln!(stream, "ERR {}", safe_wire_error(&error));
            }
        },
        _ => {
            let _ = stream.write_all(b"ERR unsupported command\n");
        }
    }
    let _ = stream.flush();
}

fn authenticate<T: Read + Write>(
    first: &str,
    reader: &mut BufReader<T>,
    token: &str,
    allow_legacy: bool,
) -> bool {
    if let Some(client_nonce) = first
        .strip_prefix("HELLO2 ")
        .and_then(|line| line.strip_suffix('\n'))
    {
        if protocol::decode_hex(client_nonce).is_none() {
            return false;
        }
        let Some(key) = protocol::decode_hex(token) else {
            return false;
        };
        let Ok(server_nonce) = protocol::nonce() else {
            return false;
        };
        let server_proof =
            protocol::proof(&key, &format!("server\n{client_nonce}\n{server_nonce}\n"));
        if writeln!(reader.get_mut(), "CHALLENGE2 {server_nonce} {server_proof}").is_err()
            || reader.get_mut().flush().is_err()
        {
            return false;
        }
        let Ok(response) = read_line_limited(reader) else {
            return false;
        };
        let Some(client_proof) = response
            .strip_prefix("AUTH2 ")
            .and_then(|line| line.strip_suffix('\n'))
        else {
            return false;
        };
        return protocol::verify(
            &key,
            &format!("client\n{client_nonce}\n{server_nonce}\n"),
            client_proof,
        );
    }
    // Compatibility only for already deployed private-network prototype clients.
    allow_legacy && constant_time_eq(first.trim().strip_prefix("AUTH ").unwrap_or(""), token)
}

fn read_line_limited(reader: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    let size = reader.take((MAX_LINE + 1) as u64).read_line(&mut line)?;
    if size == 0 || size > MAX_LINE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid request line",
        ));
    }
    Ok(line)
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.as_bytes()
        .iter()
        .zip(right.as_bytes())
        .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

fn safe_wire_error(error: &str) -> String {
    error
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || " ._-".contains(character) {
                character
            } else {
                ' '
            }
        })
        .take(180)
        .collect()
}

fn parse_positive_id(value: Option<&str>) -> Option<i64> {
    let id = value?.parse::<i64>().ok()?;
    (id > 0).then_some(id)
}

fn parse_range_args<'a>(mut parts: impl Iterator<Item = &'a str>) -> Option<(i64, u64, &'a str)> {
    let id = parse_positive_id(parts.next())?;
    let raw_offset = parts.next()?;
    if raw_offset.is_empty() || !raw_offset.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let offset = raw_offset.parse::<u64>().ok()?;
    let digest = parts.next()?;
    protocol::decode_hex(digest)?;
    if parts.next().is_some() {
        return None;
    }
    Some((id, offset, digest))
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn trash_recording(
    config: &Config,
    state: &State,
    id: i64,
    size: u64,
    digest: &str,
) -> Result<(), &'static str> {
    let _recording = state
        .recording_io
        .try_lock()
        .map_err(|_| trash::TrashRejection::Busy.response())?;
    if !state.running.load(Ordering::Acquire) || state.mic_running.load(Ordering::Acquire) {
        return Err(trash::TrashRejection::Busy.response());
    }
    trash::move_recording_with_outcome(config, id, size, digest)
}

fn query_rows(config: &Config, sql: &str) -> Result<Vec<Vec<String>>, String> {
    let output = Command::new("/usr/bin/sqlite3")
        .arg("-readonly")
        .arg("-csv")
        .arg(&config.database)
        .arg(sql)
        .output()
        .map_err(|error| format!("sqlite3 failed: {error}"))?;
    if !output.status.success() {
        return Err("recording index query failed".into());
    }
    Ok(parse_csv(&String::from_utf8_lossy(&output.stdout))
        .into_iter()
        .filter(|row| !row.is_empty())
        .collect::<Vec<_>>())
}

fn parse_csv(input: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = input.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => {
                row.push(std::mem::take(&mut field));
            }
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                if !(row.len() == 1 && row[0].is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            '\r' if !quoted => {}
            _ => field.push(character),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

fn recordings(config: &Config) -> Result<Vec<Recording>, String> {
    let columns =
        "id,createTime,playbackPath,waveFormDuration,newState,storageType,downloadState,titleName";
    let sql = format!("SELECT {columns} FROM record_table ORDER BY id");
    Ok(query_rows(config, &sql)?
        .into_iter()
        .filter_map(|row| {
            if row.len() != 8 {
                return None;
            }
            Some(Recording {
                id: row[0].parse().ok()?,
                title: row[7].clone(),
                created: row[1].clone(),
                path: row[2].clone(),
                duration: row[3].parse().unwrap_or(0),
                new_state: row[4].parse().unwrap_or(0),
                storage_type: row[5].parse().unwrap_or(-1),
            })
        })
        .collect::<Vec<_>>())
}

fn recorder_status(address: &str, capacity: &str) -> String {
    let address = address.trim().to_ascii_uppercase();
    let mut fields = String::new();
    if address.len() == 17
        && address != "00:00:00:00:00:00"
        && address != "FF:FF:FF:FF:FF:FF"
        && address
            .split(':')
            .all(|part| part.len() == 2 && part.bytes().all(|v| v.is_ascii_hexdigit()))
    {
        fields.push_str(&format!("\"bluetoothAddress\":\"{address}\","));
    }
    if let Ok(percent @ 0..=100) = capacity.trim().parse::<u8>() {
        fields.push_str(&format!("\"battery\":{percent},"));
    }
    fields
}

fn list_json(config: &Config, _state: &State) -> Result<String, String> {
    let rows = recordings(config)?;
    let completed = rows.iter().filter(|row| row.new_state == 1).count();
    let local = rows.iter().filter(|row| row.storage_type == 0).count();
    let mut body = format!(
        "{{\"count\":{},\"completed\":{},\"local\":{},{}{}\"items\":[",
        rows.len(),
        completed,
        local,
        if cfg!(any(target_os = "linux", all(unix, test))) && config.transport == TransportMode::Tls
        {
            "\"trashSupported\":true,"
        } else {
            ""
        },
        if config.transport == TransportMode::Tls {
            let status = recorder_status(
                &fs::read_to_string("/sys/class/bluetooth/hci0/address").unwrap_or_default(),
                &fs::read_to_string("/sys/class/power_supply/battery/capacity").unwrap_or_default(),
            );
            #[cfg(any(target_os = "linux", all(unix, test)))]
            let status = {
                let mut fields = status;
                telemetry::append(&mut fields, config, _state);
                fields
            };
            status
        } else {
            String::new()
        }
    );
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            body.push(',');
        }
        let source_filename = Path::new(&row.path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let complete = row.new_state == 1;
        let is_local = row.storage_type == 0;

        let filename = recording_names::export_filename(&row.title, source_filename);
        let file_bytes = safe_record_path(config, &row.path)
            .and_then(|path| {
                fs::metadata(path)
                    .map_err(|_| "".into())
                    .map(|meta| if meta.is_file() { meta.len() } else { 0 })
            })
            .unwrap_or(0);
        let selectable = complete && is_local && !source_filename.is_empty() && file_bytes > 0;
        body.push_str(&format!(
            "{{\"id\":{},\"filename\":\"{}\",\"created\":\"{}\",\"durationSeconds\":{},\"completed\":{},\"local\":{},\"recordingState\":\"{}\",\"selectable\":{},\"sizeBytes\":{},\"sourcePath\":\"{}\"}}",
            row.id,
            json_escape(&filename),
            json_escape(&row.created),
            row.duration.max(0),
            complete,
            is_local,
            if complete { "已结束" } else { "未结束" },
            selectable,
            file_bytes,
            json_escape(&row.path)
        ));
    }
    body.push_str("]}");
    Ok(body)
}

fn json_escape(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            value if value.is_control() => output.push(' '),
            value => output.push(value),
        }
    }
    output
}

fn recording_source_path(config: &Config, id: i64) -> Result<PathBuf, String> {
    let sql = format!(
        "SELECT id,createTime,playbackPath,waveFormDuration,newState,storageType,downloadState FROM record_table WHERE id={id} LIMIT 1"
    );
    let row = query_rows(config, &sql)?
        .into_iter()
        .next()
        .ok_or("recording not found")?;
    if row.len() != 7 || row[0].parse::<i64>().ok() != Some(id) {
        return Err("recording index is invalid".into());
    }
    if row[4] != "1" || row[5] != "0" {
        return Err("recording is not completed local audio".into());
    }
    let source = safe_record_path(config, &row[2])?;
    if is_open(&source) {
        return Err("recording is still open on E1".into());
    }
    Ok(source)
}

fn recording_snapshot(source: &Path) -> Result<(u64, String), String> {
    let before = fs::metadata(source).map_err(|_| "recording file is unavailable")?;
    if !before.is_file() || before.len() == 0 {
        return Err("recording file is empty or unavailable".into());
    }
    let digest = sha256(source)?;
    let after = fs::metadata(source).map_err(|_| "recording file changed during checksum")?;
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return Err("recording file changed during checksum".into());
    }
    Ok((before.len(), digest))
}

fn stat_recording(stream: &mut impl Write, config: &Config, id: i64) -> Result<(), String> {
    let source = recording_source_path(config, id)?;
    let (size, digest) = recording_snapshot(&source)?;
    writeln!(stream, "OK {size} {digest}").map_err(|_| "connection closed".into())
}

fn send_recording(stream: &mut impl Write, config: &Config, id: i64) -> Result<(), String> {
    let source = recording_source_path(config, id)?;
    send_recording_source(stream, &source, None)
}

fn send_recording_range(
    stream: &mut impl Write,
    config: &Config,
    id: i64,
    offset: u64,
    digest: &str,
) -> Result<(), String> {
    let source = recording_source_path(config, id)?;
    send_recording_source(stream, &source, Some((offset, digest)))
}

fn send_recording_source(
    stream: &mut impl Write,
    source: &Path,
    range: Option<(u64, &str)>,
) -> Result<(), String> {
    let (size, digest) = recording_snapshot(source)?;
    let offset = range.map(|(offset, _)| offset).unwrap_or(0);
    if offset > size {
        return Err("invalid recording range".into());
    }
    if let Some((_, expected_digest)) = range {
        if expected_digest != digest {
            return Err("recording version changed".into());
        }
    }
    let mut input = File::open(source).map_err(|_| "recording file could not be opened")?;
    input
        .seek(SeekFrom::Start(offset))
        .map_err(|_| "recording seek failed")?;
    if range.is_some() {
        writeln!(stream, "OK {size} {digest} {offset}").map_err(|_| "connection closed")?;
    } else {
        writeln!(stream, "OK {size} {digest}").map_err(|_| "connection closed")?;
    }
    let copied = io::copy(&mut input.take(size - offset), stream)
        .map_err(|_| "connection closed during download")?;
    if copied != size - offset {
        return Err("recording length changed during download".into());
    }
    let after = recording_snapshot(source)?;
    if after != (size, digest) {
        return Err("recording changed during download".into());
    }
    Ok(())
}

fn safe_record_path(config: &Config, value: &str) -> Result<PathBuf, String> {
    if !value.starts_with("/sdcard/") || value.contains("/../") || value.ends_with("/..") {
        return Err("recording path is outside the E1 audio area".into());
    }
    // /sdcard is the recorder DB alias. Resolve against the configured
    // storage root and reject absolute suffixes or symlink escapes.
    let relative = Path::new(&value["/sdcard/".len()..]);
    if relative.is_absolute() {
        return Err("invalid recording path".into());
    }
    let source = config
        .recording_root
        .join(relative)
        .canonicalize()
        .map_err(|_| "recording path is unavailable")?;
    let root = config
        .recording_root
        .canonicalize()
        .map_err(|_| "recording directory is unavailable")?;
    if !source.starts_with(&root) {
        return Err("recording path is outside the E1 audio area".into());
    }
    Ok(source)
}

fn is_open(path: &Path) -> bool {
    let wanted = path.to_string_lossy();
    let processes = match fs::read_dir("/proc") {
        Ok(items) => items,
        Err(_) => return false,
    };
    for process in processes.flatten() {
        if !process
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|byte| byte.is_ascii_digit())
        {
            continue;
        }
        let descriptors = match fs::read_dir(process.path().join("fd")) {
            Ok(items) => items,
            Err(_) => continue,
        };
        for descriptor in descriptors.flatten() {
            if fs::read_link(descriptor.path())
                .is_ok_and(|target| target.to_string_lossy() == wanted)
            {
                return true;
            }
        }
    }
    false
}

fn sha256(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut input = File::open(path).map_err(|_| "recording checksum failed")?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let size = input
            .read(&mut buffer)
            .map_err(|_| "recording checksum failed")?;
        if size == 0 {
            break;
        }
        hasher.update(&buffer[..size]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

struct CaptureGuard<'a> {
    child: Child,
    state: &'a State,
}
impl Drop for CaptureGuard<'_> {
    fn drop(&mut self) {
        terminate_child(&mut self.child);
        if let Ok(mut socket) = self.state.mic_socket.lock() {
            *socket = None;
        }
        self.state.mic_pid.store(0, Ordering::Release);
        self.state.mic_running.store(false, Ordering::Release);
    }
}

fn stream_microphone(
    stream: &mut impl Write,
    control: &e1_tls::Socket,
    config: &Config,
    state: &State,
    compact: bool,
) -> Result<(), String> {
    // A clock syscall holds both locks briefly. Let MIC wait for it instead
    // of reporting a maintenance failure for a fresh voice request.
    #[cfg(any(target_os = "linux", all(unix, test)))]
    let correction = state.correction.lock().map_err(|_| "clock unavailable")?;
    // TRASH and capture claim the same gate before checking or opening audio.
    let _recording = state.recording_io.try_lock().map_err(|_| {
        if state.mic_running.load(Ordering::Acquire) {
            "microphone is already running"
        } else {
            "recording maintenance is in progress"
        }
    })?;
    if state
        .mic_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("microphone is already running".into());
    }
    #[cfg(any(target_os = "linux", all(unix, test)))]
    drop(correction);
    let child = match Command::new(&config.arecord)
        .args([
            "-q",
            "-D",
            &config.mic_device,
            "-t",
            "raw",
            "-f",
            "S16_LE",
            "-c",
            "1",
            "-r",
            "16000",
            "--period-time=20000",
            "--buffer-time=80000",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            state.mic_running.store(false, Ordering::Release);
            return Err("could not start E1 PDM capture".into());
        }
    };
    state.mic_pid.store(child.id() as i32, Ordering::Release);
    let mut capture = CaptureGuard { child, state };
    if let Ok(mut socket) = state.mic_socket.lock() {
        *socket = Some(
            control
                .try_clone()
                .map_err(|_| "cannot track capture connection")?,
        );
    }
    control
        .set_write_timeout(Some(Duration::from_millis(1500)))
        .map_err(|_| "capture timeout unavailable")?;
    let mut source = capture
        .child
        .stdout
        .take()
        .ok_or("capture stream unavailable")?;
    let mut buffer = [0_u8; 1280];
    let mut packets = e1_voice::Packetizer::default();
    let mut filled = 0;
    let mut started = false;
    loop {
        // Only the first reply is text. Never append an error string to PCM after OK.
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let mut fd = libc::pollfd {
                fd: source.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: fd remains owned by source and the array contains one entry.
            let ready = unsafe { libc::poll(&mut fd, 1, if started { 1500 } else { 800 }) };
            if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if ready <= 0 {
                break;
            }
        }
        // Pipes may split a 20 ms block. Poll each fragment so even a
        // truncated capture can be stopped within the same bounded time.
        let limit = if compact {
            e1_voice::PCM_BYTES
        } else {
            buffer.len()
        };
        let size = match source.read(&mut buffer[filled..limit]) {
            Ok(0) => break,
            Ok(size) => size,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        filled += size;
        if compact && filled < e1_voice::PCM_BYTES {
            continue;
        }
        if !started {
            let header: &[u8] = if compact {
                b"OK DVI4 16000 1 320\n"
            } else {
                b"OK PCM S16_LE 16000 1\n"
            };
            if stream.write_all(header).is_err() {
                return Ok(());
            }
            started = true;
        }
        let result = if compact {
            packets.push(stream, buffer[..e1_voice::PCM_BYTES].try_into().unwrap())
        } else {
            stream
                .write_all(&buffer[..filled])
                .and_then(|_| stream.flush())
        };
        if result.is_err() {
            return Ok(());
        }
        filled = 0;
    }
    if started {
        if compact {
            let _ = packets.flush(stream);
        }
        Ok(())
    } else {
        Err("capture produced no audio".into())
    }
}

fn stop_microphone(state: &State) {
    if let Ok(socket) = state.mic_socket.lock() {
        if let Some(socket) = socket.as_ref() {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
    let pid = state.mic_pid.load(Ordering::Acquire);
    if pid > 0 {
        #[cfg(unix)]
        unsafe {
            let _ = kill(pid, 15);
        }
    }
}

fn terminate_child(child: &mut Child) {
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
}

fn cleanup_agent_files(config: &Config) {
    if config.lifecycle == Lifecycle::Persistent {
        return;
    }
    let Some(directory) = config.token_file.parent() else {
        return;
    };
    let Some(name) = directory.file_name().and_then(|value| value.to_str()) else {
        return;
    };
    if !name.starts_with(".e1-local-agent-")
        || !name[".e1-local-agent-".len()..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return;
    }
    let _ = fs::remove_file(&config.token_file);
    if let Ok(executable) = std::env::current_exe() {
        if executable.parent() == Some(directory) {
            let _ = fs::remove_file(executable);
        }
    }
    let _ = fs::remove_file(directory.join("agent.log"));
    let _ = fs::remove_file(directory.join("pid"));
    let _ = fs::remove_dir(directory);
}

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
    fn signal(number: i32, handler: usize) -> usize;
}
#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn setsockopt(
        fd: i32,
        level: i32,
        option: i32,
        value: *const std::ffi::c_void,
        length: u32,
    ) -> i32;
}

#[cfg(test)]
mod protocol_tests;

#[cfg(test)]
mod lifecycle_tests;

#[cfg(test)]
mod recording_tests;

#[cfg(test)]
mod transport_tests;
