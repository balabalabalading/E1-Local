use e1_microphone::{
    Capture, CaptureControl, Error, Microphone, Network, OpenError, Options, Phase, Sink,
    SinkControl, SinkFactory, StopMode,
};
use std::collections::VecDeque;
use std::io::{self, Read};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

type Events = Arc<Mutex<Vec<&'static str>>>;
#[derive(Default)]
struct Pipe {
    closed: Mutex<bool>,
    wake: Condvar,
}
impl CaptureControl for Pipe {
    fn close(&self) {
        *self.closed.lock().unwrap() = true;
        self.wake.notify_all();
    }
}
struct Source {
    pipe: Arc<Pipe>,
    chunks: VecDeque<Vec<u8>>,
    disconnect: bool,
}
impl Read for Source {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if let Some(mut c) = self.chunks.pop_front() {
            let n = c.len().min(b.len());
            b[..n].copy_from_slice(&c[..n]);
            if n < c.len() {
                c.drain(..n);
                self.chunks.push_front(c);
            }
            return Ok(n);
        }
        if self.disconnect {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "disconnected"));
        }
        let mut closed = self.pipe.closed.lock().unwrap();
        while !*closed {
            closed = self.pipe.wake.wait(closed).unwrap();
        }
        Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"))
    }
}
impl Capture for Source {
    fn control(&self) -> Arc<dyn CaptureControl> {
        self.pipe.clone()
    }
}
struct Net {
    events: Events,
    pipe: Arc<Pipe>,
    disconnect: bool,
    fail: bool,
}
impl Network for Net {
    fn open(&self) -> Result<Box<dyn Capture>, OpenError> {
        self.events.lock().unwrap().push("mic");
        if self.fail {
            return Err(OpenError {
                error: Error::Network("open failed".into()),
                may_have_started: true,
            });
        }
        Ok(Box::new(Source {
            pipe: self.pipe.clone(),
            chunks: VecDeque::from([vec![1], vec![2, 3, 4]]),
            disconnect: self.disconnect,
        }))
    }
    fn stop(&self) -> Result<(), Error> {
        self.events.lock().unwrap().push("remote-stop");
        Ok(())
    }
}
struct Control {
    events: Events,
}
impl SinkControl for Control {
    fn mute(&self) {
        self.events.lock().unwrap().push("mute");
    }
}
struct Output {
    events: Events,
}
impl Sink for Output {
    fn control(&self) -> Arc<dyn SinkControl> {
        Arc::new(Control {
            events: self.events.clone(),
        })
    }
    fn push(&mut self, bytes: &[u8]) -> Result<(), Error> {
        assert!(!bytes.is_empty());
        self.events.lock().unwrap().push("pcm");
        Ok(())
    }
    fn finish(&mut self, _: Duration) -> Result<(), Error> {
        self.events.lock().unwrap().push("finish");
        Ok(())
    }
    fn stop(&mut self) {
        self.events.lock().unwrap().push("sink-stop");
    }
}
struct Factory {
    events: Events,
    fail: bool,
    gate: Option<Arc<Pipe>>,
}
impl SinkFactory for Factory {
    fn open(&self) -> Result<Box<dyn Sink>, Error> {
        self.events.lock().unwrap().push("sink");
        if let Some(g) = &self.gate {
            let mut done = g.closed.lock().unwrap();
            while !*done {
                done = g.wake.wait(done).unwrap();
            }
        }
        if self.fail {
            return Err(Error::Audio("sink failed".into()));
        }
        Ok(Box::new(Output {
            events: self.events.clone(),
        }))
    }
}
fn setup(
    disconnect: bool,
    fail_sink: bool,
    fail_net: bool,
    gate: Option<Arc<Pipe>>,
) -> (Microphone, Events) {
    let e = Arc::new(Mutex::new(vec![]));
    let net = Net {
        events: e.clone(),
        pipe: Arc::new(Pipe::default()),
        disconnect,
        fail: fail_net,
    };
    let factory = Factory {
        events: e.clone(),
        fail: fail_sink,
        gate,
    };
    (
        Microphone::with_adapters(Arc::new(net), Arc::new(factory), Options::default()).unwrap(),
        e,
    )
}
fn wait(m: &Microphone, phase: Phase) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while m.snapshot().phase != phase {
        assert!(Instant::now() < deadline, "{:?}", m.snapshot());
        std::thread::sleep(Duration::from_millis(2));
    }
}
#[test]
fn sink_opens_before_mic_and_duplicate_start_is_rejected() {
    let (m, e) = setup(false, false, false, None);
    m.start().unwrap();
    wait(&m, Phase::Running);
    assert!(matches!(m.start(), Err(Error::Busy)));
    m.stop(StopMode::Immediate, Duration::from_secs(1)).unwrap();
    let e = e.lock().unwrap();
    assert!(e.iter().position(|x| *x == "sink") < e.iter().position(|x| *x == "mic"));
    assert_eq!(e.iter().filter(|x| **x == "remote-stop").count(), 1);
    assert!(e.contains(&"sink-stop"));
}
#[test]
fn failed_sink_never_starts_capture() {
    let (m, e) = setup(false, true, false, None);
    m.start().unwrap();
    wait(&m, Phase::Failed);
    assert_eq!(*e.lock().unwrap(), vec!["sink"]);
}
#[test]
fn failed_capture_still_releases_output_and_attempts_remote_stop() {
    let (m, e) = setup(false, false, true, None);
    m.start().unwrap();
    wait(&m, Phase::Failed);
    let e = e.lock().unwrap();
    assert!(e.contains(&"remote-stop"));
    assert!(e.contains(&"sink-stop"));
}
#[test]
fn disconnect_fails_session_and_does_not_restart_capture() {
    let (m, e) = setup(true, false, false, None);
    m.start().unwrap();
    wait(&m, Phase::Failed);
    let e = e.lock().unwrap();
    assert_eq!(e.iter().filter(|x| **x == "mic").count(), 1);
    assert_eq!(e.iter().filter(|x| **x == "remote-stop").count(), 1);
    assert!(!e.contains(&"finish"));
}
#[test]
fn stop_interrupts_blocked_read_and_mutes_immediately() {
    let (m, e) = setup(false, false, false, None);
    m.start().unwrap();
    wait(&m, Phase::Running);
    let before = Instant::now();
    m.stop(StopMode::Immediate, Duration::from_secs(1)).unwrap();
    assert!(before.elapsed() < Duration::from_millis(500));
    let e = e.lock().unwrap();
    assert!(e.contains(&"mute"));
    assert!(!e.contains(&"finish"));
}
#[test]
fn graceful_stop_finishes_received_pcm_before_releasing_sink() {
    let (m, e) = setup(false, false, false, None);
    m.start().unwrap();
    wait(&m, Phase::Running);
    m.stop(
        StopMode::Drain(Duration::from_millis(100)),
        Duration::from_secs(1),
    )
    .unwrap();
    let e = e.lock().unwrap();
    assert!(e.iter().position(|x| *x == "finish") < e.iter().position(|x| *x == "sink-stop"));
}
#[test]
fn cancelling_start_is_bounded_and_does_not_open_mic_after_sink_returns() {
    let gate = Arc::new(Pipe::default());
    let (m, e) = setup(false, false, false, Some(gate.clone()));
    m.start().unwrap();
    let begin = Instant::now();
    assert!(matches!(
        m.stop(StopMode::Immediate, Duration::from_millis(30)),
        Err(Error::StopPending)
    ));
    assert!(begin.elapsed() < Duration::from_millis(200));
    assert_eq!(m.snapshot().phase, Phase::Stopping);
    gate.close();
    wait(&m, Phase::Stopped);
    assert!(!e.lock().unwrap().contains(&"mic"));
}
#[test]
fn drop_requests_cleanup_without_waiting_on_pcm() {
    let (m, e) = setup(false, false, false, None);
    m.start().unwrap();
    wait(&m, Phase::Running);
    drop(m);
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        if e.lock().unwrap().contains(&"sink-stop") {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        e.lock()
            .unwrap()
            .iter()
            .filter(|x| **x == "remote-stop")
            .count(),
        1
    );
}

#[test]
fn explicit_capture_rejection_does_not_stop_another_session() {
    struct Busy(Events);
    impl Network for Busy {
        fn open(&self) -> Result<Box<dyn Capture>, OpenError> {
            self.0.lock().unwrap().push("mic");
            Err(OpenError {
                error: Error::Network("microphone already running".into()),
                may_have_started: false,
            })
        }
        fn stop(&self) -> Result<(), Error> {
            self.0.lock().unwrap().push("remote-stop");
            Ok(())
        }
    }
    let e = Arc::new(Mutex::new(vec![]));
    let m = Microphone::with_adapters(
        Arc::new(Busy(e.clone())),
        Arc::new(Factory {
            events: e.clone(),
            fail: false,
            gate: None,
        }),
        Options::default(),
    )
    .unwrap();
    m.start().unwrap();
    wait(&m, Phase::Failed);
    assert!(!e.lock().unwrap().contains(&"remote-stop"));
    assert!(e.lock().unwrap().contains(&"sink-stop"));
}

#[test]
fn remote_stop_failure_is_visible_and_does_not_leave_sink_running() {
    struct FailedStop(Net);
    impl Network for FailedStop {
        fn open(&self) -> Result<Box<dyn Capture>, OpenError> {
            self.0.open()
        }
        fn stop(&self) -> Result<(), Error> {
            self.0.events.lock().unwrap().push("remote-stop");
            Err(Error::Network("stop acknowledgement unavailable".into()))
        }
    }
    let e = Arc::new(Mutex::new(vec![]));
    let net = Net {
        events: e.clone(),
        pipe: Arc::new(Pipe::default()),
        disconnect: false,
        fail: false,
    };
    let m = Microphone::with_adapters(
        Arc::new(FailedStop(net)),
        Arc::new(Factory {
            events: e.clone(),
            fail: false,
            gate: None,
        }),
        Options::default(),
    )
    .unwrap();
    m.start().unwrap();
    wait(&m, Phase::Running);
    let result = m.stop(StopMode::Immediate, Duration::from_secs(1)).unwrap();
    assert_eq!(result.phase, Phase::Failed);
    assert!(matches!(
        result.remote_stop,
        e1_microphone::RemoteStop::Failed(_)
    ));
    assert!(e.lock().unwrap().contains(&"sink-stop"));
}

#[test]
fn immediate_stop_can_interrupt_graceful_tail_wait_without_failure() {
    struct TailControl(Arc<Pipe>);
    impl SinkControl for TailControl {
        fn mute(&self) {
            self.0.close();
        }
    }
    struct TailSink {
        events: Events,
        muted: Arc<Pipe>,
    }
    impl Sink for TailSink {
        fn control(&self) -> Arc<dyn SinkControl> {
            Arc::new(TailControl(self.muted.clone()))
        }
        fn push(&mut self, _: &[u8]) -> Result<(), Error> {
            Ok(())
        }
        fn finish(&mut self, _: Duration) -> Result<(), Error> {
            self.events.lock().unwrap().push("finish");
            let mut muted = self.muted.closed.lock().unwrap();
            while !*muted {
                muted = self.muted.wake.wait(muted).unwrap();
            }
            Err(Error::Audio("stopped".into()))
        }
        fn stop(&mut self) {
            self.events.lock().unwrap().push("sink-stop");
        }
    }
    struct TailFactory(Events);
    impl SinkFactory for TailFactory {
        fn open(&self) -> Result<Box<dyn Sink>, Error> {
            Ok(Box::new(TailSink {
                events: self.0.clone(),
                muted: Arc::new(Pipe::default()),
            }))
        }
    }
    let e = Arc::new(Mutex::new(vec![]));
    let net = Net {
        events: e.clone(),
        pipe: Arc::new(Pipe::default()),
        disconnect: false,
        fail: false,
    };
    let m = Microphone::with_adapters(
        Arc::new(net),
        Arc::new(TailFactory(e.clone())),
        Options::default(),
    )
    .unwrap();
    m.start().unwrap();
    wait(&m, Phase::Running);
    m.request_stop(StopMode::Drain(Duration::from_secs(1)))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while !e.lock().unwrap().contains(&"finish") {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    let result = m.stop(StopMode::Immediate, Duration::from_secs(1)).unwrap();
    assert_eq!(result.phase, Phase::Stopped);
    assert!(result.error.is_none());
}

#[test]
fn normal_stop_discards_only_an_unpaired_half_sample() {
    struct OddNet(Arc<Pipe>, Arc<Mutex<bool>>);
    struct OddSource {
        source: Source,
        delivered: Arc<Mutex<bool>>,
    }
    impl Read for OddSource {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let n = self.source.read(b)?;
            if n > 0 {
                *self.delivered.lock().unwrap() = true;
            }
            Ok(n)
        }
    }
    impl Capture for OddSource {
        fn control(&self) -> Arc<dyn CaptureControl> {
            self.source.control()
        }
    }
    impl Network for OddNet {
        fn open(&self) -> Result<Box<dyn Capture>, OpenError> {
            Ok(Box::new(OddSource {
                source: Source {
                    pipe: self.0.clone(),
                    chunks: VecDeque::from([vec![1]]),
                    disconnect: false,
                },
                delivered: self.1.clone(),
            }))
        }
        fn stop(&self) -> Result<(), Error> {
            Ok(())
        }
    }
    struct FramedSink {
        odd: bool,
        seen: Arc<Mutex<bool>>,
    }
    impl Sink for FramedSink {
        fn control(&self) -> Arc<dyn SinkControl> {
            Arc::new(Control {
                events: Arc::new(Mutex::new(vec![])),
            })
        }
        fn push(&mut self, b: &[u8]) -> Result<(), Error> {
            self.odd ^= b.len() % 2 != 0;
            *self.seen.lock().unwrap() = true;
            Ok(())
        }
        fn finish(&mut self, _: Duration) -> Result<(), Error> {
            if self.odd {
                Err(Error::Audio("IncompleteFrame".into()))
            } else {
                Ok(())
            }
        }
        fn stop(&mut self) {}
    }
    struct FramedFactory(Arc<Mutex<bool>>);
    impl SinkFactory for FramedFactory {
        fn open(&self) -> Result<Box<dyn Sink>, Error> {
            Ok(Box::new(FramedSink {
                odd: false,
                seen: self.0.clone(),
            }))
        }
    }
    let seen = Arc::new(Mutex::new(false));
    let pipe = Arc::new(Pipe::default());
    let m = Microphone::with_adapters(
        Arc::new(OddNet(pipe.clone(), seen.clone())),
        Arc::new(FramedFactory(seen.clone())),
        Options::default(),
    )
    .unwrap();
    m.start().unwrap();
    wait(&m, Phase::Running);
    // The source's next read is blocked after delivering the single low byte.
    let deadline = Instant::now() + Duration::from_secs(1);
    while !*seen.lock().unwrap() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        m.stop(
            StopMode::Drain(Duration::from_millis(50)),
            Duration::from_secs(1)
        )
        .unwrap()
        .phase,
        Phase::Stopped
    );
}

#[test]
fn immediate_discards_and_drain_preserves_in_flight_pcm() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct LateSource {
        pipe: Arc<Pipe>,
        events: Events,
    }
    impl Read for LateSource {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            self.events.lock().unwrap().push("read-entered");
            let mut closed = self.pipe.closed.lock().unwrap();
            while !*closed {
                closed = self.pipe.wake.wait(closed).unwrap();
            }
            bytes[..2].copy_from_slice(&[1, 2]);
            Ok(2)
        }
    }
    impl Capture for LateSource {
        fn read_buffered(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            let mut events = self.events.lock().unwrap();
            if events.contains(&"decoded-tail") {
                return Ok(0);
            }
            events.push("decoded-tail");
            bytes[..2].copy_from_slice(&[3, 4]);
            Ok(2)
        }
        fn control(&self) -> Arc<dyn CaptureControl> {
            self.pipe.clone()
        }
    }
    struct LateNet {
        pipe: Arc<Pipe>,
        events: Events,
    }
    impl Network for LateNet {
        fn open(&self) -> Result<Box<dyn Capture>, OpenError> {
            Ok(Box::new(LateSource {
                pipe: self.pipe.clone(),
                events: self.events.clone(),
            }))
        }
        fn stop(&self) -> Result<(), Error> {
            Ok(())
        }
    }
    struct Muted(Arc<AtomicBool>);
    impl SinkControl for Muted {
        fn mute(&self) {
            self.0.store(true, Ordering::Release);
        }
    }
    struct LateSink {
        muted: Arc<AtomicBool>,
        events: Events,
    }
    impl Sink for LateSink {
        fn control(&self) -> Arc<dyn SinkControl> {
            Arc::new(Muted(self.muted.clone()))
        }
        fn push(&mut self, _: &[u8]) -> Result<(), Error> {
            self.events.lock().unwrap().push("late-push");
            if self.muted.load(Ordering::Acquire) {
                Err(Error::Audio("Audio output has stopped".into()))
            } else {
                Ok(())
            }
        }
        fn finish(&mut self, _: Duration) -> Result<(), Error> {
            Ok(())
        }
        fn stop(&mut self) {}
    }
    struct LateFactory(Events);
    impl SinkFactory for LateFactory {
        fn open(&self) -> Result<Box<dyn Sink>, Error> {
            Ok(Box::new(LateSink {
                muted: Arc::new(AtomicBool::new(false)),
                events: self.0.clone(),
            }))
        }
    }
    for (mode, expect_push) in [
        (StopMode::Immediate, false),
        (StopMode::Drain(Duration::from_millis(100)), true),
    ] {
        let events = Arc::new(Mutex::new(vec![]));
        let m = Microphone::with_adapters(
            Arc::new(LateNet {
                pipe: Arc::new(Pipe::default()),
                events: events.clone(),
            }),
            Arc::new(LateFactory(events.clone())),
            Options::default(),
        )
        .unwrap();
        m.start().unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while !events.lock().unwrap().contains(&"read-entered") {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        let snapshot = m.stop(mode, Duration::from_secs(1)).unwrap();
        assert_eq!(snapshot.phase, Phase::Stopped);
        assert!(snapshot.error.is_none());
        let events = events.lock().unwrap();
        assert_eq!(events.contains(&"late-push"), expect_push);
        assert_eq!(events.contains(&"decoded-tail"), expect_push);
        assert_eq!(
            events.iter().filter(|e| **e == "late-push").count(),
            if expect_push { 2 } else { 0 }
        );
    }
}

#[test]
fn disconnect_cleanup_is_stopping_while_remote_stop_is_pending() {
    struct GatedStop {
        inner: Net,
        gate: Arc<Pipe>,
    }
    impl Network for GatedStop {
        fn open(&self) -> Result<Box<dyn Capture>, OpenError> {
            self.inner.open()
        }
        fn stop(&self) -> Result<(), Error> {
            let mut done = self.gate.closed.lock().unwrap();
            while !*done {
                done = self.gate.wake.wait(done).unwrap();
            }
            Ok(())
        }
    }
    let events = Arc::new(Mutex::new(vec![]));
    let gate = Arc::new(Pipe::default());
    let inner = Net {
        events: events.clone(),
        pipe: Arc::new(Pipe::default()),
        disconnect: true,
        fail: false,
    };
    let m = Microphone::with_adapters(
        Arc::new(GatedStop {
            inner,
            gate: gate.clone(),
        }),
        Arc::new(Factory {
            events: events.clone(),
            fail: false,
            gate: None,
        }),
        Options::default(),
    )
    .unwrap();
    m.start().unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while !events.lock().unwrap().contains(&"sink-stop") {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    let snapshot = loop {
        let snapshot = m.snapshot();
        if snapshot.error.is_some() {
            break snapshot;
        }
        if Instant::now() >= deadline {
            gate.close();
            panic!("local cleanup did not publish its error");
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    // Release even if the assertions below expose the original incorrect state.
    gate.close();
    assert_eq!(snapshot.phase, Phase::Stopping);
    assert_eq!(snapshot.remote_stop, e1_microphone::RemoteStop::Pending);
    assert!(
        snapshot.local_finished,
        "release voice trigger as soon as local drain completes"
    );
    assert!(snapshot.error.is_some());
    wait(&m, Phase::Failed);
}

#[test]
fn expiring_stalled_output_does_not_open_a_late_microphone() {
    let gate = Arc::new(Pipe::default());
    let (m, events) = setup(false, false, false, Some(gate.clone()));
    m.start().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !events.lock().unwrap().contains(&"sink") {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(m.expire_output_open());
    assert_eq!(m.snapshot().phase, Phase::Failed);
    assert!(!m.expire_output_open());
    gate.close();
    while !events.lock().unwrap().contains(&"sink-stop") {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!events.lock().unwrap().contains(&"mic"));
    assert_eq!(m.snapshot().phase, Phase::Failed);
}

#[test]
fn output_deadline_never_detaches_an_active_capture() {
    let (m, _) = setup(false, false, false, None);
    m.start().unwrap();
    wait(&m, Phase::Running);
    assert!(!m.expire_output_open());
    assert_eq!(m.snapshot().phase, Phase::Running);
    m.stop(StopMode::Immediate, Duration::from_secs(1)).unwrap();
}

#[test]
fn phase_observer_sleeps_until_a_transition_and_cannot_miss_a_prior_stop() {
    let (m, _) = setup(false, false, false, None);
    m.start().unwrap();
    wait(&m, Phase::Running);
    m.wait_while_phase(Phase::Running, Duration::from_millis(6));
    assert_eq!(m.snapshot().phase, Phase::Running);
    let start = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(30));
            m.request_stop(StopMode::Immediate).unwrap();
        });
        m.wait_while_phase(Phase::Running, Duration::from_secs(2));
        assert_ne!(m.snapshot().phase, Phase::Running);
        m.wait_while_phase(Phase::Running, Duration::from_secs(2));
    });
    assert!(start.elapsed() < Duration::from_secs(1));
    wait(&m, Phase::Stopped);
}

#[cfg(feature = "local-voice-logs")]
#[test]
fn diagnostic_events_observe_first_complete_frame_and_terminal_cleanup() {
    use e1_microphone::{DiagnosticEvent, SessionResult};

    let (m, events) = setup(false, false, false, None);
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let captured = recorded.clone();
    m.start_with_diagnostics(move |event| {
        let saw_pcm = events.lock().unwrap().contains(&"pcm");
        captured.lock().unwrap().push((event, saw_pcm));
    })
    .unwrap();
    let limit = Instant::now() + Duration::from_secs(2);
    while !recorded
        .lock()
        .unwrap()
        .contains(&(DiagnosticEvent::FirstFrame, true))
    {
        assert!(Instant::now() < limit);
        std::thread::sleep(Duration::from_millis(2));
    }

    m.stop(StopMode::Immediate, Duration::from_secs(1)).unwrap();
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded[0], (DiagnosticEvent::OutputReady, false));
    assert_eq!(recorded[1], (DiagnosticEvent::Running, false));
    assert_eq!(recorded[2], (DiagnosticEvent::FirstFrame, true));
    assert!(recorded.contains(&(DiagnosticEvent::LocalFinished, true)));
    let summaries: Vec<_> = recorded
        .iter()
        .filter_map(|(event, saw_pcm)| match event {
            DiagnosticEvent::Summary(summary) if *saw_pcm => Some(summary),
            _ => None,
        })
        .collect();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].totals.input_frames, 2);
    assert_eq!(summaries[0].totals.stream_errors(), 0);
    assert!(summaries[0].capture_ms.is_some());
    assert!(summaries[0].stop_ms.is_some());
    assert!(recorded.contains(&(DiagnosticEvent::RemoteAcknowledged, true)));
    assert_eq!(
        recorded.last(),
        Some(&(DiagnosticEvent::Finished(SessionResult::Stopped), true))
    );
}

#[cfg(feature = "local-voice-logs")]
#[test]
fn diagnostic_events_classify_stream_loss_without_exposing_error_text() {
    use e1_microphone::{DiagnosticEvent, SessionResult};

    let (m, _) = setup(true, false, false, None);
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let captured = recorded.clone();
    m.start_with_diagnostics(move |event| captured.lock().unwrap().push(event))
        .unwrap();
    wait(&m, Phase::Failed);
    let recorded = recorded.lock().unwrap();
    let summaries: Vec<_> = recorded
        .iter()
        .filter_map(|event| match event {
            DiagnosticEvent::Summary(summary) => Some(summary),
            _ => None,
        })
        .collect();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].totals.stream_errors(), 1);
    assert_eq!(summaries[0].totals.input_interruptions, 1);
    assert_eq!(summaries[0].totals.output_stream_errors, 0);
    assert_eq!(
        recorded.last(),
        Some(&DiagnosticEvent::Finished(SessionResult::StreamInterrupted))
    );
}

#[cfg(feature = "local-voice-logs")]
#[test]
fn timed_out_output_does_not_log_success_or_emit_after_terminal() {
    use e1_microphone::{CaptureSummary, DiagnosticEvent, SessionResult};

    let gate = Arc::new(Pipe::default());
    let (m, events) = setup(false, false, false, Some(gate.clone()));
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let captured = recorded.clone();
    m.start_with_diagnostics(move |event| captured.lock().unwrap().push(event))
        .unwrap();
    assert!(m.expire_output_open());
    gate.close();
    let limit = Instant::now() + Duration::from_secs(2);
    while !events.lock().unwrap().contains(&"sink-stop") {
        assert!(Instant::now() < limit);
        std::thread::sleep(Duration::from_millis(2));
    }

    assert!(matches!(
        recorded.lock().unwrap().as_slice(),
        [
            DiagnosticEvent::Summary(CaptureSummary {
                capture_ms: None,
                stop_ms: None,
                ..
            }),
            DiagnosticEvent::Finished(SessionResult::OutputTimedOut)
        ]
    ));
}

#[cfg(feature = "local-voice-logs")]
#[test]
fn cancelling_a_blocked_output_open_does_not_claim_local_release() {
    use e1_microphone::DiagnosticEvent;
    let gate = Arc::new(Pipe::default());
    let (m, _) = setup(false, false, false, Some(gate.clone()));
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let captured = recorded.clone();
    m.start_with_diagnostics(move |event| captured.lock().unwrap().push(event))
        .unwrap();
    m.request_stop(StopMode::Immediate).unwrap();
    assert!(m.expire_output_open());
    let summary = recorded
        .lock()
        .unwrap()
        .iter()
        .find_map(|event| match event {
            DiagnosticEvent::Summary(summary) => Some(*summary),
            _ => None,
        });
    gate.close();
    assert_eq!(summary.unwrap().stop_ms, None);
}
