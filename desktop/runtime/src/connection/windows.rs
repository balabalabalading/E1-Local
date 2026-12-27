//! A Windows session carries the same pinned TLS identity from the user's
//! selection through the operation. Never open the selected file in the UI.
use super::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;

// Do not rewrite credentials when the recorder moves networks. Even USB
// hints must pass the normal pinned TLS handshake and authenticated PING.
#[derive(Default)]
pub(super) struct Hints(Option<(String, SocketAddr)>);

impl Hints {
    pub(super) fn preferred(&self, pair: &Pairing, fallback: SocketAddr) -> SocketAddr {
        self.0
            .as_ref()
            .filter(|(setup, _)| pair.tls.is_some() && *setup == pair.setup_id())
            .map_or(fallback, |(_, address)| *address)
    }
    pub(super) fn remember_usb(
        &mut self,
        pair: &Pairing,
        fingerprint: &str,
        host: Ipv4Addr,
    ) -> bool {
        if pair.tls.is_none()
            || pair.fingerprint.as_deref() != Some(fingerprint)
            || !host.is_private()
        {
            return false;
        }
        self.0 = Some((
            pair.setup_id(),
            SocketAddr::from((host, pair.address.port())),
        ));
        true
    }
}

#[cfg(windows)]
pub(super) static HINTS: std::sync::Mutex<Hints> = std::sync::Mutex::new(Hints(None));

#[cfg(windows)]
pub(crate) fn remember_usb(path: &Path, fingerprint: &str, host: Option<Ipv4Addr>) -> bool {
    let (Ok(pair), Some(host)) = (load_pairing(path), host) else {
        return false;
    };
    HINTS.lock().unwrap().remember_usb(&pair, fingerprint, host)
}

pub(crate) struct Bound(Pairing);

pub(crate) fn bound(path: &Path, setup: &str) -> Result<Bound, String> {
    let pair = load_pairing(path).map_err(|e| failure_status(e).message.to_owned())?;
    if pair.tls.is_none() || pair.setup_id() != setup {
        return Err("加密配对已变化或不可用，请重新刷新。".into());
    }
    Ok(Bound(pair))
}

impl Bound {
    pub(crate) fn refresh(
        self,
        path: &Path,
        clock: Option<&ClockRequest>,
        cancelled: &dyn Fn() -> bool,
    ) -> ConnectionSnapshot {
        refresh_pairing(path, self.0, clock, cancelled)
    }

    pub(crate) fn archive(self) -> Result<ImportContext, String> {
        context_for(self.0)
    }

    pub(crate) fn input(self, cancelled: &dyn Fn() -> bool) -> Result<Client, String> {
        resolution::EndpointResolver::new(self.0, Duration::from_secs(1))
            .resolve_input(cancelled)
            .map_err(resolution_message)
    }
}

pub(crate) fn status(path: Option<&Path>) -> PairingStatus {
    let Some(path) = path else {
        return failure_status(PairingFailure::Missing);
    };
    match load_pairing(path) {
        Ok(pair) if pair.tls.is_some() => PairingStatus {
            state: "ready",
            setup_id: Some(pair.setup_id()),
            message: "已有加密配对，请让 E1 与这台电脑连接同一 Wi-Fi。",
        },
        Ok(_) => PairingStatus {
            state: "unsupported",
            setup_id: None,
            message: "请在原维护电脑上升级到加密设备服务。",
        },
        Err(PairingFailure::Missing) => PairingStatus {
            state: "missing",
            setup_id: None,
            message: "新设备可通过 USB 检查安装计划，已配对的 E1 可导入连接资料。",
        },
        Err(e) => failure_status(e),
    }
}

const INVALID: &str = "请选择原维护电脑上的有效加密配对文件。";
const CONFLICT: &str = "本机已有配对或维护记录，未覆盖。";
const FAILED: &str = "无法安全保存配对，请检查本机应用目录。";

pub(crate) struct Candidate {
    raw: RawPairing,
    ticket: String,
}

impl Candidate {
    pub(crate) fn read(source: &Path) -> Result<Self, String> {
        if !source.is_absolute()
            || !crate::windows::local_file(source)
            || !source
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= MAX_PAIRING_BYTES)
        {
            return Err(INVALID.into());
        }
        let mut bytes = Vec::new();
        File::open(source)
            .and_then(|f| f.take(MAX_PAIRING_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|_| INVALID)?;
        if bytes.len() as u64 > MAX_PAIRING_BYTES {
            return Err(INVALID.into());
        }
        let raw: RawPairing = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
        if raw.lifecycle.as_deref() != Some("persistent")
            || raw.protocol_version != 3
            || !parse_pairing(&bytes).is_ok_and(|p| p.tls.is_some())
        {
            return Err(INVALID.into());
        }
        Ok(Self {
            raw,
            ticket: format!("{:x}", Sha256::digest(&bytes)),
        })
    }

    pub(crate) fn preview(&self) -> Value {
        json!({"ticket": self.ticket, "fingerprint": self.raw.fingerprint})
    }

    pub(crate) fn install(
        &self,
        path: &Path,
        ticket: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        self.commit(path, ticket, |context| {
            !cancelled()
                && context
                    .initial(cancelled)
                    .and_then(|client| client.list_recordings())
                    .is_ok()
                && !cancelled()
        })
    }

    pub(super) fn commit(
        &self,
        path: &Path,
        ticket: &str,
        verify: impl FnOnce(ImportContext) -> bool,
    ) -> Result<(), String> {
        if self.ticket != ticket {
            return Err("配对文件已变化，请重新核对指纹。".into());
        }
        let folder = path.parent().ok_or(FAILED)?;
        let vacant = || {
            crate::windows::local_file(path)
                && [
                    "wifi-session.json",
                    "persistent-install.json",
                    "persistent-tls-install.json",
                    "desktop-usb-operation.json",
                ]
                .iter()
                .all(|n| {
                    folder
                        .join(n)
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
                })
        };
        if !vacant() {
            return Err(CONFLICT.into());
        }
        // Never copy an installation journal, private keys or extension fields.
        let r = &self.raw;
        let bytes = serde_json::to_vec(&json!({
            "protocolVersion":3,"lifecycle":"persistent","host":r.host,"port":r.port,
            "fingerprint":r.fingerprint,"token":r.token,"tlsCaDer":r.tls_ca_der,
            "tlsServerName":r.tls_server_name
        }))
        .map_err(|_| INVALID)?;
        let pair = parse_pairing(&bytes).map_err(|_| INVALID)?;
        if !verify(context_for(pair)?) {
            return Err("未能通过加密连接验证设备并读取录音列表，未保存配对。".into());
        }
        fs::create_dir_all(folder).map_err(|_| FAILED)?;
        if !vacant() {
            return Err(CONFLICT.into());
        }
        let temp = folder.join(format!(
            ".e1-pair-{:016x}.tmp",
            getrandom::u64().map_err(|_| FAILED)?
        ));
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut staged = options.open(&temp).map_err(|_| FAILED)?;
        let saved = staged.write_all(&bytes).and_then(|_| staged.sync_all());
        drop(staged);
        let result = saved.and_then(|_| fs::hard_link(&temp, path));
        let _ = fs::remove_file(temp);
        result.map_err(|_| FAILED.into())
    }
}
