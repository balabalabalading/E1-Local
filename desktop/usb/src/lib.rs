//! Native E1 USB primitives. Nothing enumerates, opens, or writes a device until
//! the caller explicitly invokes the corresponding operation.
pub use rsadb::auth::HostKey;
use rsadb::services::sync::{SyncClient, SyncFeatures};
use rsadb::{Channel, Session, auth, transport::usb};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

mod probe;
pub use probe::{ProbeStatus, probe_e1};

pub const VENDOR_ID: u16 = 0x2207;
pub const PRODUCT_ID: u16 = 0x0011;
const MAX_SHELL_BYTES: usize = 8 * 1024 * 1024;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    NoDevice,
    MultipleDevices,
    WrongDevice,
    MissingSerial,
    InvalidInput(&'static str),
    Key,
    Unauthorized,
    Io(io::Error),
    Adb(String),
    Timeout,
    RemoteFailure,
    OutputTooLarge,
    Random,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDevice => f.write_str("No matching E1 ADB device is attached"),
            Self::MultipleDevices => {
                f.write_str("Multiple E1 devices are attached; select a serial")
            }
            Self::WrongDevice => f.write_str("The selected USB device is not an E1"),
            Self::MissingSerial => {
                f.write_str("E1 has no usable USB serial; pairing is unavailable")
            }
            Self::InvalidInput(message) => f.write_str(message),
            Self::Key => {
                f.write_str("Cannot read the explicit ADB private key; existing key was preserved")
            }
            Self::Unauthorized => f.write_str("The E1 has not authorized this host's ADB key"),
            Self::Io(error) => write!(f, "USB local file operation failed: {error}"),
            Self::Adb(message) => write!(f, "ADB operation failed: {message}"),
            Self::Timeout => {
                f.write_str("USB operation timed out; check E1 authorization and connection")
            }
            Self::RemoteFailure => f.write_str("Remote command did not return its success marker"),
            Self::OutputTooLarge => f.write_str("Remote shell output exceeded 8 MiB"),
            Self::Random => f.write_str("Cannot generate a USB command success marker"),
        }
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
impl From<rsadb::Error> for Error {
    fn from(error: rsadb::Error) -> Self {
        match error {
            rsadb::Error::Unauthorized => Self::Unauthorized,
            _ => Self::Adb(error.to_string()),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceDescriptor {
    pub serial: String,
    pub vendor_id: u16,
    pub product_id: u16,
}
impl DeviceDescriptor {
    pub fn is_e1(&self) -> bool {
        self.vendor_id == VENDOR_ID && self.product_id == PRODUCT_ID
    }
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.serial)
    }
}
pub fn fingerprint(serial: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"SogouE1\0");
    hash.update(serial.as_bytes());
    format!("{:x}", hash.finalize())
}

/// Select exactly one E1, or exactly one E1 matching the explicit serial. A
/// serial matching another USB type never permits opening it.
pub fn select_e1(devices: &[DeviceDescriptor], serial: Option<&str>) -> Result<DeviceDescriptor> {
    let eligible: Vec<_> = devices
        .iter()
        .filter(|device| device.is_e1() && serial.is_none_or(|value| device.serial == value))
        .collect();
    match eligible.as_slice() {
        [] if serial
            .is_some_and(|value| devices.iter().any(|d| d.serial == value && !d.is_e1())) =>
        {
            Err(Error::WrongDevice)
        }
        [] => Err(Error::NoDevice),
        [one] if one.serial.is_empty() => Err(Error::MissingSerial),
        [one] => Ok((*one).clone()),
        _ => Err(Error::MultipleDevices),
    }
}

fn descriptor(native: &usb::UsbDeviceInfo) -> DeviceDescriptor {
    DeviceDescriptor {
        serial: native.serial().unwrap_or_default().to_owned(),
        vendor_id: native.vendor_id(),
        product_id: native.product_id(),
    }
}
/// Enumerate only E1 devices exposing an ADB interface. Does not open or claim.
pub async fn enumerate(timeout: Duration) -> Result<Vec<DeviceDescriptor>> {
    bounded(timeout, async {
        Ok(usb::list()
            .await?
            .iter()
            .map(descriptor)
            .filter(DeviceDescriptor::is_e1)
            .collect())
    })
    .await
}

/// Read exactly the supplied private key, never a fallback/default key path.
pub fn read_key(private_path: &Path) -> Result<HostKey> {
    if fs::symlink_metadata(private_path)
        .map_err(|_| Error::Key)?
        .file_type()
        .is_symlink()
    {
        return Err(Error::Key);
    }
    let paths = auth::KeyPaths {
        private: private_path.to_owned(),
        public: private_path.with_extension("pub"),
    };
    auth::read_key(&paths, "e1-local@desktop").map_err(|_| Error::Key)
}

/// Explicit local-only key initialization. A raced or existing key is loaded,
/// never replaced. The public line is generated in memory for ADB authorization;
/// no separate public-key file needs to be written.
pub fn load_or_create_key(private_path: &Path) -> Result<HostKey> {
    match fs::symlink_metadata(private_path) {
        Ok(_) => return read_key(private_path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if let Some(parent) = private_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let key = HostKey::generate("e1-local@desktop").map_err(|_| Error::Key)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = match options.open(private_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return read_key(private_path);
        }
        Err(error) => return Err(error.into()),
    };
    file.write_all(key.to_pem().map_err(|_| Error::Key)?.as_bytes())?;
    file.sync_all()?;
    Ok(key)
}

/// Single-quote one complete shell argument; no local shell is used by USB APIs.
pub fn shell_quote(value: &str) -> Result<String> {
    if value.contains('\0') {
        return Err(Error::InvalidInput("Shell arguments cannot contain NUL"));
    }
    Ok(format!("'{}'", value.replace('\'', "'\"'\"'")))
}

/// A random success marker proves successful command completion even on legacy
/// ADB shell services without a remote exit-status frame. Not Debug/Serialize.
pub struct CheckedCommand {
    script: String,
    marker: String,
}
impl CheckedCommand {
    pub fn new(command: &str) -> Result<Self> {
        let quoted = shell_quote(command)?;
        let mut random = [0; 24];
        getrandom::fill(&mut random).map_err(|_| Error::Random)?;
        let marker = format!(
            "E1_USB_OK_{}",
            random
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        // A separate shell process avoids conditional-list suppression of `-e`.
        let script = format!(
            "/bin/sh -eu -c {quoted}\ne1_result=$?\nif [ \"$e1_result\" -eq 0 ]; then printf '\\n{marker}\\n'; fi\nexit \"$e1_result\""
        );
        Ok(Self { script, marker })
    }
    pub fn script(&self) -> &str {
        &self.script
    }
    pub fn parse_output(&self, output: &[u8]) -> Result<Vec<u8>> {
        for suffix in [
            format!("\r\n{}\r\n", self.marker),
            format!("\n{}\n", self.marker),
        ] {
            if let Some(body) = output.strip_suffix(suffix.as_bytes()) {
                return Ok(body.to_vec());
            }
        }
        Err(Error::RemoteFailure)
    }
}

fn validate_timeout(timeout: Duration) -> Result<()> {
    if timeout.is_zero() || timeout > Duration::from_secs(300) {
        return Err(Error::InvalidInput(
            "USB timeout must be positive and at most 300 seconds",
        ));
    }
    Ok(())
}
async fn bounded<T>(timeout: Duration, operation: impl Future<Output = Result<T>>) -> Result<T> {
    validate_timeout(timeout)?;
    tokio::time::timeout(timeout, operation)
        .await
        .map_err(|_| Error::Timeout)?
}

/// Owns one authenticated direct ADB session. Dropping it stops background I/O.
pub struct UsbSession {
    session: Session,
    device: DeviceDescriptor,
}
impl UsbSession {
    /// Reads an already-initialized key. The whole USB open/auth operation is
    /// bounded, including waiting for the user to accept the key on E1.
    pub async fn connect(
        device: &DeviceDescriptor,
        private_key: &Path,
        auth_wait: Duration,
    ) -> Result<Self> {
        if !device.is_e1() {
            return Err(Error::WrongDevice);
        }
        if device.serial.is_empty() {
            return Err(Error::MissingSerial);
        }
        validate_timeout(auth_wait)?;
        let key = read_key(private_key)?;
        bounded(auth_wait, async {
            let devices = usb::list().await?;
            let descriptors: Vec<_> = devices.iter().map(descriptor).collect();
            let selected = select_e1(&descriptors, Some(&device.serial))?;
            let native = devices
                .iter()
                .find(|native| descriptor(native) == selected)
                .ok_or(Error::NoDevice)?;
            let transport = usb::open(native).await?;
            let session = Session::connect(transport, &key, auth_wait).await?;
            Ok(Self {
                session,
                device: selected,
            })
        })
        .await
    }
    pub fn device(&self) -> &DeviceDescriptor {
        &self.device
    }
    pub fn close(&self) {
        self.session.close();
    }
    /// Uses legacy `shell:` for deterministic merged output and requires the
    /// random completion marker. Output is bounded; timed-out streams are dropped.
    pub async fn shell_checked(&self, command: &str, timeout: Duration) -> Result<Vec<u8>> {
        let checked = CheckedCommand::new(command)?;
        bounded(timeout, async {
            let mut channel = self
                .session
                .open_stream(&format!("shell:{}", checked.script()))
                .await?;
            let mut output = Vec::new();
            while let Some(chunk) = channel.recv().await? {
                if output.len().saturating_add(chunk.len()) > MAX_SHELL_BYTES {
                    return Err(Error::OutputTooLarge);
                }
                output.extend_from_slice(&chunk);
            }
            channel.close().await?;
            checked.parse_output(&output)
        })
        .await
    }
    /// Low-level sync push, not a transaction or installer. Caller must select
    /// and verify a new staging path before calling and verify its hash after.
    /// No shell interpolation is used. Only explicit absolute paths are accepted.
    pub async fn push_file(
        &self,
        local: &Path,
        remote: &str,
        permissions: u32,
        timeout: Duration,
    ) -> Result<()> {
        if !remote.starts_with('/')
            || remote.contains(['\0', '\n', '\r', ','])
            || permissions & !0o777 != 0
        {
            return Err(Error::InvalidInput(
                "Invalid explicit push path or file permissions",
            ));
        }
        bounded(timeout, async {
            let file = tokio::fs::File::open(local).await?;
            if !file.metadata().await?.is_file() {
                return Err(Error::InvalidInput("Push source must be a regular file"));
            }
            let channel = self.session.open_stream("sync:").await?;
            let features = SyncFeatures::from_features(&self.session.banner().features);
            let mut sync = SyncClient::new(channel, features);
            sync.push(remote, 0o100000 | permissions, 0, file).await?;
            sync.quit().await?;
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn pending_operation_has_a_real_deadline() {
        let result: Result<()> = bounded(Duration::from_millis(10), std::future::pending()).await;
        assert!(matches!(result, Err(Error::Timeout)));
        assert!(matches!(
            bounded(Duration::ZERO, async { Ok(()) }).await,
            Err(Error::InvalidInput(_))
        ));
    }
    #[test]
    fn invalid_existing_key_is_never_overwritten() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("explicit-key");
        fs::write(&path, b"existing key bytes").unwrap();
        assert!(matches!(load_or_create_key(&path), Err(Error::Key)));
        assert_eq!(fs::read(&path).unwrap(), b"existing key bytes");
    }
    #[test]
    fn explicit_key_creation_is_reused_without_touching_a_public_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("custom-private");
        let public = directory.path().join("custom-private.pub");
        fs::write(&public, b"leave this public file alone").unwrap();
        let first = load_or_create_key(&path).unwrap();
        let original = fs::read(&path).unwrap();
        let again = load_or_create_key(&path).unwrap();
        assert_eq!(
            first.public_key_line().unwrap(),
            again.public_key_line().unwrap()
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read(public).unwrap(), b"leave this public file alone");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
