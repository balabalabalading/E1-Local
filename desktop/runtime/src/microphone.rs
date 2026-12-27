use crate::operation::{OperationGate, OperationLease};
#[cfg(voice_logs)]
use crate::voice_log::Trace;
#[cfg(voice_logs)]
use e1_microphone::{DiagnosticEvent, SessionResult};
use e1_microphone::{Microphone, Options, Phase, RemoteStop, StopMode};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputChoice {
    id: String,
    name: String,
    format: Option<String>,
    supported: bool,
    reason: &'static str,
}

fn choice(device: e1_audio::OutputDevice, platform: &str) -> OutputChoice {
    let name = device.name.to_ascii_lowercase();
    let virtual_device = match platform {
        "macos" => name.contains("blackhole"),
        "windows" => cable_endpoint(&name, "cable input"),
        _ => false,
    };
    let supported = virtual_device && device.format.is_some();
    OutputChoice {
        id: device.id,
        name: device.name,
        format: device.format.map(|format| {
            format!(
                "{} Hz · {} 声道 · {}",
                format.sample_rate, format.channels, format.sample_format
            )
        }),
        supported,
        reason: if !virtual_device {
            "请选择 BlackHole（macOS）或 CABLE Input（Windows）虚拟输出。"
        } else if !supported {
            "此端点没有支持的单/双声道音频格式。"
        } else {
            "受支持的虚拟输出；仍需实际应用收音验收。"
        },
    }
}

pub(crate) fn cable_endpoint(name: &str, expected: &str) -> bool {
    let label = name.trim().to_ascii_lowercase();
    label == expected
        || label
            .strip_prefix(expected)
            .is_some_and(|s| s.starts_with(" ("))
}

struct CaptureSession {
    controller: Arc<Microphone>,
    transport: Option<&'static str>,
}

fn transport_of(client: &e1_desktop_core::Client) -> &'static str {
    if client.is_direct() {
        "bluetooth"
    } else {
        "wifi"
    }
}

fn native_session(
    client: e1_desktop_core::Client,
    output: String,
) -> Result<CaptureSession, String> {
    let transport = Some(transport_of(&client));
    let controller = Microphone::native(client, output, 300, Options::default())
        .map(Arc::new)
        .map_err(|_| "无法创建麦克风会话，请检查所选音频输出和配对。".to_owned())?;
    Ok(CaptureSession {
        controller,
        transport,
    })
}

trait Platform: Send + Sync {
    fn outputs(&self) -> Result<Vec<OutputChoice>, String>;
    fn create(&self, output: &str, cancelled: &AtomicBool) -> Result<CaptureSession, String>;
}

struct NativePlatform {
    gate: Arc<OperationGate>,
}
impl Platform for NativePlatform {
    fn outputs(&self) -> Result<Vec<OutputChoice>, String> {
        e1_audio::enumerate_output_devices()
            .map(|devices| {
                devices
                    .into_iter()
                    .map(|device| choice(device, std::env::consts::OS))
                    .collect()
            })
            .map_err(|_| "无法读取音频输出设备，请检查设备连接后重试。".into())
    }
    fn create(&self, output: &str, cancelled: &AtomicBool) -> Result<CaptureSession, String> {
        let path = crate::connection::default_pairing_path()
            .ok_or_else(|| "当前平台没有可用配对目录。".to_owned())?;
        let client = crate::connection::microphone_client(&path, &|| {
            self.gate.closing() || cancelled.load(Ordering::Acquire)
        })?;
        native_session(client, output.to_owned())
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioView {
    pub(crate) input_frames: u64,
    queued_frames: usize,
    dropped_frames: u64,
    underrun_frames: u64,
    stream_errors: u64,
    overloads: u64,
    peak: f32,
    rms: f32,
}
impl From<e1_audio::AudioStats> for AudioView {
    fn from(stats: e1_audio::AudioStats) -> Self {
        Self {
            input_frames: stats.input_frames,
            queued_frames: stats.queued_frames,
            dropped_frames: stats.dropped_frames,
            underrun_frames: stats.underrun_frames,
            stream_errors: stats.stream_errors,
            overloads: stats.overloads,
            peak: stats.peak,
            rms: stats.rms,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum InputOwner {
    Manual,
    Keys,
    Consumer,
}

#[cfg(voice_logs)]
fn request_trace(owner: InputOwner, origin: Option<Trace>) -> Trace {
    let detail = match owner {
        InputOwner::Manual => "manual",
        InputOwner::Keys => "keys",
        InputOwner::Consumer => "consumer",
    };
    match origin {
        Some(trace) => trace.request(detail),
        None => Trace::new().request_only(detail),
    }
}

#[cfg(voice_logs)]
fn log_capture(trace: Trace, event: DiagnosticEvent) {
    let (event, detail) = match event {
        DiagnosticEvent::Health(window) => return trace.health(window),
        DiagnosticEvent::Summary(summary) => return trace.summary(summary),
        DiagnosticEvent::OutputReady => ("mic_output", "ready"),
        DiagnosticEvent::Running => ("mic_running", "ready"),
        DiagnosticEvent::FirstFrame => ("mic_first_frame", "accepted"),
        DiagnosticEvent::StopRequested(mode) => ("mic_stop", stop_kind(mode)),
        DiagnosticEvent::LocalFinished => ("mic_local_finish", "released"),
        DiagnosticEvent::RemotePending => ("mic_remote_stop", "pending"),
        DiagnosticEvent::RemoteAcknowledged => ("mic_remote_stop", "acknowledged"),
        DiagnosticEvent::RemoteFailed => ("mic_remote_stop", "failed"),
        DiagnosticEvent::Finished(result) => (
            "mic_end",
            match result {
                SessionResult::Stopped => "stopped",
                SessionResult::Cancelled => "cancelled",
                SessionResult::OutputFailed => "output_failed",
                SessionResult::OutputTimedOut => "output_timed_out",
                SessionResult::ConnectionFailed => "connection_failed",
                SessionResult::StreamInterrupted => "stream_interrupted",
                SessionResult::RemoteStopFailed => "remote_stop_failed",
                SessionResult::WorkerFailed => "worker_failed",
            },
        ),
    };
    trace.emit(event, detail);
}

#[cfg(voice_logs)]
fn stop_kind(mode: StopMode) -> &'static str {
    match mode {
        StopMode::Immediate => "immediate",
        StopMode::Drain(_) => "drain",
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MicSnapshot {
    pub owner: Option<InputOwner>,
    pub local_finished: bool,
    pub phase: &'static str,
    pub prepared: bool,
    pub prepared_ms: u64,
    pub prepare_retry_ms: u64,
    pub active: bool,
    pub error: bool,
    pub message: String,
    pub remote_stop: &'static str,
    pub audio: Option<AudioView>,
    pub outputs: Vec<OutputChoice>,
    pub selected_output_id: Option<String>,
    pub selected_output_available: bool,
    pub enumerating: bool,
    pub platform: &'static str,
}

impl MicSnapshot {
    // The recorder accepts PREPARE_MIC during stop. It only authenticates a
    // single-use connection. The operation lease still protects actual MIC.
    pub(crate) fn may_prepare(&self) -> bool {
        let finishing = self.phase == "stopping"
            && matches!(self.owner, Some(InputOwner::Consumer | InputOwner::Keys))
            && !self.error;
        (!self.active || finishing) && self.prepared_ms <= 2000 && self.selected_output_available
    }
}

struct Inner {
    snapshot: MicSnapshot,
    controller: Option<Arc<Microphone>>,
    transport: Option<&'static str>,
    capture_confirmed: bool,
    operation: Option<OperationLease>,
    next_consumer: bool,
    #[cfg(voice_logs)]
    trace: Option<Trace>,
    #[cfg(voice_logs)]
    queued_trace: Option<Trace>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
struct Standby {
    epoch: u64,
    preparing: bool,
    authenticated: Option<(String, e1_desktop_core::Client)>,
    retry_after: Option<std::time::Instant>,
}
#[derive(Clone)]
pub struct MicrophoneManager {
    standby: Arc<Mutex<Standby>>,
    standby_changed: Arc<std::sync::Condvar>,
    inner: Arc<Mutex<Inner>>,
    gate: Arc<OperationGate>,
    platform: Arc<dyn Platform>,
    preferences: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preferences {
    selected_output_id: String,
}

impl MicrophoneManager {
    fn new(
        gate: Arc<OperationGate>,
        platform: Arc<dyn Platform>,
        preferences: Option<PathBuf>,
    ) -> Self {
        let selected = preferences
            .as_ref()
            .and_then(|path| fs::read(path).ok())
            .filter(|bytes| bytes.len() <= 64 * 1024)
            .and_then(|bytes| serde_json::from_slice::<Preferences>(&bytes).ok())
            .map(|preferences| preferences.selected_output_id)
            .filter(|id| !id.is_empty());
        Self {
            standby: Default::default(),
            standby_changed: Default::default(),
            inner: Arc::new(Mutex::new(Inner {
                snapshot: MicSnapshot {
                    phase: "idle",
                    owner: None,
                    local_finished: true,
                    prepared: false,
                    prepared_ms: 0,
                    prepare_retry_ms: 0,
                    active: false,
                    error: false,
                    message: "刷新音频设备并明确选择虚拟输出后，再主动开始麦克风。".into(),
                    remote_stop: "not-required",
                    audio: None,
                    outputs: vec![],
                    selected_output_id: selected,
                    selected_output_available: false,
                    enumerating: false,
                    platform: std::env::consts::OS,
                },
                controller: None,
                transport: None,
                capture_confirmed: false,
                operation: None,
                next_consumer: false,
                #[cfg(voice_logs)]
                trace: None,
                #[cfg(voice_logs)]
                queued_trace: None,
                cancelled: Arc::new(AtomicBool::new(false)),
            })),
            gate,
            platform,
            preferences,
        }
    }
    pub fn from_default(gate: Arc<OperationGate>) -> Self {
        let preferences = crate::connection::default_pairing_path().and_then(|path| {
            path.parent()
                .map(|parent| parent.join("microphone-settings.json"))
        });
        let platform = Arc::new(NativePlatform { gate: gate.clone() });
        Self::new(gate, platform, preferences)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn for_windows(gate: Arc<OperationGate>) -> Self {
        Self::new(gate.clone(), Arc::new(NativePlatform { gate }), None)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn select_cable(&self) -> Result<(), String> {
        let outputs = self.refresh_outputs()?.outputs;
        let mut candidates = outputs
            .iter()
            .filter(|o| o.supported && cable_endpoint(&o.name, "cable input"));
        let choice = candidates
            .next()
            .ok_or("没有找到受支持的 CABLE Input，请检查虚拟声卡。")?;
        if candidates.next().is_some() {
            return Err("发现多个 CABLE Input，无法确认使用哪个通道。".into());
        }
        self.select_output(&choice.id).map(|_| ())
    }
    pub fn snapshot(&self) -> MicSnapshot {
        let controller = self
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .controller
            .clone();
        if let Some(controller) = controller {
            self.observe(&controller);
        }
        let mut snapshot = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot
            .clone();
        let standby = self.standby.lock().unwrap();
        snapshot.prepare_retry_ms = standby.retry_after.map_or(0, |when| {
            when.saturating_duration_since(std::time::Instant::now())
                .as_millis() as u64
        });
        snapshot.prepared_ms = standby.authenticated.as_ref().map_or(0, |(_, c)| {
            c.microphone_reservation_left().as_millis() as u64
        });
        snapshot.prepared = snapshot.prepared_ms > 0;
        snapshot
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn actual_transport(&self) -> Option<&'static str> {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.snapshot.active {
            return inner.capture_confirmed.then_some(inner.transport).flatten();
        }
        drop(inner);
        self.standby
            .lock()
            .unwrap()
            .authenticated
            .as_ref()
            .filter(|(_, client)| client.microphone_prepared())
            .map(|(_, client)| transport_of(client))
    }

    pub(crate) fn disarm(&self) {
        let mut s = self.standby.lock().unwrap();
        *s = Standby {
            epoch: s.epoch.wrapping_add(1),
            ..Default::default()
        };
        self.standby_changed.notify_all();
    }
    pub(crate) fn prepare(&self, existing: Option<e1_desktop_core::Client>) {
        let mic = self.snapshot();
        if !mic.may_prepare() || self.gate.inputs_blocked() {
            return;
        }
        let mut slot = self.standby.lock().unwrap();
        if slot.preparing
            || slot
                .retry_after
                .is_some_and(|t| std::time::Instant::now() < t)
        {
            return;
        }
        // During renewal the prior reservation is still usable. A request
        // can take it immediately, invalidating this worker's epoch.
        if !mic.prepared {
            slot.authenticated = None;
        }
        slot.preparing = true;
        let epoch = slot.epoch;
        let manager = self.clone();
        if std::thread::Builder::new()
            .name("e1-mic-ready".into())
            .spawn(move || {
                let cancelled = || {
                    manager.gate.inputs_blocked() || manager.standby.lock().unwrap().epoch != epoch
                };
                let next = (|| {
                    let path = crate::connection::default_pairing_path()?;
                    let key = crate::connection::pairing_status(&path).setup_id?;
                    let client = existing
                        .or_else(|| crate::connection::microphone_client(&path, &cancelled).ok())?;
                    if cancelled() {
                        return None;
                    }
                    Some((key, client.prepare_microphone().ok()?))
                })();
                let mut s = manager.standby.lock().unwrap();
                if s.epoch == epoch {
                    s.preparing = false;
                    s.retry_after = next
                        .is_none()
                        .then(|| std::time::Instant::now() + Duration::from_secs(15));
                    if next.is_some()
                        || !s
                            .authenticated
                            .as_ref()
                            .is_some_and(|(_, c)| c.microphone_prepared())
                    {
                        s.authenticated = next;
                    }
                    drop(s);
                    manager.standby_changed.notify_all();
                    crate::input_changed();
                }
            })
            .is_err()
        {
            slot.preparing = false;
        }
    }
    pub fn refresh_outputs(&self) -> Result<MicSnapshot, String> {
        let _operation = self.gate.acquire("audio-devices")?;
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .snapshot
            .enumerating = true;
        let result = self.platform.outputs();
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.snapshot.enumerating = false;
        match result {
            Ok(outputs) => {
                inner.snapshot.selected_output_available = outputs.iter().any(|output| {
                    output.supported
                        && Some(&output.id) == inner.snapshot.selected_output_id.as_ref()
                });
                inner.snapshot.outputs = outputs;
                inner.snapshot.message = if inner.snapshot.selected_output_available {
                    "音频通道已就绪。开启后才会从 E1 接收声音。"
                } else if inner.snapshot.outputs.iter().any(|output| output.supported) {
                    "请选择虚拟音频通道。开启前不会采集声音。"
                } else {
                    "未发现受支持的虚拟输出。请按下方说明自行安装后刷新；应用不会安装驱动。"
                }
                .into();
                Ok(inner.snapshot.clone())
            }
            Err(message) => {
                inner.snapshot.selected_output_available = false;
                inner.snapshot.outputs.clear();
                inner.snapshot.message = message.clone();
                Err(message)
            }
        }
    }
    pub fn select_output(&self, id: &str) -> Result<MicSnapshot, String> {
        let _operation = self.gate.acquire("audio-devices")?;
        let outputs = self.platform.outputs().inspect_err(|_| {
            self.inner
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .snapshot
                .selected_output_available = false;
        })?;
        if !outputs
            .iter()
            .any(|output| output.id == id && output.supported)
        {
            return Err("请选择当前存在且受支持的虚拟输出，不会回退到扬声器。".into());
        }
        if let Some(path) = &self.preferences {
            save_selection(path, id)?;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.snapshot.outputs = outputs;
        inner.snapshot.selected_output_id = Some(id.to_owned());
        inner.snapshot.selected_output_available = true;
        inner.snapshot.message = "输出选择已保存。仅在输入时采集声音。".into();
        Ok(inner.snapshot.clone())
    }
    pub fn start(&self) -> Result<MicSnapshot, String> {
        self.start_for(InputOwner::Manual)
    }
    #[cfg(voice_logs)]
    pub(crate) fn log_manual_start_rejected(&self) {
        request_trace(InputOwner::Manual, None).emit("mic_end", "keys_active");
    }
    #[cfg(any(test, not(voice_logs)))]
    pub(crate) fn consumer_demand(&self, active: bool) -> Result<(), String> {
        self.consumer_demand_with_origin(
            active,
            #[cfg(voice_logs)]
            None,
        )
    }
    pub(crate) fn consumer_demand_with_origin(
        &self,
        active: bool,
        #[cfg(voice_logs)] origin: Option<Trace>,
    ) -> Result<(), String> {
        // A key can cause WeType to acquire the input. Its matching close
        // must never stop a session owned by the physical key (or vice versa).
        if !active {
            self.request_drain_for(InputOwner::Consumer);
            return Ok(());
        }
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.snapshot.active {
            if inner.snapshot.owner == Some(InputOwner::Consumer)
                && inner.cancelled.load(Ordering::Acquire)
                && !self.gate.inputs_blocked()
            {
                #[cfg(voice_logs)]
                if !inner.next_consumer {
                    let trace = request_trace(InputOwner::Consumer, origin);
                    trace.emit("mic_queued", "consumer");
                    inner.queued_trace = Some(trace);
                }
                inner.next_consumer = true;
            } else {
                #[cfg(voice_logs)]
                request_trace(InputOwner::Consumer, origin).emit("mic_end", "already_active");
            }
            return Ok(());
        }
        self.begin(
            inner,
            InputOwner::Consumer,
            #[cfg(voice_logs)]
            origin,
        )
        .map(|_| ())
    }
    pub(crate) fn start_for(&self, owner: InputOwner) -> Result<MicSnapshot, String> {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        self.begin(
            inner,
            owner,
            #[cfg(voice_logs)]
            None,
        )
    }
    #[cfg(voice_logs)]
    pub(crate) fn start_for_key(&self, origin: Trace) -> Result<MicSnapshot, String> {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        self.begin(inner, InputOwner::Keys, Some(origin))
    }
    fn begin(
        &self,
        mut inner: std::sync::MutexGuard<'_, Inner>,
        owner: InputOwner,
        #[cfg(voice_logs)] origin: Option<Trace>,
    ) -> Result<MicSnapshot, String> {
        #[cfg(voice_logs)]
        let trace = request_trace(owner, origin);
        let id = inner
            .snapshot
            .selected_output_id
            .as_ref()
            .filter(|id| {
                inner.snapshot.selected_output_available
                    && inner
                        .snapshot
                        .outputs
                        .iter()
                        .any(|output| &output.id == *id && output.supported)
            })
            .cloned()
            .ok_or_else(|| {
                #[cfg(voice_logs)]
                trace.emit("mic_end", "output_unavailable");
                "请先刷新并明确选择受支持的虚拟输出。".to_owned()
            })?;
        inner.operation = Some(self.gate.acquire("microphone").inspect_err(|_| {
            #[cfg(voice_logs)]
            trace.emit(
                "mic_end",
                if self.gate.inputs_blocked() {
                    "inputs_blocked"
                } else {
                    "gate_busy"
                },
            );
        })?);
        self.launch(
            inner,
            owner,
            id,
            #[cfg(voice_logs)]
            trace,
        )
    }
    fn launch(
        &self,
        mut inner: std::sync::MutexGuard<'_, Inner>,
        owner: InputOwner,
        id: String,
        #[cfg(voice_logs)] trace: Trace,
    ) -> Result<MicSnapshot, String> {
        #[cfg(voice_logs)]
        {
            trace.emit("mic_start", "accepted");
            inner.trace = Some(trace);
        }
        inner.next_consumer = false;
        inner.controller = None;
        inner.transport = None;
        inner.capture_confirmed = false;
        inner.snapshot.audio = None;
        inner.snapshot.remote_stop = "not-required";
        inner.cancelled = Arc::new(AtomicBool::new(false));
        let cancelled = inner.cancelled.clone();
        inner.snapshot.phase = "starting";
        inner.snapshot.owner = Some(owner);
        inner.snapshot.local_finished = false;
        inner.snapshot.active = true;
        inner.snapshot.error = false;
        inner.snapshot.message = "正在验证 E1 地址并准备所选音频输出…".into();
        let snapshot = inner.snapshot.clone();
        drop(inner);
        crate::input_changed();
        let manager = self.clone();
        if std::thread::Builder::new()
            .name("e1-app-mic-session".into())
            .spawn(move || {
                manager.prepare_and_observe(
                    id,
                    cancelled,
                    #[cfg(voice_logs)]
                    trace,
                )
            })
            .is_err()
        {
            self.preparation_failed(
                "无法创建麦克风后台任务。".into(),
                false,
                #[cfg(voice_logs)]
                "worker_failed",
            );
            return Err("无法创建麦克风后台任务。".into());
        }
        Ok(snapshot)
    }
    fn preparation_failed(
        &self,
        message: String,
        cancelled: bool,
        #[cfg(voice_logs)] reason: &'static str,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        #[cfg(voice_logs)]
        if let Some(trace) = inner.trace.take() {
            trace.unstarted_summary();
            trace.emit("mic_end", reason);
        }
        inner.snapshot.phase = if cancelled { "stopped" } else { "failed" };
        inner.snapshot.active = false;
        inner.snapshot.owner = None;
        inner.snapshot.local_finished = true;
        inner.snapshot.error = !cancelled;
        inner.snapshot.message = message;
        self.complete(inner);
        crate::input_changed();
    }
    // Reuse the lease only for a *new* demand that arrived while the previous
    // consumer was stopping. No timer, no second click and no restart after an
    // error. A release, explicit stop or sleep revokes that demand under lock.
    fn complete(&self, mut inner: std::sync::MutexGuard<'_, Inner>) {
        #[cfg(voice_logs)]
        {
            inner.trace = None;
        }
        if std::mem::take(&mut inner.next_consumer)
            && !inner.snapshot.error
            && !self.gate.inputs_blocked()
        {
            if let Some(id) = inner.snapshot.selected_output_id.clone() {
                #[cfg(voice_logs)]
                let trace = inner
                    .queued_trace
                    .take()
                    .unwrap_or_else(|| request_trace(InputOwner::Consumer, None));
                let _ = self.launch(
                    inner,
                    InputOwner::Consumer,
                    id,
                    #[cfg(voice_logs)]
                    trace,
                );
                return;
            }
        }
        #[cfg(voice_logs)]
        if let Some(trace) = inner.queued_trace.take() {
            trace.emit("mic_end", "queue_revoked");
        }
        inner.operation.take();
    }
    fn prepare_and_observe(
        &self,
        id: String,
        cancelled: Arc<AtomicBool>,
        #[cfg(voice_logs)] trace: Trace,
    ) {
        // Address resolution never holds the UI/status/exit mutex. The complete
        // preparation still owns the operation lease, including cancellation.
        let ready = {
            let mut s = self.standby.lock().unwrap();
            // An explicit request may arrive while PREPARE_MIC is in flight.
            // Let that one authentication finish instead of racing it with a
            // second RFCOMM connection. Stop and suspend remain interruptible.
            let deadline = std::time::Instant::now() + Duration::from_millis(1100);
            while s.preparing
                && !s
                    .authenticated
                    .as_ref()
                    .is_some_and(|(_, c)| c.microphone_prepared())
                && std::time::Instant::now() < deadline
            {
                if cancelled.load(Ordering::Acquire) || self.gate.inputs_blocked() {
                    drop(s);
                    self.preparation_failed(
                        "已取消麦克风准备，未启动采音。".into(),
                        true,
                        #[cfg(voice_logs)]
                        "cancelled",
                    );
                    return;
                }
                s = self
                    .standby_changed
                    .wait_timeout(s, Duration::from_millis(50))
                    .unwrap()
                    .0;
            }
            // Cancellation can win just as the reservation becomes ready or
            // before this worker even starts. Leave the connection available
            // for a newer request, without creating a second controller.
            if cancelled.load(Ordering::Acquire) || self.gate.inputs_blocked() {
                drop(s);
                self.preparation_failed(
                    "已取消麦克风准备，未启动采音。".into(),
                    true,
                    #[cfg(voice_logs)]
                    "cancelled",
                );
                return;
            }
            let staged = s.authenticated.take();
            *s = Standby {
                epoch: s.epoch.wrapping_add(1),
                ..Default::default()
            };
            staged
        };
        let result = match ready {
            Some((key, client))
                if client.microphone_prepared()
                    && crate::connection::default_pairing_status()
                        .setup_id
                        .as_ref()
                        == Some(&key) =>
            {
                #[cfg(voice_logs)]
                trace.emit("mic_prepare", "warm_hit");
                native_session(client, id)
            }
            _ => {
                #[cfg(voice_logs)]
                trace.emit("mic_prepare", "warm_miss");
                self.platform.create(&id, &cancelled)
            }
        };
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if cancelled.load(Ordering::Acquire) || self.gate.inputs_blocked() {
            drop(inner);
            self.preparation_failed(
                "已取消麦克风准备，未启动采音。".into(),
                true,
                #[cfg(voice_logs)]
                "cancelled",
            );
            return;
        }
        let CaptureSession {
            controller,
            transport,
        } = match result {
            Ok(session) => session,
            Err(message) => {
                drop(inner);
                self.preparation_failed(
                    message,
                    false,
                    #[cfg(voice_logs)]
                    "connection_failed",
                );
                return;
            }
        };
        // Serialize the final cancellation check with request_exit/stop. start()
        // only launches the native session; it does not resolve an address.
        #[cfg(voice_logs)]
        let started = {
            trace.emit("mic_transport", transport.unwrap_or("unknown"));
            controller.start_with_diagnostics(move |event| log_capture(trace, event))
        };
        #[cfg(not(voice_logs))]
        let started = controller.start();
        if started.is_err() {
            drop(inner);
            self.preparation_failed(
                "麦克风会话启动失败，未确认采音成功。".into(),
                false,
                #[cfg(voice_logs)]
                "worker_failed",
            );
            return;
        }
        inner.controller = Some(controller.clone());
        inner.transport = transport;
        drop(inner);
        let started = std::time::Instant::now();
        let mut checked = false;
        loop {
            if !checked && started.elapsed() >= Duration::from_secs(5) {
                checked = true;
                controller.expire_output_open();
            }
            let phase = controller.snapshot().phase;
            if self.observe(&controller) {
                break;
            }
            // Wake on a real start, stop or error. The initial driver-open
            // deadline still applies even if no callback has ever arrived.
            let timeout = if checked {
                Duration::from_secs(60)
            } else {
                Duration::from_secs(5).saturating_sub(started.elapsed())
            };
            controller.wait_while_phase(phase, timeout);
        }
    }
    fn observe(&self, controller: &Arc<Microphone>) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if !inner
            .controller
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, controller))
        {
            return true;
        }
        // Read after taking the session lock so an older status poll cannot
        // overwrite a stop request or a newly running consumer.
        let native = controller.snapshot();
        let terminal = matches!(native.phase, Phase::Stopped | Phase::Failed);
        inner.capture_confirmed |= native.phase == Phase::Running;
        let snapshot = &mut inner.snapshot;
        let previous = snapshot.phase;
        snapshot.phase = match native.phase {
            Phase::Starting => "starting",
            Phase::Running => "running",
            Phase::Stopping => "stopping",
            Phase::Stopped => "stopped",
            Phase::Failed => "failed",
        };
        snapshot.active = !terminal;
        snapshot.local_finished = native.local_finished;
        if terminal {
            snapshot.owner = None;
        }
        snapshot.error =
            native.error.is_some() || matches!(native.remote_stop, RemoteStop::Failed(_));
        snapshot.remote_stop = match native.remote_stop {
            RemoteStop::NotRequired => "not-required",
            RemoteStop::Pending => "pending",
            RemoteStop::Acknowledged => "acknowledged",
            RemoteStop::Failed(_) => "failed",
        };
        snapshot.audio = native.audio.map(Into::into);
        snapshot.message = match native.phase {
            Phase::Starting => "正在启动采音；尚未确认实时音频就绪。",
            Phase::Running => "正在将 E1 的声音送到所选输入通道。",
            Phase::Stopping => "停止仍在收尾，等待本机音频释放与 E1 停止确认；当前不能开始新会话。",
            Phase::Stopped => "麦克风已停止。",
            Phase::Failed if snapshot.remote_stop == "failed" => {
                "会话失败，本机输出已结束，但未确认 E1 远端停止。请检查设备，必要时通过 USB 恢复。"
            }
            Phase::Failed
                if native
                    .error
                    .as_deref()
                    .is_some_and(|e| e.starts_with("Audio output:"))
                    && snapshot.remote_stop == "not-required" =>
            {
                "本机音频通道未就绪，E1 未采音。请检查虚拟音频设备并刷新后重试。"
            }
            Phase::Failed
                if native
                    .error
                    .as_deref()
                    .is_some_and(|e| e.starts_with("Audio output:")) =>
            {
                "本机音频输出中断，麦克风已停止。请检查虚拟音频通道。"
            }
            Phase::Failed
                if native
                    .error
                    .as_deref()
                    .is_some_and(|e| e.starts_with("Microphone connection:"))
                    && snapshot.audio.as_ref().is_some_and(|s| s.input_frames > 0) =>
            {
                "E1 的实时音频流中断，麦克风已停止。请检查连接后重新开启。"
            }
            Phase::Failed => "麦克风会话失败。请检查所选输出、配对和网络。不会自动恢复采音。",
        }
        .into();
        let changed = previous != snapshot.phase;
        if terminal {
            self.complete(inner);
        } else {
            drop(inner);
        }
        if changed {
            crate::input_changed();
        }
        terminal
    }
    fn cancel_owned(&self, owner: Option<InputOwner>, _mode: StopMode) -> Option<Arc<Microphone>> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if owner.is_some() && owner != inner.snapshot.owner {
            return None;
        }
        inner.next_consumer = false;
        #[cfg(voice_logs)]
        if let Some(trace) = inner.queued_trace.take() {
            trace.emit("mic_end", "queue_revoked");
        }
        inner.cancelled.store(true, Ordering::Release);
        self.standby_changed.notify_all();
        if inner.snapshot.active && inner.controller.is_none() {
            #[cfg(voice_logs)]
            if inner.snapshot.phase != "stopping" {
                if let Some(trace) = inner.trace {
                    inner.trace = Some(trace.stopping(stop_kind(_mode)));
                }
            }
            inner.snapshot.phase = "stopping";
            inner.snapshot.message = "正在取消地址验证；不会在解析完成后启动采音。".into();
        }
        inner.controller.clone()
    }
    fn stop_mode(&self, mode: StopMode, timeout: Duration) -> MicSnapshot {
        if let Some(controller) = self.cancel_owned(None, mode) {
            let _ = controller.stop(mode, timeout);
            self.observe(&controller);
        }
        self.snapshot()
    }
    pub fn stop(&self) -> MicSnapshot {
        self.stop_mode(
            StopMode::Drain(Duration::from_millis(500)),
            Duration::from_secs(2),
        )
    }
    // KEYS must keep sending heartbeats while audio drains and remote stop
    // completes. request_stop schedules remote work; it never waits for it.
    pub(crate) fn request_drain_for(&self, owner: InputOwner) {
        let mode = StopMode::Drain(Duration::from_millis(500));
        if let Some(controller) = self.cancel_owned(Some(owner), mode) {
            let _ = controller.request_stop(mode);
            self.observe(&controller);
        }
    }
    pub fn request_drain(&self) {
        let mode = StopMode::Drain(Duration::from_millis(500));
        if let Some(controller) = self.cancel_owned(None, mode) {
            let _ = controller.request_stop(mode);
            self.observe(&controller);
        }
    }
    pub fn request_exit(&self) {
        self.disarm();
        if let Some(controller) = self.cancel_owned(None, StopMode::Immediate) {
            let _ = controller.request_stop(StopMode::Immediate);
            self.observe(&controller);
        }
    }
}

fn save_selection(path: &Path, id: &str) -> Result<(), String> {
    let mut random = [0; 8];
    getrandom::fill(&mut random).map_err(|_| "无法保存输出选择。".to_owned())?;
    let temporary = path.with_extension(format!("{:x}.tmp", u64::from_ne_bytes(random)));
    let result = (|| -> std::io::Result<()> {
        fs::create_dir_all(path.parent().ok_or(std::io::ErrorKind::InvalidInput)?)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(&serde_json::to_vec(&Preferences {
            selected_output_id: id.into(),
        })?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|_| "无法保存音频输出选择，请检查本机应用目录权限。".into())
}

#[cfg(test)]
mod tests;
