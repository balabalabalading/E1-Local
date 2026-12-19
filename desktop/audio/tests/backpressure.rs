use e1_audio::{AudioError, PlaybackTiming, pcm_pipeline};
use std::time::{Duration, Instant};

#[test]
fn sustained_bursts_split_into_small_chunks_do_not_drop_samples() {
    let (mut input, mut output, monitor) = pcm_pipeline(48_000, 2, 5_760).unwrap();
    let observed = monitor.clone();
    let consumer = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut played = 0;
        while !observed.is_ring_drained() && Instant::now() < deadline {
            let mut callback = [0_f32; 960];
            output.render_f32(&mut callback);
            played += callback
                .chunks_exact(2)
                .filter(|frame| frame[0] == 0.5 && frame[1] == 0.5)
                .count();
            // Accelerated deterministic audio clock, no hardware stream.
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(observed.is_ring_drained());
        played
    });
    let packet: Vec<u8> = [16384_i16; 160]
        .iter()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    // Four 250 ms bursts, each already split into 10 ms network reads.
    for _ in 0..4 {
        for _ in 0..25 {
            input
                .push_pcm_wait(&packet, Duration::from_millis(250))
                .unwrap();
        }
    }
    input.finish_wait(Duration::from_millis(250)).unwrap();
    let played = consumer.join().unwrap();
    assert_eq!(monitor.stats().dropped_frames, 0);
    assert_eq!(played, 48_000);
}

#[test]
fn stalled_consumer_times_out_without_consuming_or_dropping_the_chunk() {
    let (mut input, _output, monitor) = pcm_pipeline(48_000, 1, 480).unwrap();
    let packet = vec![0; 320];
    input.push_pcm_wait(&packet, Duration::ZERO).unwrap();
    let before = Instant::now();
    assert!(matches!(
        input.push_pcm_wait(&packet, Duration::from_millis(5)),
        Err(AudioError::BackpressureTimeout)
    ));
    assert!(before.elapsed() < Duration::from_secs(1));
    assert_eq!(monitor.stats().input_frames, 160);
    assert_eq!(monitor.stats().dropped_frames, 0);
}

#[test]
fn immediate_stop_interrupts_a_producer_wait() {
    let (mut input, _output, monitor) = pcm_pipeline(48_000, 1, 480).unwrap();
    let packet = vec![0; 320];
    input.push_pcm_wait(&packet, Duration::ZERO).unwrap();
    let (started, ready) = std::sync::mpsc::channel();
    let (sent, received) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        started.send(()).unwrap();
        sent.send(input.push_pcm_wait(&packet, Duration::from_secs(2)))
            .unwrap();
    });
    ready.recv().unwrap();
    std::thread::sleep(Duration::from_millis(5));
    monitor.stop();
    assert!(matches!(
        received.recv_timeout(Duration::from_millis(500)).unwrap(),
        Err(AudioError::Stopped)
    ));
    worker.join().unwrap();
    assert_eq!(monitor.stats().input_frames, 160);
    assert_eq!(monitor.stats().dropped_frames, 0);
}

#[test]
fn graceful_finish_waits_for_tail_capacity_then_backend_playback() {
    let (mut input, mut output, monitor) = pcm_pipeline(48_000, 1, 4).unwrap();
    input
        .push_pcm_wait(&[0, 0, 0xe0, 0x2e], Duration::ZERO)
        .unwrap(); // 0,12000
    assert!(matches!(
        input.finish_wait(Duration::ZERO),
        Err(AudioError::BackpressureTimeout)
    ));
    let (tail_ready, resume) = std::sync::mpsc::channel();
    let observed = monitor.clone();
    let consumer = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut played = Vec::new();
        while !observed.is_playback_complete() && Instant::now() < deadline {
            let now = Duration::from_millis(played.len() as u64);
            let mut frame = [0_i16; 1];
            output.render_i16_timed(
                &mut frame,
                PlaybackTiming {
                    callback: now,
                    playback: now + Duration::from_millis(1),
                },
            );
            played.push(frame[0]);
            if played.len() == 2 {
                // Two free slots permit the producer to finish. Advance the
                // synthetic audio clock only once it has published the tail.
                resume.recv_timeout(Duration::from_secs(1)).unwrap();
            }
        }
        assert!(observed.is_playback_complete());
        played
    });
    input.finish_wait(Duration::from_millis(500)).unwrap();
    tail_ready.send(()).unwrap();
    monitor
        .wait_for_playback(Duration::from_millis(500))
        .unwrap();
    let played = consumer.join().unwrap();
    assert_eq!(&played[..6], &[0, 4000, 8000, 12000, 12000, 12000]);
    assert_eq!(monitor.stats().dropped_frames, 0);
}
