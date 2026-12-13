use e1_audio::{AudioError, PlaybackTiming, pcm_pipeline};
use std::time::Duration;

fn bytes(samples: &[i16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

#[test]
fn pcm_split_bytes_and_chunks_keep_first_and_last_samples() {
    let (mut input, mut output, monitor) = pcm_pipeline(16_000, 1, 32).unwrap();
    let pcm = bytes(&[-32768, -1000, 1000, 32767]);
    input.push_pcm(&pcm[..1]).unwrap();
    input.push_pcm(&pcm[1..5]).unwrap();
    input.push_pcm(&pcm[5..]).unwrap();
    input.finish().unwrap();
    let mut actual = [0_i16; 4];
    output.render_i16(&mut actual);
    assert_eq!(actual, [-32768, -1000, 1000, 32767]);
    assert!(monitor.is_drained());
}

#[test]
fn resampling_interpolates_and_flushes_tail_to_exact_duration() {
    let (mut input, mut output, _) = pcm_pipeline(48_000, 2, 16).unwrap();
    input.push_pcm(&bytes(&[0, 12_000])).unwrap();
    input.finish().unwrap();
    let mut actual = [0_i16; 12];
    output.render_i16(&mut actual);
    assert_eq!(
        actual,
        [
            0, 0, 4000, 4000, 8000, 8000, 12000, 12000, 12000, 12000, 12000, 12000
        ]
    );
}

#[test]
fn fractional_sample_rate_keeps_chunk_independent_duration() {
    let (mut input, mut output, monitor) = pcm_pipeline(44_100, 1, 50_000).unwrap();
    for _ in 0..100 {
        input.push_pcm(&bytes(&[1000; 160])).unwrap();
    }
    input.finish().unwrap();
    let mut actual = vec![0_i16; 44_100];
    output.render_i16(&mut actual);
    assert!(actual.iter().all(|sample| *sample == 1000));
    assert!(monitor.is_drained());
    assert_eq!(monitor.stats().input_frames, 16_000);
    assert_eq!(monitor.stats().underrun_frames, 0);
}

#[test]
fn bounded_queue_drops_new_frames_and_reports_levels() {
    let (mut input, mut output, monitor) = pcm_pipeline(16_000, 1, 2).unwrap();
    input.push_pcm(&bytes(&[16384; 5])).unwrap();
    input.finish().unwrap();
    assert_eq!(monitor.stats().queued_frames, 2);
    assert_eq!(monitor.stats().dropped_frames, 3);
    assert!((monitor.stats().rms - 0.5).abs() < 0.00001);
    let mut actual = [0.0; 4];
    output.render_f32(&mut actual);
    assert_eq!(actual, [0.5, 0.5, 0.0, 0.0]);
    assert_eq!(monitor.stats().underrun_frames, 2);
}

#[test]
fn stop_mutes_buffered_audio_and_rejects_more_input() {
    let (mut input, mut output, monitor) = pcm_pipeline(16_000, 2, 8).unwrap();
    input.push_pcm(&bytes(&[1000; 4])).unwrap();
    monitor.stop();
    let mut actual = [1.0; 8];
    output.render_f32(&mut actual);
    assert_eq!(actual, [0.0; 8]);
    assert_eq!(monitor.stats().queued_frames, 0);
    assert!(matches!(input.push_pcm(&[0, 0]), Err(AudioError::Stopped)));
}

#[test]
fn unsigned_silence_and_truncated_pcm_are_explicit() {
    let (mut input, mut output, _) = pcm_pipeline(16_000, 1, 4).unwrap();
    let mut silence = [0_u16; 2];
    output.render_u16(&mut silence);
    assert_eq!(silence, [32768; 2]);
    input.push_pcm(&[1]).unwrap();
    assert!(matches!(input.finish(), Err(AudioError::IncompleteFrame)));
}

#[test]
fn unsigned_output_maps_pcm_endpoints_without_wraparound() {
    let (mut input, mut output, _) = pcm_pipeline(16_000, 1, 4).unwrap();
    input.push_pcm(&bytes(&[i16::MIN, 0, i16::MAX])).unwrap();
    input.finish().unwrap();
    let mut actual = [0_u16; 3];
    output.render_u16(&mut actual);
    assert_eq!(actual, [0, 32768, 65535]);
}

#[test]
fn concurrent_reader_keeps_exact_accepted_or_dropped_accounting() {
    let (mut input, mut output, monitor) = pcm_pipeline(16_000, 1, 64).unwrap();
    let producer = std::thread::spawn(move || {
        for _ in 0..100 {
            input.push_pcm(&bytes(&[16384; 100])).unwrap();
        }
        input.finish().unwrap();
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut played = 0_u64;
    while !monitor.is_drained() && std::time::Instant::now() < deadline {
        let mut frame = [0.0];
        output.render_f32(&mut frame);
        if frame[0] != 0.0 {
            assert_eq!(frame[0], 0.5);
            played += 1;
        }
    }
    producer.join().unwrap();
    assert!(monitor.is_drained());
    assert_eq!(monitor.stats().queued_frames, 0);
    assert_eq!(played + monitor.stats().dropped_frames, 10_000);
}

#[test]
fn unsupported_pipeline_parameters_are_rejected() {
    assert!(pcm_pipeline(0, 2, 128).is_err());
    assert!(pcm_pipeline(48_000, 0, 128).is_err());
    assert!(pcm_pipeline(48_000, 6, 128).is_err());
    assert!(pcm_pipeline(48_000, 2, 0).is_err());
    assert!(pcm_pipeline(48_000, 2, 1_000_001).is_err());
}

#[test]
fn ring_empty_does_not_claim_the_last_callback_has_played() {
    let (mut input, mut output, monitor) = pcm_pipeline(16_000, 1, 32).unwrap();
    input.push_pcm(&bytes(&[12000])).unwrap();
    input.finish().unwrap();
    output.render_f32_timed(
        &mut [0.0; 4],
        PlaybackTiming {
            callback: Duration::ZERO,
            playback: Duration::from_millis(20),
        },
    );
    assert!(monitor.is_ring_drained());
    assert!(!monitor.is_playback_complete());
    assert!(matches!(
        monitor.wait_for_playback(Duration::ZERO),
        Err(AudioError::PlaybackTimeout)
    ));
    // Last PCM is one frame, not the whole four-frame callback buffer.
    output.render_f32_timed(
        &mut [0.0; 4],
        PlaybackTiming {
            callback: Duration::from_nanos(20_062_499),
            playback: Duration::from_millis(40),
        },
    );
    assert!(!monitor.is_playback_complete());
    output.render_f32_timed(
        &mut [0.0; 4],
        PlaybackTiming {
            callback: Duration::from_nanos(20_062_500),
            playback: Duration::from_millis(40),
        },
    );
    assert!(monitor.is_playback_complete());
    monitor.wait_for_playback(Duration::ZERO).unwrap();
}

#[test]
fn completion_wait_is_bounded_and_cancel_is_not_playback() {
    let (mut input, mut output, monitor) = pcm_pipeline(16_000, 1, 8).unwrap();
    input.push_pcm(&bytes(&[1, 2])).unwrap();
    input.finish().unwrap();
    output.render_i16(&mut [0; 2]); // no backend timestamps: ring-only evidence
    assert!(monitor.is_ring_drained());
    let before = std::time::Instant::now();
    assert!(matches!(
        monitor.wait_for_playback(Duration::from_millis(5)),
        Err(AudioError::PlaybackTimeout)
    ));
    assert!(before.elapsed() < Duration::from_secs(1));
    monitor.stop();
    assert!(!monitor.is_playback_complete());
    assert!(matches!(
        monitor.wait_for_playback(Duration::ZERO),
        Err(AudioError::Stopped)
    ));
}

#[test]
fn untimed_audio_cannot_reuse_an_older_playback_timestamp() {
    let (mut input, mut output, monitor) = pcm_pipeline(16_000, 1, 8).unwrap();
    input.push_pcm(&bytes(&[1])).unwrap();
    output.render_f32_timed(
        &mut [0.0; 1],
        PlaybackTiming {
            callback: Duration::ZERO,
            playback: Duration::from_millis(20),
        },
    );
    input.push_pcm(&bytes(&[2])).unwrap();
    output.render_f32(&mut [0.0; 1]);
    input.finish().unwrap();
    output.render_f32_timed(
        &mut [0.0; 1],
        PlaybackTiming {
            callback: Duration::from_secs(1),
            playback: Duration::from_millis(1020),
        },
    );
    assert!(!monitor.is_playback_complete());
}

#[test]
fn live_output_primes_before_playing_and_drains_a_short_tail_without_an_underrun() {
    let (mut input, mut output, monitor) = pcm_pipeline(16_000, 1, 2048).unwrap();
    output.set_preroll(Duration::from_millis(40));
    let mut frame = [1.0; 320];
    output.render_f32(&mut frame);
    input.push_pcm(&bytes(&[8000; 320])).unwrap();
    output.render_f32(&mut frame);
    assert!(frame.iter().all(|x| *x == 0.0));
    assert_eq!(monitor.stats().queued_frames, 320);
    assert_eq!(monitor.stats().underrun_frames, 0);
    input.push_pcm(&bytes(&[6000; 320])).unwrap();
    output.render_f32(&mut frame);
    assert_eq!(frame[0], 8000.0 / 32768.0);
    output.render_f32(&mut frame);
    assert_eq!(frame[0], 6000.0 / 32768.0);
    output.render_f32(&mut frame);
    assert_eq!(monitor.stats().underrun_frames, 320);
    input.push_pcm(&bytes(&[9000; 10])).unwrap();
    input.finish().unwrap();
    output.render_f32(&mut frame);
    assert_eq!(frame[0], 9000.0 / 32768.0);
    assert!(frame[10..].iter().all(|v| *v == 0.0));
    assert_eq!(monitor.stats().underrun_frames, 320);
    assert!(monitor.is_ring_drained());
}

#[test]
fn stopping_before_preroll_still_plays_the_complete_short_utterance() {
    let (mut input, mut output, monitor) = pcm_pipeline(16_000, 1, 2048).unwrap();
    output.set_preroll(Duration::from_millis(40));
    input.push_pcm(&bytes(&[1, 2, 3])).unwrap();
    input.finish().unwrap();
    let mut frame = [0i16; 16];
    output.render_i16(&mut frame);
    assert_eq!(&frame[..3], &[1, 2, 3]);
    assert_eq!(monitor.stats().underrun_frames, 0);
}

#[test]
fn live_clock_recovers_latency_after_an_early_burst_without_dropping_pcm() {
    let (mut input, mut output, monitor) = pcm_pipeline(48_000, 1, 14_400).unwrap();
    output.set_preroll(Duration::from_millis(120));
    let data = bytes(&[3200; 160]);
    for _ in 0..29 {
        input.push_pcm(&data).unwrap();
    }
    let mut out = [0.0; 480];
    for _ in 0..1000 {
        output.render_f32(&mut out);
        assert!(out.iter().all(|v| *v == 3200.0 / 32768.0));
        input.push_pcm(&data).unwrap();
    }
    let stats = monitor.stats();
    assert_eq!(stats.dropped_frames, 0);
    assert_eq!(stats.underrun_frames, 0);
    assert_eq!(stats.input_frames, 1029 * 160);
    assert!(
        (4800..=8640).contains(&stats.queued_frames),
        "queue stayed high: {}",
        stats.queued_frames
    );
}

#[test]
fn repeating_radio_stalls_borrow_a_little_latency_only_while_needed() {
    let (mut input, mut output, monitor) = pcm_pipeline(16_000, 1, 4800).unwrap();
    output.set_preroll(Duration::from_millis(120));
    let data = bytes(&[4000; 160]);
    let mut block = [0.0; 160];
    for _ in 0..12 {
        input.push_pcm(&data).unwrap();
    }
    for delay in 0..3 {
        // The radio buffers 220 ms and then releases its burst at once.
        for _ in 0..22 {
            output.render_f32(&mut block);
        }
        for _ in 0..22 {
            input.push_pcm(&data).unwrap();
        }
        for _ in 0..900 {
            output.render_f32(&mut block);
            input.push_pcm(&data).unwrap();
        }
        assert_eq!(
            monitor.stats().underrun_frames,
            1600,
            "repeated gap at burst {delay}"
        );
        assert!(monitor.stats().queued_frames <= 3680);
    }
    for _ in 0..6000 {
        output.render_f32(&mut block);
        input.push_pcm(&data).unwrap();
    }
    let stats = monitor.stats();
    assert!(stats.queued_frames <= 2560);
    assert_eq!(stats.dropped_frames, 0);
    assert_eq!(stats.underrun_frames, 1600);
}
