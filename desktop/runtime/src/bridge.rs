//! Minimal, typed boundary for the native host. Credentials and protocol errors
//! never enter UI state. Device operations use the same gate as the desktop app.
use crate::{
    connection::{self, direct},
    jobs, keymap, microphone, usb_setup,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::ffi::{c_char, CStr, CString};
use std::path::PathBuf;
use std::sync::OnceLock;

// The menu subscribes once. No PCM, key codes or secrets cross this
// notification; workers only ask the main actor to request fresh state.
static INPUT_OBSERVER: OnceLock<extern "C" fn()> = OnceLock::new();
#[no_mangle]
pub extern "C" fn e1_observe_input(observer: extern "C" fn()) {
    let _ = INPUT_OBSERVER.set(observer);
}
#[cfg(voice_logs)]
#[no_mangle]
pub extern "C" fn e1_voice_input_log(event: u8) {
    let (event, detail) = match event {
        0 => ("input_occupancy", "opened"),
        1 => ("input_occupancy", "closed"),
        3 => ("input_demand_edge", "closed"),
        4 => ("input_demand_skipped", "stale"),
        5 => ("input_demand_skipped", "inactive"),
        _ => return,
    };
    crate::voice_log::Trace::new().emit(event, detail);
}

#[cfg(voice_logs)]
static VOICE_DEMANDS: std::sync::Mutex<Vec<(u64, crate::voice_log::Trace)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(voice_logs)]
#[no_mangle]
pub extern "C" fn e1_voice_demand_open() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
    let trace = crate::voice_log::Trace::new();
    trace.emit("input_demand_edge", "opened");
    let mut pending = VOICE_DEMANDS.lock().unwrap_or_else(|err| err.into_inner());
    // Bound diagnostics memory even if the host never finishes a demand.
    if pending.len() >= 16 {
        return 0;
    }
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    pending.push((token, trace));
    token
}

#[cfg(voice_logs)]
fn take_voice_demand(token: u64) -> Option<crate::voice_log::Trace> {
    let mut pending = VOICE_DEMANDS.lock().unwrap_or_else(|err| err.into_inner());
    let index = pending.iter().position(|&(id, _)| id == token)?;
    Some(pending.swap_remove(index).1)
}

#[cfg(voice_logs)]
#[no_mangle]
pub extern "C" fn e1_voice_demand_discard(token: u64) {
    let _ = take_voice_demand(token);
}

#[cfg(voice_logs)]
#[no_mangle]
pub extern "C" fn e1_voice_log_flush() {
    crate::voice_log::flush();
}

pub(crate) fn notify_input() {
    if let Some(post) = INPUT_OBSERVER.get() {
        post();
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
enum Request {
    Status,
    Refresh {
        clock: Option<connection::ClockRequest>,
    },
    Link {
        preference: direct::Preference,
    },
    Sync {
        ids: Vec<u64>,
    },
    Preview {
        id: u64,
    },
    Retry,
    Cancel,
    Folder {
        path: PathBuf,
    },
    UsbProbe,
    UsbCheck,
    UsbApply {
        operation: String,
        confirmation: String,
        confirmed: bool,
    },
    MicDevices,
    MicSelect {
        id: String,
    },
    MicPrepare,
    MicIdle,
    MicStart,
    MicStop,
    MicDemand {
        active: bool,
        #[cfg(voice_logs)]
        #[serde(rename = "voiceDemandToken")]
        voice_demand_token: Option<u64>,
    },
    TrashRecording {
        setup: String,
        expected: e1_desktop_core::Recording,
        digest: String,
        backup: connection::trash::LocalBackup,
        confirmed: bool,
    },
    SetVoiceShortcuts {
        toggle: keymap::Shortcut,
        hold: keymap::Shortcut,
        stop: keymap::Shortcut,
        #[serde(rename = "volumeUp")]
        volume_up: Option<keymap::Shortcut>,
        #[serde(rename = "volumeDown")]
        volume_down: Option<keymap::Shortcut>,
    },
    KeysOn,
    KeysOff,
    SuspendInputs,
    ResumeInputs,
    Shutdown,
}
struct Runtime {
    archive: jobs::JobManager,
    usb: usb_setup::UsbManager,
    microphone: microphone::MicrophoneManager,
    keys: keymap::KeyManager,
}
impl Runtime {
    fn shared() -> &'static Self {
        static RUNTIME: OnceLock<Runtime> = OnceLock::new();
        RUNTIME.get_or_init(|| {
            let archive = jobs::JobManager::from_default();
            let usb = usb_setup::UsbManager::from_default(archive.gate());
            let microphone = microphone::MicrophoneManager::from_default(archive.gate());
            #[cfg(not(feature = "bench-keymap"))]
            let keys = keymap::KeyManager::new_voice_shortcuts(microphone.clone(), archive.gate());
            // Keep the older configurable profile for the isolated hardware harness.
            #[cfg(feature = "bench-keymap")]
            let keys = keymap::KeyManager::new(microphone.clone(), archive.gate());
            Self {
                archive,
                usb,
                microphone,
                keys,
            }
        })
    }
    fn run(&self, request: Request) -> Result<Value, String> {
        use Request::*;
        if matches!(request, Request::UsbCheck | Request::UsbApply { .. }) {
            self.microphone.disarm();
        }
        let mut list = None;
        match request {
            Status => {}
            Link { preference } => {
                let _lease = self.archive.operation("link")?;
                self.microphone.disarm();
                direct::configure(preference);
            }
            Refresh { clock } => {
                let _lease = self.archive.operation("connection")?;
                let gate = self.archive.gate();
                list = Some(connection::refresh_with_clock(clock.as_ref(), &|| {
                    gate.closing()
                }));
            }
            Folder { path } => {
                self.archive.set_directory(path)?;
            }
            Sync { ids } => jobs::spawn(self.archive.clone(), self.archive.begin(ids)?),
            Preview { id } => jobs::spawn(self.archive.clone(), self.archive.preview(id)?),
            Retry => jobs::spawn(self.archive.clone(), self.archive.retry()?),
            Cancel => {
                self.archive.cancel();
            }
            UsbProbe => usb_setup::spawn(self.usb.clone(), self.usb.begin_probe()?),
            UsbCheck => usb_setup::spawn(self.usb.clone(), self.usb.begin_prepare()?),
            UsbApply {
                operation,
                confirmation,
                confirmed,
            } => {
                let request = self
                    .usb
                    .begin_action(&operation, &confirmation, confirmed)?;
                usb_setup::spawn(self.usb.clone(), request);
            }
            MicDevices => {
                self.microphone.refresh_outputs()?;
            }
            MicSelect { id } => {
                self.microphone.select_output(&id)?;
            }
            MicPrepare => {
                if matches!(
                    self.archive.gate().active_kind(),
                    None | Some("microphone" | "remote-keys")
                ) {
                    self.microphone.prepare(None);
                }
            }
            MicIdle => {
                if !self.keys.keeps_audio_ready() {
                    self.microphone.disarm();
                }
            }
            MicStart => {
                if self.keys.snapshot().active {
                    #[cfg(voice_logs)]
                    self.microphone.log_manual_start_rejected();
                    return Err("请用 E1 按键启动，或先关闭按键控制。".into());
                }
                self.microphone.start()?;
            }
            MicStop => {
                self.microphone.request_drain();
            }
            MicDemand {
                active,
                #[cfg(voice_logs)]
                voice_demand_token,
            } => {
                #[cfg(voice_logs)]
                self.microphone.consumer_demand_with_origin(
                    active,
                    voice_demand_token
                        .filter(|_| active)
                        .and_then(take_voice_demand),
                )?;
                #[cfg(not(voice_logs))]
                self.microphone.consumer_demand(active)?;
            }
            TrashRecording {
                setup,
                expected,
                digest,
                backup,
                confirmed,
            } => {
                if !confirmed {
                    return Ok(json!({"error":"未确认移除录音。", "requiresTrashRefresh":false}));
                }
                let _lease = match self.archive.operation("trash") {
                    Ok(lease) => lease,
                    Err(error) => return Ok(json!({"error":error, "requiresTrashRefresh":false})),
                };
                let gate = self.archive.gate();
                let archive = self.archive.snapshot().directory;
                let outcome = connection::trash::move_to_trash(
                    &setup,
                    &expected,
                    &digest,
                    &backup,
                    std::path::Path::new(&archive),
                    &|| gate.closing(),
                );
                if let Err(error) = outcome {
                    return Ok(
                        json!({"error":error.message, "requiresTrashRefresh":error.requires_refresh}),
                    );
                }
            }
            SetVoiceShortcuts {
                toggle,
                hold,
                stop,
                volume_up,
                volume_down,
            } => self
                .keys
                .set_voice_shortcuts(toggle, hold, stop, volume_up, volume_down)?,
            KeysOn => {
                self.keys.enable()?;
            }
            KeysOff => self.keys.disable(),
            SuspendInputs => {
                self.archive.gate().suspend_inputs(true);
                self.microphone.request_exit();
                self.keys.disable();
            }
            ResumeInputs => self.archive.gate().suspend_inputs(false),
            Shutdown => {
                self.archive.gate().close();
                self.keys.disable();
                self.archive.cancel();
                self.microphone.request_exit();
            }
        }
        let pairing = connection::default_pairing_status();
        let setup = pairing.setup_id.as_deref().unwrap_or_default();
        let microphone = self.microphone.snapshot();
        let keys = self.keys.snapshot();
        let input_active = microphone.active || keys.active;
        Ok(json!({
            "pairing":pairing, "connection":list, "preference":direct::preference(),
            "bluetoothReady":direct::available(setup), "link":direct::current(setup, input_active),
            "fileLink":direct::verified_file_transport(setup),
            "micLink":self.microphone.actual_transport(),
            "archive":self.archive.snapshot(),"usb":self.usb.snapshot(),
            "microphone":microphone,"keys":keys,
            "busy":self.archive.busy()
        }))
    }
}
#[no_mangle]
pub extern "C" fn e1_register_bluetooth_keys(callback: direct::Connector) {
    let _ = direct::CONNECT_KEYS.set(callback);
}

#[no_mangle]
pub extern "C" fn e1_register_bluetooth(callback: direct::Connector) {
    let _ = direct::CONNECT.set(callback);
}
/// # Safety
/// Supply null or a NUL-terminated UTF-8 string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn e1_call(request: *const c_char) -> *mut c_char {
    let result = std::panic::catch_unwind(|| -> Result<Value, String> {
        if request.is_null() {
            return Err("请求为空。".into());
        }
        let bytes = unsafe { CStr::from_ptr(request) }.to_bytes();
        if bytes.len() > 32768 {
            return Err("请求过长。".into());
        }
        let input: Request = serde_json::from_slice(bytes).map_err(|_| "请求参数无效。")?;
        Runtime::shared().run(input)
    })
    .unwrap_or_else(|_| Err("操作意外中断，请重新连接。".into()));
    let value = result.unwrap_or_else(|error| json!({"error":error}));
    CString::new(value.to_string())
        .unwrap_or_default()
        .into_raw()
}
/// # Safety
/// Only pass null or a still-owned response returned by e1_call.
#[no_mangle]
pub unsafe extern "C" fn e1_free(reply: *mut c_char) {
    if !reply.is_null() {
        drop(unsafe { CString::from_raw(reply) });
    }
}

#[cfg(all(test, voice_logs))]
#[test]
fn voice_demand_token_is_consumed_or_discarded_once() {
    let first = e1_voice_demand_open();
    let next = e1_voice_demand_open();
    e1_voice_demand_discard(first);
    assert!(take_voice_demand(first).is_none());
    let trace = take_voice_demand(next).unwrap();
    assert_eq!(
        crate::voice_log::events(trace),
        [("input_demand_edge", "opened")]
    );
    assert!(take_voice_demand(next).is_none());
}

#[cfg(test)]
#[test]
fn voice_demand_wire_token_is_only_accepted_in_debug() {
    let request = r#"{"action":"micDemand","active":true,"voiceDemandToken":42}"#;
    let decoded = serde_json::from_str::<Request>(request);
    #[cfg(voice_logs)]
    assert!(matches!(
        decoded,
        Ok(Request::MicDemand {
            active: true,
            voice_demand_token: Some(42),
        })
    ));
    #[cfg(not(voice_logs))]
    assert!(decoded.is_err());
    assert!(serde_json::from_str::<Request>(r#"{"action":"micDemand","active":true}"#).is_ok());
}
