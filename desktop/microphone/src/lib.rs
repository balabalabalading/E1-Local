//! Explicit microphone sessions. No discovery, automatic restart, default audio
//! routing, or system settings are performed by this crate.
use e1_audio::{AudioMonitor, AudioStats, OutputSession, PcmInput};
use e1_desktop_core::{Client, MicControl, MicStream};
use std::fmt;
use std::io::{self, Read};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(feature = "local-voice-logs")]
mod health;
#[cfg(feature = "local-voice-logs")]
use health::HealthTracker;
#[cfg(feature = "local-voice-logs")]
pub use health::{CaptureHealth, CaptureSummary};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    InvalidOptions,
    Network(String),
    Audio(String),
    Worker(String),
    StopPending,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("A microphone session is still active"),
            Self::InvalidOptions => f.write_str("Invalid microphone session options"),
            Self::Network(s) => write!(f, "Microphone connection: {s}"),
            Self::Audio(s) => write!(f, "Audio output: {s}"),
            Self::Worker(s) => write!(f, "Microphone worker: {s}"),
            Self::StopPending => f.write_str("Local stop requested; cleanup is still pending"),
        }
    }
}
impl std::error::Error for Error {}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Running,
    Stopping,
    Stopped,
    Failed,
}
impl Phase {
    fn terminal(self) -> bool {
        matches!(self, Self::Stopped | Self::Failed)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopMode {
    Immediate,
    Drain(Duration),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteStop {
    NotRequired,
    Pending,
    Acknowledged,
    Failed(String),
}
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub phase: Phase,
    pub error: Option<String>,
    pub remote_stop: RemoteStop,
    /// All local samples have been handed off (or cancelled). Remote stop
    /// confirmation may still be pending and must still block another start.
    pub local_finished: bool,
    pub audio: Option<AudioStats>,
}
#[derive(Clone, Debug)]
pub struct Options {
    pub shutdown_timeout: Duration,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            shutdown_timeout: Duration::from_secs(2),
        }
    }
}

/// The controller can interrupt a blocked read without holding the reader lock.
pub trait CaptureControl: Send + Sync {
    fn close(&self);
}
pub trait Capture: Read + Send {
    /// Only return decoded or authenticated in-memory audio. Never wait on IO.
    fn read_buffered(&mut self, _out: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
    fn control(&self) -> Arc<dyn CaptureControl>;
}
#[derive(Debug)]
pub struct OpenError {
    pub error: Error,
    pub may_have_started: bool,
}
pub trait Network: Send + Sync {
    fn open(&self) -> Result<Box<dyn Capture>, OpenError>;
    /// One explicit, bounded operation. No retry/replay is performed here.
    fn stop(&self) -> Result<(), Error>;
}
pub trait SinkControl: Send + Sync {
    fn mute(&self);
    fn stats(&self) -> Option<AudioStats> {
        None
    }
}
/// Created and destroyed entirely on the session's output thread. The sink need
/// not be Send (platform audio handles can require a control thread).
pub trait Sink {
    fn control(&self) -> Arc<dyn SinkControl>;
    fn push(&mut self, bytes: &[u8]) -> Result<(), Error>;
    fn finish(&mut self, timeout: Duration) -> Result<(), Error>;
    fn stop(&mut self);
}
pub trait SinkFactory: Send + Sync {
    fn open(&self) -> Result<Box<dyn Sink>, Error>;
}

#[cfg(feature = "local-voice-logs")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionResult {
    Stopped,
    Cancelled,
    OutputFailed,
    OutputTimedOut,
    ConnectionFailed,
    StreamInterrupted,
    RemoteStopFailed,
    WorkerFailed,
}

#[cfg(feature = "local-voice-logs")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticEvent {
    OutputReady,
    Running,
    FirstFrame,
    Health(CaptureHealth),
    Summary(CaptureSummary),
    StopRequested(StopMode),
    LocalFinished,
    RemotePending,
    RemoteAcknowledged,
    RemoteFailed,
    Finished(SessionResult),
}

#[cfg(feature = "local-voice-logs")]
type Observer = Box<dyn Fn(DiagnosticEvent) + Send + Sync>;

struct State {
    phase: Phase,
    error: Option<String>,
    mode: StopMode,
    capture: Option<Arc<dyn CaptureControl>>,
    sink: Option<Arc<dyn SinkControl>>,
    worker_done: bool,
    remote: RemoteStop,
    #[cfg(feature = "local-voice-logs")]
    diagnostic_running: bool,
    #[cfg(feature = "local-voice-logs")]
    health: Option<HealthTracker>,
    #[cfg(feature = "local-voice-logs")]
    diagnostic_failure: Option<SessionResult>,
}
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    cancel: AtomicBool,
    may_have_capture: AtomicBool,
    #[cfg(feature = "local-voice-logs")]
    diagnostics: Option<Observer>,
}
impl Shared {
    #[cfg(test)]
    fn new() -> Self {
        Self::with_observer(
            #[cfg(feature = "local-voice-logs")]
            None,
        )
    }
    fn with_observer(#[cfg(feature = "local-voice-logs")] diagnostics: Option<Observer>) -> Self {
        Self {
            state: Mutex::new(State {
                phase: Phase::Starting,
                error: None,
                mode: StopMode::Immediate,
                capture: None,
                sink: None,
                worker_done: false,
                remote: RemoteStop::NotRequired,
                #[cfg(feature = "local-voice-logs")]
                diagnostic_running: false,
                #[cfg(feature = "local-voice-logs")]
                health: diagnostics
                    .as_ref()
                    .map(|_| HealthTracker::new(Instant::now())),
                #[cfg(feature = "local-voice-logs")]
                diagnostic_failure: None,
            }),
            changed: Condvar::new(),
            cancel: AtomicBool::new(false),
            may_have_capture: AtomicBool::new(false),
            #[cfg(feature = "local-voice-logs")]
            diagnostics,
        }
    }
    #[cfg(feature = "local-voice-logs")]
    fn emit(&self, event: DiagnosticEvent) {
        if let Some(observe) = &self.diagnostics {
            observe(event);
        }
    }
    #[cfg(feature = "local-voice-logs")]
    fn watch_health(&self, interval: Duration) {
        let mut deadline = Instant::now() + interval;
        let mut state = self.state.lock().unwrap();
        while state.health.as_ref().is_some_and(HealthTracker::observing) {
            let now = Instant::now();
            if now >= deadline {
                let stats = state.sink.as_ref().and_then(|sink| sink.stats());
                let health = state.health.as_mut().unwrap().sample(now, stats);
                self.emit(DiagnosticEvent::Health(health));
                deadline = now + interval;
            } else {
                (state, _) = self.changed.wait_timeout(state, deadline - now).unwrap();
            }
        }
    }
    #[cfg(feature = "local-voice-logs")]
    fn frame_accepted(&self, bytes: usize) {
        if self.diagnostics.is_some() {
            if let Some(health) = &mut self.state.lock().unwrap().health {
                health.accepted(Instant::now(), (bytes / 2) as u64);
            }
        }
    }
    #[cfg(feature = "local-voice-logs")]
    fn end_capture_observation(&self) {
        if self.diagnostics.is_some() {
            if let Some(health) = &mut self.state.lock().unwrap().health {
                health.end_capture(Instant::now());
                self.changed.notify_all();
            }
        }
    }
    fn snapshot(&self) -> Snapshot {
        let s = self.state.lock().unwrap();
        let mut result = Snapshot {
            phase: s.phase,
            error: s.error.clone(),
            remote_stop: s.remote.clone(),
            local_finished: s.worker_done,
            audio: None,
        };
        let sink = s.sink.clone();
        drop(s);
        result.audio = sink.and_then(|sink| sink.stats());
        result
    }
    fn finalize(&self, s: &mut State) {
        if s.worker_done {
            #[cfg(feature = "local-voice-logs")]
            if let Some(health) = s.health.take() {
                let stats = s.sink.as_ref().and_then(|sink| sink.stats());
                let mut summary = health.finish(Instant::now(), stats);
                if s.diagnostic_failure == Some(SessionResult::StreamInterrupted) {
                    summary.totals.input_interruptions = 1;
                }
                // Opening can expire while the driver still owns the output.
                // Only a completed sink has an observed local release.
                if s.sink.is_none() {
                    summary.stop_ms = None;
                }
                self.emit(DiagnosticEvent::Summary(summary));
            }
            #[cfg(feature = "local-voice-logs")]
            let terminal_before = s.phase.terminal();
            s.phase = if matches!(s.remote, RemoteStop::Pending) {
                Phase::Stopping
            } else if s.error.is_some() || matches!(s.remote, RemoteStop::Failed(_)) {
                Phase::Failed
            } else {
                Phase::Stopped
            };
            #[cfg(feature = "local-voice-logs")]
            if !terminal_before && s.phase.terminal() {
                let result = if let Some(reason) = s.diagnostic_failure {
                    reason
                } else if matches!(s.remote, RemoteStop::Failed(_)) {
                    SessionResult::RemoteStopFailed
                } else if s.diagnostic_running {
                    SessionResult::Stopped
                } else {
                    SessionResult::Cancelled
                };
                self.emit(DiagnosticEvent::Finished(result));
            }
        }
        self.changed.notify_all();
    }
    fn immediate_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
            && self.state.lock().unwrap().mode == StopMode::Immediate
    }
    fn done(&self, error: Option<Error>) {
        let mut s = self.state.lock().unwrap();
        #[cfg(feature = "local-voice-logs")]
        if !s.worker_done {
            s.diagnostic_failure = error.as_ref().map(|error| match error {
                Error::Audio(_) => SessionResult::OutputFailed,
                Error::Network(_) if s.capture.is_some() => SessionResult::StreamInterrupted,
                Error::Network(_) => SessionResult::ConnectionFailed,
                _ => SessionResult::WorkerFailed,
            });
            if s.sink.is_some() {
                self.emit(DiagnosticEvent::LocalFinished);
            }
        }
        s.worker_done = true;
        s.capture = None;
        if let Some(error) = error {
            s.error = Some(error.to_string());
        }
        self.finalize(&mut s);
    }
    fn interrupt(&self, mode: StopMode) {
        self.cancel.store(true, Ordering::Release);
        let mut s = self.state.lock().unwrap();
        if s.phase.terminal() {
            return;
        }
        #[cfg(feature = "local-voice-logs")]
        if let Some(health) = &mut s.health {
            health.request_stop(Instant::now());
        }
        if s.phase != Phase::Stopping || mode == StopMode::Immediate {
            #[cfg(feature = "local-voice-logs")]
            if s.phase != Phase::Stopping || s.mode != mode {
                self.emit(DiagnosticEvent::StopRequested(mode));
            }
            s.mode = mode;
        }
        s.phase = Phase::Stopping;
        let capture = s.capture.clone();
        let sink = s.sink.clone();
        let mute = s.mode == StopMode::Immediate;
        self.changed.notify_all();
        drop(s);
        if let Some(c) = capture {
            c.close();
        }
        if mute {
            if let Some(sink) = sink {
                sink.mute();
            }
        }
    }
}
fn stop_remote(shared: &Arc<Shared>, network: &Arc<dyn Network>) {
    if !shared.may_have_capture.load(Ordering::Acquire) {
        return;
    }
    {
        let mut s = shared.state.lock().unwrap();
        if !matches!(s.remote, RemoteStop::NotRequired) {
            return;
        }
        // Claim the single STOP and publish Pending together. The capture
        // worker can mark itself finished as soon as it returns from here.
        s.remote = RemoteStop::Pending;
        #[cfg(feature = "local-voice-logs")]
        shared.emit(DiagnosticEvent::RemotePending);
        s.phase = Phase::Stopping;
        shared.changed.notify_all();
    }
    let shared = shared.clone();
    let network = network.clone();
    let on_failure = shared.clone();
    if let Err(error) = thread::Builder::new()
        .name("e1-mic-stop".into())
        .spawn(move || {
            let result = network.stop();
            let mut s = shared.state.lock().unwrap();
            #[cfg(feature = "local-voice-logs")]
            shared.emit(if result.is_ok() {
                DiagnosticEvent::RemoteAcknowledged
            } else {
                DiagnosticEvent::RemoteFailed
            });
            s.remote = match result {
                Ok(()) => RemoteStop::Acknowledged,
                Err(error) => RemoteStop::Failed(error.to_string()),
            };
            shared.finalize(&mut s);
        })
    {
        let mut s = on_failure.state.lock().unwrap();
        s.remote = RemoteStop::Failed(error.to_string());
        #[cfg(feature = "local-voice-logs")]
        on_failure.emit(DiagnosticEvent::RemoteFailed);
        on_failure.finalize(&mut s);
    }
}

/// Own one controller per application. `start` never waits for network/audio IO;
/// `stop` has an explicit total wait limit and reports pending cleanup honestly.
pub struct Microphone {
    network: Arc<dyn Network>,
    sinks: Arc<dyn SinkFactory>,
    options: Options,
    current: Mutex<Option<Arc<Shared>>>,
}
impl Microphone {
    pub fn with_adapters(
        network: Arc<dyn Network>,
        sinks: Arc<dyn SinkFactory>,
        options: Options,
    ) -> Result<Self, Error> {
        if options.shutdown_timeout.is_zero() || options.shutdown_timeout > Duration::from_secs(10)
        {
            return Err(Error::InvalidOptions);
        }
        Ok(Self {
            network,
            sinks,
            options,
            current: Mutex::new(None),
        })
    }
    pub fn native(
        client: Client,
        device_id: String,
        buffer_ms: u32,
        options: Options,
    ) -> Result<Self, Error> {
        if device_id.is_empty() || !(20..=2000).contains(&buffer_ms) {
            return Err(Error::InvalidOptions);
        }
        Self::with_adapters(
            Arc::new(NativeNetwork(client)),
            Arc::new(NativeSinkFactory {
                device_id,
                buffer_ms,
            }),
            options,
        )
    }
    pub fn start(&self) -> Result<(), Error> {
        self.start_session(
            #[cfg(feature = "local-voice-logs")]
            None,
        )
    }
    /// The observer must return promptly and must not call the controller.
    #[cfg(feature = "local-voice-logs")]
    pub fn start_with_diagnostics(
        &self,
        observe: impl Fn(DiagnosticEvent) + Send + Sync + 'static,
    ) -> Result<(), Error> {
        self.start_session(Some(Box::new(observe)))
    }
    fn start_session(
        &self,
        #[cfg(feature = "local-voice-logs")] diagnostics: Option<Observer>,
    ) -> Result<(), Error> {
        let mut current = self.current.lock().unwrap();
        if current
            .as_ref()
            .is_some_and(|r| !r.snapshot().phase.terminal())
        {
            return Err(Error::Busy);
        }
        let shared = Arc::new(Shared::with_observer(
            #[cfg(feature = "local-voice-logs")]
            diagnostics,
        ));
        let worker_shared = shared.clone();
        let network = self.network.clone();
        let sinks = self.sinks.clone();
        thread::Builder::new()
            .name("e1-mic-capture".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(&worker_shared, &network, &sinks)
                }));
                if result.is_err() {
                    worker_shared.interrupt(StopMode::Immediate);
                    stop_remote(&worker_shared, &network);
                    worker_shared.done(Some(Error::Worker("capture worker panicked".into())));
                }
            })
            .map_err(|e| Error::Worker(e.to_string()))?;
        #[cfg(feature = "local-voice-logs")]
        if shared.diagnostics.is_some() {
            let monitor = shared.clone();
            let _ = thread::Builder::new()
                .name("e1-mic-health".into())
                .spawn(move || monitor.watch_health(Duration::from_secs(10)));
        }
        *current = Some(shared);
        Ok(())
    }
    pub fn snapshot(&self) -> Snapshot {
        self.current
            .lock()
            .unwrap()
            .as_ref()
            .map(|r| r.snapshot())
            .unwrap_or(Snapshot {
                phase: Phase::Stopped,
                error: None,
                remote_stop: RemoteStop::NotRequired,
                local_finished: true,
                audio: None,
            })
    }
    /// Wait on the same transition signal as stop(). Rechecking under the
    /// lock also covers a change between taking a status snapshot and waiting.
    pub fn wait_while_phase(&self, phase: Phase, timeout: Duration) {
        if phase.terminal() {
            return;
        }
        let Some(shared) = self.current.lock().unwrap().clone() else {
            return;
        };
        let state = shared.state.lock().unwrap();
        drop(
            shared
                .changed
                .wait_timeout_while(state, timeout, |s| s.phase == phase)
                .unwrap(),
        );
    }
    /// The platform can block in its device driver. Retire just the local
    /// pre-capture phase. The same lock protects publishing the sink, so a late
    /// open will see cancellation before it can send MIC to the recorder.
    pub fn expire_output_open(&self) -> bool {
        let Some(shared) = self.current.lock().unwrap().clone() else {
            return false;
        };
        let mut state = shared.state.lock().unwrap();
        if state.phase.terminal() || state.sink.is_some() || state.worker_done {
            return false;
        }
        if !shared.cancel.swap(true, Ordering::AcqRel) {
            state.error = Some("Audio output: initialization timed out".into());
            #[cfg(feature = "local-voice-logs")]
            {
                state.diagnostic_failure = Some(SessionResult::OutputTimedOut);
            }
        }
        state.worker_done = true;
        shared.finalize(&mut state);
        true
    }
    pub fn request_stop(&self, mode: StopMode) -> Result<(), Error> {
        if let StopMode::Drain(wait) = mode {
            if wait.is_zero() || wait > Duration::from_secs(2) {
                return Err(Error::InvalidOptions);
            }
        }
        let shared = self.current.lock().unwrap().clone();
        if let Some(shared) = shared {
            shared.interrupt(mode);
            stop_remote(&shared, &self.network);
        }
        Ok(())
    }
    pub fn stop(&self, mode: StopMode, timeout: Duration) -> Result<Snapshot, Error> {
        self.request_stop(mode)?;
        let shared = self.current.lock().unwrap().clone();
        let Some(shared) = shared else {
            return Ok(self.snapshot());
        };
        let end = Instant::now()
            .checked_add(timeout)
            .ok_or(Error::InvalidOptions)?;
        let mut state = shared.state.lock().unwrap();
        while !state.phase.terminal() {
            let now = Instant::now();
            if now >= end {
                return Err(Error::StopPending);
            }
            let (s, result) = shared.changed.wait_timeout(state, end - now).unwrap();
            state = s;
            if result.timed_out() && !state.phase.terminal() {
                return Err(Error::StopPending);
            }
        }
        drop(state);
        Ok(shared.snapshot())
    }
}
impl Drop for Microphone {
    fn drop(&mut self) {
        let _ = self.stop(StopMode::Immediate, self.options.shutdown_timeout);
    }
}

fn run(shared: &Arc<Shared>, network: &Arc<dyn Network>, sinks: &Arc<dyn SinkFactory>) {
    let mut sink = match sinks.open() {
        Ok(s) => s,
        Err(e) => {
            shared.done(if shared.cancel.load(Ordering::Acquire) {
                None
            } else {
                Some(e)
            });
            return;
        }
    };
    {
        let mut state = shared.state.lock().unwrap();
        state.sink = Some(sink.control());
        #[cfg(feature = "local-voice-logs")]
        if !state.phase.terminal() {
            shared.emit(DiagnosticEvent::OutputReady);
        }
    }
    if shared.cancel.load(Ordering::Acquire) {
        sink.stop();
        shared.done(None);
        return;
    }
    let mut capture = match network.open() {
        Ok(c) => {
            shared.may_have_capture.store(true, Ordering::Release);
            c
        }
        Err(e) => {
            shared
                .may_have_capture
                .store(e.may_have_started, Ordering::Release);
            stop_remote(shared, network);
            sink.stop();
            shared.done(if shared.cancel.load(Ordering::Acquire) {
                None
            } else {
                Some(e.error)
            });
            return;
        }
    };
    {
        let mut s = shared.state.lock().unwrap();
        s.capture = Some(capture.control());
    }
    let was_running = {
        let mut s = shared.state.lock().unwrap();
        if !shared.cancel.load(Ordering::Acquire) {
            s.phase = Phase::Running;
            #[cfg(feature = "local-voice-logs")]
            {
                s.diagnostic_running = true;
                shared.emit(DiagnosticEvent::Running);
            }
            shared.changed.notify_all();
            true
        } else {
            false
        }
    };
    // At most 10 ms of input per push, below the minimum 20 ms output buffer.
    // Retain an odd TCP byte here so a stop never hands an incomplete sample to
    // finish(); an unpaired half-sample cannot be played and is discarded.
    let mut buffer = [0_u8; 321];
    let mut pending = None;
    let mut failure = None;
    // A radio packet can contain 60 ms of speech. After shutdown keep at
    // most that much already-authenticated PCM, without another socket read.
    let mut tail_left = 60 * 16 * 2;
    #[cfg(feature = "local-voice-logs")]
    let mut first_frame = true;
    loop {
        let draining = shared.cancel.load(Ordering::Acquire);
        if draining && (!was_running || shared.immediate_cancelled() || tail_left == 0) {
            break;
        }
        let prefix = if let Some(low) = pending.take() {
            buffer[0] = low;
            1
        } else {
            0
        };
        let result = if draining {
            capture.read_buffered(&mut buffer[prefix..prefix + tail_left.min(320)])
        } else {
            capture.read(&mut buffer[prefix..prefix + 320])
        };
        match result {
            Ok(0) => {
                if !shared.cancel.load(Ordering::Acquire) {
                    failure = Some(Error::Network("microphone data ended unexpectedly".into()));
                }
                break;
            }
            Ok(n) => {
                // A blocked read may complete with already received bytes even
                // after local shutdown. Immediate stop discards that in-flight
                // block; ordinary Drain still forwards complete received PCM.
                if shared.immediate_cancelled() {
                    break;
                }
                if draining {
                    tail_left -= n;
                }
                let total = prefix + n;
                let complete = total & !1;
                if complete != total {
                    pending = Some(buffer[total - 1]);
                }
                if complete > 0 {
                    if let Err(e) = sink.push(&buffer[..complete]) {
                        // Immediate cancellation can mute the sink after the
                        // pre-push check. A stopped producer is expected then.
                        if !shared.immediate_cancelled() {
                            failure = Some(e);
                        }
                        break;
                    }
                    #[cfg(feature = "local-voice-logs")]
                    shared.frame_accepted(complete);
                    #[cfg(feature = "local-voice-logs")]
                    if first_frame {
                        first_frame = false;
                        shared.emit(DiagnosticEvent::FirstFrame);
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                if prefix == 1 {
                    pending = Some(buffer[0]);
                }
                continue;
            }
            Err(e) => {
                if !shared.cancel.load(Ordering::Acquire) {
                    failure = Some(Error::Network(e.to_string()));
                }
                break;
            }
        }
    }
    #[cfg(feature = "local-voice-logs")]
    shared.end_capture_observation();
    capture.control().close();
    drop(capture);
    stop_remote(shared, network);
    let mode = shared.state.lock().unwrap().mode;
    if shared.cancel.load(Ordering::Acquire) && was_running && failure.is_none() {
        if let StopMode::Drain(wait) = mode {
            if let Err(e) = sink.finish(wait) {
                // A later emergency stop deliberately cancels playback wait.
                if shared.state.lock().unwrap().mode != StopMode::Immediate {
                    failure = Some(e);
                }
            }
        }
    } else {
        sink.control().mute();
    }
    sink.stop();
    drop(sink);
    shared.done(failure);
}

struct NativeNetwork(Client);
impl Network for NativeNetwork {
    fn open(&self) -> Result<Box<dyn Capture>, OpenError> {
        let stream = self.0.open_microphone_claimed().map_err(|e| OpenError {
            error: Error::Network(e.error.to_string()),
            may_have_started: e.may_have_started,
        })?;
        let control = match stream.control() {
            Ok(c) => c,
            Err(error) => {
                return Err(OpenError {
                    error: Error::Network(error.to_string()),
                    may_have_started: true,
                });
            }
        };
        Ok(Box::new(NativeCapture { stream, control }))
    }
    fn stop(&self) -> Result<(), Error> {
        self.0
            .stop_microphone()
            .map_err(|e| Error::Network(e.to_string()))
    }
}
struct NativeCapture {
    stream: MicStream,
    control: MicControl,
}
struct NativeCaptureControl(MicControl);
impl CaptureControl for NativeCaptureControl {
    fn close(&self) {
        let _ = self.0.close();
    }
}
impl Read for NativeCapture {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.stream.read(b)
    }
}
impl Capture for NativeCapture {
    fn read_buffered(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.stream.read_buffered(out)
    }
    fn control(&self) -> Arc<dyn CaptureControl> {
        Arc::new(NativeCaptureControl(self.control.clone()))
    }
}
struct NativeSinkFactory {
    device_id: String,
    buffer_ms: u32,
}
impl SinkFactory for NativeSinkFactory {
    fn open(&self) -> Result<Box<dyn Sink>, Error> {
        // Bound the number of stalled platform opens, even after a timeout.
        static OPENING: AtomicBool = AtomicBool::new(false);
        struct Opening;
        impl Drop for Opening {
            fn drop(&mut self) {
                OPENING.store(false, Ordering::Release);
            }
        }
        if OPENING.swap(true, Ordering::AcqRel) {
            return Err(Error::Audio(
                "previous device initialization pending".into(),
            ));
        }
        let _opening = Opening;
        let mut session = OutputSession::open(&self.device_id, self.buffer_ms)
            .map_err(|e| Error::Audio(e.to_string()))?;
        let monitor = session.monitor();
        let input = session
            .take_input()
            .ok_or_else(|| Error::Audio("PCM producer unavailable".into()))?;
        Ok(Box::new(NativeSink {
            session,
            input,
            monitor,
        }))
    }
}
struct NativeSink {
    session: OutputSession,
    input: PcmInput,
    monitor: AudioMonitor,
}
struct NativeSinkControl(AudioMonitor);
impl SinkControl for NativeSinkControl {
    fn mute(&self) {
        self.0.stop();
    }
    fn stats(&self) -> Option<AudioStats> {
        Some(self.0.stats())
    }
}
impl Sink for NativeSink {
    fn control(&self) -> Arc<dyn SinkControl> {
        Arc::new(NativeSinkControl(self.monitor.clone()))
    }
    fn push(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.input
            // TCP can deliver many 10 ms reads back-to-back. Reserve actual
            // callback queue capacity rather than dropping the accumulated burst.
            .push_pcm_wait(bytes, Duration::from_millis(250))
            .map_err(|e| Error::Audio(e.to_string()))
    }
    fn finish(&mut self, timeout: Duration) -> Result<(), Error> {
        let started = Instant::now();
        self.input
            .finish_wait(timeout)
            .map_err(|e| Error::Audio(e.to_string()))?;
        self.monitor
            .wait_for_playback(timeout.saturating_sub(started.elapsed()))
            .map_err(|e| Error::Audio(e.to_string()))
    }
    fn stop(&mut self) {
        self.session.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, mpsc};

    #[cfg(feature = "local-voice-logs")]
    #[test]
    fn observer_reports_with_no_capture_progress_and_stops_after_completion() {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared::with_observer(Some(Box::new(move |event| {
            tx.send(event).unwrap();
        }))));
        let monitor = shared.clone();
        let observer = thread::spawn(move || monitor.watch_health(Duration::from_millis(5)));
        let row = rx.recv_timeout(Duration::from_secs(2));
        shared.done(None);
        observer.join().unwrap();

        assert!(matches!(
            row,
            Ok(DiagnosticEvent::Health(CaptureHealth {
                input_frames: 0,
                max_frame_gap_ms: 0,
                stalls: 0,
                ..
            }))
        ));
        let remaining: Vec<_> = rx.try_iter().collect();
        assert!(matches!(
            remaining.as_slice(),
            [
                ..,
                DiagnosticEvent::Summary(_),
                DiagnosticEvent::Finished(SessionResult::Cancelled)
            ]
        ));
    }

    struct PendingStop {
        called: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl Network for PendingStop {
        fn open(&self) -> Result<Box<dyn Capture>, OpenError> {
            panic!("the test starts with active capture")
        }

        fn stop(&self) -> Result<(), Error> {
            self.called.send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .map_err(|error| Error::Network(error.to_string()))
        }
    }

    #[test]
    fn concurrent_stops_publish_pending_before_either_caller_returns() {
        let shared = Arc::new(Shared::new());
        shared.may_have_capture.store(true, Ordering::Release);
        let (called, remote_started) = mpsc::channel();
        let (acknowledge, release) = mpsc::channel();
        let network: Arc<dyn Network> = Arc::new(PendingStop {
            called,
            release: Mutex::new(release),
        });
        let ready = Barrier::new(3);

        let returned_early = thread::scope(|scope| {
            // Prevent publication while the two callers enter stop_remote.
            let state = shared.state.lock().unwrap();
            let (returned, exits) = mpsc::channel();
            for _ in 0..2 {
                let (shared, network, ready, returned) =
                    (&shared, &network, &ready, returned.clone());
                scope.spawn(move || {
                    ready.wait();
                    stop_remote(shared, network);
                    returned.send(()).unwrap();
                });
            }
            ready.wait();
            let early = exits.recv_timeout(Duration::from_millis(250)).is_ok();
            drop(state);
            // Keep exits alive until the workers have reported their return.
            exits.recv_timeout(Duration::from_secs(1)).unwrap();
            if !early {
                exits.recv_timeout(Duration::from_secs(1)).unwrap();
            }
            early
        });
        remote_started.recv_timeout(Duration::from_secs(1)).unwrap();
        shared.done(None);
        let stopping = shared.snapshot();
        acknowledge.send(()).unwrap();

        assert!(
            !returned_early,
            "stop returned before pending was published"
        );
        assert_eq!(stopping.phase, Phase::Stopping);
        assert_eq!(stopping.remote_stop, RemoteStop::Pending);
        assert!(stopping.local_finished);

        let state = shared.state.lock().unwrap();
        let (state, _) = shared
            .changed
            .wait_timeout_while(state, Duration::from_secs(1), |s| !s.phase.terminal())
            .unwrap();
        assert_eq!(state.phase, Phase::Stopped);
        assert_eq!(state.remote, RemoteStop::Acknowledged);
        assert!(
            remote_started.try_recv().is_err(),
            "remote stop was retried"
        );
    }
}
