//! Authenticated discovery and mutual possession proof. Payloads remain plaintext.
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::fs::File;
use std::io::{self, Read};
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

type HmacSha256 = Hmac<Sha256>;

pub fn decode_hex(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut output = [0_u8; 32];
    for (index, slot) in output.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(output)
}

pub fn proof(key: &[u8; 32], message: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts fixed-size key");
    mac.update(message.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn verify(key: &[u8; 32], message: &str, supplied: &str) -> bool {
    let Some(bytes) = decode_hex(supplied) else {
        return false;
    };
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts fixed-size key");
    mac.update(message.as_bytes());
    mac.verify_slice(&bytes).is_ok()
}

pub fn nonce() -> io::Result<String> {
    let mut bytes = [0_u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn discovery_reply(query: &[u8], key: &[u8; 32], port: u16) -> Option<String> {
    let line = std::str::from_utf8(query).ok()?;
    let nonce = line.strip_prefix("E1DISCOVER/1 ")?.strip_suffix('\n')?;
    decode_hex(nonce)?;
    let signature = proof(key, &format!("discovery\n{nonce}\n{port}\n"));
    Some(format!("E1HERE/1 {nonce} {port} {signature}\n"))
}

pub fn serve_discovery(socket: UdpSocket, key: &[u8; 32], tcp_port: u16, running: &AtomicBool) {
    if socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .is_err()
    {
        return;
    }
    // One larger than the accepted wire request catches truncated datagrams.
    let mut buffer = [0_u8; 128];
    while running.load(Ordering::Acquire) {
        match socket.recv_from(&mut buffer) {
            Ok((size, address)) if size < buffer.len() => {
                if let Some(reply) = discovery_reply(&buffer[..size], key, tcp_port) {
                    let _ = socket.send_to(reply.as_bytes(), address);
                }
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
}
