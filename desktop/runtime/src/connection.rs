use e1_desktop_core::{Client, Error, RecordingList};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_PAIRING_BYTES: u64 = 64 * 1024;
#[cfg(target_os = "macos")]
pub(crate) mod direct;
pub(crate) mod resolution;
#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) mod trash;
#[cfg(any(windows, test))]
pub(crate) mod windows;

// This type is deliberately neither Serialize nor Debug. It never crosses IPC.
struct Pairing {
    address: SocketAddr,
    token: String,
    fingerprint: Option<String>,
    tls: Option<TlsPeer>,
}

struct TlsPeer {
    ca_der: Vec<u8>,
    server_name: String,
}

impl Pairing {
    fn setup_id(&self) -> String {
        use sha2::{Digest, Sha256};
        format!(
            "{:x}",
            Sha256::digest(format!("e1-setup-v1:{}:{:?}", self.token, self.fingerprint))
        )
    }
    fn client(&self, timeout: Duration) -> e1_desktop_core::Result<Client> {
        match &self.tls {
            Some(peer) => Client::new_secure(
                self.address,
                &self.token,
                timeout,
                &peer.ca_der,
                &peer.server_name,
            ),
            None => Client::new(self.address, &self.token, timeout),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPairing {
    host: String,
    #[serde(default)]
    lifecycle: Option<String>,
    port: u16,
    token: String,
    protocol_version: u8,
    #[serde(default)]
    fingerprint: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    tls_ca_der: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    tls_server_name: Option<String>,
}

// A present null/number is invalid, rather than indistinguishable from absence.
fn present_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

#[derive(Clone, Serialize)]
pub struct PairingStatus {
    pub state: &'static str,
    pub message: &'static str,
    // A non-secret, address-independent key for local onboarding progress.
    pub setup_id: Option<String>,
}

#[derive(Serialize)]
pub struct ConnectionSnapshot {
    pub state: &'static str,
    pub message: String,
    pub recordings: Option<RecordingList>,
    #[serde(flatten)]
    pub clock: Option<ClockFeedback>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClockFeedback {
    pub clock_message: &'static str,
    pub clock_out_of_range: bool,
}

impl ClockFeedback {
    fn status(clock_message: &'static str) -> Self {
        Self {
            clock_message,
            clock_out_of_range: false,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClockRequest {
    #[serde(rename = "setupID")]
    setup_id: String,
    undo: Option<u64>,
}

impl ClockRequest {
    fn target(
        &self,
        setup: &str,
        remote: Option<u64>,
        receipt: Option<u64>,
        now: u64,
    ) -> Result<(u64, u64), ClockFeedback> {
        if setup.is_empty() || setup != self.setup_id {
            return Err(ClockFeedback::status("配对已变化，未校时。"));
        }
        let observed = remote.ok_or(ClockFeedback::status(
            "当前设备服务不支持校时，可通过 USB 检查更新。",
        ))?;
        if let Some(id) = self.undo {
            return if Some(id) == receipt {
                Ok((observed, id))
            } else {
                Err(ClockFeedback::status("上次校时已无法撤销。"))
            };
        }
        match observed.abs_diff(now) {
            0..=4 => Err(ClockFeedback::status("E1 与电脑时间一致，无需调整。")),
            5..=86400 => Ok((observed, now)),
            _ => Err(ClockFeedback {
                clock_out_of_range: true,
                clock_message: if observed > now {
                    "E1 时间偏快，与电脑相差超过 24 小时。\n已跳过自动校时，录音前请核对时间。"
                } else {
                    "E1 时间偏慢，与电脑相差超过 24 小时。\n已跳过自动校时，录音前请核对时间。"
                },
            }),
        }
    }

    fn apply(
        &self,
        path: &Path,
        setup: &str,
        client: &Client,
        list: &mut RecordingList,
        cancelled: &dyn Fn() -> bool,
    ) -> ClockFeedback {
        use std::time::{Instant, SystemTime, UNIX_EPOCH};
        let started = Instant::now();
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return ClockFeedback::status("电脑时间无效，未校时。");
        };
        let (observed, target) = match self.target(
            setup,
            list.clock_unix_seconds,
            list.clock_undo,
            now.as_secs(),
        ) {
            Ok(change) => change,
            Err(reason) => return reason,
        };
        let undo = self.undo.is_some();
        let result = client.change_clock(observed, target, undo, || {
            !cancelled()
                && load_pairing(path).is_ok_and(|p| p.tls.is_some() && p.setup_id() == setup)
                && started.elapsed() < Duration::from_secs(2)
        });
        ClockFeedback::status(match result {
            Ok(()) => {
                list.clock_undo = (!undo).then_some(target);
                if undo {
                    "已还原校时前的时间偏差。"
                } else {
                    "已按电脑时间调整 E1。"
                }
            }
            Err(Error::Remote(reason)) if reason == "CLOCK BUSY" => {
                "设备正在使用或刚完成校时，本次未调整。"
            }
            Err(Error::Remote(_)) | Err(Error::InvalidInput(_)) => {
                "本次未调整 E1 时间，请稍后重连。"
            }
            Err(_) => "未能确认校时结果，请刷新并检查 E1 时间。",
        })
    }
}

enum PairingFailure {
    Missing,
    Invalid,
    Unreadable,
}

fn parse_pairing(bytes: &[u8]) -> Result<Pairing, PairingFailure> {
    let raw: RawPairing = serde_json::from_slice(bytes).map_err(|_| PairingFailure::Invalid)?;
    let host = if raw.host == "bluetooth"
        && raw.protocol_version == 3
        && raw.lifecycle.as_deref() == Some("persistent")
    {
        Ipv4Addr::UNSPECIFIED
    } else {
        raw.host
            .parse::<Ipv4Addr>()
            .ok()
            .filter(Ipv4Addr::is_private)
            .ok_or(PairingFailure::Invalid)?
    };
    if raw.port != 47437
        || raw.token.len() != 64
        || !raw
            .token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(PairingFailure::Invalid);
    }
    let tls = match raw.protocol_version {
        2 if raw.tls_ca_der.is_none() && raw.tls_server_name.is_none() => None,
        3 => {
            let fingerprint = raw.fingerprint.as_deref().ok_or(PairingFailure::Invalid)?;
            let encoded_ca = raw.tls_ca_der.as_deref().ok_or(PairingFailure::Invalid)?;
            let server_name = raw.tls_server_name.ok_or(PairingFailure::Invalid)?;
            let ca_der = e1_pairing::validate_peer(fingerprint, encoded_ca, &server_name)
                .map_err(|_| PairingFailure::Invalid)?;
            Some(TlsPeer {
                ca_der,
                server_name,
            })
        }
        _ => return Err(PairingFailure::Invalid),
    };
    Ok(Pairing {
        address: SocketAddr::new(IpAddr::V4(host), raw.port),
        token: raw.token,
        fingerprint: raw.fingerprint,
        tls,
    })
}

fn load_pairing(path: &Path) -> Result<Pairing, PairingFailure> {
    #[cfg(windows)]
    if !crate::windows::local_file(path) {
        return Err(PairingFailure::Unreadable);
    }
    let file = File::open(path).map_err(|error| match error.kind() {
        ErrorKind::NotFound => PairingFailure::Missing,
        _ => PairingFailure::Unreadable,
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_PAIRING_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PairingFailure::Unreadable)?;
    if bytes.len() as u64 > MAX_PAIRING_BYTES {
        return Err(PairingFailure::Invalid);
    }
    parse_pairing(&bytes)
}

fn failure_status(failure: PairingFailure) -> PairingStatus {
    match failure {
        PairingFailure::Missing => PairingStatus {
            state: "missing",
            message: "首次使用，请点击「开始设置」，用数据线连接你的 E1。",
            setup_id: None,
        },
        PairingFailure::Invalid => PairingStatus {
            state: "invalid",
            setup_id: None,
            message: "本机配对格式不兼容或已损坏。需要完整的 v2 或 TLS 安全配对，请通过 USB 检查或重新配对。原配置未更改。",
        },
        PairingFailure::Unreadable => PairingStatus {
            state: "unreadable",
            setup_id: None,
            message: "无法读取本机配对。请检查当前账户的文件访问权限后重试。原配置未更改。",
        },
    }
}

pub fn pairing_status(path: &Path) -> PairingStatus {
    match load_pairing(path) {
        Ok(pairing) => PairingStatus {
            state: "ready",
            setup_id: Some(pairing.setup_id()),
            message: if pairing.tls.is_some() {
                "已完成加密配对。请让 E1 保持开机，使用蓝牙直连或连接同一 Wi-Fi。"
            } else {
                "这台电脑已有旧版连接设置。可以连接使用，也可在设置中升级为加密连接。"
            },
        },
        Err(error) => failure_status(error),
    }
}

pub fn default_pairing_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return dirs::data_dir().map(|path| path.join("SogouE1/wifi-session.json"));
    #[cfg(target_os = "windows")]
    return dirs::data_local_dir().map(|path| path.join("SogouE1/wifi-session.json"));
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    None
}

#[cfg(target_os = "macos")]
pub(crate) fn remember_usb(fingerprint: &str, address: Option<&str>, host: Option<Ipv4Addr>) {
    let Some(pairing) = default_pairing_path().and_then(|p| load_pairing(&p).ok()) else {
        return;
    };
    if pairing.fingerprint.as_deref() == Some(fingerprint) {
        direct::remember(&pairing, address, host, true);
    }
}

pub fn default_pairing_status() -> PairingStatus {
    default_pairing_path()
        .map(|path| pairing_status(&path))
        .unwrap_or(PairingStatus {
            state: "unsupported",
            setup_id: None,
            message: "当前平台尚未配置配对目录。需要先完成支持平台的 USB 配对。",
        })
}

pub fn failed(message: &str) -> ConnectionSnapshot {
    ConnectionSnapshot {
        state: "failed",
        message: message.to_owned(),
        recordings: None,
        clock: None,
    }
}

fn core_failure(error: Error) -> ConnectionSnapshot {
    let message = match error {
        Error::Authentication => "设备身份验证失败。请确认使用正确的 E1 配对，必要时通过 USB 重新配对。",
        #[cfg(target_os="macos")]
        Error::Io(_) if direct::preference()==direct::Preference::Bluetooth => "蓝牙连接已中断。请确认 E1 在附近，且已启用支持蓝牙的设备服务。",
        Error::Io(_) => "无法连接 E1。请确认设备开机、服务已启用、电脑与 E1 在同一局域网，并检查应用的本地网络权限。设备地址变动且找不到时，接入 USB 数据线并点「检查 USB」，随后重试。",
        Error::Remote(_) => "E1 拒绝了读取请求。请确认设备服务版本兼容，稍后重试。",
        Error::Protocol(_) => "E1 返回的数据格式不兼容。请通过 USB 检查设备服务版本后重试。",
        Error::InvalidInput(_) | Error::Random => "无法准备安全连接。请检查配对或重新启动应用后重试。",
    };
    // Never return device-supplied errors or credential-bearing parse details.
    failed(message)
}

#[cfg(test)]
fn query_device(client: &Client) -> ConnectionSnapshot {
    if let Err(error) = client.ping() {
        return core_failure(error);
    }
    list_snapshot(client)
}

fn list_snapshot(client: &Client) -> ConnectionSnapshot {
    match client.list_recordings() {
        Ok(list) => ConnectionSnapshot {
            state: "connected",
            message: format!("已验证 E1 身份，读取 {} 条录音。", list.count),
            recordings: Some(list),
            clock: None,
        },
        Err(error) => core_failure(error),
    }
}

pub fn check_from_path(path: &Path, cancelled: &dyn Fn() -> bool) -> ConnectionSnapshot {
    refresh_from_path(path, None, cancelled)
}

fn refresh_from_path(
    path: &Path,
    clock: Option<&ClockRequest>,
    cancelled: &dyn Fn() -> bool,
) -> ConnectionSnapshot {
    let pairing = match load_pairing(path) {
        Ok(pairing) => pairing,
        Err(error) => return failed(failure_status(error).message),
    };
    refresh_pairing(path, pairing, clock, cancelled)
}

fn refresh_pairing(
    path: &Path,
    pairing: Pairing,
    clock: Option<&ClockRequest>,
    cancelled: &dyn Fn() -> bool,
) -> ConnectionSnapshot {
    let setup = clock
        .filter(|_| pairing.tls.is_some())
        .map(|_| pairing.setup_id());
    let resolver = resolution::EndpointResolver::new(pairing, Duration::from_secs(5));
    match resolver.resolve(resolver.cached(), cancelled) {
        Ok(_) if cancelled() => failed("地址解析已取消，未开始新的业务操作。"),
        Ok(client) => {
            let mut snapshot = list_snapshot(&client);
            if let (Some(action), Some(list)) = (clock, &mut snapshot.recordings) {
                if !cancelled() {
                    snapshot.clock = Some(match setup.as_deref() {
                        Some(id) => action.apply(path, id, &client, list, cancelled),
                        None => ClockFeedback::status("当前连接不支持安全校时。"),
                    });
                }
            }
            #[cfg(target_os = "macos")]
            if let Some(list) = &snapshot.recordings {
                resolver.record_success(&client, list.bluetooth_address.as_deref());
            }
            if snapshot.recordings.is_none() && !cancelled() {
                resolver.invalidate_file_transport();
            }
            snapshot
        }
        Err(error) => {
            if !cancelled() {
                resolver.invalidate_file_transport();
            }
            failed(&resolution_message(error))
        }
    }
}

pub fn check_saved_connection(cancelled: &dyn Fn() -> bool) -> ConnectionSnapshot {
    refresh_with_clock(None, cancelled)
}

pub(crate) fn refresh_with_clock(
    clock: Option<&ClockRequest>,
    cancelled: &dyn Fn() -> bool,
) -> ConnectionSnapshot {
    match default_pairing_path() {
        Some(path) => refresh_from_path(&path, clock, cancelled),
        None => failed(default_pairing_status().message),
    }
}

// Diagnostics stop at an authenticated PING. Never request a listing, downgrade
// to a legacy session, or expose the addresses and secrets held by Pairing.
#[cfg(any(windows, test))]
pub(crate) fn diagnose_wifi(path: &Path, cancelled: &dyn Fn() -> bool) -> crate::windows::Wifi {
    use crate::windows::Wifi;
    let pairing = match load_pairing(path) {
        Ok(pairing) if pairing.tls.is_some() => pairing,
        Ok(_) | Err(PairingFailure::Invalid) => return Wifi::Invalid,
        Err(PairingFailure::Missing) => return Wifi::Unpaired,
        Err(PairingFailure::Unreadable) => return Wifi::Unavailable,
    };
    let resolver = resolution::EndpointResolver::new(pairing, Duration::from_secs(5));
    match resolver.resolve(resolver.cached(), cancelled) {
        Ok(_) => Wifi::Connected,
        Err(Error::Authentication) => Wifi::Rejected,
        Err(Error::Io(_)) => Wifi::Unreachable,
        Err(_) => Wifi::Unavailable,
    }
}

pub(crate) struct ImportContext {
    pub fingerprint: String,
    resolver: resolution::EndpointResolver,
}
// The device hashes the full recording before STAT and GET_RANGE headers.
// Keep endpoint probing/authentication and body-stall detection at their
// existing short timeouts; only an import's file preparation gets this wait.
const IMPORT_FILE_PREPARATION_TIMEOUT: Duration = Duration::from_secs(30);
impl ImportContext {
    pub(crate) fn record_list(&self, client: &Client, list: &RecordingList) {
        #[cfg(target_os = "macos")]
        self.resolver
            .record_success(client, list.bluetooth_address.as_deref());
        #[cfg(not(target_os = "macos"))]
        let _ = (client, list);
    }

    pub fn initial(&self, cancelled: &dyn Fn() -> bool) -> e1_desktop_core::Result<Client> {
        self.resolver
            .resolve(self.resolver.cached(), cancelled)?
            .with_file_preparation_timeout(IMPORT_FILE_PREPARATION_TIMEOUT)
    }
    pub fn reconnect(
        &self,
        previous: &Client,
        cancelled: &dyn Fn() -> bool,
    ) -> e1_desktop_core::Result<Client> {
        self.resolver
            .resolve(previous.address(), cancelled)?
            .with_file_preparation_timeout(IMPORT_FILE_PREPARATION_TIMEOUT)
    }
}

pub(crate) fn import_context(path: &Path) -> Result<ImportContext, String> {
    let pairing = load_pairing(path).map_err(|error| failure_status(error).message.to_owned())?;
    context_for(pairing)
}

fn context_for(pairing: Pairing) -> Result<ImportContext, String> {
    let fingerprint = pairing
        .fingerprint
        .as_ref()
        .filter(|value| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .cloned()
        .ok_or_else(|| "配对缺少有效设备指纹，请通过 USB 检查配对后再导入。".to_owned())?;
    Ok(ImportContext {
        fingerprint,
        resolver: resolution::EndpointResolver::new(pairing, Duration::from_secs(5)),
    })
}

pub(crate) fn microphone_client(
    path: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<Client, String> {
    let pairing = load_pairing(path).map_err(|error| failure_status(error).message.to_owned())?;
    #[cfg(windows)]
    if pairing.tls.is_none() {
        return Err("Windows 需要经过验证的加密配对。".into());
    }
    let resolver = resolution::EndpointResolver::new(pairing, Duration::from_secs(1));
    resolver
        .resolve_input(cancelled)
        .map_err(resolution_message)
}

pub(crate) fn resolution_message(error: Error) -> String {
    match &error {
        Error::InvalidInput("Bluetooth pairing unavailable") => {
            "尚未记录这台 E1 的蓝牙地址。请先用 USB 检查，或通过 Wi-Fi 连接一次。".into()
        }
        #[cfg(target_os = "macos")]
        Error::Io(_) if direct::preference() == direct::Preference::Bluetooth => {
            "蓝牙未连通。请确认 E1 在附近、已更新设备服务，并允许本应用使用蓝牙。".into()
        }
        Error::Io(error) if error.kind() == ErrorKind::Interrupted => {
            "地址解析已取消，未开始新的业务操作。".into()
        }
        Error::Io(error) if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
            "查找 E1 或验证连接超时。请唤醒 E1 并检查本地网络。若换过网络，接入数据线后用「检查 USB」刷新地址。".into()
        }
        Error::Io(error) if error.kind() == ErrorKind::ResourceBusy => {
            "仍有只读地址探测正在收尾，请稍后重试。".into()
        }
        _ => core_failure(error).message,
    }
}

#[cfg(test)]
pub(crate) mod tests;
