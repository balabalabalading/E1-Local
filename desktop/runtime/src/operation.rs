use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct OperationGate {
    state: Mutex<GateState>,
}

#[derive(Default)]
struct GateState {
    active: Option<(u64, &'static str)>,
    microphone: Option<u64>,
    sequence: u64,
    closing: bool,
    inputs_suspended: bool,
    remote_keys: bool,
}

#[derive(Clone)]
pub struct OperationLease {
    _held: Arc<Held>,
}

struct Held {
    gate: Arc<OperationGate>,
    id: u64,
}

impl OperationGate {
    pub fn acquire(self: &Arc<Self>, kind: &'static str) -> Result<OperationLease, String> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.closing {
            return Err("应用正在退出，不能开始新的设备操作。".into());
        }
        if state.inputs_suspended && kind == "microphone" {
            return Err("电脑已暂停输入，请在唤醒后重新开启麦克风。".into());
        }
        // Background file reads may already be in progress when speech begins.
        // Never make an input edge wait behind a large transfer. USB, route
        // changes and setup always retain their exclusive device lease.
        let input = kind == "microphone";
        let can_share = |op| matches!(op, "connection" | "import");
        if state.microphone.is_some()
            || state.active.is_some_and(|(_, op)| !input || !can_share(op))
            || (state.remote_keys
                && !input
                && !can_share(kind)
                && !matches!(kind, "directory" | "trash"))
        {
            return Err("已有设备操作或目录选择正在进行，请稍后再试。".into());
        }
        state.sequence += 1;
        let id = state.sequence;
        if input {
            state.microphone = Some(id);
        } else {
            state.active = Some((id, kind));
        }
        Ok(OperationLease {
            _held: Arc::new(Held {
                gate: self.clone(),
                id,
            }),
        })
    }
    pub fn active_kind(&self) -> Option<&'static str> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state
            .active
            .map(|(_, kind)| kind)
            .or(state.microphone.map(|_| "microphone"))
            .or(state.remote_keys.then_some("remote-keys"))
    }
    pub fn acquire_keys(self: &Arc<Self>) -> Result<KeyLease, String> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.closing
            || state.inputs_suspended
            || state.microphone.is_some()
            || state
                .active
                .is_some_and(|(_, op)| !matches!(op, "connection" | "import"))
            || state.remote_keys
        {
            return Err("请等待当前操作结束，再开启按键映射。".into());
        }
        state.remote_keys = true;
        Ok(KeyLease(self.clone()))
    }
    // Do not cancel a USB transaction or an existing file transfer on screen sleep.
    // Serialize the pause with both kinds of audio-related lease acquisition.
    pub fn suspend_inputs(&self, paused: bool) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .inputs_suspended = paused;
    }
    pub fn inputs_blocked(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closing || state.inputs_suspended
    }
    pub fn busy(&self) -> bool {
        self.active_kind().is_some()
    }
    pub fn close(&self) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .closing = true;
    }
    pub fn closing(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .closing
    }
}

pub struct KeyLease(Arc<OperationGate>);
impl Drop for KeyLease {
    fn drop(&mut self) {
        self.0
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remote_keys = false;
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut state = self
            .gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.microphone == Some(self.id) {
            state.microphone = None;
        }
        if state.active.is_some_and(|(id, _)| id == self.id) {
            state.active = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys_in_standby_allow_sync_and_keep_usb_exclusive() {
        let gate = Arc::new(OperationGate::default());
        let keys = gate.acquire_keys().unwrap();
        assert!(gate.acquire("usb").is_err());
        let read = gate.acquire("connection").unwrap();
        assert!(gate.acquire("usb").is_err());
        drop(read);
        let import = gate.acquire("import").unwrap();
        assert!(gate.acquire("import").is_err());
        assert!(gate.acquire_keys().is_err());
        let mic = gate.acquire("microphone").unwrap();
        assert!(gate.acquire("microphone").is_err());
        drop(mic);
        assert_eq!(gate.active_kind(), Some("import"));
        drop(import);
        let trash = gate.acquire("trash").unwrap();
        assert!(gate.acquire("microphone").is_err());
        assert!(gate.acquire("connection").is_err());
        drop(trash);
        assert!(gate.busy());
        drop(keys);
        assert!(!gate.busy());
        assert!(gate.acquire("usb").is_ok());
    }
    #[test]
    fn speech_can_start_during_a_transfer_but_blocks_further_device_work() {
        let gate = Arc::new(OperationGate::default());
        let read = gate.acquire("import").unwrap();
        let mic = gate.acquire("microphone").unwrap();
        drop(read);
        assert_eq!(gate.active_kind(), Some("microphone"));
        assert!(gate.acquire("import").is_err());
        assert!(gate.acquire("usb").is_err());
        assert!(gate.acquire("microphone").is_err());
        drop(mic);
        let usb = gate.acquire("usb").unwrap();
        assert!(gate.acquire("microphone").is_err());
        assert!(gate.acquire_keys().is_err());
        drop(usb);
        assert!(!gate.busy());
    }
    #[test]
    fn concurrent_usb_and_import_reservations_have_exactly_one_winner() {
        let gate = Arc::new(OperationGate::default());
        let start = Arc::new(std::sync::Barrier::new(3));
        let finish = Arc::new(std::sync::Barrier::new(3));
        let mut workers = Vec::new();
        for kind in ["usb", "import"] {
            let gate = gate.clone();
            let start = start.clone();
            let finish = finish.clone();
            workers.push(std::thread::spawn(move || {
                start.wait();
                let lease = gate.acquire(kind);
                let won = lease.is_ok();
                finish.wait();
                drop(lease);
                won
            }));
        }
        start.wait();
        finish.wait();
        assert_eq!(
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap() as usize)
                .sum::<usize>(),
            1
        );
        assert!(!gate.busy());
    }
    #[test]
    fn exit_gate_blocks_new_operations_but_releases_existing_lease() {
        let gate = Arc::new(OperationGate::default());
        let lease = gate.acquire("usb").unwrap();
        gate.close();
        assert!(gate.acquire("import").is_err());
        drop(lease);
        assert!(!gate.busy());
        assert!(gate.closing());
    }
}
