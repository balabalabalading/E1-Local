use crate::{DeviceDescriptor, Error, HostKey, descriptor, read_key, validate_timeout};
use rsadb::auth::TOKEN_LEN;
use rsadb::session::Banner;
use rsadb::transport::{Transport, WireConfig, usb};
use rsadb::wire::{
    AUTH_SIGNATURE, AUTH_TOKEN, Command, MAX_PAYLOAD, Message, VERSION, VERSION_MIN,
};
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProbeStatus {
    NotDetected,
    WrongDevice,
    MultipleDevices,
    AuthorizationRequired,
    Connected,
    Offline,
    #[cfg(windows)]
    InterfaceBlocked,
    #[cfg(windows)]
    UsbUnavailable,
    Unavailable,
}

/// Check the directly attached E1 ADB interface. Reuse an existing local key
/// only for signing a challenge. No public key is offered and no shell or
/// sync channel is opened, so this never prompts for a new authorization.
pub async fn probe_e1(private_key: Option<&Path>, timeout: Duration) -> ProbeStatus {
    if validate_timeout(timeout).is_err() {
        return ProbeStatus::Unavailable;
    }
    let deadline = Instant::now() + timeout;
    let devices = match timeout_at(deadline, usb::list()).await {
        Ok(Ok(devices)) => devices,
        _ => return ProbeStatus::Unavailable,
    };
    let descriptors: Vec<_> = devices.iter().map(descriptor).collect();
    let index = match select_device(&descriptors) {
        Ok(index) => index,
        Err(status) => return status,
    };
    let key = match probe_key(private_key) {
        Ok(key) => key,
        Err(_) => return ProbeStatus::Unavailable,
    };
    let result = timeout_at(deadline, async {
        let mut transport = usb::open(&devices[index]).await?;
        probe_handshake(&mut transport, key.as_ref()).await
    })
    .await;
    match result {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => status_for_error(&error),
        Err(_) => ProbeStatus::Offline,
    }
}

fn select_device(devices: &[DeviceDescriptor]) -> Result<usize, ProbeStatus> {
    let mut candidates = devices
        .iter()
        .enumerate()
        .filter(|(_, device)| device.is_e1());
    match (candidates.next(), candidates.next()) {
        (None, _) if devices.is_empty() => Err(ProbeStatus::NotDetected),
        (None, _) => Err(ProbeStatus::WrongDevice),
        (Some(_), Some(_)) => Err(ProbeStatus::MultipleDevices),
        (Some((_, device)), None) if device.serial.trim().is_empty() => {
            Err(ProbeStatus::WrongDevice)
        }
        (Some((index, _)), None) => Ok(index),
    }
}

fn probe_key(path: Option<&Path>) -> crate::Result<Option<HostKey>> {
    let Some(path) = path else {
        return Ok(None);
    };
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => read_key(path).map(Some),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        _ => Err(Error::Key),
    }
}

fn status_for_error(error: &rsadb::Error) -> ProbeStatus {
    match error {
        // rsadb merges Busy with PermissionDenied, and wraps unsupported
        // WinUSB bindings as Usb. Never infer a specific driver from text.
        #[cfg(windows)]
        rsadb::Error::ClaimFailed(_) => ProbeStatus::InterfaceBlocked,
        #[cfg(windows)]
        rsadb::Error::Usb(_) => ProbeStatus::UsbUnavailable,
        #[cfg(not(windows))]
        rsadb::Error::ClaimFailed(_) => ProbeStatus::Unavailable,
        rsadb::Error::Unsupported(_) | rsadb::Error::Key(_) => ProbeStatus::Unavailable,
        _ => ProbeStatus::Offline,
    }
}

async fn probe_handshake(
    usb: &mut impl Transport,
    existing_key: Option<&HostKey>,
) -> rsadb::Result<ProbeStatus> {
    usb.configure(WireConfig::INITIAL);
    usb.send(Message::new(
        Command::Connect,
        VERSION,
        MAX_PAYLOAD,
        Banner::host(),
    ))
    .await?;
    let mut remaining_key = existing_key;
    // Closing a previous session can leave stream packets on the bulk endpoint.
    // Ignore a bounded number before deciding the device is unresponsive.
    for _ in 0..=64 {
        let reply = usb.recv().await?;
        match reply.command {
            Command::Connect
                if reply.arg0 >= VERSION_MIN && reply.payload.starts_with(b"device::") =>
            {
                return Ok(ProbeStatus::Connected);
            }
            Command::Auth if reply.arg0 == AUTH_TOKEN && reply.payload.len() == TOKEN_LEN => {
                let Some(key) = remaining_key.take() else {
                    return Ok(ProbeStatus::AuthorizationRequired);
                };
                let signature = key.sign_token(&reply.payload)?;
                usb.send(Message::new(Command::Auth, AUTH_SIGNATURE, 0, signature))
                    .await?;
            }
            Command::StartTls => return Ok(ProbeStatus::Unavailable),
            Command::Close | Command::Write | Command::Okay | Command::Sync => {}
            _ => return Ok(ProbeStatus::Offline),
        }
    }
    Ok(ProbeStatus::Offline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsadb::transport::{MessageSink, MessageSource};
    use std::collections::VecDeque;

    fn device(vendor_id: u16, product_id: u16, serial: &str) -> DeviceDescriptor {
        DeviceDescriptor {
            serial: serial.into(),
            vendor_id,
            product_id,
        }
    }

    #[test]
    #[cfg(windows)]
    fn winusb_errors_do_not_imply_an_offline_device() {
        assert_eq!(
            status_for_error(&rsadb::Error::Usb("private".into())),
            ProbeStatus::UsbUnavailable
        );
        assert_eq!(
            status_for_error(&rsadb::Error::ClaimFailed("private".into())),
            ProbeStatus::InterfaceBlocked
        );
        assert_eq!(
            status_for_error(&rsadb::Error::Disconnected),
            ProbeStatus::Offline
        );
    }

    #[test]
    fn usb_candidates_require_one_identifiable_e1() {
        let e1 = device(crate::VENDOR_ID, crate::PRODUCT_ID, "fixture");
        let foreign = device(0x1234, 0x5678, "phone");
        let unidentifiable = device(crate::VENDOR_ID, crate::PRODUCT_ID, "");

        assert_eq!(select_device(&[]), Err(ProbeStatus::NotDetected));
        assert_eq!(
            select_device(std::slice::from_ref(&foreign)),
            Err(ProbeStatus::WrongDevice)
        );
        assert_eq!(
            select_device(&[unidentifiable]),
            Err(ProbeStatus::WrongDevice)
        );
        assert_eq!(
            select_device(&[e1.clone(), e1.clone()]),
            Err(ProbeStatus::MultipleDevices)
        );
        assert_eq!(select_device(&[foreign, e1]), Ok(1));
    }

    #[derive(Default)]
    struct FakeUsb {
        incoming: VecDeque<Message>,
        sent: Vec<Message>,
    }

    impl MessageSink for FakeUsb {
        async fn send(&mut self, message: Message) -> rsadb::Result<()> {
            self.sent.push(message);
            Ok(())
        }
    }

    impl MessageSource for FakeUsb {
        async fn recv(&mut self) -> rsadb::Result<Message> {
            self.incoming.pop_front().ok_or(rsadb::Error::Disconnected)
        }
    }

    impl Transport for FakeUsb {
        type Sink = Self;
        type Source = Self;

        fn configure(&mut self, _: WireConfig) {}

        fn split(self) -> (Self::Sink, Self::Source) {
            (self, Self::default())
        }
    }

    fn token() -> Message {
        Message::new(Command::Auth, AUTH_TOKEN, 0, vec![42; TOKEN_LEN])
    }

    fn banner(banner: &'static str) -> Message {
        Message::new(Command::Connect, VERSION_MIN, MAX_PAYLOAD, banner)
    }

    #[tokio::test]
    async fn first_connection_reads_auth_challenge_without_offering_a_key() {
        let mut usb = FakeUsb {
            incoming: [Message::new(Command::Close, 0, 0, vec![]), token()].into(),
            ..Default::default()
        };
        assert_eq!(
            probe_handshake(&mut usb, None).await.unwrap(),
            ProbeStatus::AuthorizationRequired
        );
        assert_eq!(usb.sent.len(), 1);
        assert_eq!(usb.sent[0].command, Command::Connect);
    }

    #[tokio::test]
    async fn accepts_an_existing_signature_never_sends_a_public_key() {
        let key = HostKey::generate("fixture@local").unwrap();
        for (reply, expected) in [
            (banner("device::"), ProbeStatus::Connected),
            (token(), ProbeStatus::AuthorizationRequired),
        ] {
            let mut usb = FakeUsb {
                incoming: [token(), reply].into(),
                ..Default::default()
            };
            assert_eq!(
                probe_handshake(&mut usb, Some(&key)).await.unwrap(),
                expected
            );
            assert_eq!(usb.sent.len(), 2);
            assert_eq!(usb.sent[1].command, Command::Auth);
            assert_eq!(usb.sent[1].arg0, AUTH_SIGNATURE);
        }
    }

    #[tokio::test]
    async fn only_a_valid_device_banner_confirms_connectivity() {
        for (reply, expected) in [
            (banner("device::"), ProbeStatus::Connected),
            (banner("recovery::"), ProbeStatus::Offline),
            (
                Message::new(Command::Connect, VERSION_MIN - 1, MAX_PAYLOAD, "device::"),
                ProbeStatus::Offline,
            ),
            (
                Message::new(Command::Auth, AUTH_TOKEN, 0, vec![42; 7]),
                ProbeStatus::Offline,
            ),
        ] {
            let mut usb = FakeUsb {
                incoming: [reply].into(),
                ..Default::default()
            };
            assert_eq!(probe_handshake(&mut usb, None).await.unwrap(), expected);
        }
        let mut usb = FakeUsb::default();
        assert_eq!(
            status_for_error(&probe_handshake(&mut usb, None).await.unwrap_err()),
            ProbeStatus::Offline
        );
    }

    #[tokio::test]
    async fn absent_key_is_never_created_and_invalid_key_is_preserved() {
        let directory = tempfile::tempdir().unwrap();
        let key = directory.path().join("adbkey");
        assert!(probe_key(Some(&key)).unwrap().is_none());
        assert!(!key.exists());
        assert!(!key.with_extension("pub").exists());

        std::fs::write(&key, b"keep this file").unwrap();
        assert!(matches!(probe_key(Some(&key)), Err(crate::Error::Key)));
        assert_eq!(std::fs::read(&key).unwrap(), b"keep this file");
        assert!(!key.with_extension("pub").exists());
        assert!(matches!(
            probe_key(Some(directory.path())),
            Err(crate::Error::Key)
        ));
    }
}
