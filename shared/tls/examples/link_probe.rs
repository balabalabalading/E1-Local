//! Link-only acceptance binary. It opens no sockets and reads no credentials.
fn main() {
    let provider = rustls::crypto::ring::default_provider();
    assert!(!provider.cipher_suites.is_empty());
    println!("ring TLS provider linked; no network or credential operations");
}
