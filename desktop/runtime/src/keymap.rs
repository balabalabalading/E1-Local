mod voice_shortcuts;
#[cfg(any(windows, test))]
pub(crate) mod windows;
use voice_shortcuts::VoiceShortcuts;

use crate::microphone::{InputOwner, MicSnapshot, MicrophoneManager};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    None,
    Microphone,
    HoldVoice,
    PushToTalk,
    TapVoice,
    Stop,
    Shortcut,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shortcut {
    pub key: u16,
    pub modifiers: Vec<u16>,
}
fn modifier_flag(key: u16) -> Option<u64> {
    Some(match key {
        55 => (1 << 20) | 0x8,
        54 => (1 << 20) | 0x10,
        56 => (1 << 17) | 0x2,
        60 => (1 << 17) | 0x4,
        59 => (1 << 18) | 0x1,
        62 => (1 << 18) | 0x2000,
        58 => (1 << 19) | 0x20,
        61 => (1 << 19) | 0x40,
        _ => return None,
    })
}
impl Shortcut {
    fn valid(&self) -> bool {
        matches!(self.key,0..=51|53|64..=65|67|69|71|75..=76|78..=81|82..=92|96..=111|113..=126)
            && self.modifiers.len() <= 8
            && self.modifiers.iter().all(|k| modifier_flag(*k).is_some())
            && self.modifiers.iter().collect::<BTreeSet<_>>().len() == self.modifiers.len()
    }
}
// Complete one shortcut before returning; cleanup is attempted for every
// successful modifier press, even when the letter press/release fails.
#[cfg(any(target_os = "macos", test))]
fn emit_shortcut(shortcut: &Shortcut, mut emit: impl FnMut(u16, bool, u64) -> bool) -> bool {
    if !shortcut.valid() {
        return false;
    }
    let mut held: Vec<(u16, u64)> = Vec::new();
    let mut flags = 0;
    let mut ok = true;
    for &key in &shortcut.modifiers {
        let next = flags | modifier_flag(key).unwrap();
        if !emit(key, true, next) {
            ok = false;
            break;
        }
        held.push((key, flags));
        flags = next;
    }
    if ok {
        if emit(shortcut.key, true, flags) {
            ok = emit(shortcut.key, false, flags);
        } else {
            ok = false;
        }
    }
    for (key, remaining) in held.into_iter().rev() {
        ok = emit(key, false, remaining) && ok;
    }
    ok
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub bindings: BTreeMap<u16, Action>,
    pub trigger: u16,
    #[serde(default)]
    pub tap_trigger: Option<u16>,
    #[serde(default)]
    pub shortcuts: BTreeMap<u16, Shortcut>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            bindings: (2..=6).map(|n| (n, Action::None)).collect(),
            trigger: 63,
            tap_trigger: None,
            shortcuts: BTreeMap::new(),
        }
    }
}
impl Settings {
    fn validate(&self) -> Result<(), String> {
        if self.bindings.len() != 5
            || !(2..=6).all(|n| self.bindings.contains_key(&n))
            || ![63, 54, 61].contains(&self.trigger)
            || self
                .tap_trigger
                .is_some_and(|key| ![63, 54, 61, WECHAT_CHORD].contains(&key))
            || self.shortcuts.len() > 5
            || self
                .shortcuts
                .iter()
                .any(|(k, s)| !(2..=6).contains(k) || !s.valid())
            || self
                .bindings
                .iter()
                .any(|(k, a)| *a == Action::Shortcut && !self.shortcuts.contains_key(k))
        {
            return Err("无效的按键设置；自定义快捷键需要先录入。".into());
        }
        Ok(())
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyMode {
    Custom,
    FixedWeChat,
    VoiceShortcuts,
}
impl KeyMode {
    fn settings(self, load_custom: impl FnOnce() -> Option<Settings>) -> Settings {
        match self {
            Self::Custom => load_custom().unwrap_or_default(),
            Self::VoiceShortcuts => {
                VoiceShortcuts::load(voice_shortcuts::path().as_deref()).settings()
            }
            Self::FixedWeChat => {
                let mut settings = Settings::default();
                settings.bindings.insert(2, Action::PushToTalk);
                settings.bindings.insert(4, Action::TapVoice);
                settings.tap_trigger = Some(WECHAT_CHORD);
                settings
            }
        }
    }
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub active: bool,
    pub listening: bool,
    pub blocked_by_capture: bool,
    pub message: String,
    pub last_key: Option<u16>,
    pub settings: Settings,
    pub supported: bool,
    pub accessibility_granted: bool,
}
struct Inner {
    snapshot: Snapshot,
    cancel: Arc<AtomicBool>,
    control: Option<e1_desktop_core::MicControl>,
}
#[derive(Clone)]
pub struct KeyManager {
    inner: Arc<Mutex<Inner>>,
    mic: MicrophoneManager,
    gate: Arc<crate::operation::OperationGate>,
    mode: KeyMode,
}
#[cfg(not(windows))]
const DEVICE_RECORDING: &str = "请先停止原机录音，Mac 会自动重连按键。";
#[cfg(windows)]
const DEVICE_RECORDING: &str = "请先停止原机录音，再开启按键接管。";

fn key_open_message(error: e1_desktop_core::Error) -> &'static str {
    match error {
        e1_desktop_core::Error::Remote(reason)
            if reason == "stop device recording before enabling remote keys" =>
        {
            DEVICE_RECORDING
        }
        e1_desktop_core::Error::Remote(reason) if reason == "remote keys already active" => {
            "另一条按键连接尚未释放，请稍候。"
        }
        _ => "无法接管按键，请确认 E1 已唤醒且设备服务支持按键控制。",
    }
}

impl KeyManager {
    /// The original configurable profile, kept for the earlier desktop app.
    pub fn new(mic: MicrophoneManager, gate: Arc<crate::operation::OperationGate>) -> Self {
        Self::with_mode(mic, gate, KeyMode::Custom)
    }
    pub fn new_fixed_wechat(
        mic: MicrophoneManager,
        gate: Arc<crate::operation::OperationGate>,
    ) -> Self {
        Self::with_mode(mic, gate, KeyMode::FixedWeChat)
    }

    #[cfg(not(feature = "bench-keymap"))]
    pub(crate) fn new_voice_shortcuts(
        mic: MicrophoneManager,
        gate: Arc<crate::operation::OperationGate>,
    ) -> Self {
        Self::with_mode(mic, gate, KeyMode::VoiceShortcuts)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn for_windows(
        mic: MicrophoneManager,
        gate: Arc<crate::operation::OperationGate>,
    ) -> Self {
        Self::with_settings(mic, gate, KeyMode::VoiceShortcuts, Settings::default())
    }

    fn with_mode(
        mic: MicrophoneManager,
        gate: Arc<crate::operation::OperationGate>,
        mode: KeyMode,
    ) -> Self {
        let settings = mode.settings(|| {
            settings_path()
                .and_then(|p| std::fs::read(p).ok())
                .filter(|b| b.len() < 16384)
                .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
                .filter(|s| s.validate().is_ok())
        });
        Self::with_settings(mic, gate, mode, settings)
    }

    fn with_settings(
        mic: MicrophoneManager,
        gate: Arc<crate::operation::OperationGate>,
        mode: KeyMode,
        settings: Settings,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                snapshot: Snapshot {
                    active: false,
                    listening: false,
                    blocked_by_capture: false,
                    message: "按键映射未开启。".into(),
                    last_key: None,
                    settings,
                    supported: cfg!(any(windows, target_os = "macos")),
                    accessibility_granted: keyboard::trusted(),
                },
                cancel: Arc::new(AtomicBool::new(false)),
                control: None,
            })),
            mic,
            gate,
            mode,
        }
    }
    pub fn snapshot(&self) -> Snapshot {
        let mut snapshot = self.inner.lock().unwrap().snapshot.clone();
        snapshot.accessibility_granted = keyboard::trusted();
        snapshot
    }
    pub fn save(&self, settings: Settings) -> Result<Snapshot, String> {
        if self.mode != KeyMode::Custom {
            return Err("请在「实体按键」设置两颗按键的快捷键。".into());
        }
        settings.validate()?;
        let mut inner = self.inner.lock().unwrap();
        if inner.snapshot.active {
            return Err("请先关闭按键映射，再修改功能。".into());
        }
        let path = settings_path().ok_or("无法保存按键设置。")?;
        let temp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec(&settings).map_err(|_| "无法编码按键设置。")?;
        std::fs::write(&temp, bytes)
            .and_then(|_| std::fs::rename(&temp, &path))
            .map_err(|_| "无法保存按键设置。")?;
        inner.snapshot.settings = settings;
        inner.snapshot.message = "按键设置已保存，尚未开启映射。".into();
        Ok(inner.snapshot.clone())
    }

    pub(crate) fn set_voice_shortcuts(
        &self,
        toggle: Shortcut,
        hold: Shortcut,
        stop: Shortcut,
        volume_up: Option<Shortcut>,
        volume_down: Option<Shortcut>,
    ) -> Result<(), String> {
        if self.mode != KeyMode::VoiceShortcuts {
            return Err("当前版本使用旧版按键配置。".into());
        }
        let path = voice_shortcuts::path().ok_or("无法保存按键映射。")?;
        let mut inner = self.inner.lock().unwrap();
        let shortcuts = VoiceShortcuts {
            toggle,
            hold,
            stop,
            volume_up,
            volume_down,
        };
        shortcuts.save(&path)?;
        inner.snapshot.settings = shortcuts.settings();
        Ok(())
    }
    pub(crate) fn keeps_audio_ready(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.snapshot.active
            && inner
                .snapshot
                .settings
                .bindings
                .values()
                .any(|a| is_audio(*a))
    }
    pub fn disable(&self) {
        let inner = self.inner.lock().unwrap();
        inner.cancel.store(true, Ordering::Release);
        if let Some(control) = &inner.control {
            let _ = control.close();
        }
    }
    pub fn enable(&self) -> Result<Snapshot, String> {
        self.enable_bound(None)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn enable_windows(
        &self,
        setup: String,
        profile: windows::Profile,
    ) -> Result<(), String> {
        self.enable_bound(Some((setup, profile.settings()?)))
            .map(|_| ())
    }

    fn enable_bound(&self, profile: Option<(String, Settings)>) -> Result<Snapshot, String> {
        let mut inner = self.inner.lock().unwrap();
        if inner.snapshot.active {
            return Err("按键映射已开启或正在收尾。".into());
        }
        let setup = match profile {
            Some((setup, settings)) if cfg!(windows) && self.mode == KeyMode::VoiceShortcuts => {
                inner.snapshot.settings = settings;
                Some(setup)
            }
            None if cfg!(target_os = "macos") => None,
            _ => return Err("请先确认当前设备和按键设置。".into()),
        };
        if self.mode != KeyMode::VoiceShortcuts && self.mic.snapshot().active {
            return Err("请先停止麦克风，再开启按键映射。".into());
        }
        if inner.snapshot.settings.bindings.values().any(|a| {
            matches!(
                a,
                Action::HoldVoice | Action::PushToTalk | Action::TapVoice | Action::Shortcut
            )
        }) && !keyboard::trusted()
        {
            return Err("请在系统设置的辅助功能中允许 E1 Local，再开启映射。".into());
        }
        let mic_binding = inner
            .snapshot
            .settings
            .bindings
            .values()
            .any(|a| is_audio(*a));
        if mic_binding && !self.mic.snapshot().selected_output_available {
            return Err("请选择已连接的虚拟输入通道，再开启语音按键。".into());
        }
        if inner
            .snapshot
            .settings
            .bindings
            .values()
            .all(|a| matches!(a, Action::None | Action::Stop))
        {
            return Err("请先为至少一个按键选择功能。".into());
        }
        let lease = self.gate.acquire_keys()?;
        if self.mode != KeyMode::VoiceShortcuts {
            self.mic.disarm();
        }
        inner.snapshot.last_key = None;
        let settings = inner.snapshot.settings.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        inner.cancel = cancel.clone();
        inner.snapshot.active = true;
        inner.snapshot.listening = false;
        inner.snapshot.message = "正在连接按键控制；旧设备服务需要先更新。".into();
        let manager = self.clone();
        if std::thread::Builder::new()
            .name("e1-keys".into())
            .spawn(move || {
                let _lease = lease;
                if manager.mode == KeyMode::VoiceShortcuts {
                    manager.run_shortcuts(cancel, setup.as_deref());
                } else {
                    manager.run(settings, cancel);
                }
            })
            .is_err()
        {
            inner.snapshot.active = false;
            return Err("无法启动按键监听。".into());
        }
        Ok(inner.snapshot.clone())
    }

    fn open_keys(
        &self,
        cancel: &AtomicBool,
        setup: Option<&str>,
    ) -> Result<Option<(e1_desktop_core::Client, e1_desktop_core::KeyStream)>, String> {
        let path = crate::connection::default_pairing_path().ok_or("没有已配对的录音笔。")?;
        let cancelled = || cancel.load(Ordering::Acquire);
        let client = match setup {
            #[cfg(any(windows, test))]
            Some(id) => crate::connection::windows::bound(&path, id)?.input(&cancelled)?,
            None => crate::connection::microphone_client(&path, &cancelled)?,
            #[cfg(not(any(windows, test)))]
            Some(_) => return Err("配对不可用。".into()),
        };
        if cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        #[cfg(target_os = "macos")]
        let reader = crate::connection::direct::key_client(&client)
            .map_err(|_| "无法准备按键连接，请检查 E1 配对。")?;
        #[cfg(not(target_os = "macos"))]
        let reader = &client;
        let stream = reader.open_keys().map_err(key_open_message)?;
        {
            let mut inner = self.inner.lock().unwrap();
            if cancel.load(Ordering::Acquire) {
                return Ok(None);
            }
            inner.control = Some(stream.control().map_err(|_| "按键连接无法取消。")?);
            inner.snapshot.listening = true;
            inner.snapshot.blocked_by_capture = false;
            inner.snapshot.message = "E1 按键已接管，可以使用已配置的快捷键。".into();
        }
        crate::input_changed();
        Ok(Some((client, stream)))
    }

    fn run_shortcuts(&self, cancel: Arc<AtomicBool>, setup: Option<&str>) {
        let mut mapping = voice_shortcuts::Mapping::new(keyboard::emit);
        let result = (|| -> Result<(), String> {
            let Some((_, mut stream)) = self.open_keys(&cancel, setup)? else {
                return Ok(());
            };
            while !cancel.load(Ordering::Acquire) {
                let event = stream.next_event().map_err(|_| {
                    #[cfg(voice_logs)]
                    mapping.stream_ended(cancel.load(Ordering::Acquire));
                    "按键连接已断开，映射已停止。"
                })?;
                let Some((code, value)) = event else { continue };
                let mut inner = self.inner.lock().unwrap();
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let last = mapping.event(
                    code,
                    value,
                    &inner.snapshot.settings.shortcuts,
                    keyboard::trusted,
                )?;
                if let Some(code) = last {
                    inner.snapshot.last_key = Some(code);
                    drop(inner);
                    crate::input_changed();
                }
            }
            Ok(())
        })();
        // Explicit user cancellation must not hide a failed key release.
        let cleanup = mapping.finish();
        let was_cancelled = cancel.swap(true, Ordering::AcqRel);
        match cleanup {
            Err(reason) => self.report_stopped(Err(reason.into()), false),
            Ok(()) => self.report_stopped(result, was_cancelled),
        }
    }

    fn run(&self, settings: Settings, cancel: Arc<AtomicBool>) {
        let mut session: Option<VoiceSession> = None;
        let mut held: Option<(u16, Action)> = None;
        let mut draining = false;
        let mut pending = PendingPress::default();
        let mut down = BTreeSet::new();
        let result = (|| -> Result<(), String> {
            let Some((client, mut stream)) = self.open_keys(&cancel, None)? else {
                return Ok(());
            };
            // A separate, bounded reader keeps the recorder heartbeat live
            // while the audio worker starts, drains or releases the trigger.
            let (send, events) = std::sync::mpsc::sync_channel(16);
            let reader_cancel = cancel.clone();
            let _reader = std::thread::Builder::new()
                .name("e1-key-input".into())
                .spawn(move || {
                    while !reader_cancel.load(Ordering::Acquire) {
                        match stream.next_event() {
                            Ok(Some(event)) => {
                                if send.try_send(event).is_err() {
                                    break;
                                }
                            }
                            Ok(None) => {}
                            Err(_) => break,
                        }
                    }
                })
                .map_err(|_| "无法启动按键读取。")?;
            let warm = settings.bindings.values().any(|a| is_audio(*a));
            let begin = |press: CapturePress| {
                if cancel.load(Ordering::Acquire) {
                    return None;
                }
                #[cfg(voice_logs)]
                let result = self.mic.start_for_key(press.origin);
                #[cfg(not(voice_logs))]
                let result = self.mic.start_for(InputOwner::Keys);
                match result {
                    Ok(_) => Some(press.binding),
                    Err(message) => {
                        self.inner.lock().unwrap().snapshot.message = message;
                        crate::input_changed();
                        None
                    }
                }
            };
            while !cancel.load(Ordering::Acquire) {
                // Handle key edges already in the channel before beginning a
                // shortcut or a queued session. A short MARK press may have
                // ended while the audio worker was getting ready.
                use std::sync::mpsc::TryRecvError;
                let next_event = match events.try_recv() {
                    Ok(event) => Some(event),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => {
                        return Err("按键连接已断开，映射已停止。".into());
                    }
                };
                let mic = self.mic.snapshot();
                if let Some((_, action)) = held {
                    if local_audio_finished(&mic) {
                        // Release the voice shortcut after local playback, without
                        // making the recognizer wait for a second TLS round trip.
                        session.take();
                        held = None;
                        draining = false;
                    } else if session.is_none()
                        && can_trigger(
                            mic.phase,
                            mic.audio.as_ref().map_or(0, |a| a.input_frames),
                            draining,
                            next_event.is_some(),
                        )
                    {
                        if cancel.load(Ordering::Acquire) {
                            break;
                        }
                        let trigger = if action == Action::TapVoice {
                            settings.tap_trigger.unwrap_or(settings.trigger)
                        } else {
                            settings.trigger
                        };
                        session = Some(VoiceSession::begin(action, trigger, keyboard::post)?);
                    }
                }
                let (code, value) = match next_event {
                    Some(event) => event,
                    None => {
                        if let Some(key) =
                            pending.poll(mic.owner, mic.phase, std::time::Instant::now())
                        {
                            held = begin(key);
                        } else if warm && mic.may_prepare() {
                            self.mic.prepare(Some(client.clone()));
                        }
                        let wait = if pending.binding().is_some()
                            || (held.is_some() && (session.is_none() || draining))
                        {
                            10
                        } else {
                            150
                        };
                        match events.recv_timeout(Duration::from_millis(wait)) {
                            Ok(event) => event,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(_) => return Err("按键连接已断开，映射已停止。".into()),
                        }
                    }
                };
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let action = settings
                    .bindings
                    .get(&code)
                    .copied()
                    .unwrap_or(Action::None);
                if value == 1 {
                    self.inner.lock().unwrap().snapshot.last_key = Some(code);
                }
                let requested = pending.binding().or(held.filter(|_| !draining));
                match intent(self.mode, &mut down, code, value, action, requested) {
                    Intent::Ignore => {}
                    Intent::Start => {
                        let current = self.mic.snapshot();
                        if !current.active && !draining {
                            held = begin(CapturePress::new((code, action)));
                        } else {
                            pending.queue(
                                (code, action),
                                current.owner,
                                current.phase,
                                std::time::Instant::now(),
                            );
                        }
                    }
                    Intent::Stop => {
                        pending.cancel();
                        if held.is_some() && !draining {
                            draining = true;
                            self.mic.request_drain_for(InputOwner::Keys);
                        }
                    }
                    Intent::Shortcut => {
                        let shortcut = settings
                            .shortcuts
                            .get(&code)
                            .ok_or("该按键未设置快捷键。")?;
                        if !keyboard::send(shortcut) {
                            return Err("发送自定义快捷键失败，请检查辅助功能权限。".into());
                        }
                    }
                }
            }
            Ok(())
        })();
        let was_cancelled = cancel.swap(true, Ordering::AcqRel);
        if let Some(control) = self.inner.lock().unwrap().control.take() {
            let _ = control.close();
        }
        self.mic.disarm();
        if held.is_some() {
            self.mic.request_drain_for(InputOwner::Keys);
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(3) {
                let mic = self.mic.snapshot();
                if local_audio_finished(&mic) {
                    session.take();
                }
                if mic.owner != Some(InputOwner::Keys) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            session.take();
        }
        self.report_stopped(result, was_cancelled);
    }

    fn report_stopped(&self, result: Result<(), String>, was_cancelled: bool) {
        let mut inner = self.inner.lock().unwrap();
        inner.control = None;
        inner.snapshot.active = false;
        inner.snapshot.listening = false;
        inner.snapshot.message = match result {
            Ok(()) => "映射已关闭，录音笔按键恢复原功能。".into(),
            Err(_) if was_cancelled => "映射已关闭，录音笔按键恢复原功能。".into(),
            Err(error) => error,
        };
        inner.snapshot.blocked_by_capture = inner.snapshot.message == DEVICE_RECORDING;
        drop(inner);
        crate::input_changed();
    }
}
struct CapturePress {
    binding: (u16, Action),
    #[cfg(voice_logs)]
    origin: crate::voice_log::Trace,
}

impl CapturePress {
    fn new(binding: (u16, Action)) -> Self {
        Self {
            binding,
            #[cfg(voice_logs)]
            origin: {
                let trace = crate::voice_log::Trace::new();
                trace.emit("input_trigger", "keys");
                trace
            },
        }
    }
}

// A fresh press is allowed to wait for our own previous stop ACK only. Never
// queue behind another owner, a lost connection, or an unconfirmed stop.
#[derive(Default)]
struct PendingPress(Option<(CapturePress, std::time::Instant)>);
impl PendingPress {
    fn binding(&self) -> Option<(u16, Action)> {
        self.0.as_ref().map(|(press, _)| press.binding)
    }
    fn cancel(&mut self) {
        self.0 = None;
    }
    fn queue(
        &mut self,
        key: (u16, Action),
        owner: Option<InputOwner>,
        phase: &str,
        now: std::time::Instant,
    ) {
        if owner == Some(InputOwner::Keys) && phase == "stopping" {
            self.0 = Some((CapturePress::new(key), now + Duration::from_millis(2400)));
        }
    }
    fn poll(
        &mut self,
        owner: Option<InputOwner>,
        phase: &str,
        now: std::time::Instant,
    ) -> Option<CapturePress> {
        let deadline = self.0.as_ref()?.1;
        if now < deadline && owner == Some(InputOwner::Keys) && phase == "stopping" {
            return None;
        }
        let (press, _) = self.0.take()?;
        (now < deadline && owner.is_none() && phase == "stopped").then_some(press)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Intent {
    Ignore,
    Start,
    Stop,
    Shortcut,
}
fn is_audio(action: Action) -> bool {
    matches!(
        action,
        Action::Microphone | Action::PushToTalk | Action::TapVoice | Action::HoldVoice
    )
}
fn local_audio_finished(mic: &MicSnapshot) -> bool {
    !mic.active || mic.owner != Some(InputOwner::Keys) || mic.local_finished
}
fn can_trigger(phase: &str, frames: u64, draining: bool, key_event_queued: bool) -> bool {
    !key_event_queued && !draining && phase == "running" && frames > 0
}
fn intent(
    mode: KeyMode,
    down: &mut BTreeSet<u16>,
    code: u16,
    value: i32,
    action: Action,
    held: Option<(u16, Action)>,
) -> Intent {
    let released = value == 0 && down.contains(&code);
    if !fresh_press(down, code, value) {
        return if released && held == Some((code, Action::PushToTalk)) {
            Intent::Stop
        } else {
            Intent::Ignore
        };
    }
    match action {
        Action::None => Intent::Ignore,
        Action::Shortcut => Intent::Shortcut,
        Action::Stop => Intent::Stop,
        _ if matches!(held, Some((_, Action::PushToTalk))) => Intent::Ignore,
        _ if mode == KeyMode::FixedWeChat && held.is_some_and(|(active, _)| active != code) => {
            Intent::Ignore
        }
        _ if held.is_some() => Intent::Stop,
        _ => Intent::Start,
    }
}
fn fresh_press(down: &mut BTreeSet<u16>, code: u16, value: i32) -> bool {
    match value {
        0 => {
            down.remove(&code);
            false
        }
        1 => down.insert(code),
        _ => false,
    }
}
struct VoiceSession {
    action: Action,
    key: u16,
    post: fn(u16, bool) -> bool,
}
impl VoiceSession {
    fn begin(action: Action, key: u16, post: fn(u16, bool) -> bool) -> Result<Self, String> {
        if matches!(
            action,
            Action::HoldVoice | Action::PushToTalk | Action::TapVoice
        ) && !post(key, true)
        {
            return Err("发送语音快捷键失败；已停止麦克风。".into());
        }
        // Build the drop guard only once the full start shortcut has been
        // emitted. If releasing a tap fails, try the release again without
        // another down event that might switch the recognizer twice.
        if action == Action::TapVoice && !release(key, post) {
            return Err("快捷键释放未确认；已停止会话，请检查辅助功能权限。".into());
        }
        Ok(Self { action, key, post })
    }
}
fn release(key: u16, post: fn(u16, bool) -> bool) -> bool {
    post(key, false) || post(key, false)
}
impl Drop for VoiceSession {
    fn drop(&mut self) {
        match self.action {
            Action::TapVoice if (self.post)(self.key, true) => {
                release(self.key, self.post);
            }
            Action::HoldVoice | Action::PushToTalk => {
                release(self.key, self.post);
            }
            _ => {}
        }
    }
}
fn settings_path() -> Option<std::path::PathBuf> {
    crate::connection::default_pairing_path()
        .and_then(|p| p.parent().map(|p| p.join("keymap-settings.json")))
}
// A bounded supported shortcut ID, not a hardware key code.
const WECHAT_CHORD: u16 = 65535;
#[cfg(any(target_os = "macos", test))]
fn post_shortcut(key: u16, down: bool, mut emit: impl FnMut(u16, bool, u64) -> bool) -> bool {
    let modifier = match key {
        63 => 1 << 23,
        54 => (1 << 20) | 0x10,
        61 => (1 << 19) | 0x40,
        WECHAT_CHORD => {
            // Right Control, left Command, V. Retain modifiers on V-up,
            // then release in reverse order, including partial failures.
            let ctrl = (1 << 18) | 0x2000;
            let both = ctrl | (1 << 20) | 0x8;
            let keys = [62, 55, 9];
            let pressed = [ctrl, both, both];
            let released = [0, ctrl, both];
            if down {
                for i in 0..keys.len() {
                    if !emit(keys[i], true, pressed[i]) {
                        for j in (0..i).rev() {
                            emit(keys[j], false, released[j]);
                        }
                        return false;
                    }
                }
                return true;
            }
            let mut ok = true;
            for i in (0..keys.len()).rev() {
                ok = emit(keys[i], false, released[i]) && ok;
            }
            return ok;
        }
        _ => return false,
    };
    emit(key, down, if down { modifier } else { 0 })
}
// Control/Command transitions in the compound shortcut are modifier-change
// events. Sending them as ordinary key-down/up events loses side-specific
// modifier state in shortcut listeners. Keep the verified Fn path unchanged.
#[cfg(any(target_os = "macos", test))]
fn shortcut_event_type(key: u16, down: bool) -> u32 {
    if modifier_flag(key).is_some() {
        12
    } else if down {
        10
    } else {
        11
    }
}
#[cfg(target_os = "macos")]
mod keyboard {
    use std::ffi::c_void;
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut c_void;
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CGEventSetType(event: *mut c_void, event_type: u32);
        fn CGEventPost(tap: u32, event: *mut c_void);
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(value: *const c_void);
    }
    pub fn trusted() -> bool {
        unsafe { AXIsProcessTrusted() }
    }
    pub fn post(key: u16, down: bool) -> bool {
        if !trusted() {
            return false;
        }
        super::post_shortcut(key, down, emit)
    }
    pub fn send(shortcut: &super::Shortcut) -> bool {
        if !trusted() {
            return false;
        }
        super::emit_shortcut(shortcut, emit)
    }
    pub(super) fn emit(key: u16, down: bool, flags: u64) -> bool {
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null(), key, down);
            if event.is_null() {
                return false;
            }
            CGEventSetType(event, super::shortcut_event_type(key, down));
            CGEventSetFlags(event, flags);
            CGEventPost(0, event);
            CFRelease(event);
            true
        }
    }
}
#[cfg(not(target_os = "macos"))]
mod keyboard {
    pub fn trusted() -> bool {
        cfg!(windows)
    }
    pub fn post(_: u16, _: bool) -> bool {
        false
    }
    pub fn send(_: &super::Shortcut) -> bool {
        false
    }
    #[cfg(windows)]
    pub(super) use super::windows::emit;
    #[cfg(not(windows))]
    pub(super) fn emit(_: u16, _: bool, _: u64) -> bool {
        false
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    thread_local! { static POSTS: std::cell::RefCell<Vec<(u16,bool)>> = const { std::cell::RefCell::new(Vec::new()) }; }
    #[test]
    fn key_recovery_identifies_oem_recording_without_echoing_remote_text() {
        use e1_desktop_core::Error;
        let busy = Error::Remote("stop device recording before enabling remote keys".into());
        let other = Error::Remote("personal-data-from-device".into());
        assert!(key_open_message(busy).contains("原机录音"));
        assert!(!key_open_message(other).contains("personal-data"));
        assert!(!key_open_message(Error::Authentication).contains("原机录音"));
    }
    fn post(key: u16, down: bool) -> bool {
        POSTS.with(|p| p.borrow_mut().push((key, down)));
        true
    }
    #[test]
    fn voice_trigger_cleanup_pairs_hold_and_tap_and_never_ends_failed_start() {
        POSTS.with(|p| p.borrow_mut().clear());
        let session = VoiceSession::begin(Action::HoldVoice, 63, post).unwrap();
        POSTS.with(|p| assert_eq!(*p.borrow(), vec![(63, true)]));
        drop(session);
        POSTS.with(|p| assert_eq!(*p.borrow(), vec![(63, true), (63, false)]));
        POSTS.with(|p| p.borrow_mut().clear());
        drop(VoiceSession::begin(Action::TapVoice, 54, post).unwrap());
        POSTS.with(|p| {
            assert_eq!(
                *p.borrow(),
                vec![(54, true), (54, false), (54, true), (54, false)]
            )
        });
        POSTS.with(|p| p.borrow_mut().clear());
        assert!(VoiceSession::begin(Action::HoldVoice, 63, |_, _| false).is_err());
        drop(VoiceSession::begin(Action::Microphone, 63, post).unwrap());
        POSTS.with(|p| assert!(p.borrow().is_empty()));
    }
    #[test]
    fn failed_tap_release_never_posts_an_extra_toggle() {
        POSTS.with(|p| p.borrow_mut().clear());
        let result = VoiceSession::begin(Action::TapVoice, WECHAT_CHORD, |key, down| {
            POSTS.with(|p| p.borrow_mut().push((key, down)));
            down
        });
        assert!(result.is_err());
        POSTS.with(|p| {
            assert_eq!(
                &*p.borrow(),
                &[
                    (WECHAT_CHORD, true),
                    (WECHAT_CHORD, false),
                    (WECHAT_CHORD, false)
                ]
            )
        });
    }
    #[test]
    fn tap_posts_complete_start_and_stop_with_a_transient_release_failure() {
        POSTS.with(|p| p.borrow_mut().clear());
        let session = VoiceSession::begin(Action::TapVoice, WECHAT_CHORD, |key, down| {
            POSTS.with(|p| {
                let mut posts = p.borrow_mut();
                posts.push((key, down));
                !matches!(posts.len(), 2 | 5)
            })
        })
        .unwrap();
        POSTS.with(|p| {
            assert_eq!(
                &*p.borrow(),
                &[
                    (WECHAT_CHORD, true),
                    (WECHAT_CHORD, false),
                    (WECHAT_CHORD, false)
                ]
            )
        });
        drop(session);
        POSTS.with(|p| assert_eq!(p.borrow().iter().filter(|(_, down)| *down).count(), 2));
    }
    #[test]
    fn wechat_chord_preserves_sides_flags_and_releases_partial_presses() {
        let ctrl = (1 << 18) | 0x2000;
        let both = ctrl | (1 << 20) | 0x8;
        let mut events = Vec::new();
        assert!(post_shortcut(WECHAT_CHORD, true, |k, d, f| {
            events.push((k, d, f));
            true
        }));
        assert!(post_shortcut(WECHAT_CHORD, false, |k, d, f| {
            events.push((k, d, f));
            true
        }));
        assert_eq!(
            events,
            vec![
                (62, true, ctrl),
                (55, true, both),
                (9, true, both),
                (9, false, both),
                (55, false, ctrl),
                (62, false, 0)
            ]
        );
        for fail in 0..3 {
            let mut events = Vec::new();
            let mut downs = 0;
            assert!(!post_shortcut(WECHAT_CHORD, true, |k, d, f| {
                events.push((k, d, f));
                if d {
                    let ok = downs != fail;
                    downs += 1;
                    ok
                } else {
                    true
                }
            }));
            assert_eq!(events.iter().filter(|(_, d, _)| !d).count(), fail);
            if fail > 0 {
                assert_eq!(events.last(), Some(&(62, false, 0)));
            }
        }
        let mut releases = Vec::new();
        assert!(!post_shortcut(WECHAT_CHORD, false, |k, _, _| {
            releases.push(k);
            k != 9
        }));
        assert_eq!(releases, vec![9, 55, 62]);
    }
    #[test]
    fn compound_modifiers_use_flags_changed_and_letter_uses_key_events() {
        for down in [true, false] {
            assert_eq!(shortcut_event_type(62, down), 12);
            assert_eq!(shortcut_event_type(55, down), 12);
        }
        assert_eq!(shortcut_event_type(9, true), 10);
        assert_eq!(shortcut_event_type(9, false), 11);
        assert_eq!(shortcut_event_type(63, true), 10);
        assert_eq!(shortcut_event_type(63, false), 11);
    }
    #[test]
    fn legacy_settings_keep_existing_shortcut_until_separately_configured() {
        let old = serde_json::json!({"bindings":{"2":"none","3":"tapVoice","4":"holdVoice","5":"none","6":"none"},"trigger":54});
        let mut settings: Settings = serde_json::from_value(old).unwrap();
        assert!(settings.validate().is_ok());
        assert_eq!(settings.tap_trigger.unwrap_or(settings.trigger), 54);
        settings.trigger = 63;
        settings.tap_trigger = Some(WECHAT_CHORD);
        assert!(settings.validate().is_ok());
        let saved = serde_json::to_vec(&settings).unwrap();
        let loaded: Settings = serde_json::from_slice(&saved).unwrap();
        assert_eq!(loaded.trigger, 63);
        assert_eq!(loaded.tap_trigger, Some(WECHAT_CHORD));
        settings.tap_trigger = Some(9);
        assert!(settings.validate().is_err());
    }
    #[test]
    fn fixed_wechat_profile_never_loads_old_keymap() {
        let settings = KeyMode::FixedWeChat.settings(|| panic!("must not read the old keymap"));
        assert!(settings.validate().is_ok());
        assert_eq!(settings.trigger, 63);
        assert_eq!(settings.tap_trigger, Some(WECHAT_CHORD));
        assert!(settings.shortcuts.is_empty());
        assert_eq!(
            settings.bindings,
            BTreeMap::from([
                (2, Action::PushToTalk),
                (3, Action::None),
                (4, Action::TapVoice),
                (5, Action::None),
                (6, Action::None),
            ])
        );
        let custom = KeyMode::Custom.settings(|| {
            let mut value = Settings::default();
            value.bindings.insert(3, Action::Microphone);
            Some(value)
        });
        assert_eq!(custom.bindings[&3], Action::Microphone);
    }
    #[test]
    fn custom_shortcuts_validate_per_key_and_release_modifiers_on_failure() {
        let shortcut = Shortcut {
            key: 9,
            modifiers: vec![62, 55],
        };
        let mut settings = Settings::default();
        settings.bindings.insert(2, Action::Shortcut);
        assert!(settings.validate().is_err());
        settings.shortcuts.insert(2, shortcut.clone());
        assert!(settings.validate().is_ok());
        let mut events = Vec::new();
        assert!(emit_shortcut(&shortcut, |k, d, f| {
            events.push((k, d, f));
            true
        }));
        assert_eq!(
            events.iter().map(|(k, d, _)| (*k, *d)).collect::<Vec<_>>(),
            vec![
                (62, true),
                (55, true),
                (9, true),
                (9, false),
                (55, false),
                (62, false)
            ]
        );
        assert_eq!(events.last().unwrap().2, 0);
        let mut events = Vec::new();
        assert!(!emit_shortcut(&shortcut, |k, d, _| {
            events.push((k, d));
            !(k == 9 && d)
        }));
        assert_eq!(&events[3..], &[(55, false), (62, false)]);
        settings.shortcuts.get_mut(&2).unwrap().modifiers.push(55);
        assert!(settings.validate().is_err());
        assert!(!Shortcut {
            key: 127,
            modifiers: vec![]
        }
        .valid());
        assert!(!Shortcut {
            key: 9,
            modifiers: vec![63]
        }
        .valid());
    }
    #[test]
    fn repeat_and_duplicate_down_do_not_toggle() {
        let mut down = BTreeSet::new();
        assert!(fresh_press(&mut down, 4, 1));
        assert!(!fresh_press(&mut down, 4, 2));
        assert!(!fresh_press(&mut down, 4, 1));
        assert!(!fresh_press(&mut down, 4, 0));
        assert!(fresh_press(&mut down, 4, 1));
    }
    #[test]
    fn settings_only_accept_adc_keys_and_supported_triggers() {
        let mut s = Settings::default();
        assert!(s.validate().is_ok());
        s.bindings.insert(116, Action::Stop);
        assert!(s.validate().is_err());
        s.bindings.remove(&116);
        s.trigger = 0;
        assert!(s.validate().is_err());
    }
}

#[cfg(test)]
mod press_tests {
    use super::*;
    #[test]
    fn mark_cannot_end_continuous_speech() {
        let mut down = BTreeSet::new();
        let held = Some((4, Action::TapVoice));
        let mode = KeyMode::FixedWeChat;
        assert_eq!(
            intent(mode, &mut down, 4, 1, Action::TapVoice, None),
            Intent::Start
        );
        for (code, value, action) in [
            (4, 2, Action::TapVoice),
            (4, 1, Action::TapVoice),
            (2, 1, Action::PushToTalk),
            (2, 0, Action::PushToTalk),
            (4, 0, Action::TapVoice),
            (3, 1, Action::None),
            (5, 1, Action::None),
            (6, 1, Action::None),
        ] {
            assert_eq!(
                intent(mode, &mut down, code, value, action, held),
                Intent::Ignore
            );
        }
        assert_eq!(
            intent(mode, &mut down, 4, 1, Action::TapVoice, held),
            Intent::Stop
        );
        assert_eq!(
            intent(KeyMode::Custom, &mut down, 2, 1, Action::PushToTalk, held),
            Intent::Stop,
            "preserve the older editable keymap's cross-key stop behavior"
        );
    }
    #[test]
    fn quick_mark_release_never_arms_the_shortcut() {
        let mut down = BTreeSet::new();
        let mode = KeyMode::FixedWeChat;
        let held = Some((2, Action::PushToTalk));
        assert_eq!(
            intent(mode, &mut down, 2, 1, Action::PushToTalk, None),
            Intent::Start
        );
        assert_eq!(
            intent(mode, &mut down, 4, 1, Action::TapVoice, held),
            Intent::Ignore
        );
        // PCM has just arrived, with the MARK release already in the queue.
        assert!(!can_trigger("running", 160, false, true));
        assert_eq!(
            intent(mode, &mut down, 2, 0, Action::PushToTalk, held),
            Intent::Stop
        );
        assert!(!can_trigger("running", 320, true, false));
    }
    #[test]
    fn push_to_talk_ends_on_matching_release_and_respects_explicit_stop() {
        let mut down = BTreeSet::new();
        let mode = KeyMode::Custom;
        let start = Action::PushToTalk;
        let held = Some((4, start));
        assert_eq!(intent(mode, &mut down, 4, 1, start, None), Intent::Start);
        for (key, value) in [(4, 2), (4, 1), (2, 0), (3, 1)] {
            assert_eq!(
                intent(mode, &mut down, key, value, start, held),
                Intent::Ignore
            );
        }
        assert_eq!(intent(mode, &mut down, 4, 0, start, held), Intent::Stop);
        assert_eq!(intent(mode, &mut down, 4, 0, start, held), Intent::Ignore);
        assert_eq!(
            intent(mode, &mut down, 2, 1, Action::Stop, held),
            Intent::Stop
        );
    }
    #[test]
    fn next_press_survives_stop_ack_but_never_a_release_or_a_failed_session() {
        use std::time::Instant;
        let start = Instant::now();
        let mut next = PendingPress::default();
        let mode = KeyMode::Custom;
        let keys = Some(InputOwner::Keys);
        let phase = "stopping";
        next.queue((4, Action::HoldVoice), keys, phase, start);
        assert_eq!(next.binding(), Some((4, Action::HoldVoice)));
        assert_eq!(
            next.poll(keys, phase, start).map(|press| press.binding),
            None
        );
        let press = next
            .poll(None, "stopped", start + Duration::from_millis(800))
            .unwrap();
        assert_eq!(press.binding, (4, Action::HoldVoice));
        #[cfg(voice_logs)]
        assert_eq!(
            crate::voice_log::events(press.origin),
            [("input_trigger", "keys")]
        );
        assert_eq!(
            next.poll(None, "stopped", start).map(|press| press.binding),
            None
        );
        for action in [Action::PushToTalk, Action::TapVoice, Action::Microphone] {
            let mut down = BTreeSet::new();
            assert_eq!(intent(mode, &mut down, 3, 1, action, None), Intent::Start);
            next.queue((3, action), keys, phase, start);
            let release = intent(mode, &mut down, 3, 0, action, next.binding());
            if action == Action::PushToTalk {
                assert_eq!(release, Intent::Stop);
            } else {
                assert_eq!(release, Intent::Ignore);
                assert_eq!(
                    intent(mode, &mut down, 3, 1, action, next.binding()),
                    Intent::Stop
                );
            }
            next.cancel();
            assert_eq!(
                next.poll(None, "stopped", start).map(|press| press.binding),
                None
            );
        }
        for owner in [Some(InputOwner::Consumer), Some(InputOwner::Manual)] {
            next.queue((4, Action::HoldVoice), owner, phase, start);
            assert_eq!(next.binding(), None);
        }
        next.queue((4, Action::HoldVoice), keys, phase, start);
        assert_eq!(
            next.poll(None, "failed", start).map(|press| press.binding),
            None
        );
        assert_eq!(next.binding(), None);
        next.queue((4, Action::HoldVoice), keys, phase, start);
        assert_eq!(
            next.poll(None, "stopped", start + Duration::from_secs(3))
                .map(|press| press.binding),
            None
        );
        assert_eq!(next.binding(), None);
    }
    #[test]
    fn historical_toggle_is_unchanged_and_voice_requires_pcm() {
        let mut down = BTreeSet::new();
        let mode = KeyMode::Custom;
        for a in [Action::HoldVoice, Action::TapVoice, Action::Microphone] {
            let held = Some((4, a));
            assert_eq!(intent(mode, &mut down, 4, 1, a, None), Intent::Start);
            assert_eq!(intent(mode, &mut down, 4, 0, a, held), Intent::Ignore);
            assert_eq!(intent(mode, &mut down, 4, 1, a, held), Intent::Stop);
            assert_eq!(intent(mode, &mut down, 4, 0, a, None), Intent::Ignore);
        }
        assert!(!can_trigger("starting", 0, false, false));
        assert!(!can_trigger("running", 0, false, false));
        assert!(!can_trigger("running", 160, true, false));
        assert!(can_trigger("running", 160, false, false));
        assert!(!can_trigger("stopping", 160, false, false));
    }
}

#[cfg(test)]
mod push_trigger_tests {
    use super::*;
    thread_local! { static EVENTS: std::cell::RefCell<Vec<(u16,bool)>> = const { std::cell::RefCell::new(Vec::new()) }; }
    #[test]
    fn push_to_talk_releases_the_same_trigger_once_on_disconnect() {
        let trigger = VoiceSession::begin(Action::PushToTalk, 63, |code, down| {
            EVENTS.with(|e| e.borrow_mut().push((code, down)));
            true
        })
        .unwrap();
        EVENTS.with(|e| assert_eq!(&*e.borrow(), &[(63, true)]));
        drop(trigger);
        EVENTS.with(|e| assert_eq!(&*e.borrow(), &[(63, true), (63, false)]));
    }
}
