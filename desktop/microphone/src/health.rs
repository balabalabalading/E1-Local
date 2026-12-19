use e1_audio::AudioStats;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureHealth {
    pub window_ms: u64,
    pub input_frames: u64,
    pub dropped_frames: u64,
    pub output_stream_errors: u64,
    pub input_interruptions: u64,
    pub max_frame_gap_ms: u64,
    pub stalls: u64,
}

impl CaptureHealth {
    pub fn stream_errors(&self) -> u64 {
        self.output_stream_errors
            .saturating_add(self.input_interruptions)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureSummary {
    pub totals: CaptureHealth,
    pub capture_ms: Option<u64>,
    pub stop_ms: Option<u64>,
}

const STALL: Duration = Duration::from_secs(1);

pub(crate) struct HealthTracker {
    started: Instant,
    last_report: Instant,
    first_frame: Option<Instant>,
    last_frame: Option<Instant>,
    capture_end: Option<Instant>,
    stop_requested: Option<Instant>,
    gap_counted: bool,
    totals: CaptureHealth,
    last_totals: CaptureHealth,
    window_gap_ms: u64,
}

fn ms(duration: Duration) -> u64 {
    duration.as_millis().try_into().unwrap_or(u64::MAX)
}

impl HealthTracker {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            started: now,
            last_report: now,
            first_frame: None,
            last_frame: None,
            capture_end: None,
            stop_requested: None,
            gap_counted: false,
            totals: CaptureHealth::default(),
            last_totals: CaptureHealth::default(),
            window_gap_ms: 0,
        }
    }

    fn observe_gap(&mut self, now: Instant) {
        if let Some(last) = self.last_frame {
            let gap = now.saturating_duration_since(last);
            let gap_ms = ms(gap);
            self.window_gap_ms = self.window_gap_ms.max(gap_ms);
            self.totals.max_frame_gap_ms = self.totals.max_frame_gap_ms.max(gap_ms);
            if gap >= STALL && !self.gap_counted {
                self.gap_counted = true;
                self.totals.stalls += 1;
            }
        }
    }

    pub(crate) fn accepted(&mut self, now: Instant, frames: u64) {
        // A drain can forward buffered frames after the stop request.
        // Count them in the session total without extending the live interval.
        self.totals.input_frames += frames;
        if self.capture_end.is_none() {
            self.observe_gap(now);
            self.first_frame.get_or_insert(now);
            self.last_frame = Some(now);
            self.gap_counted = false;
        }
    }

    pub(crate) fn end_capture(&mut self, now: Instant) {
        if self.capture_end.is_none() {
            self.observe_gap(now);
            self.capture_end = Some(now);
        }
    }

    pub(crate) fn request_stop(&mut self, now: Instant) {
        self.stop_requested.get_or_insert(now);
        self.end_capture(now);
    }

    pub(crate) fn observing(&self) -> bool {
        self.capture_end.is_none()
    }

    fn update_counters(&mut self, stats: Option<AudioStats>) {
        if let Some(stats) = stats {
            self.totals.dropped_frames = stats.dropped_frames;
            self.totals.output_stream_errors = stats.stream_errors;
        }
    }

    pub(crate) fn sample(&mut self, now: Instant, stats: Option<AudioStats>) -> CaptureHealth {
        self.observe_gap(now);
        self.update_counters(stats);
        let window = CaptureHealth {
            window_ms: ms(now.duration_since(self.last_report)),
            input_frames: self.totals.input_frames - self.last_totals.input_frames,
            dropped_frames: self
                .totals
                .dropped_frames
                .saturating_sub(self.last_totals.dropped_frames),
            // A read interruption ends capture and is reported in the final summary.
            input_interruptions: 0,
            output_stream_errors: self
                .totals
                .output_stream_errors
                .saturating_sub(self.last_totals.output_stream_errors),
            max_frame_gap_ms: self.window_gap_ms,
            stalls: self.totals.stalls - self.last_totals.stalls,
        };
        self.window_gap_ms = 0;
        self.last_report = now;
        self.last_totals = self.totals;
        window
    }

    pub(crate) fn finish(mut self, now: Instant, stats: Option<AudioStats>) -> CaptureSummary {
        self.end_capture(now);
        self.update_counters(stats);
        self.totals.window_ms = ms(now.duration_since(self.started));
        CaptureSummary {
            totals: self.totals,
            capture_ms: self
                .first_frame
                .map(|first| ms(self.capture_end.unwrap().duration_since(first))),
            stop_ms: self.stop_requested.map(|stop| ms(now.duration_since(stop))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counters(dropped_frames: u64, stream_errors: u64) -> AudioStats {
        AudioStats {
            input_frames: 0,
            queued_frames: 0,
            dropped_frames,
            underrun_frames: 0,
            stream_errors,
            overloads: 0,
            peak: 0.0,
            rms: 0.0,
            stopped: false,
            finished: false,
        }
    }

    #[test]
    fn reports_a_stall_once_across_windows_then_detects_a_new_stall() {
        let start = Instant::now();
        let time = |seconds| start + Duration::from_secs(seconds);
        let mut health = HealthTracker::new(start);

        // Startup delay is observable, but no samples have flowed yet.
        assert_eq!(
            health.sample(time(10), None),
            CaptureHealth {
                window_ms: 10_000,
                ..CaptureHealth::default()
            },
        );

        health.accepted(time(11), 160);
        assert_eq!(
            health.sample(time(20), Some(counters(2, 1))),
            CaptureHealth {
                window_ms: 10_000,
                input_frames: 160,
                dropped_frames: 2,
                output_stream_errors: 1,
                input_interruptions: 0,
                max_frame_gap_ms: 9_000,
                stalls: 1,
            }
        );
        let ongoing = health.sample(time(30), Some(counters(2, 1)));
        assert_eq!(ongoing.input_frames, 0);
        assert_eq!(ongoing.dropped_frames, 0);
        assert_eq!(ongoing.stream_errors(), 0);
        assert_eq!(ongoing.max_frame_gap_ms, 19_000);
        assert_eq!(ongoing.stalls, 0);

        health.accepted(time(31), 320);
        health.request_stop(time(32));
        assert!(!health.observing());
        health.accepted(time(33), 80);
        let summary = health.finish(time(34), Some(counters(5, 2)));
        assert_eq!(
            summary,
            CaptureSummary {
                capture_ms: Some(21_000),
                stop_ms: Some(2_000),
                totals: CaptureHealth {
                    window_ms: 34_000,
                    input_frames: 560,
                    dropped_frames: 5,
                    output_stream_errors: 2,
                    input_interruptions: 0,
                    max_frame_gap_ms: 20_000,
                    stalls: 2,
                },
            }
        );
    }

    #[test]
    fn subsecond_gap_is_measured_without_counting_a_stall() {
        let start = Instant::now();
        let mut health = HealthTracker::new(start);
        health.accepted(start, 160);
        health.accepted(start + Duration::from_millis(999), 160);
        health.end_capture(start + Duration::from_secs(1));
        let summary = health.finish(start + Duration::from_secs(3), None);
        assert_eq!(summary.capture_ms, Some(1_000));
        assert_eq!(summary.stop_ms, None);
        assert_eq!(summary.totals.max_frame_gap_ms, 999);
        assert_eq!(summary.totals.stalls, 0);
    }
}
