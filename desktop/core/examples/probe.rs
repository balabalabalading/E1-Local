//! Manual, read-only E1 probe. Credentials come only from the supplied path.
use e1_desktop_core::{Client, discovery};
use serde::Deserialize;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Deserialize)]
struct Settings {
    host: IpAddr,
    port: u16,
    token: String,
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = PathBuf::from(
        args.next()
            .ok_or("Usage: probe <explicit-config.json> [--discover]")?,
    );
    let discover = match args.next() {
        None => false,
        Some(flag) if flag == "--discover" => true,
        _ => return Err("Usage: probe <explicit-config.json> [--discover]".into()),
    };
    if args.next().is_some() {
        return Err("Usage: probe <explicit-config.json> [--discover]".into());
    }
    let settings: Settings = serde_json::from_slice(&std::fs::read(path)?)?;
    let client = if discover {
        let interfaces = discovery::local_interfaces()?;
        println!("Eligible IPv4 interfaces: {}", interfaces.len());
        let candidates = discovery::discover_on_interfaces(
            &settings.token,
            Duration::from_millis(600),
            &interfaces,
        )?;
        println!("Signed UDP candidates: {}", candidates.len());
        let mut verified = None;
        for candidate in candidates {
            if let Ok(client) = candidate.verify(&settings.token, Duration::from_secs(3)) {
                verified = Some(client);
                break;
            }
        }
        verified.ok_or("No discovered candidate passed TCP identity and PING")?
    } else {
        Client::new(
            SocketAddr::new(settings.host, settings.port),
            &settings.token,
            Duration::from_secs(3),
        )?
    };
    println!("Authenticated device: {}", client.ping()?);
    let recordings = client.list_recordings()?;
    println!("Recording entries: {}", recordings.items.len());
    // Deliberately no config writes, file downloads, MIC, STOP, or shell commands.
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("Probe failed: {error}");
        std::process::exit(1);
    }
}
