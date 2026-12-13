//! Manual local UDP diagnostic; no E1 credentials or protocol commands.
use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::thread;
use std::time::{Duration, Instant};

const MESSAGE: &[u8] = b"e1-local-udp-probe";
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 3 {
        return Err(
            "Usage: udp_broadcast_probe <local-ipv4> <broadcast-ipv4> <local-echo-port>".into(),
        );
    }
    let local: Ipv4Addr = args[0].parse()?;
    let broadcast: Ipv4Addr = args[1].parse()?;
    let port: u16 = args[2].parse()?;
    if !local.is_private() || !broadcast.is_private() || port == 0 {
        return Err(
            "Only an explicit private IPv4 local/broadcast pair and port are accepted".into(),
        );
    }
    let socket = UdpSocket::bind((local, 0))?;
    socket.set_broadcast(true)?;
    socket.set_nonblocking(true)?;
    socket.send_to(MESSAGE, (broadcast, port))?;
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut bytes = [0; 128];
    loop {
        match socket.recv_from(&mut bytes) {
            Ok((size, source)) if &bytes[..size] == MESSAGE && source.port() == port => {
                println!("Rust UDP echo received");
                return Ok(());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error.into()),
        }
        if Instant::now() >= deadline {
            return Err("Rust UDP echo timed out after one second".into());
        }
        thread::sleep(Duration::from_millis(2));
    }
}
fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
