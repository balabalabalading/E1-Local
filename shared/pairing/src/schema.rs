//! Public peer-field encoding shared by installer/config consumers. This does
//! not decide protocol versions or accept mixed legacy/TLS schemas.
use crate::{Error, Result, derived_name};
use base64::{Engine, engine::general_purpose::STANDARD};

pub const MAX_CA_DER_BYTES: usize = 16 * 1024;
const MAX_CA_BASE64_BYTES: usize = MAX_CA_DER_BYTES.div_ceil(3) * 4;

/// Standard padded base64 for a public CA certificate; contains no private key.
pub fn encode_ca(ca_der: &[u8]) -> String {
    STANDARD.encode(ca_der)
}

/// Validate canonical public pairing fields without I/O or network operations.
/// Only the supplied certificate is parsed as a root; no system roots are read.
pub fn validate_peer(fingerprint: &str, ca_base64: &str, server_name: &str) -> Result<Vec<u8>> {
    if server_name != derived_name(fingerprint)? {
        return Err(Error::InvalidPeer(
            "server name must exactly match the fingerprint-derived stable name",
        ));
    }
    if ca_base64.len() > MAX_CA_BASE64_BYTES {
        return Err(Error::InvalidPeer("CA certificate exceeds 16 KiB"));
    }
    let ca = STANDARD
        .decode(ca_base64)
        .map_err(|_| Error::InvalidPeer("CA must be canonical standard base64"))?;
    if ca.len() > MAX_CA_DER_BYTES {
        return Err(Error::InvalidPeer("CA certificate exceeds 16 KiB"));
    }
    if STANDARD.encode(&ca) != ca_base64 {
        return Err(Error::InvalidPeer("CA must be canonical standard base64"));
    }
    e1_tls::ClientTrust::new(&ca, server_name)?;
    Ok(ca)
}
