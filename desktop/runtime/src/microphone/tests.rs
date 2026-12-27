use super::*;
use e1_microphone::{Capture, CaptureControl, Network, OpenError, Sink, SinkControl, SinkFactory};
use std::io::{self, Read};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Condvar,
};
use std::time::Instant;

struct Signal {
    closed: Mutex<bool>,
    changed: Condvar,
}
impl CaptureControl for Signal {
    fn close(&self) {
        *self.closed.lock().unwrap() = true;
        self.changed.notify_all();
    }
}
struct Stream(Arc<Signal>);
impl Read for Stream {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        let mut closed = self.0.closed.lock().unwrap();
        while !*closed {
            closed = self.0.changed.wait(closed).unwrap();
        }
        Ok(0)
    }
}
impl Capture for Stream {
    fn control(&self) -> Arc<dyn CaptureControl> {
        self.0.clone()
    }
}
struct Net {
    signal: Arc<Signal>,
    stop_fails: bool,
    delay: Duration,
}
impl Network for Net {
    fn open(&self) -> Result<Box<dyn Capture>, OpenError> {
        // Each call opens a fresh capture, including after a completed drain.
        *self.signal.closed.lock().unwrap() = false;
        Ok(Box::new(Stream(self.signal.clone())))
    }
    fn stop(&self) -> Result<(), e1_microphone::Error> {
        std::thread::sleep(self.delay);
        if self.stop_fails {
            return Err(e1_microphone::Error::Network("missing stop ACK".into()));
        }
        Ok(())
    }
}
struct Control(Arc<AtomicBool>);
impl SinkControl for Control {
    fn mute(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}
struct TestSink(Arc<AtomicBool>);
impl Sink for TestSink {
    fn control(&self) -> Arc<dyn SinkControl> {
        Arc::new(Control(self.0.clone()))
    }
    fn push(&mut self, _: &[u8]) -> Result<(), e1_microphone::Error> {
        Ok(())
    }
    fn finish(&mut self, _: Duration) -> Result<(), e1_microphone::Error> {
        Ok(())
    }
    fn stop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}
struct Factory(Arc<AtomicBool>);
impl SinkFactory for Factory {
    fn open(&self) -> Result<Box<dyn Sink>, e1_microphone::Error> {
        Ok(Box::new(TestSink(self.0.clone())))
    }
}
struct FakePlatform {
    controller: Arc<Microphone>,
    created: AtomicUsize,
    fail: AtomicBool,
}
impl Platform for FakePlatform {
    fn outputs(&self) -> Result<Vec<OutputChoice>, String> {
        Ok(vec![choice(device("virtual", "BlackHole 2ch"), "macos")])
    }
    fn create(&self, _: &str, _: &AtomicBool) -> Result<CaptureSession, String> {
        self.created.fetch_add(1, Ordering::Relaxed);
        if self.fail.load(Ordering::Relaxed) {
            Err("测试启动失败".into())
        } else {
            Ok(CaptureSession {
                controller: self.controller.clone(),
                transport: Some("wifi"),
            })
        }
    }
}
fn device(id: &str, name: &str) -> e1_audio::OutputDevice {
    e1_audio::OutputDevice {
        id: id.into(),
        name: name.into(),
        format: Some(e1_audio::OutputFormat {
            sample_rate: 48000,
            channels: 2,
            sample_format: "f32",
        }),
    }
}
fn setup(delay: Duration, fail: bool) -> (MicrophoneManager, Arc<FakePlatform>, Arc<AtomicBool>) {
    setup_network(delay, fail, false)
}
fn setup_network(
    delay: Duration,
    fail: bool,
    stop_fails: bool,
) -> (MicrophoneManager, Arc<FakePlatform>, Arc<AtomicBool>) {
    let signal = Arc::new(Signal {
        closed: Mutex::new(false),
        changed: Condvar::new(),
    });
    let muted = Arc::new(AtomicBool::new(false));
    let controller = Arc::new(
        Microphone::with_adapters(
            Arc::new(Net {
                signal,
                delay,
                stop_fails,
            }),
            Arc::new(Factory(muted.clone())),
            Options::default(),
        )
        .unwrap(),
    );
    let platform = Arc::new(FakePlatform {
        controller,
        created: AtomicUsize::new(0),
        fail: AtomicBool::new(fail),
    });
    (
        MicrophoneManager::new(Arc::new(OperationGate::default()), platform.clone(), None),
        platform,
        muted,
    )
}
fn wait_phase(manager: &MicrophoneManager, phase: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while manager.snapshot().phase != phase && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(manager.snapshot().phase, phase);
}

#[test]
fn start_requires_explicit_supported_selection_and_never_falls_back() {
    let (manager, platform, _) = setup(Duration::ZERO, false);
    assert!(manager.start().is_err());
    manager.refresh_outputs().unwrap();
    assert!(manager.start().is_err());
    assert!(manager.select_output("unknown").is_err());
    assert_eq!(platform.created.load(Ordering::Relaxed), 0);
}

#[test]
fn stop_pending_holds_usb_import_gate_until_real_terminal_state() {
    let (manager, _, _) = setup(Duration::from_millis(150), false);
    manager.select_output("virtual").unwrap();
    manager.start().unwrap();
    wait_phase(&manager, "running");
    assert!(manager.gate.acquire("usb").is_err());
    assert!(manager.gate.acquire("import").is_err());
    let stopped = manager.stop_mode(
        StopMode::Drain(Duration::from_millis(500)),
        Duration::from_millis(10),
    );
    assert_eq!(stopped.phase, "stopping");
    assert!(stopped.active);
    assert!(manager.gate.acquire("usb").is_err());
    wait_phase(&manager, "stopped");
    assert_eq!(manager.snapshot().remote_stop, "acknowledged");
    assert!(manager.gate.acquire("import").is_ok());
}

#[test]
fn failed_start_does_not_claim_running_or_stopped_success() {
    let (manager, _, _) = setup(Duration::ZERO, true);
    manager.select_output("virtual").unwrap();
    manager.start().unwrap();
    wait_phase(&manager, "failed");
    let state = manager.snapshot();
    assert_eq!(state.phase, "failed");
    assert!(!state.active);
    assert!(state.error);
    assert!(!manager.gate.busy());
}

#[test]
fn exit_uses_immediate_stop_and_never_restarts_capture() {
    let (manager, platform, muted) = setup(Duration::ZERO, false);
    manager.select_output("virtual").unwrap();
    manager.start().unwrap();
    wait_phase(&manager, "running");
    manager.gate.close();
    manager.request_exit();
    wait_phase(&manager, "stopped");
    assert!(muted.load(Ordering::Relaxed));
    assert_eq!(platform.created.load(Ordering::Relaxed), 1);
    assert!(manager.start().is_err());
}

#[test]
fn speakers_and_missing_formats_are_not_supported_virtual_routes() {
    assert!(
        !choice(
            device("speaker", "Speakers (CABLE Input Monitor)"),
            "windows"
        )
        .supported
    );
    assert!(!choice(device("other", "CABLE Input 2"), "windows").supported);
    assert!(!choice(device("speaker", "MacBook Speakers"), "macos").supported);
    assert!(choice(device("blackhole", "BlackHole 2ch"), "macos").supported);
    assert!(
        choice(
            device("cable", "CABLE Input (VB-Audio Virtual Cable)"),
            "windows"
        )
        .supported
    );
    let mut output = device("broken", "BlackHole 2ch");
    output.format = None;
    assert!(!choice(output, "macos").supported);
}

#[test]
fn saved_output_is_retained_without_automatic_device_open_or_capture() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("microphone.json");
    let (_, platform, _) = setup(Duration::ZERO, false);
    let first = MicrophoneManager::new(
        Arc::new(OperationGate::default()),
        platform.clone(),
        Some(path.clone()),
    );
    first.select_output("virtual").unwrap();
    let reopened = MicrophoneManager::new(
        Arc::new(OperationGate::default()),
        platform.clone(),
        Some(path),
    );
    assert_eq!(
        reopened.snapshot().selected_output_id.as_deref(),
        Some("virtual")
    );
    assert!(!reopened.snapshot().selected_output_available);
    assert_eq!(reopened.snapshot().phase, "idle");
    reopened.refresh_outputs().unwrap();
    assert!(reopened.snapshot().selected_output_available);
    assert!(!reopened.snapshot().active);
    assert_eq!(platform.created.load(Ordering::Relaxed), 0);
}

#[test]
fn next_start_failure_is_not_overwritten_by_previous_stopped_controller() {
    let (manager, platform, _) = setup(Duration::ZERO, false);
    manager.select_output("virtual").unwrap();
    manager.start().unwrap();
    wait_phase(&manager, "running");
    manager.stop();
    wait_phase(&manager, "stopped");
    platform.fail.store(true, Ordering::Relaxed);
    manager.start().unwrap();
    wait_phase(&manager, "failed");
    assert_eq!(manager.snapshot().phase, "failed");
    assert!(manager.snapshot().error);
}

#[test]
fn exit_during_address_preparation_is_responsive_and_never_starts_late_capture() {
    struct Preparing {
        base: Arc<FakePlatform>,
        entered: Arc<AtomicBool>,
    }
    impl Platform for Preparing {
        fn outputs(&self) -> Result<Vec<OutputChoice>, String> {
            self.base.outputs()
        }
        fn create(&self, _: &str, cancelled: &AtomicBool) -> Result<CaptureSession, String> {
            self.entered.store(true, Ordering::Release);
            while !cancelled.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            // Deliberately late successful preparation.
            Ok(CaptureSession {
                controller: self.base.controller.clone(),
                transport: None,
            })
        }
    }
    let (_, base, _) = setup(Duration::ZERO, false);
    let entered = Arc::new(AtomicBool::new(false));
    let manager = MicrophoneManager::new(
        Arc::new(OperationGate::default()),
        Arc::new(Preparing {
            base: base.clone(),
            entered: entered.clone(),
        }),
        None,
    );
    manager.select_output("virtual").unwrap();
    assert_eq!(manager.start().unwrap().phase, "starting");
    let deadline = Instant::now() + Duration::from_secs(1);
    while !entered.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert!(entered.load(Ordering::Acquire));
    assert!(manager.gate.acquire("usb").is_err());
    let start = Instant::now();
    manager.gate.close();
    manager.request_exit();
    assert!(start.elapsed() < Duration::from_millis(100));
    wait_phase(&manager, "stopped");
    assert_eq!(base.controller.snapshot().phase, Phase::Stopped);
    assert_eq!(manager.snapshot().remote_stop, "not-required");
    assert!(!manager.gate.busy());
}

#[test]
fn key_stop_request_does_not_wait_for_remote_stop_and_keeps_gate_until_terminal() {
    let (manager, _, _) = setup(Duration::from_millis(800), false);
    manager.select_output("virtual").unwrap();
    manager.start().unwrap();
    wait_phase(&manager, "running");
    let start = Instant::now();
    manager.request_drain();
    assert!(start.elapsed() < Duration::from_millis(200));
    assert!(manager.snapshot().active);
    assert!(manager.gate.acquire("usb").is_err());
    wait_phase(&manager, "stopped");
    assert_eq!(manager.snapshot().remote_stop, "acknowledged");
    assert!(manager.gate.acquire("usb").is_ok());
}

#[test]
fn sleep_denies_late_input_without_interrupting_usb_or_restarting_on_wake() {
    let (manager, platform, _) = setup(Duration::ZERO, false);
    manager.select_output("virtual").unwrap();
    manager.start().unwrap();
    wait_phase(&manager, "running");
    manager.gate.suspend_inputs(true);
    manager.request_exit();
    wait_phase(&manager, "stopped");

    assert!(manager.start().is_err());
    assert!(manager.gate.acquire_keys().is_err());
    let update = manager.gate.acquire("usb").unwrap();
    manager.gate.suspend_inputs(false);
    assert_eq!(manager.gate.active_kind(), Some("usb"));
    drop(update);
    assert_eq!(platform.created.load(Ordering::Relaxed), 1);
    assert!(!manager.snapshot().active);
    assert!(manager.gate.acquire("microphone").is_ok());
    assert!(manager.gate.acquire_keys().is_ok());
    manager.gate.close();
    manager.gate.suspend_inputs(false);
    assert!(manager.gate.acquire_keys().is_err());
    assert!(manager.gate.acquire("microphone").is_err());
}

#[test]
fn microphone_ownership_survives_overlapping_clients_and_late_release() {
    let (manager, _, _) = setup(Duration::from_millis(25), false);
    manager.select_output("virtual").unwrap();
    let keys = manager.gate.acquire_keys().unwrap();
    manager.start_for(InputOwner::Keys).unwrap();
    wait_phase(&manager, "running");
    manager.consumer_demand(true).unwrap();
    manager.consumer_demand(false).unwrap();
    assert!(manager.snapshot().active);
    assert_eq!(manager.snapshot().owner, Some(InputOwner::Keys));
    manager.request_drain_for(InputOwner::Keys);
    wait_phase(&manager, "stopped");
    manager.consumer_demand(true).unwrap();
    wait_phase(&manager, "running");
    manager.request_drain_for(InputOwner::Keys);
    assert!(manager.snapshot().active);
    assert_eq!(manager.snapshot().owner, Some(InputOwner::Consumer));
    manager.consumer_demand(false).unwrap();
    wait_phase(&manager, "stopped");
    assert_eq!(manager.snapshot().owner, None);
    assert_eq!(manager.gate.active_kind(), Some("remote-keys"));
    drop(keys);
}
#[test]
fn trigger_during_preauthentication_does_not_race_a_second_open_and_can_be_cancelled() {
    let (manager, platform, _) = setup(Duration::ZERO, false);
    manager.select_output("virtual").unwrap();
    manager.standby.lock().unwrap().preparing = true;
    manager.consumer_demand(true).unwrap();
    std::thread::sleep(Duration::from_millis(75));
    assert_eq!(platform.created.load(Ordering::Acquire), 0);
    manager.consumer_demand(false).unwrap();
    wait_phase(&manager, "stopped");
    assert_eq!(platform.created.load(Ordering::Acquire), 0);
    assert!(!manager.gate.busy());
}

#[test]
fn failed_preparation_exposes_a_bounded_retry_delay_to_the_host() {
    let (manager, _, _) = setup(Duration::ZERO, false);
    let delay = || serde_json::to_value(manager.snapshot()).unwrap()["prepareRetryMs"].as_u64();
    assert_eq!(delay(), Some(0));
    manager.standby.lock().unwrap().retry_after = Some(Instant::now() + Duration::from_secs(15));
    assert!(matches!(delay(), Some(1..=15000)));
    manager.standby.lock().unwrap().retry_after = Some(Instant::now() - Duration::from_secs(1));
    assert_eq!(delay(), Some(0));
    manager.standby.lock().unwrap().retry_after = Some(Instant::now() + Duration::from_secs(15));
    manager.request_exit();
    assert_eq!(delay(), Some(0));
}

#[test]
fn a_failed_prepare_does_not_consume_the_next_live_request() {
    let (manager, platform, _) = setup(Duration::ZERO, false);
    manager.select_output("virtual").unwrap();
    manager.standby.lock().unwrap().preparing = true;
    manager.consumer_demand(true).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    manager.standby.lock().unwrap().preparing = false;
    wait_phase(&manager, "running");
    assert_eq!(platform.created.load(Ordering::Acquire), 1);
    manager.consumer_demand(false).unwrap();
    wait_phase(&manager, "stopped");
}
#[test]
fn resident_authentication_can_overlap_stop_but_cannot_begin_another_capture() {
    let (manager, platform, _) = setup(Duration::from_millis(200), false);
    manager.select_output("virtual").unwrap();
    for owner in [InputOwner::Manual, InputOwner::Keys, InputOwner::Consumer] {
        assert!(manager.snapshot().may_prepare());
        manager.start_for(owner).unwrap();
        wait_phase(&manager, "running");
        assert!(!manager.snapshot().may_prepare());
        manager.request_drain_for(owner);
        let stopping = manager.snapshot();
        assert_eq!(stopping.phase, "stopping");
        assert_eq!(stopping.may_prepare(), owner != InputOwner::Manual);
        assert!(manager.start_for(InputOwner::Consumer).is_err());
        wait_phase(&manager, "stopped");
    }
    assert_eq!(platform.created.load(Ordering::Relaxed), 3);
}
#[test]
fn warm_reservation_is_renewed_shortly_before_expiry() {
    let (manager, _, _) = setup(Duration::ZERO, false);
    manager.select_output("virtual").unwrap();
    let mut snapshot = manager.snapshot();
    snapshot.prepared = true;
    snapshot.prepared_ms = 10_000;
    assert!(!snapshot.may_prepare());
    snapshot.prepared_ms = 1_500;
    assert!(snapshot.may_prepare());
    snapshot.selected_output_available = false;
    assert!(!snapshot.may_prepare());
}

#[test]
fn consumer_reopening_during_stop_gets_one_new_capture_without_a_second_edge() {
    let (manager, platform, _) = setup(Duration::from_millis(190), false);
    manager.select_output("virtual").unwrap();
    manager.consumer_demand(true).unwrap();
    wait_phase(&manager, "running");
    #[cfg(voice_logs)]
    let first_trace = manager.inner.lock().unwrap().trace.unwrap();
    manager.consumer_demand(false).unwrap();
    assert_eq!(manager.snapshot().phase, "stopping");
    manager.consumer_demand(true).unwrap();
    manager.consumer_demand(true).unwrap();
    #[cfg(voice_logs)]
    let queued_trace = manager.inner.lock().unwrap().queued_trace.unwrap();
    assert_eq!(manager.snapshot().phase, "stopping");
    assert_eq!(platform.created.load(Ordering::Acquire), 1);
    assert!(manager.gate.acquire("usb").is_err());
    wait_phase(&manager, "running");
    assert_eq!(platform.created.load(Ordering::Acquire), 2);
    assert_eq!(manager.snapshot().owner, Some(InputOwner::Consumer));
    manager.consumer_demand(false).unwrap();
    wait_phase(&manager, "stopped");
    assert!(!manager.gate.busy());
    #[cfg(voice_logs)]
    {
        let first = crate::voice_log::events(first_trace);
        let queued = crate::voice_log::events(queued_trace);
        assert_eq!(first[0], ("mic_request", "consumer"));
        assert!(!first.contains(&("mic_queued", "consumer")));
        assert_eq!(
            queued[..2],
            [("mic_request", "consumer"), ("mic_queued", "consumer")]
        );
        for events in [first, queued] {
            assert!(events.contains(&("mic_stop", "drain")));
            assert!(events.contains(&("mic_remote_stop", "acknowledged")));
            assert!(events.contains(&("mic_local_finish", "released")));
            assert!(!events.iter().any(|(kind, _)| *kind == "mic_first_frame"));
            assert_eq!(
                events.iter().filter(|(kind, _)| *kind == "mic_end").count(),
                1
            );
            assert_eq!(events.last(), Some(&("mic_end", "stopped")));
        }
    }
}

#[test]
fn latest_close_cancel_and_sleep_all_revoke_a_pending_consumer_request() {
    for how in 0..3 {
        let (manager, platform, _) = setup(Duration::from_millis(95), false);
        manager.select_output("virtual").unwrap();
        manager.consumer_demand(true).unwrap();
        wait_phase(&manager, "running");
        manager.consumer_demand(false).unwrap();
        manager.consumer_demand(true).unwrap();
        match how {
            0 => manager.consumer_demand(false).unwrap(),
            1 => manager.request_drain(),
            _ => {
                manager.gate.suspend_inputs(true);
                manager.request_exit();
            }
        }
        wait_phase(&manager, "stopped");
        assert_eq!(platform.created.load(Ordering::Acquire), 1);
        assert!(!manager.gate.busy());
    }
}

#[test]
fn a_failed_remote_stop_retires_the_pending_request() {
    let (manager, platform, _) = setup_network(Duration::from_millis(90), false, true);
    manager.select_output("virtual").unwrap();
    manager.consumer_demand(true).unwrap();
    wait_phase(&manager, "running");
    #[cfg(voice_logs)]
    let first_trace = manager.inner.lock().unwrap().trace.unwrap();
    manager.consumer_demand(false).unwrap();
    manager.consumer_demand(true).unwrap();
    #[cfg(voice_logs)]
    let queued_trace = manager.inner.lock().unwrap().queued_trace.unwrap();
    wait_phase(&manager, "failed");
    assert_eq!(manager.snapshot().remote_stop, "failed");
    assert_eq!(platform.created.load(Ordering::Acquire), 1);
    assert!(!manager.gate.busy());
    #[cfg(voice_logs)]
    {
        let first = crate::voice_log::events(first_trace);
        assert!(first.contains(&("mic_remote_stop", "failed")));
        assert_eq!(first.last(), Some(&("mic_end", "remote_stop_failed")));
        assert_eq!(
            crate::voice_log::events(queued_trace),
            [
                ("mic_request", "consumer"),
                ("mic_queued", "consumer"),
                ("mic_end", "queue_revoked"),
            ]
        );
    }
}

#[test]
fn reconfigure_while_first_start_is_still_preparing_needs_no_third_trigger() {
    let (manager, platform, _) = setup(Duration::ZERO, false);
    manager.select_output("virtual").unwrap();
    manager.standby.lock().unwrap().preparing = true;
    manager.consumer_demand(true).unwrap();
    manager.consumer_demand(false).unwrap();
    manager.consumer_demand(true).unwrap();
    manager.standby.lock().unwrap().preparing = false;
    manager.standby_changed.notify_all();
    wait_phase(&manager, "running");
    assert_eq!(platform.created.load(Ordering::Acquire), 1);
    manager.consumer_demand(false).unwrap();
    wait_phase(&manager, "stopped");
    assert!(!manager.gate.busy());
}

#[cfg(target_os = "macos")]
#[test]
fn actual_microphone_transport_follows_the_capture_lifecycle() {
    let (manager, _, _) = setup(Duration::ZERO, false);
    manager.select_output("virtual").unwrap();
    assert_eq!(manager.actual_transport(), None);
    manager.start().unwrap();
    wait_phase(&manager, "running");
    assert_eq!(manager.actual_transport(), Some("wifi"));
    manager.stop();
    wait_phase(&manager, "stopped");
    assert_eq!(manager.actual_transport(), None);
}

#[cfg(voice_logs)]
#[test]
fn observed_demand_keeps_its_trace_when_queued_behind_a_stop() {
    let (manager, _, _) = setup(Duration::from_millis(190), false);
    manager.select_output("virtual").unwrap();
    let first = Trace::new();
    first.emit("input_demand_edge", "opened");
    manager
        .consumer_demand_with_origin(true, Some(first))
        .unwrap();
    wait_phase(&manager, "running");
    manager.consumer_demand(false).unwrap();

    let second = Trace::new();
    second.emit("input_demand_edge", "opened");
    manager
        .consumer_demand_with_origin(true, Some(second))
        .unwrap();
    wait_phase(&manager, "running");
    manager.consumer_demand(false).unwrap();
    wait_phase(&manager, "stopped");

    let first = crate::voice_log::events(first);
    let second = crate::voice_log::events(second);
    for events in [&first, &second] {
        assert_eq!(events[0], ("input_demand_edge", "opened"));
        assert_eq!(events[1], ("mic_request", "consumer"));
        assert!(events.contains(&("mic_start", "accepted")));
        assert_eq!(
            events.iter().filter(|(kind, _)| *kind == "mic_end").count(),
            1
        );
    }
    assert!(!first.contains(&("mic_queued", "consumer")));
    assert!(second.contains(&("mic_queued", "consumer")));
}
