//! Commands for the interactive application, intentionally not part of the
//! serializable diagnostic report. Long reads run on the caller's worker;
//! cancellation, input release and status can run concurrently.
use super::*;
use crate::connection::windows::{bound, status, Candidate};
use crate::{jobs, keymap, microphone, usb_setup};
use e1_desktop_core::Recording;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Command {
    Snapshot {},
    Refresh {
        setup: String,
        clock: Option<connection::ClockRequest>,
    },
    Sync {
        setup: String,
        revision: u64,
        directory: PathBuf,
        ids: Vec<u64>,
    },
    CancelSync {
        #[serde(rename = "runId")]
        run_id: u64,
    },
    UsbCheck {},
    UsbApply {
        operation: String,
        confirmation: String,
        confirmed: bool,
    },
    PreviewPairing {
        path: PathBuf,
    },
    ImportPairing {
        path: PathBuf,
        ticket: String,
        confirmed: bool,
    },
    KeysOn {
        setup: String,
        profile: keymap::windows::Profile,
        confirmed: bool,
    },
    KeysOff {},
    MicArm {
        setup: String,
        confirmed: bool,
    },
    MicPrepare {
        setup: String,
    },
    MicStart {
        setup: String,
        confirmed: bool,
    },
    MicStop {},
    MicIdle {},
}

struct Listing {
    setup: String,
    revision: u64,
    items: Vec<Recording>,
}

impl Listing {
    fn select(&self, setup: &str, revision: u64, ids: &[u64]) -> Result<Vec<Recording>, String> {
        if self.setup != setup || self.revision != revision || ids.is_empty() || ids.len() > 1000 {
            return Err("设备或录音清单已变更，请刷新后重新选择。".into());
        }
        ids.iter()
            .map(|id| {
                self.items
                    .iter()
                    .find(|r| r.id == *id && r.completed && r.selectable && r.local)
                    .cloned()
                    .ok_or_else(|| "选择的录音不可用，请重新刷新。".into())
            })
            .collect()
    }
}

pub(super) struct Desktop {
    pub(super) archive: jobs::JobManager,
    usb: usb_setup::UsbManager,
    mic: microphone::MicrophoneManager,
    keys: keymap::KeyManager,
    path: Option<PathBuf>,
    listing: Mutex<Option<Listing>>,
    armed: Mutex<Option<String>>,
}

impl Desktop {
    pub(super) fn shared() -> &'static Self {
        static INSTANCE: OnceLock<Desktop> = OnceLock::new();
        INSTANCE.get_or_init(|| {
            #[cfg(windows)]
            let path = connection::default_pairing_path();
            #[cfg(not(windows))]
            let path = None;
            Self::new(path)
        })
    }

    fn new(path: Option<PathBuf>) -> Self {
        let archive = jobs::JobManager::new(PathBuf::new(), None);
        let usb = usb_setup::UsbManager::new(
            archive.gate(),
            path.as_deref().and_then(Path::parent).map(Path::to_owned),
        );
        let mic = microphone::MicrophoneManager::for_windows(archive.gate());
        let keys = keymap::KeyManager::for_windows(mic.clone(), archive.gate());
        Self {
            archive,
            usb,
            mic,
            keys,
            path,
            listing: Mutex::new(None),
            armed: Mutex::new(None),
        }
    }

    fn path(&self) -> Result<&Path, String> {
        self.path
            .as_deref()
            .filter(|p| local_file(p))
            .ok_or_else(|| "本机配对目录不可用。".into())
    }

    fn idle(&self) {
        self.armed.lock().unwrap().take();
        self.mic.request_exit();
    }

    pub(super) fn pause(&self, exiting: bool) {
        self.keys.disable();
        self.idle();
        self.listing.lock().unwrap().take();
        if exiting {
            self.archive.cancel();
        }
    }

    fn current(&self, setup: &str) -> bool {
        !self.archive.gate().inputs_blocked()
            && status(self.path.as_deref()).setup_id.as_deref() == Some(setup)
    }

    pub(super) fn execute(&self, command: Command) -> Result<Value, String> {
        use Command::*;
        let gate = self.archive.gate();
        let cancelled = || gate.inputs_blocked();
        if cancelled()
            && !matches!(
                command,
                Snapshot {} | CancelSync { .. } | KeysOff {} | MicStop {} | MicIdle {}
            )
        {
            return Err("应用已暂停，请解锁后再试。".into());
        }
        let mut connection = None;
        let mut revision = None;
        let mut preview = None;
        match command {
            Snapshot {} => {}
            Refresh { setup, clock } => {
                let _lease = self.archive.operation("connection")?;
                self.listing.lock().unwrap().take();
                let path = self.path()?;
                let result = bound(path, &setup)?.refresh(path, clock.as_ref(), &cancelled);
                if !self.current(&setup) {
                    return Err("配对已变化，请刷新设备。".into());
                }
                if let Some(list) = result.recordings.as_ref() {
                    let id = getrandom::u64().map_err(|_| "无法标记录音清单。")?;
                    revision = Some(id);
                    *self.listing.lock().unwrap() = Some(Listing {
                        setup,
                        revision: id,
                        items: list.items.clone(),
                    });
                }
                connection = Some(result);
            }
            Sync {
                setup,
                revision,
                directory,
                ids,
            } => {
                #[cfg(windows)]
                if !e1_transfer::is_volume_path(&directory) {
                    return Err("未能核对同步磁盘，请重新选择目录。".into());
                }
                let selected = self
                    .listing
                    .lock()
                    .unwrap()
                    .as_ref()
                    .ok_or("请先刷新设备。")?
                    .select(&setup, revision, &ids)?;
                let source = bound(self.path()?, &setup)?.archive()?;
                let run = self.archive.begin_selected(directory, selected)?;
                crate::input_changed();
                jobs::run_bound_batch(self.archive.clone(), run, Ok(source));
            }
            CancelSync { run_id } => {
                self.archive.cancel_run(Some(run_id));
            }
            UsbCheck {} | UsbApply { .. } => {
                let path = self.path()?;
                for name in [
                    "adbkey",
                    "persistent-tls-install.json",
                    "persistent-install.json",
                    "desktop-usb-operation.json",
                ] {
                    if !local_file(&path.with_file_name(name)) {
                        return Err("无法安全读取本机维护记录。".into());
                    }
                }
                if matches!(command, UsbApply { .. })
                    && path.exists()
                    && !path.with_file_name("persistent-tls-install.json").is_file()
                    && !path.with_file_name("persistent-install.json").is_file()
                {
                    return Err("这台电脑仅持有日常配对，请在原维护电脑上检查或更新服务。".into());
                }
                if self.armed.lock().unwrap().is_some() {
                    return Err("请先关闭语音待命。".into());
                }
                let request = if let UsbApply {
                    operation,
                    confirmation,
                    confirmed,
                } = command
                {
                    if !allowed(&operation, self.usb.snapshot().mode) {
                        return Err("当前版本不提供此维护操作。".into());
                    }
                    self.usb
                        .begin_action(&operation, &confirmation, confirmed)?
                } else {
                    self.usb.begin_prepare()?
                };
                self.listing.lock().unwrap().take();
                usb_setup::spawn(self.usb.clone(), request);
            }
            PreviewPairing { path } => {
                let _lease = self.archive.operation("pairing")?;
                preview = Some(Candidate::read(&path)?.preview());
            }
            ImportPairing {
                path,
                ticket,
                confirmed,
            } => {
                if !confirmed {
                    return Err("请先确认配对来源与设备指纹。".into());
                }
                let _lease = self.archive.operation("pairing")?;
                Candidate::read(&path)?.install(self.path()?, &ticket, &cancelled)?;
                self.listing.lock().unwrap().take();
            }
            KeysOn {
                setup,
                profile,
                confirmed,
            } => {
                if !confirmed || !self.current(&setup) {
                    return Err("请确认当前配对和实体按键设置。".into());
                }
                self.keys.enable_windows(setup, profile)?;
            }
            KeysOff {} => self.keys.disable(),
            MicArm { setup, confirmed } => {
                if !confirmed || !self.current(&setup) {
                    return Err("请确认当前设备和语音待命。".into());
                }
                self.mic.select_cable()?;
                let mut armed = self.armed.lock().unwrap();
                if !self.current(&setup) {
                    return Err("设备已变化，请重新连接。".into());
                }
                *armed = Some(setup);
                self.mic.prepare(None);
            }
            MicPrepare { ref setup } | MicStart { ref setup, .. } => {
                let armed = self.armed.lock().unwrap();
                if armed.as_ref() != Some(setup) || !self.current(setup) {
                    return Err("语音待命已关闭或设备已变化。".into());
                }
                match command {
                    MicStart {
                        confirmed: true, ..
                    } => {
                        self.mic.start()?;
                    }
                    MicStart { .. } => return Err("请确认开始传音。".into()),
                    _ if matches!(gate.active_kind(), None | Some("remote-keys")) => {
                        self.mic.prepare(None)
                    }
                    _ => {}
                }
            }
            MicStop {} => self.mic.request_drain(),
            MicIdle {} => self.idle(),
        }
        let mut usb = self.usb.snapshot();
        usb.allowed_actions.retain(|op| allowed(op, usb.mode));
        let usb = json!({
            "active":usb.active, "state":usb.state, "message":usb.message, "phase":usb.phase,
            "servicePhase":usb.service_phase, "confirmationId":usb.confirmation_id,
            "allowedActions":usb.allowed_actions, "recoveryRequired":usb.recovery_required,
            "plan":usb.confirmation_id.as_ref().map(|_| &usb.plan)
        });
        let keys = self.keys.snapshot();
        let mic = self.mic.snapshot();
        let pairing = status(self.path.as_deref());
        Ok(json!({
            "abi": ABI, "pairing":{"state":pairing.state,"message":pairing.message,"setup":pairing.setup_id},
            "usb":usb, "archive":self.archive.snapshot(), "connection":connection, "revision":revision,
            "preview":preview, "inputsBlocked":gate.inputs_blocked(),
            "keys":{"active":keys.active,"listening":keys.listening,"message":keys.message},
            "microphone":{"armed":self.armed.lock().unwrap().is_some(), "active":mic.active,
                "message":mic.message,"phase":mic.phase, "preparedMs":mic.prepared_ms,
                "prepareRetryMs":mic.prepare_retry_ms}
        }))
    }
}

fn allowed(op: &str, mode: &str) -> bool {
    (matches!(mode, "tls-fresh" | "tls-migration")
        && matches!(op, "resume" | "disable" | "update-agent" | "recover-agent"))
        || (mode == "tls-fresh" && matches!(op, "install" | "cleanup-tls"))
}

#[test]
fn windows_selection_belongs_to_one_revision_pair_and_copyable_recording() {
    let mut rows = Listing {
        setup: "current".into(),
        revision: 42,
        items: vec![Recording {
            id: 3,
            filename: "demo.mp3".into(),
            created: "2026".into(),
            duration_seconds: 10,
            completed: true,
            local: true,
            selectable: true,
            size_bytes: 120,
        }],
    };
    assert_eq!(rows.select("current", 42, &[3]).unwrap(), rows.items);
    assert!(rows.select("other", 42, &[3]).is_err());
    assert!(rows.select("current", 41, &[3]).is_err());
    assert!(rows.select("current", 42, &[3, 4]).is_err());
    rows.items[0].selectable = false;
    assert!(rows.select("current", 42, &[3]).is_err());
}

#[test]
fn windows_tls_owner_can_stop_or_remove_only_their_own_fresh_service() {
    assert!(allowed("disable", "tls-fresh"));
    assert!(allowed("cleanup-tls", "tls-fresh"));
    assert!(!allowed("cleanup-tls", "tls-migration"));
    assert!(!allowed("cleanup-tls", "unverified"));
    assert!(!allowed("rollback-legacy", "tls-migration"));
    assert!(!allowed("install", "legacy-v2"));
}
