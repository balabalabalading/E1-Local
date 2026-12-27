use crate::operation::{OperationGate, OperationLease};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod policy;
use policy::{allowed_with_recovery, Mode};

const TLS_AGENT: &[u8] =
    include_bytes!("../../../device/service/vendor/e1-wifi-agent-tls-linux-aarch64");
const TLS_HELPER_SHA256: &str = "4af9ed56a3af3e4640feba59665902678888176f0ecfc8a06f6bc43b8ec48244";
const MARKER_OWNER: &str = "e1-desktop-usb-operation-v1";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanView {
    directory_pattern: &'static str,
    hook: &'static str,
    managed_files: Vec<&'static str>,
    recovery: &'static str,
    helper_sha256: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AdbStatus {
    Unchecked,
    Checking,
    NotDetected,
    AuthorizationRequired,
    Connected,
    Offline,
    WrongDevice,
    MultipleDevices,
    #[cfg(windows)]
    InterfaceBlocked,
    #[cfg(windows)]
    UsbUnavailable,
    Unavailable,
}

impl AdbStatus {
    fn message(self) -> &'static str {
        match self {
            Self::Unchecked => "用数据线连接已解锁的 E1，然后检查 USB 调试。",
            Self::Checking => "正在检查 E1 的 USB 调试连接…",
            Self::NotDetected => "未检测到 E1 USB 调试接口。请确认数据线可传输数据、E1 已解锁且 USB 调试已开启，再试一次。",
            Self::AuthorizationRequired => "已检测到 E1，USB 调试已开启。点击「检查安装计划」，并在 E1 上允许这台电脑 调试。",
            Self::Connected => "E1 的 USB 调试已连接。可以继续检查设备服务的安装计划。",
            Self::Offline => "已检测到 E1 USB 调试接口，暂未建立连接。请唤醒 E1、重新插拔数据线后重试。",
            Self::WrongDevice => "检测到 USB 调试接口，但无法确认设备是 E1。请检查连接。",
            Self::MultipleDevices => "检测到多台 E1。请只连接要设置的那一台。",
            #[cfg(windows)]
            Self::InterfaceBlocked => "无法独占 ADB 接口。请检查访问权限或关闭占用接口的工具。",
            #[cfg(windows)]
            Self::UsbUnavailable => "USB 接口不可用。请检查 E1 的 ADB 接口和 WinUSB 驱动。",
            Self::Unavailable => "暂时无法完成 USB 调试检查。请检查 USB 连接和本机权限，退出占用 ADB 的其他工具后重试。",
        }
    }

    fn from_usb_error(error: &e1_usb::Error) -> Self {
        match error {
            e1_usb::Error::NoDevice => Self::NotDetected,
            e1_usb::Error::MultipleDevices => Self::MultipleDevices,
            e1_usb::Error::WrongDevice | e1_usb::Error::MissingSerial => Self::WrongDevice,
            e1_usb::Error::Unauthorized => Self::AuthorizationRequired,
            e1_usb::Error::Timeout | e1_usb::Error::Adb(_) => Self::Offline,
            _ => Self::Unavailable,
        }
    }
}

impl From<e1_usb::ProbeStatus> for AdbStatus {
    fn from(status: e1_usb::ProbeStatus) -> Self {
        match status {
            e1_usb::ProbeStatus::NotDetected => Self::NotDetected,
            e1_usb::ProbeStatus::WrongDevice => Self::WrongDevice,
            e1_usb::ProbeStatus::MultipleDevices => Self::MultipleDevices,
            e1_usb::ProbeStatus::AuthorizationRequired => Self::AuthorizationRequired,
            e1_usb::ProbeStatus::Connected => Self::Connected,
            e1_usb::ProbeStatus::Offline => Self::Offline,
            #[cfg(windows)]
            e1_usb::ProbeStatus::InterfaceBlocked => Self::InterfaceBlocked,
            #[cfg(windows)]
            e1_usb::ProbeStatus::UsbUnavailable => Self::UsbUnavailable,
            e1_usb::ProbeStatus::Unavailable => Self::Unavailable,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsbSnapshot {
    pub mode: &'static str,
    pub active: bool,
    pub state: &'static str,
    pub phase: &'static str,
    pub service_phase: String,
    pub message: String,
    pub adb_status: AdbStatus,
    pub adb_message: &'static str,
    pub transaction_started: bool,
    pub confirmation_id: Option<String>,
    pub allowed_actions: Vec<&'static str>,
    pub recovery_required: bool,
    pub recovery_only: bool,
    pub plan: PlanView,
    pub windows_unverified: bool,
}

impl UsbSnapshot {
    fn set_adb_status(&mut self, status: AdbStatus) {
        self.adb_status = status;
        self.adb_message = status.message();
    }
}

#[derive(Clone, Copy)]
enum Action {
    Probe,
    Prepare,
    Install,
    Resume,
    Disable,
    Uninstall,
    UpgradeTls,
    UpdateAgent,
    RecoverAgent,
    CleanupTls,
    RollbackLegacy,
}
impl Action {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "install" => Some(Self::Install),
            "resume" => Some(Self::Resume),
            "disable" => Some(Self::Disable),
            "uninstall" => Some(Self::Uninstall),
            "upgrade-tls" => Some(Self::UpgradeTls),
            "update-agent" => Some(Self::UpdateAgent),
            "recover-agent" => Some(Self::RecoverAgent),
            "cleanup-tls" => Some(Self::CleanupTls),
            "rollback-legacy" => Some(Self::RollbackLegacy),
            _ => None,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Probe => "probe",
            Self::Prepare => "prepare",
            Self::Install => "install",
            Self::Resume => "resume",
            Self::Disable => "disable",
            Self::Uninstall => "uninstall",
            Self::UpgradeTls => "upgrade-tls",
            Self::UpdateAgent => "update-agent",
            Self::RecoverAgent => "recover-agent",
            Self::CleanupTls => "cleanup-tls",
            Self::RollbackLegacy => "rollback-legacy",
        }
    }
}

struct Ticket {
    id: String,
    fingerprint: String,
    phase: String,
    mode: Mode,
    rollback_legacy_available: bool,
    recovery_only: bool,
}
struct Inner {
    snapshot: UsbSnapshot,
    ticket: Option<Ticket>,
}

pub struct UsbRequest {
    action: Action,
    fingerprint: Option<String>,
    mode: Option<Mode>,
    prepared_phase: Option<String>,
    recovery_only: Option<bool>,
    _operation: OperationLease,
}

#[derive(Clone)]
pub struct UsbManager {
    inner: Arc<Mutex<Inner>>,
    gate: Arc<OperationGate>,
    directory: Option<PathBuf>,
}

fn plan_view(mode: Mode, recovery_only: bool) -> PlanView {
    let plan = e1_service::plan();
    let mut managed_files = plan.managed_files;
    managed_files.extend([
        "server-cert.der 和 server-key.der（TLS 安装或升级时新增）",
        "本机 persistent-tls-install.json（受保护的 TLS 恢复记录）",
        "本机 .e1-tls-stage-<suffix>/（仅事务期间私有暂存证书和服务器密钥）",
        "本机 wifi-session.json（TLS 健康检查后提交 CA、稳定名称及配对元数据）",
    ]);
    if matches!(mode, Mode::LegacyV2 | Mode::TlsMigration) {
        managed_files.push("本机 .e1-tls-rollback-<suffix>/{legacy-journal.json,legacy-config.json,legacy-hook.sh}（升级恢复快照）");
    }
    let recovery = if recovery_only {
        "当前是经严格校验的恢复专用状态。仅可显式恢复旧 v2 明文服务，不能启用或继续 TLS；恢复会校验尚存文件与旧快照，未知内容保留。"
    } else {
        match mode {
        Mode::LegacyV2 => "若选择升级：先私有暂存并校验证书、候选程序和旧 v2 快照，再停止旧服务、切换自有入口并验证 TLS PING/LIST；旧目录和安装记录保留。失败后可通过 USB 继续 TLS 恢复或明确恢复旧 v2 明文服务。旧 v2 的启用、停用和卸载仍为独立操作。",
        Mode::TlsMigration => "这是从旧 v2 升级的 TLS 事务。恢复/启用保持 TLS；恢复旧 v2 是单独的明确操作，仅在旧快照验证通过后可用，会恢复旧配置与入口并清理已校验的 TLS 自有文件。不会自动降级。未知文件会保留。",
        Mode::TlsFresh => "新安装默认使用 TLS：健康检查通过后才提交本机配对。失败时保留阶段和恢复材料；USB 恢复保持 TLS，TLS 清理只删除校验匹配的自有文件与入口。此事务没有旧 v2 服务可恢复。未知内容会保留并拒绝覆盖。",
        Mode::Unverified => "请通过 USB 读取并校验事务类型与文件归属，再确认具体操作。恢复记录无法验证时不会改用旧协议安装器。",
    }
    };
    PlanView {
        directory_pattern: plan.directory_pattern,
        hook: plan.hook,
        managed_files,
        recovery,
        helper_sha256: format!("{:x}", Sha256::digest(TLS_AGENT)),
    }
}

fn confirmation_id() -> Option<String> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).ok()?;
    Some(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

impl UsbManager {
    pub fn new(gate: Arc<OperationGate>, directory: Option<PathBuf>) -> Self {
        let recovery = directory
            .as_ref()
            .is_some_and(|path| path.join("desktop-usb-operation.json").exists());
        Self {
            inner: Arc::new(Mutex::new(Inner {
                snapshot: UsbSnapshot {
                    mode: Mode::Unverified.name(),
                    active: false,
                    state: if recovery { "needs-inspect" } else { "idle" },
                    phase: "idle",
                    service_phase: String::new(),
                    message: if recovery {
                        "上次 USB 事务未确认结束。请接回同一 E1，检查后恢复或卸载；原安装记录保留。"
                    } else {
                        "接回 E1 数据线，点击 USB 设置后读取设备并等待授权。"
                    }
                    .into(),
                    adb_status: AdbStatus::Unchecked,
                    adb_message: AdbStatus::Unchecked.message(),
                    transaction_started: false,
                    confirmation_id: None,
                    allowed_actions: vec![],
                    recovery_required: recovery,
                    recovery_only: false,
                    plan: plan_view(Mode::Unverified, false),
                    windows_unverified: cfg!(target_os = "windows"),
                },
                ticket: None,
            })),
            gate,
            directory,
        }
    }

    pub fn from_default(gate: Arc<OperationGate>) -> Self {
        Self::new(
            gate,
            crate::connection::default_pairing_path()
                .and_then(|path| path.parent().map(Path::to_path_buf)),
        )
    }
    pub fn snapshot(&self) -> UsbSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .snapshot
            .clone()
    }

    pub fn notify_window_close(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.snapshot.active && inner.snapshot.state == "running" {
            inner.snapshot.message =
                "USB 操作正在进行，请保持连接，等待当前操作收尾后再关闭窗口。".into();
        }
    }

    pub fn begin_probe(&self) -> Result<UsbRequest, String> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let operation = self.gate.acquire("usb")?;
        inner.snapshot.active = true;
        inner.snapshot.set_adb_status(AdbStatus::Checking);
        Ok(UsbRequest {
            action: Action::Probe,
            fingerprint: None,
            mode: None,
            prepared_phase: None,
            recovery_only: None,
            _operation: operation,
        })
    }

    fn probe_finished(&self, status: AdbStatus) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.snapshot.active = false;
        inner.snapshot.set_adb_status(status);
    }

    fn set_adb_status(&self, status: AdbStatus) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.snapshot.set_adb_status(status);
    }

    pub fn begin_prepare(&self) -> Result<UsbRequest, String> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let operation = self.gate.acquire("usb")?;
        inner.ticket = None;
        inner.snapshot.confirmation_id = None;
        inner.snapshot.allowed_actions.clear();
        inner.snapshot.mode = Mode::Unverified.name();
        inner.snapshot.service_phase.clear();
        inner.snapshot.recovery_only = false;
        inner.snapshot.active = true;
        inner.snapshot.state = "running";
        inner.snapshot.phase = "enumerating";
        inner.snapshot.set_adb_status(AdbStatus::Checking);
        inner.snapshot.transaction_started = false;
        inner.snapshot.message = "正在枚举唯一的 E1 USB 设备…".into();
        Ok(UsbRequest {
            action: Action::Prepare,
            fingerprint: None,
            mode: None,
            prepared_phase: None,
            recovery_only: None,
            _operation: operation,
        })
    }

    pub fn begin_action(
        &self,
        action: &str,
        confirmation: &str,
        confirmed: bool,
    ) -> Result<UsbRequest, String> {
        let action = Action::parse(action).ok_or_else(|| "未知的 USB 服务操作。".to_owned())?;
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let ticket = inner
            .ticket
            .as_ref()
            .ok_or_else(|| "请先通过 USB 检查设备并阅读具体变更计划。".to_owned())?;
        if ticket.mode.name() != inner.snapshot.mode
            || ticket.phase != inner.snapshot.service_phase
            || ticket.recovery_only != inner.snapshot.recovery_only
        {
            inner.ticket = None;
            inner.snapshot.confirmation_id = None;
            inner.snapshot.allowed_actions.clear();
            return Err("当前事务类型或阶段已改变，请重新通过 USB 检查计划。".into());
        }
        if !confirmed
            || ticket.id != confirmation
            || !allowed_with_recovery(
                ticket.mode,
                &ticket.phase,
                ticket.rollback_legacy_available,
                ticket.recovery_only,
            )
            .contains(&action.name())
        {
            return Err("请确认当前 USB 设备的具体变更与恢复计划后再执行此操作。".into());
        }
        let fingerprint = ticket.fingerprint.clone();
        let mode = ticket.mode;
        let prepared_phase = ticket.phase.clone();
        let recovery_only = ticket.recovery_only;
        let operation = self.gate.acquire("usb")?;
        inner.ticket = None;
        inner.snapshot.confirmation_id = None;
        inner.snapshot.allowed_actions.clear();
        inner.snapshot.active = true;
        inner.snapshot.state = "running";
        inner.snapshot.phase = "enumerating";
        inner.snapshot.set_adb_status(AdbStatus::Checking);
        inner.snapshot.transaction_started = false;
        inner.snapshot.message = "正在重新确认唯一 USB 设备与本次计划的身份…".into();
        Ok(UsbRequest {
            action,
            fingerprint: Some(fingerprint),
            mode: Some(mode),
            prepared_phase: Some(prepared_phase),
            recovery_only: Some(recovery_only),
            _operation: operation,
        })
    }

    fn stage(&self, phase: &'static str, message: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.snapshot.phase = phase;
        inner.snapshot.message = message.to_owned();
    }
    fn prepared(
        &self,
        fingerprint: String,
        phase: String,
        mode: Mode,
        rollback_legacy_available: bool,
        recovery_only: bool,
    ) {
        let actions = allowed_with_recovery(mode, &phase, rollback_legacy_available, recovery_only);
        if actions.is_empty() {
            self.failed(
                "读取到未支持的事务阶段或恢复来源，现有记录保留。请重新检查，未签发变更确认票据。",
                true,
            );
            return;
        }
        let Some(id) = confirmation_id() else {
            self.failed("无法生成计划确认编号，请重试。", false);
            return;
        };
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.snapshot.active = false;
        inner.snapshot.state = "ready";
        inner.snapshot.phase = "prepared";
        inner.snapshot.service_phase = phase.clone();
        inner.snapshot.mode = mode.name();
        inner.snapshot.plan = plan_view(mode, recovery_only);
        inner.snapshot.recovery_only = recovery_only;
        inner.snapshot.allowed_actions = actions;
        inner.snapshot.confirmation_id = Some(id.clone());
        inner.snapshot.message =
            "USB 身份与启动入口检查完成。阅读以下具体变更和恢复方法，确认后选择操作。".into();
        inner.ticket = Some(Ticket {
            id,
            fingerprint,
            phase,
            mode,
            rollback_legacy_available,
            recovery_only,
        });
    }
    pub fn failed(&self, message: &str, recovery: bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.snapshot.active = false;
        inner.snapshot.state = if recovery { "needs-inspect" } else { "failed" };
        inner.snapshot.phase = "failed";
        if inner.snapshot.adb_status == AdbStatus::Checking {
            inner.snapshot.set_adb_status(AdbStatus::Unavailable);
        }
        inner.snapshot.mode = Mode::Unverified.name();
        inner.snapshot.service_phase.clear();
        inner.snapshot.recovery_only = false;
        inner.snapshot.message = message.to_owned();
        inner.snapshot.recovery_required |= recovery;
        inner.snapshot.confirmation_id = None;
        inner.snapshot.allowed_actions.clear();
        inner.ticket = None;
    }
    fn transaction_started(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.snapshot.transaction_started = true;
        inner.snapshot.recovery_required = true;
    }
    fn validate_request_plan(
        &self,
        request: &UsbRequest,
        current: &Inspection,
    ) -> Result<(), String> {
        if self.gate.closing() {
            return Err("应用正在退出，未开始新的设备变更。".into());
        }
        if request.mode != Some(current.mode)
            || request.prepared_phase.as_deref() != Some(current.status.phase.as_str())
            || request.recovery_only != Some(current.recovery_only)
            || !allowed_with_recovery(
                current.mode,
                &current.status.phase,
                current.rollback_legacy_available,
                current.recovery_only,
            )
            .contains(&request.action.name())
        {
            return Err("USB 事务类型或阶段已改变，请重新检查并确认具体计划。".into());
        }
        Ok(())
    }
    fn completed(&self, status: e1_service::InstallationStatus, action: Action, mode: Mode) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.ticket = None;
        inner.snapshot.confirmation_id = None;
        inner.snapshot.allowed_actions.clear();
        inner.snapshot.active = false;
        inner.snapshot.state = "complete";
        inner.snapshot.phase = "complete";
        inner.snapshot.mode = mode.name();
        inner.snapshot.service_phase = status.phase;
        inner.snapshot.plan = plan_view(mode, false);
        inner.snapshot.recovery_only = false;
        inner.snapshot.recovery_required = false;
        let message = match action {
            Action::UpdateAgent => "设备服务已更新，已通过身份验证和录音清单检查。原配对保留。",
            Action::RecoverAgent => "已恢复经校验的设备服务和安装记录。",
            Action::Install => "TLS 服务安装与身份健康检查完成。设备重启和纯 Wi-Fi 使用仍需实机验收。",
            Action::UpgradeTls => "已完成显式 TLS 升级与健康检查。旧 v2 恢复快照保留，只有明确选择恢复旧 v2 才会切回明文协议。",
            Action::Resume => "已通过 USB 恢复对应服务，身份健康检查通过。TLS 事务保持 TLS。",
            Action::Disable => "已停用自有服务；安装与配对保留，重新启用需要 USB。",
            Action::Uninstall if status.preserved_directory => "已卸载可校验的旧 v2 自有文件；其他内容与非空目录保留。",
            Action::Uninstall => "已卸载旧 v2 自有服务和启动入口；原厂程序、录音及 ADB 授权保留。",
            Action::CleanupTls if status.preserved_directory => "已清理可校验的 TLS 自有文件；其他内容与非空目录保留。",
            Action::CleanupTls => "已清理 TLS 自有服务、入口及对应恢复材料；原厂程序、录音和 ADB 授权保留。",
            Action::RollbackLegacy => "已按明确请求恢复旧 v2 配置与入口。该服务使用旧明文协议，TLS 自有文件已按归属校验清理。",
            Action::Probe | Action::Prepare => "USB 检查完成。",
        };
        inner.snapshot.message = format!("{message} 如需其他操作，请重新检查 USB 连接。");
    }
}

fn trusted_tls_payloads() -> e1_service::Result<e1_service::TlsPayloads> {
    if format!("{:x}", Sha256::digest(TLS_AGENT)) != TLS_HELPER_SHA256 {
        return Err(e1_service::Error::Invalid(
            "TLS helper candidate hash does not match the reviewed build",
        ));
    }
    e1_service::TlsPayloads::new(TLS_AGENT.to_vec())
}

fn usb_error(error: e1_usb::Error) -> &'static str {
    match error {
        e1_usb::Error::NoDevice => {
            "未发现 E1 USB ADB 设备。请使用数据线直连并开启设备 ADB 后重试。"
        }
        e1_usb::Error::MultipleDevices => "检测到多台 E1，请只保留要设置的一台 USB 连接后重试。",
        e1_usb::Error::Unauthorized => "检测到 E1 USB 调试，请在 E1 上允许这台电脑，然后重试。",
        e1_usb::Error::Timeout => {
            "USB 连接或授权超时。请检查数据线，并在 E1 上允许此电脑授权后重试。"
        }
        e1_usb::Error::Key => {
            "现有本机授权密钥不可读取，已保留。请检查私有应用目录权限，不能直接覆盖此密钥。"
        }
        e1_usb::Error::WrongDevice | e1_usb::Error::MissingSerial => {
            "USB 设备身份不符合 E1 配对要求，未开始安装。"
        }
        _ => "原生 USB 操作未完成，请检查设备连接与授权后重试。Windows 驱动绑定尚未实机验证。",
    }
}

fn service_error(error: e1_service::Error) -> (&'static str, bool) {
    match error {
        e1_service::Error::RecoveryNeeded => ("设备服务需要恢复。已保留本机恢复记录。请保持 USB 连接，重新检查后恢复或卸载；也请确认应用的本地网络权限。", true),
        e1_service::Error::RollbackIncomplete => ("无法确认恢复已完成，安装记录已保留。请接回同一 E1 的 USB，检查恢复状态后继续卸载或恢复。", true),
        e1_service::Error::Conflict(_) => ("设备入口或自有文件与预期不符，拒绝覆盖或删除，原内容保留。请检查后重试。", false),
        e1_service::Error::Identity => ("USB 设备与已确认计划的身份不符，未继续操作。请连接原设备并重新检查。", false),
        e1_service::Error::InvalidRecord => ("安装恢复记录不符合要求，拒绝覆盖或删除。请保留记录并检查。", true),
        e1_service::Error::Busy => ("另一个安装事务正在进行，请稍后重试。", false),
        e1_service::Error::Io(_) => ("无法访问本机私有安装状态目录，现有文件保留，请检查访问权限。", true),
        _ => ("设备服务操作未完成。请保持 USB 连接，重新检查安装与恢复状态后再操作。", true),
    }
}

#[derive(Serialize, Deserialize)]
struct RecoveryMarker {
    owner: String,
    action: String,
    fingerprint: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    phase: Option<String>,
}

fn marker_path(directory: &Path) -> PathBuf {
    directory.join("desktop-usb-operation.json")
}
fn verify_marker(path: &Path) -> Result<(), String> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if !metadata.file_type().is_file() {
            return Err("本地 USB 恢复标记类型异常，已保留，请检查。".into());
        }
        let bytes = fs::read(path).map_err(|_| "无法读取本地 USB 恢复标记。".to_owned())?;
        let marker: RecoveryMarker = serde_json::from_slice(&bytes)
            .map_err(|_| "本地 USB 恢复标记无效，已保留。".to_owned())?;
        if marker.owner != MARKER_OWNER {
            return Err("本地 USB 恢复标记不属于此应用，拒绝覆盖。".into());
        }
    }
    Ok(())
}
fn write_marker(
    directory: &Path,
    action: Action,
    fingerprint: &str,
    mode: Mode,
    phase: &str,
) -> Result<(), String> {
    let path = marker_path(directory);
    verify_marker(&path)?;
    let mut random = [0; 8];
    getrandom::fill(&mut random).map_err(|_| "无法准备 USB 恢复记录。".to_owned())?;
    let temporary = directory.join(format!(".desktop-usb-{:x}.tmp", u64::from_ne_bytes(random)));
    let result = (|| -> std::io::Result<()> {
        fs::create_dir_all(directory)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        let marker = RecoveryMarker {
            owner: MARKER_OWNER.into(),
            action: action.name().into(),
            fingerprint: fingerprint.into(),
            mode: Some(mode.name().into()),
            phase: Some(phase.into()),
        };
        file.write_all(&serde_json::to_vec(&marker)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|_| "无法安全保存 USB 事务恢复标记，未开始设备变更。".into())
}
fn clear_marker(directory: &Path) -> Result<(), String> {
    let path = marker_path(directory);
    verify_marker(&path)?;
    if path.exists() {
        fs::remove_file(path)
            .map_err(|_| "服务操作已结束，但本地恢复标记无法清理，请重新检查。".to_owned())?;
    }
    Ok(())
}

struct Inspection {
    mode: Mode,
    status: e1_service::InstallationStatus,
    rollback_legacy_available: bool,
    recovery_only: bool,
}
async fn inspect_for_plan<R: e1_service::Remote>(
    legacy: &e1_service::Installer<'_, R>,
    tls: &e1_service::TlsInstaller<'_, R>,
    fingerprint: &str,
) -> e1_service::Result<Inspection> {
    // Only None permits legacy inspection. An invalid TLS record is never an
    // instruction to read legacy state or to downgrade the operation.
    match tls.recorded_status()? {
        Some(recorded) => {
            let mut status = tls.inspect(fingerprint).await?;
            let current = tls
                .recorded_status()?
                .ok_or(e1_service::Error::InvalidRecord)?;
            if current.origin != recorded.origin
                || current.installation.phase != status.phase
                || current.installation.remote_dir != status.remote_dir
            {
                return Err(e1_service::Error::Conflict(
                    "TLS transaction changed during inspection",
                ));
            }
            if current.update_available && !current.recovery_only {
                status.phase = "update-available".into();
            }
            let mode = match current.origin {
                e1_service::TlsOrigin::Fresh => Mode::TlsFresh,
                e1_service::TlsOrigin::LegacyMigration => Mode::TlsMigration,
            };
            Ok(Inspection {
                mode,
                status,
                rollback_legacy_available: current.rollback_legacy_available,
                recovery_only: current.recovery_only,
            })
        }
        None => {
            let status = match legacy.inspect(fingerprint).await {
                Ok(status) => status,
                Err(_) => legacy.inspect_recovery(fingerprint).await?,
            };
            if status.phase == "not-installed" {
                // New users install TLS by default, after its own preflight.
                Ok(Inspection {
                    mode: Mode::TlsFresh,
                    status: tls.inspect(fingerprint).await?,
                    rollback_legacy_available: false,
                    recovery_only: false,
                })
            } else {
                Ok(Inspection {
                    mode: Mode::LegacyV2,
                    status,
                    rollback_legacy_available: false,
                    recovery_only: false,
                })
            }
        }
    }
}

async fn native_operation(manager: &UsbManager, request: &UsbRequest) -> Result<(), String> {
    let directory = manager
        .directory
        .as_ref()
        .ok_or_else(|| "当前平台没有可用的私有应用目录。".to_owned())?;
    let devices = e1_usb::enumerate(Duration::from_secs(3))
        .await
        .map_err(|error| {
            manager.set_adb_status(AdbStatus::Unavailable);
            usb_error(error).to_owned()
        })?;
    let adb_failure = |error| {
        manager.set_adb_status(AdbStatus::from_usb_error(&error));
        usb_error(error).to_owned()
    };
    let device = e1_usb::select_e1(&devices, None).map_err(adb_failure)?;
    let fingerprint = device.fingerprint();
    if request
        .fingerprint
        .as_ref()
        .is_some_and(|expected| expected != &fingerprint)
    {
        manager.set_adb_status(AdbStatus::WrongDevice);
        return Err("USB 设备与已确认的计划身份不符，请连接原设备。".into());
    }
    let key_path = directory.join("adbkey");
    manager.stage(
        "key",
        "正在复用已有本机授权；只有本次明确点击设置且密钥不存在时才初始化。",
    );
    if matches!(request.action, Action::Prepare) {
        e1_usb::load_or_create_key(&key_path)
    } else {
        e1_usb::read_key(&key_path)
    }
    .map_err(adb_failure)?;
    manager.stage(
        "authorizing",
        "请在 E1 屏幕上允许此电脑的 USB ADB 授权，最多等待 30 秒；不会开始安装。",
    );
    let session = e1_usb::UsbSession::connect(&device, &key_path, Duration::from_secs(30))
        .await
        .map_err(adb_failure)?;
    manager.set_adb_status(AdbStatus::Connected);
    #[cfg(target_os = "macos")]
    let address = session
        .shell_checked(
            "cat /sys/class/bluetooth/hci0/address",
            Duration::from_secs(2),
        )
        .await
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let remote = e1_service::NativeRemote::new(session);
    #[cfg(any(windows, target_os = "macos"))]
    let host = e1_service::Remote::current_host(&remote).await.ok();
    #[cfg(windows)]
    if matches!(request.action, Action::Prepare) {
        let session = directory.join("wifi-session.json");
        let matched = crate::connection::windows::remember_usb(&session, &fingerprint, host);
        if session.exists()
            && !directory.join("persistent-tls-install.json").is_file()
            && !directory.join("persistent-install.json").is_file()
        {
            // A secondary computer may learn a network hint, never take
            // ownership or prepare a new service for the imported session.
            if !matched {
                return Err("未能确认已配对的 E1 或其 Wi-Fi 地址，请检查设备和网络。".into());
            }
            let mut inner = manager.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.snapshot.active = false;
            inner.snapshot.state = "complete";
            inner.snapshot.phase = "address";
            inner.snapshot.message =
                "已读取配对设备的网络地址，将重新验证连接。更新设备服务请使用原维护电脑。".into();
            return Ok(());
        }
    }
    #[cfg(target_os = "macos")]
    let remote = {
        use crate::connection::direct::{preference, stream_for, Preference};
        let route = preference();
        match address.as_deref().and_then(stream_for) {
            Some(link) if route != Preference::Wifi => {
                remote.with_direct_health(link, route == Preference::Bluetooth || host.is_none())
            }
            _ => remote,
        }
    };
    let installer =
        e1_service::Installer::maintenance(&remote, e1_service::Paths::in_directory(directory))
            .map_err(|error| service_error(error).0.to_owned())?;
    let tls = e1_service::TlsInstaller::new(
        &remote,
        e1_service::Paths::in_directory(directory),
        trusted_tls_payloads().map_err(|error| service_error(error).0.to_owned())?,
    )
    .map_err(|error| service_error(error).0.to_owned())?;
    if manager.gate.closing() {
        return Err("应用正在退出，未开始新的设备变更。".into());
    }
    manager.stage("inspecting", "正在只读校验事务类型、USB 身份、启动入口及自有文件归属。未完成事务只通过严格恢复检查后提供清理操作。");
    let current = match inspect_for_plan(&installer, &tls, &fingerprint).await {
        Ok(current) => current,
        Err(error) => {
            let (message, recovery) = service_error(error);
            manager.failed(message, recovery);
            return Ok(());
        }
    };
    if matches!(request.action, Action::Prepare) {
        #[cfg(target_os = "macos")]
        crate::connection::remember_usb(&fingerprint, address.as_deref(), host);
        manager.prepared(
            fingerprint,
            current.status.phase,
            current.mode,
            current.rollback_legacy_available,
            current.recovery_only,
        );
        return Ok(());
    }
    manager.validate_request_plan(request, &current)?;
    write_marker(
        directory,
        request.action,
        &fingerprint,
        current.mode,
        &current.status.phase,
    )?;
    manager.transaction_started();
    manager.stage(
        "transaction",
        "正在执行已确认的 userdata 事务。请保持 USB 连接，退出时会等待安全收尾。",
    );
    let result = match (current.mode, request.action) {
        (Mode::TlsFresh | Mode::TlsMigration, Action::UpdateAgent) => {
            tls.update_agent(&fingerprint).await
        }
        (Mode::TlsFresh | Mode::TlsMigration, Action::RecoverAgent) => {
            tls.recover_agent(&fingerprint).await
        }
        (Mode::TlsFresh, Action::Install) => tls.install(&fingerprint).await,
        (Mode::LegacyV2, Action::UpgradeTls) => tls.upgrade_from_legacy(&fingerprint).await,
        (Mode::LegacyV2, Action::Resume) => installer.resume(&fingerprint).await,
        (Mode::LegacyV2, Action::Disable) => installer.disable(&fingerprint).await,
        (Mode::LegacyV2, Action::Uninstall) => installer.uninstall(&fingerprint).await,
        (Mode::TlsFresh | Mode::TlsMigration, Action::Resume) => tls.resume(&fingerprint).await,
        (Mode::TlsFresh | Mode::TlsMigration, Action::Disable) => tls.disable(&fingerprint).await,
        (Mode::TlsFresh, Action::CleanupTls) => tls.rollback(&fingerprint).await,
        (Mode::TlsMigration, Action::RollbackLegacy) => tls.rollback_upgrade(&fingerprint).await,
        _ => Err(e1_service::Error::Conflict(
            "Action does not match the inspected transaction mode",
        )),
    };
    match result {
        Ok(status) => {
            #[cfg(target_os = "macos")]
            crate::connection::remember_usb(&fingerprint, address.as_deref(), host);
            clear_marker(directory)?;
            let mode = match request.action {
                Action::UpgradeTls => Mode::TlsMigration,
                Action::RollbackLegacy => Mode::LegacyV2,
                Action::Uninstall | Action::CleanupTls => Mode::TlsFresh,
                _ => current.mode,
            };
            manager.completed(status, request.action, mode);
            Ok(())
        }
        Err(error) => {
            let (message, recovery) = service_error(error);
            manager.failed(message, recovery);
            Ok(())
        }
    }
}

pub fn spawn(manager: UsbManager, request: UsbRequest) {
    let fallback = manager.clone();
    let probing = matches!(request.action, Action::Probe);
    // Retain the lease through the failure callback if the probe unwinds.
    let probe_lease = probing.then(|| request._operation.clone());
    crate::background(
        move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build();
            if probing {
                let status = match runtime {
                    Ok(runtime) => {
                        let private_key =
                            manager.directory.as_ref().map(|path| path.join("adbkey"));
                        runtime
                            .block_on(e1_usb::probe_e1(
                                private_key.as_deref(),
                                Duration::from_secs(3),
                            ))
                            .into()
                    }
                    Err(_) => AdbStatus::Unavailable,
                };
                manager.probe_finished(status);
                return;
            }
            match runtime {
                Ok(runtime) => {
                    if let Err(message) = runtime.block_on(native_operation(&manager, &request)) {
                        let recovery = manager.snapshot().transaction_started
                            || manager.snapshot().recovery_required;
                        manager.failed(&message, recovery);
                    }
                }
                Err(_) => manager.failed("无法启动原生 USB 后台任务，请重试。", false),
            }
        },
        move || {
            if let Some(_lease) = probe_lease {
                fallback.probe_finished(AdbStatus::Unavailable);
                return;
            }
            fallback.failed(
                "USB 任务意外结束。请接回同一设备检查恢复状态，现有记录保留。",
                true,
            );
        },
    );
}

#[cfg(test)]
mod tests;
