use crate::{AudioError, AudioMonitor, PcmInput, PlaybackTiming, Result, pcm_pipeline};
use cpal::{
    SampleFormat, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::time::Duration;
// The first 20 ms block plus one 60 ms Bluetooth packet is enough to
// begin playback. Allow for rounding of the last interpolation sample.
const RADIO_PREROLL: Duration = Duration::from_millis(72);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputDevice {
    /// Opaque CPAL device ID. Pass this exact ID back to `OutputSession::open`.
    pub id: String,
    pub name: String,
    pub format: Option<OutputFormat>,
}

fn backend(error: cpal::Error) -> AudioError {
    AudioError::Backend(error.to_string())
}

fn handle_stream_error(monitor: &AudioMonitor, error: cpal::Error) {
    // CoreAudio issues this notification on the real-time callback thread
    // even if the next callback will play normally. Never log or allocate here.
    if error.kind() == cpal::ErrorKind::Xrun {
        monitor.overload();
    } else {
        monitor.stream_failed();
    }
}

fn timing(info: &cpal::OutputCallbackInfo) -> PlaybackTiming {
    let stamp = info.timestamp();
    PlaybackTiming {
        callback: stamp.callback.duration_since(cpal::StreamInstant::ZERO),
        playback: stamp.playback.duration_since(cpal::StreamInstant::ZERO),
    }
}

fn choose_config(device: &cpal::Device) -> Result<SupportedStreamConfig> {
    // WeType may already be reading this very device. CPAL can change its
    // nominal clock when a different rate is requested. Resample locally to
    // the selected device's current rate instead of interrupting that reader.
    #[cfg(target_os = "macos")]
    let required = Some(
        device
            .default_output_config()
            .map_err(backend)?
            .sample_rate(),
    );
    #[cfg(not(target_os = "macos"))]
    let required = None;
    supported(
        device.supported_output_configs().map_err(backend)?,
        required,
    )
}

fn supported(
    ranges: impl IntoIterator<Item = cpal::SupportedStreamConfigRange>,
    required_rate: Option<u32>,
) -> Result<SupportedStreamConfig> {
    let mut candidates = Vec::new();
    for range in ranges {
        let format_score = match range.sample_format() {
            SampleFormat::F32 => 0,
            SampleFormat::I16 => 1,
            SampleFormat::U16 => 2,
            _ => continue,
        };
        if !(1..=2).contains(&range.channels()) {
            continue;
        }
        for (rate_score, rate) in [
            required_rate.unwrap_or(48_000),
            44_100,
            16_000,
            range.min_sample_rate(),
        ]
        .into_iter()
        .enumerate()
        {
            if !(8_000..=192_000).contains(&rate)
                || required_rate.is_some_and(|wanted| rate != wanted)
            {
                continue;
            }
            if let Some(config) = range.try_with_sample_rate(rate) {
                let channel_score = u8::from(config.channels() != 2);
                candidates.push(((rate_score, channel_score, format_score), config));
            }
        }
    }
    candidates.sort_by_key(|(score, _)| *score);
    candidates
        .into_iter()
        .next()
        .map(|(_, config)| config)
        .ok_or(AudioError::UnsupportedFormat)
}

fn describe_format(config: &SupportedStreamConfig) -> OutputFormat {
    OutputFormat {
        sample_rate: config.sample_rate(),
        channels: config.channels(),
        sample_format: match config.sample_format() {
            SampleFormat::F32 => "f32",
            SampleFormat::I16 => "i16",
            SampleFormat::U16 => "u16",
            _ => "unsupported",
        },
    }
}

/// Query endpoint descriptions only. No default device, format negotiation,
/// capture stream or application process is involved.
#[cfg(windows)]
pub fn matching_capture_endpoint(matches: impl Fn(&str) -> bool) -> Result<bool> {
    let host = cpal::default_host();
    let mut unreadable = None;
    for device in host.input_devices().map_err(backend)? {
        match device.description() {
            Ok(description) if matches(description.name()) => return Ok(true),
            Ok(_) => {}
            Err(error) => unreadable = Some(backend(error)),
        }
    }
    unreadable.map_or(Ok(false), Err)
}

/// Queries output devices only. It never queries a default device or opens a
/// stream. The application must let the user explicitly select a virtual sink.
pub fn enumerate_output_devices() -> Result<Vec<OutputDevice>> {
    let host = cpal::default_host();
    let mut devices = Vec::new();
    for device in host.output_devices().map_err(backend)? {
        let Ok(id) = device.id() else {
            continue;
        };
        devices.push(OutputDevice {
            id: id.to_string(),
            name: device.to_string(),
            format: choose_config(&device).ok().as_ref().map(describe_format),
        });
    }
    Ok(devices)
}

/// Own this on the platform audio/control thread. Dropping or stopping releases
/// the CPAL stream. The producer can be taken once and moved to a network thread.
pub struct OutputSession {
    stream: Option<cpal::Stream>,
    input: Option<PcmInput>,
    monitor: AudioMonitor,
    format: OutputFormat,
}
impl OutputSession {
    /// Opens and starts only the explicitly named endpoint. No fallback to the
    /// system default occurs, even when the chosen device has disappeared.
    pub fn open(device_id: &str, buffer_ms: u32) -> Result<Self> {
        if device_id.is_empty() || !(20..=2_000).contains(&buffer_ms) {
            return Err(AudioError::InvalidConfig);
        }
        let host = cpal::default_host();
        let device = host
            .output_devices()
            .map_err(backend)?
            .find(|device| device.id().is_ok_and(|id| id.to_string() == device_id))
            .ok_or(AudioError::DeviceUnavailable)?;
        let config = choose_config(&device)?;
        let format = describe_format(&config);
        let capacity = (u64::from(format.sample_rate) * u64::from(buffer_ms) / 1000) as usize;
        let (input, mut output, monitor) =
            pcm_pipeline(format.sample_rate, format.channels, capacity)?;
        output.set_preroll(RADIO_PREROLL);
        let on_error = monitor.clone();
        let timeout = Some(Duration::from_secs(3));
        let stream = match config.sample_format() {
            SampleFormat::F32 => device.build_output_stream(
                config.config(),
                move |data: &mut [f32], info| output.render_f32_timed(data, timing(info)),
                move |error| handle_stream_error(&on_error, error),
                timeout,
            ),
            SampleFormat::I16 => device.build_output_stream(
                config.config(),
                move |data: &mut [i16], info| output.render_i16_timed(data, timing(info)),
                move |error| handle_stream_error(&on_error, error),
                timeout,
            ),
            SampleFormat::U16 => device.build_output_stream(
                config.config(),
                move |data: &mut [u16], info| output.render_u16_timed(data, timing(info)),
                move |error| handle_stream_error(&on_error, error),
                timeout,
            ),
            _ => return Err(AudioError::UnsupportedFormat),
        }
        .map_err(backend)?;
        stream.play().map_err(backend)?;
        Ok(Self {
            stream: Some(stream),
            input: Some(input),
            monitor,
            format,
        })
    }
    pub fn take_input(&mut self) -> Option<PcmInput> {
        self.input.take()
    }
    pub fn monitor(&self) -> AudioMonitor {
        self.monitor.clone()
    }
    pub fn format(&self) -> &OutputFormat {
        &self.format
    }
    pub fn stop(&mut self) {
        self.monitor.stop();
        if let Some(stream) = self.stream.take() {
            let _ = stream.pause();
            drop(stream);
        }
        self.input.take();
    }
}
impl Drop for OutputSession {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opening_an_in_use_virtual_device_preserves_its_clock() {
        let blackhole = cpal::SupportedStreamConfigRange::new(
            2,
            8_000,
            384_000,
            cpal::SupportedBufferSize::Unknown,
            SampleFormat::F32,
        );
        for rate in [16_000, 44_100, 48_000, 96_000] {
            let config = supported([blackhole], Some(rate)).unwrap();
            assert_eq!(
                config.sample_rate(),
                rate,
                "must not re-clock an active input"
            );
        }
        assert!(supported([blackhole], Some(384_000)).is_err());
        assert_eq!(supported([blackhole], None).unwrap().sample_rate(), 48_000);
    }

    #[test]
    fn transient_overload_keeps_the_stream_alive_but_a_lost_device_mutes_it() {
        let (mut input, mut output, monitor) = pcm_pipeline(16_000, 1, 1_600).unwrap();
        input
            .push_pcm(&[42_i16.to_le_bytes(); 320].concat())
            .unwrap();
        handle_stream_error(&monitor, cpal::ErrorKind::Xrun.into());
        assert!(
            !monitor.stats().stopped,
            "a recoverable overload terminated the input session"
        );
        assert_eq!(monitor.stats().stream_errors, 0);
        assert_eq!(monitor.stats().overloads, 1);
        let mut data = [0_i16; 160];
        output.render_i16(&mut data);
        assert_eq!(data, [42; 160]);
        handle_stream_error(&monitor, cpal::ErrorKind::StreamInvalidated.into());
        assert!(monitor.stats().stopped);
        assert_eq!(monitor.stats().stream_errors, 1);
        output.render_i16(&mut data);
        assert_eq!(data, [0; 160]);
        assert!(input.push_pcm(&[1, 0]).is_err());
    }
    #[test]
    fn voice_begins_on_the_second_radio_packet_without_waiting_for_a_third() {
        // The E1 sends 20 ms immediately followed by 60 ms batches. Keep
        // a jitter reserve, but do not hold the first syllable for 140 ms.
        let (mut input, mut output, monitor) = pcm_pipeline(48_000, 2, 14_400).unwrap();
        output.set_preroll(RADIO_PREROLL);
        let mut out = [0.0_f32; 960];
        input
            .push_pcm(&[6_000_i16.to_le_bytes(); 320].concat())
            .unwrap();
        output.render_f32(&mut out);
        assert!(out.iter().all(|s| *s == 0.0));
        input
            .push_pcm(&[6_000_i16.to_le_bytes(); 960].concat())
            .unwrap();
        output.render_f32(&mut out);
        assert!(
            out.iter().all(|s| *s > 0.1),
            "still waiting after 80 ms of speech"
        );
        assert_eq!(monitor.stats().underrun_frames, 0);
    }
    #[test]
    fn first_radio_burst_followed_by_a_delayed_packet_keeps_pcm_intact() {
        // 60 ms are available. The next 60 ms reach us 50 ms late.
        let (mut input, mut output, monitor) = pcm_pipeline(16_000, 1, 4800).unwrap();
        output.set_preroll(RADIO_PREROLL);
        let burst = [8000_i16.to_le_bytes(); 960].concat();
        input.push_pcm(&burst).unwrap();
        for _ in 0..11 {
            output.render_i16(&mut [0; 160]);
        }
        assert_eq!(monitor.stats().underrun_frames, 0);
        input.push_pcm(&burst).unwrap();
        let mut frame = [0_i16; 160];
        output.render_i16(&mut frame);
        assert_eq!(frame[0], 8000);
        input.finish().unwrap();
        for _ in 0..11 {
            output.render_i16(&mut frame);
            assert!(frame.iter().all(|sample| *sample == 8000));
        }
        assert!(monitor.is_ring_drained());
        assert_eq!(monitor.stats().underrun_frames, 0);
        assert_eq!(monitor.stats().dropped_frames, 0);
    }
}
