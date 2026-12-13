//! E1 Bluetooth microphone only. TLS carries 20 ms mono
//! DVI4 blocks (RFC 3551 §4.5.1 payload, no RTP header). Keep transport
//! overhead and queued radio time low without changing file transfers,
//! Wi-Fi PCM or the audio format seen by host applications.
use std::io::{self, Read};

pub const PCM_BYTES: usize = 320 * 2;
pub const BLOCK_BYTES: usize = 4 + PCM_BYTES / 4;

// IMA ADPCM 4-bit quantizer.
const STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[derive(Default)]
struct State {
    predictor: i16,
    index: u8,
}

impl State {
    fn advance(&mut self, code: u8) -> i16 {
        let step = STEPS[self.index as usize];
        let mut magnitude = step >> 3;
        for (bit, shift) in [(4, 0), (2, 1), (1, 2)] {
            if code & bit != 0 {
                magnitude += step >> shift;
            }
        }
        let delta = if code & 8 == 0 { magnitude } else { -magnitude };
        self.predictor = (i32::from(self.predictor) + delta).clamp(-32768, 32767) as i16;
        self.index = (i32::from(self.index) + [-1, -1, -1, -1, 2, 4, 6, 8][usize::from(code & 7)])
            .clamp(0, 88) as u8;
        self.predictor
    }

    fn code(&mut self, sample: i16) -> u8 {
        let delta = i32::from(sample) - i32::from(self.predictor);
        let mut magnitude = delta.abs();
        let mut code = if delta < 0 { 8 } else { 0 };
        let step = STEPS[self.index as usize];
        for (bit, shift) in [(4, 0), (2, 1), (1, 2)] {
            if magnitude >= step >> shift {
                code |= bit;
                magnitude -= step >> shift;
            }
        }
        self.advance(code);
        code
    }
}

#[derive(Default)]
pub struct Encoder(State);
impl Encoder {
    pub fn encode(&mut self, pcm: &[u8; PCM_BYTES]) -> [u8; BLOCK_BYTES] {
        let mut output = [0; BLOCK_BYTES];
        output[..2].copy_from_slice(&self.0.predictor.to_be_bytes());
        output[2] = self.0.index;
        for (out, samples) in output[4..].iter_mut().zip(pcm.chunks_exact(4)) {
            let a = self.0.code(i16::from_le_bytes([samples[0], samples[1]]));
            let b = self.0.code(i16::from_le_bytes([samples[2], samples[3]]));
            *out = a << 4 | b;
        }
        output
    }
}

#[derive(Debug)]
pub struct Decoder {
    pcm: [u8; PCM_BYTES],
    cursor: usize,
}
impl Default for Decoder {
    fn default() -> Self {
        Self {
            pcm: [0; PCM_BYTES],
            cursor: PCM_BYTES,
        }
    }
}
impl Decoder {
    /// The audio consumer can request any number of bytes. Retain one
    /// decoded block at most. A truncated block ends this session.
    pub fn read(&mut self, source: &mut impl Read, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.cursor == PCM_BYTES {
            let mut block = [0; BLOCK_BYTES];
            source.read_exact(&mut block)?;
            if block[2] as usize >= STEPS.len() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut state = State {
                predictor: i16::from_be_bytes([block[0], block[1]]),
                index: block[2],
            };
            for (samples, &byte) in self.pcm.chunks_exact_mut(4).zip(&block[4..]) {
                samples[..2].copy_from_slice(&state.advance(byte >> 4).to_le_bytes());
                samples[2..].copy_from_slice(&state.advance(byte & 15).to_le_bytes());
            }
            self.cursor = 0;
        }
        let n = (PCM_BYTES - self.cursor).min(out.len());
        out[..n].copy_from_slice(&self.pcm[self.cursor..self.cursor + n]);
        self.cursor += n;
        Ok(n)
    }
}

/// Send the first capture period immediately. Then group up to three DVI4
/// blocks in one write to reduce RFCOMM credit and TLS framing overhead.
/// The wire format remains a sequence of independently decodable blocks.
pub struct Packetizer {
    encoder: Encoder,
    sent_first: bool,
    data: [u8; BLOCK_BYTES * 3],
    used: usize,
}
impl Default for Packetizer {
    fn default() -> Self {
        Self {
            encoder: Encoder::default(),
            sent_first: false,
            data: [0; BLOCK_BYTES * 3],
            used: 0,
        }
    }
}
impl Packetizer {
    pub fn push(&mut self, out: &mut impl io::Write, pcm: &[u8; PCM_BYTES]) -> io::Result<()> {
        self.data[self.used..self.used + BLOCK_BYTES].copy_from_slice(&self.encoder.encode(pcm));
        self.used += BLOCK_BYTES;
        if !self.sent_first || self.used == self.data.len() {
            self.flush(out)?;
        }
        self.sent_first = true;
        Ok(())
    }
    pub fn flush(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        if self.used > 0 {
            let payload = &self.data[..self.used];
            self.used = 0;
            out.write_all(payload)?;
            out.flush()?;
        }
        Ok(())
    }
}
