use e1_voice::{BLOCK_BYTES, Decoder, Encoder, PCM_BYTES};
use std::io::{self, Read};

#[test]
fn dvi4_network_order_and_invalid_index() {
    assert_eq!((BLOCK_BYTES, PCM_BYTES), (164, 640));
    let mut packet = [0u8; BLOCK_BYTES];
    packet[..5].copy_from_slice(&[0x10, 0x00, 0, 0, 0x7f]);
    let mut pcm = [0; PCM_BYTES];
    let mut d = Decoder::default();
    let mut s = &packet[..];
    d.read(&mut s, &mut pcm).unwrap();
    // Step 7: +11. Next step 16: -30. High nibble first.
    assert_eq!(&pcm[..4], &[11, 16, 237, 15]);
    packet[2] = 89;
    assert_eq!(
        d.read(&mut &packet[..], &mut pcm).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        d.read(&mut &packet[..3], &mut pcm).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert_eq!(d.read(&mut &packet[..3], &mut []).unwrap(), 0);
}

struct Short<'a>(&'a [u8]);
impl Read for Short<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = out.len().min(7);
        self.0.read(&mut out[..n])
    }
}

#[test]
fn fragmented_transport_preserves_duration_and_speech_band_signal() {
    let mut wire = vec![];
    let mut pcm = Vec::<i16>::new();
    let mut encoder = Encoder::default();
    for i in 0..50 {
        let mut block = [0u8; PCM_BYTES];
        for (j, out) in block.chunks_exact_mut(2).enumerate() {
            let t = (i * 320 + j) as f64 * std::f64::consts::TAU / 16_000.0;
            let v = (8400.0 * (t * 320.0).sin() + 1800.0 * (t * 1250.0).sin()) as i16;
            pcm.push(v);
            out.copy_from_slice(&v.to_le_bytes());
        }
        wire.extend_from_slice(&encoder.encode(&block));
    }
    assert_eq!(wire.len(), 8200);
    let mut d = Decoder::default();
    let mut stream = Short(&wire);
    let mut result = Vec::new();
    while result.len() < 32000 {
        let mut out = [0; 117];
        let n = d.read(&mut stream, &mut out).unwrap();
        assert!(n > 0);
        result.extend_from_slice(&out[..n]);
    }
    assert!(stream.0.is_empty());
    assert_eq!(result.len(), 32000);
    let mut energy = 0.0;
    let mut noise = 0.0;
    for (a, b) in pcm.into_iter().zip(result.chunks_exact(2)) {
        let decoded = i16::from_le_bytes([b[0], b[1]]);
        energy += f64::from(a).powi(2);
        noise += (f64::from(a) - f64::from(decoded)).powi(2);
    }
    assert!(10.0 * (energy / noise).log10() > 25.0);
}

#[test]
fn saturation_and_silence_are_bounded() {
    let mut encoder = Encoder::default();
    let mut decoder = Decoder::default();
    for sample in [0i16, i16::MAX, i16::MIN, i16::MAX, 0] {
        let mut pcm = [0; PCM_BYTES];
        for pair in pcm.chunks_exact_mut(2) {
            pair.copy_from_slice(&sample.to_le_bytes());
        }
        let b = encoder.encode(&pcm);
        let mut s = &b[..];
        let mut out = [0; PCM_BYTES];
        assert_eq!(decoder.read(&mut s, &mut out).unwrap(), PCM_BYTES);
        let v = i16::from_le_bytes([out[638], out[639]]);
        assert!(sample.abs_diff(v) <= 4);
    }
}

#[test]
fn compact_writer_flushes_first_period_immediately_then_fewer_bounded_writes() {
    let mut wire = Vec::new();
    let mut sender = e1_voice::Packetizer::default();
    let block = [0; PCM_BYTES];
    sender.push(&mut wire, &block).unwrap();
    assert_eq!(wire.len(), BLOCK_BYTES);
    for _ in 0..2 {
        sender.push(&mut wire, &block).unwrap();
    }
    assert_eq!(wire.len(), BLOCK_BYTES);
    sender.push(&mut wire, &block).unwrap();
    assert_eq!(wire.len(), BLOCK_BYTES * 4);
    for _ in 0..2 {
        sender.push(&mut wire, &block).unwrap();
    }
    sender.flush(&mut wire).unwrap();
    sender.flush(&mut wire).unwrap();
    assert_eq!(wire.len(), BLOCK_BYTES * 6);
}
