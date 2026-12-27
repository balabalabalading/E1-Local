//! Native audio output for explicitly selected virtual devices.
//!
//! The pipeline accepts E1 PCM (16 kHz, mono, signed 16-bit little endian).
//! Creating a pure pipeline never queries or opens an audio device.
mod output;
#[cfg(windows)]
pub use output::matching_capture_endpoint;
pub use output::{OutputDevice, OutputFormat, OutputSession, enumerate_output_devices};

use rtrb::{Consumer, Producer, RingBuffer};
use std::fmt;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum AudioError {
    InvalidConfig,
    IncompleteFrame,
    Stopped,
    Finished,
    InputNotFinished,
    PlaybackTimeout,
    BackpressureTimeout,
    InputChunkTooLarge,
    DeviceUnavailable,
    UnsupportedFormat,
    Backend(String),
}
impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidConfig => "Invalid output rate, channels or buffer size",
            Self::IncompleteFrame => "PCM ended with an incomplete 16-bit frame",
            Self::Stopped => "Audio output has stopped",
            Self::Finished => "PCM input has already finished",
            Self::InputNotFinished => "Finish PCM input before waiting for playback",
            Self::PlaybackTimeout => {
                "Backend playback completion was not observed before the deadline"
            }
            Self::BackpressureTimeout => {
                "Audio output did not make room before the producer deadline"
            }
            Self::InputChunkTooLarge => {
                "PCM chunk requires more space than the bounded output queue"
            }
            Self::DeviceUnavailable => "Selected output device is unavailable; choose it again",
            Self::UnsupportedFormat => {
                "Selected device has no supported mono/stereo F32, I16 or U16 configuration"
            }
            Self::Backend(message) => return write!(f, "Audio backend: {message}"),
        })
    }
}
impl std::error::Error for AudioError {}
pub type Result<T> = std::result::Result<T, AudioError>;

#[derive(Clone, Debug, PartialEq)]
pub struct AudioStats {
    pub input_frames: u64,
    pub queued_frames: usize,
    pub dropped_frames: u64,
    pub underrun_frames: u64,
    pub stream_errors: u64,
    /// Backend overload notifications. Independent of empty software queue frames.
    pub overloads: u64,
    /// Linear amplitude, 0..=1. The UI may convert to dBFS.
    pub peak: f32,
    pub rms: f32,
    pub stopped: bool,
    pub finished: bool,
}

#[derive(Default)]
struct Shared {
    input: AtomicU64,
    queued: AtomicUsize,
    live_target: AtomicUsize,
    dropped: AtomicU64,
    underrun: AtomicU64,
    errors: AtomicU64,
    overloads: AtomicU64,
    peak: AtomicU32,
    rms: AtomicU32,
    stopped: AtomicBool,
    finished: AtomicBool,
    playback_complete: AtomicBool,
}

/// A cheap thread-safe monitoring/cancellation handle. It does not own hardware.
#[derive(Clone)]
pub struct AudioMonitor(Arc<Shared>);
impl AudioMonitor {
    pub fn stats(&self) -> AudioStats {
        let stopped = self.0.stopped.load(Ordering::Acquire);
        AudioStats {
            input_frames: self.0.input.load(Ordering::Relaxed),
            queued_frames: if stopped {
                0
            } else {
                self.0.queued.load(Ordering::Acquire)
            },
            dropped_frames: self.0.dropped.load(Ordering::Relaxed),
            underrun_frames: self.0.underrun.load(Ordering::Relaxed),
            stream_errors: self.0.errors.load(Ordering::Relaxed),
            overloads: self.0.overloads.load(Ordering::Relaxed),
            peak: f32::from_bits(self.0.peak.load(Ordering::Relaxed)),
            rms: f32::from_bits(self.0.rms.load(Ordering::Relaxed)),
            stopped,
            finished: self.0.finished.load(Ordering::Acquire),
        }
    }
    /// Mutes subsequent callbacks and rejects future PCM immediately.
    /// `OutputSession::stop` additionally releases the hardware stream.
    pub fn stop(&self) {
        self.0.stopped.store(true, Ordering::Release);
        self.0.finished.store(true, Ordering::Release);
        self.0.playback_complete.store(false, Ordering::Release);
        self.0.peak.store(0, Ordering::Relaxed);
        self.0.rms.store(0, Ordering::Relaxed);
    }
    /// Input has finished and its software ring is empty (or was cancelled).
    /// This does not mean a queued callback/device buffer has played.
    pub fn is_ring_drained(&self) -> bool {
        self.0.stopped.load(Ordering::Acquire)
            || (self.0.finished.load(Ordering::Acquire)
                && self.0.queued.load(Ordering::Acquire) == 0)
    }
    /// Compatibility alias for `is_ring_drained`; never use it as proof that
    /// pausing/dropping the output stream will retain the final audio.
    pub fn is_drained(&self) -> bool {
        self.is_ring_drained()
    }
    /// The backend callback clock has crossed the predicted playback end of the
    /// final PCM frame. This is a backend timing estimate, not physical playback
    /// measurement. Untimed pure renders cannot establish it.
    pub fn is_playback_complete(&self) -> bool {
        !self.0.stopped.load(Ordering::Acquire) && self.0.playback_complete.load(Ordering::Acquire)
    }
    /// Wait on the control thread after `PcmInput::finish`, with a caller-owned
    /// bound. No fixed padding is assumed. A missing/stalled/invalid backend
    /// clock times out; cancellation is never reported as completed playback.
    pub fn wait_for_playback(&self, timeout: Duration) -> Result<()> {
        if !self.0.finished.load(Ordering::Acquire) {
            return Err(AudioError::InputNotFinished);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(AudioError::InvalidConfig)?;
        loop {
            if self.0.stopped.load(Ordering::Acquire) {
                return Err(AudioError::Stopped);
            }
            if self.is_playback_complete() {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(AudioError::PlaybackTimeout);
            }
            std::thread::park_timeout(remaining.min(Duration::from_millis(2)));
        }
    }
    pub(crate) fn overload(&self) {
        self.0.overloads.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn stream_failed(&self) {
        self.0.errors.fetch_add(1, Ordering::Relaxed);
        self.stop();
    }
}

/// Single producer. Move it to the network reader thread if needed.
pub struct PcmInput {
    ring: Producer<f32>,
    // One 10 ms block at 48 kHz fits. Flush at each caller boundary;
    // batching never waits for another network packet.
    batch: [f32; 512],
    used: usize,
    monitor: AudioMonitor,
    rate: u32,
    pending_byte: Option<u8>,
    previous: f32,
    input_frames: u64,
    next_output_time: u64,
    step: u64,
    seen_underruns: u64,
    reserve_until: u64,
}
impl PcmInput {
    fn ensure_active(&self) -> Result<()> {
        if self.monitor.0.stopped.load(Ordering::Acquire) {
            Err(AudioError::Stopped)
        } else if self.monitor.0.finished.load(Ordering::Acquire) {
            Err(AudioError::Finished)
        } else {
            Ok(())
        }
    }
    fn emit(&mut self, sample: f32) {
        self.batch[self.used] = sample;
        self.used += 1;
        if self.used == self.batch.len() {
            self.publish();
        }
    }

    fn publish(&mut self) {
        let used = std::mem::take(&mut self.used);
        if used == 0 {
            return;
        }
        let count = used.min(self.ring.slots());
        if count != 0 {
            // The single consumer can only add space. Publish the count before
            // the chunk so it can never subtract frames we have not counted.
            if let Ok(chunk) = self.ring.write_chunk_uninit(count) {
                self.monitor.0.queued.fetch_add(count, Ordering::AcqRel);
                chunk.fill_from_iter(self.batch[..count].iter().copied());
            } else {
                self.monitor
                    .0
                    .dropped
                    .fetch_add(used as u64, Ordering::Relaxed);
                return;
            }
        }
        if count < used {
            self.monitor
                .0
                .dropped
                .fetch_add((used - count) as u64, Ordering::Relaxed);
        }
    }
    fn sample(&mut self, sample: f32) {
        let current = self.input_frames;
        if current == 0 {
            self.emit(sample);
            self.next_output_time = 16_000;
        } else {
            let right = current * u64::from(self.rate);
            let left = (current - 1) * u64::from(self.rate);
            while self.next_output_time <= right {
                let fraction = (self.next_output_time - left) as f32 / self.rate as f32;
                self.emit(self.previous + (sample - self.previous) * fraction);
                self.next_output_time += self.step;
            }
        }
        self.previous = sample;
        self.input_frames += 1;
    }
    fn wait_for_slots(&self, required: usize, timeout: Duration) -> Result<()> {
        if required > self.ring.buffer().capacity() {
            return Err(AudioError::InputChunkTooLarge);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(AudioError::InvalidConfig)?;
        loop {
            self.ensure_active()?;
            if self.ring.slots() >= required {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(AudioError::BackpressureTimeout);
            }
            // Only the producer waits. The callback remains lock/allocation free.
            std::thread::park_timeout(remaining.min(Duration::from_millis(2)));
        }
    }
    fn required_output_frames(&self, bytes: usize) -> Result<usize> {
        let complete = bytes
            .checked_add(usize::from(self.pending_byte.is_some()))
            .ok_or(AudioError::InvalidConfig)?
            / 2;
        if complete == 0 {
            return Ok(0);
        }
        let right = (u128::from(self.input_frames) + complete as u128 - 1) * u128::from(self.rate);
        let required = if self.input_frames == 0 {
            1 + right / 16_000
        } else if right >= u128::from(self.next_output_time) {
            (right - u128::from(self.next_output_time)) / 16_000 + 1
        } else {
            0
        };
        usize::try_from(required).map_err(|_| AudioError::InputChunkTooLarge)
    }
    /// Producer-thread backpressure for one bounded PCM chunk. Before mutating
    /// PCM/resampler state, wait for room for all output frames from this chunk.
    /// A timeout therefore consumes no bytes and does not silently drop samples.
    /// `AudioMonitor::stop` interrupts the wait. Large chunks must be split by the
    /// caller; this method never grows the queue or blocks the audio callback.
    pub fn push_pcm_wait(&mut self, bytes: &[u8], timeout: Duration) -> Result<()> {
        self.ensure_active()?;
        let required = self.required_output_frames(bytes.len())?;
        self.wait_for_slots(required, timeout)?;
        self.push_pcm(bytes)
    }
    /// Accept arbitrary byte chunks, retaining an odd last byte for the next call.
    /// This function never blocks waiting for a callback; overflow drops new
    /// output frames and increments `dropped_frames`.
    pub fn push_pcm(&mut self, bytes: &[u8]) -> Result<()> {
        self.ensure_active()?;
        // After a delayed radio burst, fixed-rate playback would stay behind
        // indefinitely. Slew the existing interpolator only while the live
        // queue is high. At most 3% faster; no input packet is discarded.
        // 16 kHz remains the conservative upper bound for slot reservation.
        let target = self.monitor.0.live_target.load(Ordering::Relaxed);
        if target > 0 {
            let rate = self.rate as usize;
            let depth = self.monitor.0.queued.load(Ordering::Relaxed);
            // A late burst restores the missing audio after we played silence.
            // Keep up to 80 ms of that headroom for the next 45 s, rather
            // than immediately speeding back into the same shortfall. Never
            // delay the initial packet or pause playback to fill a reserve.
            let underruns = self.monitor.0.underrun.load(Ordering::Relaxed);
            if underruns > self.seen_underruns {
                self.seen_underruns = underruns;
                self.reserve_until = self.input_frames + 45 * 16_000;
            }
            let reserve = if self.input_frames < self.reserve_until {
                rate * 80 / 1000
            } else {
                0
            };
            let excess = depth.saturating_sub(target + rate / 50 + reserve);
            self.step = 16_000 + (excess as u64 * 16_000 / (u64::from(self.rate) * 3)).min(480);
        }
        let mut position = 0;
        let mut count = 0_u64;
        let mut sum = 0_f64;
        let mut peak = 0_f32;
        let mut consume = |this: &mut Self, low, high| {
            let sample = f32::from(i16::from_le_bytes([low, high])) / 32768.0;
            this.sample(sample);
            count += 1;
            sum += f64::from(sample).powi(2);
            peak = peak.max(sample.abs());
        };
        if let Some(low) = self.pending_byte.take() {
            if let Some(high) = bytes.first() {
                consume(self, low, *high);
                position = 1;
            } else {
                self.pending_byte = Some(low);
            }
        }
        while position + 1 < bytes.len() {
            consume(self, bytes[position], bytes[position + 1]);
            position += 2;
        }
        if position < bytes.len() {
            self.pending_byte = Some(bytes[position]);
        }
        self.publish();
        if count > 0 {
            self.monitor.0.input.fetch_add(count, Ordering::Relaxed);
            self.monitor.0.peak.store(peak.to_bits(), Ordering::Relaxed);
            self.monitor.0.rms.store(
                ((sum / count as f64).sqrt() as f32).to_bits(),
                Ordering::Relaxed,
            );
        }
        Ok(())
    }
    /// Flush the final interpolation tail. Call once on normal input completion,
    /// then use `monitor.wait_for_playback(timeout)` before normal stream stop.
    /// Ring emptiness alone is not evidence of backend playback completion.
    pub fn finish(&mut self) -> Result<()> {
        self.ensure_active()?;
        if self.pending_byte.is_some() {
            return Err(AudioError::IncompleteFrame);
        }
        let end = self.input_frames * u64::from(self.rate);
        while self.next_output_time < end && self.input_frames > 0 {
            self.emit(self.previous);
            self.next_output_time += 16_000;
        }
        self.publish();
        self.monitor.0.finished.store(true, Ordering::Release);
        if self.input_frames == 0 {
            self.monitor
                .0
                .playback_complete
                .store(true, Ordering::Release);
        }
        Ok(())
    }
    /// Backpressure-aware graceful finish: reserve room for the interpolation
    /// tail within this deadline, then mark input finished. This is separate
    /// from waiting for backend playback completion.
    pub fn finish_wait(&mut self, timeout: Duration) -> Result<()> {
        self.ensure_active()?;
        if self.pending_byte.is_some() {
            return Err(AudioError::IncompleteFrame);
        }
        let remaining = (u128::from(self.input_frames) * u128::from(self.rate))
            .saturating_sub(u128::from(self.next_output_time));
        let required = usize::try_from(remaining.div_ceil(16_000))
            .map_err(|_| AudioError::InputChunkTooLarge)?;
        self.wait_for_slots(required, timeout)?;
        self.finish()
    }
    pub fn monitor(&self) -> AudioMonitor {
        self.monitor.clone()
    }
}

/// Single consumer owned by the audio callback. Render performs no allocation,
/// locking, IO or logging. Missing frames become format-correct silence.
pub struct PcmOutput {
    ring: Consumer<f32>,
    monitor: AudioMonitor,
    channels: usize,
    rate: u32,
    pending_playback_end: Option<u128>,
    previous_callback: Option<u128>,
    preroll: usize,
    playing: bool,
}

/// Monotonic timestamps from one output stream, expressed on the same clock.
/// CPAL's playback timestamp predicts when the first callback frame is delivered
/// for playback; callback is the time that callback was invoked.
#[derive(Clone, Copy, Debug)]
pub struct PlaybackTiming {
    pub callback: Duration,
    pub playback: Duration,
}

impl PcmOutput {
    /// Absorb initial radio jitter before consuming voice. The producer may
    /// finish early; short utterances bypass this threshold when draining.
    pub fn set_preroll(&mut self, duration: Duration) {
        self.preroll = ((duration.as_secs_f64() * self.rate as f64).round() as usize)
            .min(self.ring.buffer().capacity() / 2);
    }
    fn render<T: Copy>(&mut self, output: &mut [T], convert: impl Fn(f32) -> T) -> Option<usize> {
        output.fill(convert(0.0));
        if self.monitor.0.stopped.load(Ordering::Acquire) {
            return None;
        }
        let finished = self.monitor.0.finished.load(Ordering::Acquire);
        if !self.playing
            && !finished
            && self.monitor.0.queued.load(Ordering::Acquire) < self.preroll
        {
            return None;
        }
        if !self.playing {
            self.monitor
                .0
                .live_target
                .store(self.preroll, Ordering::Relaxed);
            self.playing = true;
        }
        // Claim a contiguous logical chunk, including a possible ring wrap.
        // Only one counter update per callback, with no allocation or locks.
        let frames = output.len().div_ceil(self.channels);
        let count = frames.min(self.ring.slots());
        if count > 0 {
            let chunk = self.ring.read_chunk(count).ok()?;
            let (first, second) = chunk.as_slices();
            for (frame, sample) in output
                .chunks_mut(self.channels)
                .zip(first.iter().chain(second))
            {
                frame.fill(convert(*sample));
            }
            self.monitor
                .0
                .playback_complete
                .store(false, Ordering::Release);
            self.monitor.0.queued.fetch_sub(count, Ordering::AcqRel);
            chunk.commit_all();
        }
        if count < frames && (self.preroll == 0 || !finished) {
            self.monitor
                .0
                .underrun
                .fetch_add((frames - count) as u64, Ordering::Relaxed);
        }
        count.checked_sub(1)
    }
    fn report_playback(&mut self, timing: PlaybackTiming, last_pcm_frame: Option<usize>) {
        let callback = timing.callback.as_nanos();
        let playback = timing.playback.as_nanos();
        let regressed = self
            .previous_callback
            .is_some_and(|previous| callback < previous);
        self.previous_callback = Some(callback);
        if playback < callback || regressed {
            self.pending_playback_end = None;
            self.monitor
                .0
                .playback_complete
                .store(false, Ordering::Release);
            return;
        }
        if let Some(index) = last_pcm_frame {
            // Include the duration of the last frame, not merely its start.
            let frame_end = ((index as u128 + 1) * 1_000_000_000).div_ceil(u128::from(self.rate));
            self.pending_playback_end = playback.checked_add(frame_end);
        }
        if self.monitor.0.finished.load(Ordering::Acquire)
            && self.monitor.0.queued.load(Ordering::Acquire) == 0
            && self.pending_playback_end.is_some_and(|end| callback >= end)
            && !self.monitor.0.stopped.load(Ordering::Acquire)
        {
            self.monitor
                .0
                .playback_complete
                .store(true, Ordering::Release);
        }
    }
    pub fn render_f32(&mut self, output: &mut [f32]) {
        if self.render(output, |sample| sample).is_some() {
            self.pending_playback_end = None;
        }
    }
    pub fn render_i16(&mut self, output: &mut [i16]) {
        if self
            .render(output, |sample| {
                (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16
            })
            .is_some()
        {
            self.pending_playback_end = None;
        }
    }
    pub fn render_u16(&mut self, output: &mut [u16]) {
        if self
            .render(output, |sample| {
                ((sample * 32768.0).round() + 32768.0).clamp(0.0, 65535.0) as u16
            })
            .is_some()
        {
            self.pending_playback_end = None;
        }
    }
    pub fn render_f32_timed(&mut self, output: &mut [f32], timing: PlaybackTiming) {
        let last = self.render(output, |sample| sample);
        self.report_playback(timing, last);
    }
    pub fn render_i16_timed(&mut self, output: &mut [i16], timing: PlaybackTiming) {
        let last = self.render(output, |sample| {
            (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16
        });
        self.report_playback(timing, last);
    }
    pub fn render_u16_timed(&mut self, output: &mut [u16], timing: PlaybackTiming) {
        let last = self.render(output, |sample| {
            ((sample * 32768.0).round() + 32768.0).clamp(0.0, 65535.0) as u16
        });
        self.report_playback(timing, last);
    }
}

pub fn pcm_pipeline(
    rate: u32,
    channels: u16,
    capacity_frames: usize,
) -> Result<(PcmInput, PcmOutput, AudioMonitor)> {
    if !(8_000..=192_000).contains(&rate)
        || !(1..=2).contains(&channels)
        || !(1..=1_000_000).contains(&capacity_frames)
    {
        return Err(AudioError::InvalidConfig);
    }
    let (producer, consumer) = RingBuffer::new(capacity_frames);
    let monitor = AudioMonitor(Arc::new(Shared::default()));
    Ok((
        PcmInput {
            ring: producer,
            batch: [0.0; 512],
            used: 0,
            monitor: monitor.clone(),
            rate,
            pending_byte: None,
            previous: 0.0,
            input_frames: 0,
            next_output_time: 0,
            step: 16_000,
            seen_underruns: 0,
            reserve_until: 0,
        },
        PcmOutput {
            ring: consumer,
            monitor: monitor.clone(),
            channels: usize::from(channels),
            rate,
            pending_playback_end: None,
            previous_callback: None,
            preroll: 0,
            playing: false,
        },
        monitor,
    ))
}
