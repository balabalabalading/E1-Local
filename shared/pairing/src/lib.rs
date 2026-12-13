//! Per-explicit-pairing certificate issuance. No files, configuration, device
//! operations, or CA signing-key export are performed by this crate.
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

pub mod schema;
pub use schema::{MAX_CA_DER_BYTES, encode_ca, validate_peer};

pub const NOT_BEFORE_SKEW: Duration = Duration::from_secs(300);
/// Fixed 3650 days, deliberately not a calendar-year calculation.
pub const VALIDITY: Duration = Duration::from_secs(3650 * 86400);
pub const MIN_CLOCK_UNIX_SECONDS: u64 = 1_577_836_800; // 2020-01-01 UTC
pub const MAX_CLOCK_UNIX_SECONDS: u64 = 4_102_444_800; // 2100-01-01 UTC
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    InvalidFingerprint,
    ClockOutOfRange,
    Generation(rcgen::Error),
    InvalidPeer(&'static str),
    Tls(e1_tls::Error),
}
impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFingerprint => formatter.write_str(
                "Device fingerprint must be exactly 64 lowercase hexadecimal characters",
            ),
            Self::ClockOutOfRange => {
                formatter.write_str("Pairing clock must be between 2020-01-01 and 2100-01-01 UTC")
            }
            Self::Generation(error) => {
                write!(formatter, "Pairing certificate generation failed: {error}")
            }
            Self::InvalidPeer(message) => {
                write!(formatter, "Invalid public pairing fields: {message}")
            }
            Self::Tls(error) => write!(formatter, "Invalid pairing trust certificate: {error}"),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Generation(error) => Some(error),
            Self::Tls(error) => Some(error),
            _ => None,
        }
    }
}
impl From<rcgen::Error> for Error {
    fn from(error: rcgen::Error) -> Self {
        Self::Generation(error)
    }
}
impl From<e1_tls::Error> for Error {
    fn from(error: e1_tls::Error) -> Self {
        Self::Tls(error)
    }
}

/// One freshly issued pairing. No Debug, Serialize or Clone implementation.
/// Public certificates/name/times may be copied into public host metadata.
/// The private leaf PKCS#8 bytes are borrowed explicitly, and their own Vec is
/// zeroized on drop. No guarantee is made about rcgen/ring internal allocations.
pub struct PairingMaterial {
    pub ca_der: Vec<u8>,
    pub leaf_der: Vec<u8>,
    pub server_name: String,
    pub not_before_unix: u64,
    pub not_after_unix: u64,
    server_pkcs8: Zeroizing<Vec<u8>>,
}
impl PairingMaterial {
    pub fn server_pkcs8(&self) -> &[u8] {
        self.server_pkcs8.as_slice()
    }
}

/// Issue an independent CA and distinct leaf key for an explicit USB pairing.
/// `now` comes from the caller's validated host clock, never an E1 RTC fallback.
/// Repeated calls intentionally create new trust/key material for the same name;
/// idempotent installers must reuse existing material instead of calling again.
pub fn issue(fingerprint: &str, now: SystemTime) -> Result<PairingMaterial> {
    let server_name = derived_name(fingerprint)?;
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::ClockOutOfRange)?
        .as_secs();
    if !(MIN_CLOCK_UNIX_SECONDS..=MAX_CLOCK_UNIX_SECONDS).contains(&now) {
        return Err(Error::ClockOutOfRange);
    }
    let not_before_unix = now - NOT_BEFORE_SKEW.as_secs();
    let not_after_unix = now
        .checked_add(VALIDITY.as_secs())
        .ok_or(Error::ClockOutOfRange)?;
    let not_before = time::OffsetDateTime::from_unix_timestamp(not_before_unix as i64)
        .map_err(|_| Error::ClockOutOfRange)?;
    let not_after = time::OffsetDateTime::from_unix_timestamp(not_after_unix as i64)
        .map_err(|_| Error::ClockOutOfRange)?;

    let ca_key = KeyPair::generate()?;
    let mut ca_params = CertificateParams::new(Vec::<String>::new())?;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    ca_params.not_before = not_before;
    ca_params.not_after = not_after;
    ca_params.distinguished_name = DistinguishedName::new();
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "E1 per-device pairing CA");
    let ca = ca_params.self_signed(&ca_key)?;

    let leaf_key = KeyPair::generate()?;
    let mut leaf_params = CertificateParams::new(vec![server_name.clone()])?;
    leaf_params.is_ca = IsCa::ExplicitNoCa;
    leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf_params.not_before = not_before;
    leaf_params.not_after = not_after;
    leaf_params.distinguished_name = DistinguishedName::new();
    leaf_params
        .distinguished_name
        .push(DnType::CommonName, server_name.clone());
    let leaf = leaf_params.signed_by(&leaf_key, &ca, &ca_key)?;
    // Only the server leaf key is serialized. ca_key stays local, is never
    // returned/persisted, and is dropped after this one issuance.
    let server_pkcs8 = Zeroizing::new(leaf_key.serialize_der());
    Ok(PairingMaterial {
        ca_der: ca.der().to_vec(),
        leaf_der: leaf.der().to_vec(),
        server_name,
        not_before_unix,
        not_after_unix,
        server_pkcs8,
    })
}

fn derived_name(fingerprint: &str) -> Result<String> {
    if fingerprint.len() != 64
        || !fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(Error::InvalidFingerprint);
    }
    Ok(format!("e1-{}.local", &fingerprint[..32]))
}
