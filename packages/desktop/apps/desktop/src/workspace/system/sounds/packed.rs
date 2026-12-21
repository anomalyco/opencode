//! Lazy, lossless decoder for embedded WAV sound clips packed by `opencode-platform/build.rs`.
//!
//! Each clip begins with a 1-byte mode tag:
//! - `0`: verbatim raw bytes.
//! - `1`: 16-bit mono little-endian PCM header (`head_len`, `sample_count`, `tail_len` as `u32`
//!   LE), raw `head` and `tail` bytes verbatim, then an MSB-first bitstream of 128-sample blocks
//!   (1-bit zero-block flag; otherwise 2-bit fixed predictor order `0..=3` and 4-bit Rice
//!   parameter `k` in `0..=14` with escape at unary quotient `16`, or `15` for literal 16-bit
//!   samples). Residuals wrap modulo `2^16` and are zigzag-coded for bit-exact reconstruction.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

use opencode_platform::packed_sounds;

const BLOCK_LEN: usize = 128;
const RICE_ESC: u32 = 16;
const RICE_RAW_K: u32 = 15;
const MODE_RAW: u8 = 0;
const MODE_PCM16: u8 = 1;
const MAX_WAV_BYTES: usize = 16 * 1024 * 1024;

static DECODED: [OnceLock<Box<[u8]>>; packed_sounds::COUNT] =
    [const { OnceLock::new() }; packed_sounds::COUNT];

/// Returns the decoded WAV bytes for clip `idx`, inflating at most once on first play.
/// Unplayed clips allocate zero heap bytes; invalid or empty entries return `None`.
pub(super) fn wav(idx: usize) -> Option<&'static [u8]> {
    let slot = DECODED.get(idx)?;
    let bytes = slot.get_or_init(|| decode_slot(idx).unwrap_or_default());
    let slice: &'static [u8] = bytes;
    (!slice.is_empty()).then_some(slice)
}

fn decode_slot(idx: usize) -> Option<Box<[u8]>> {
    let start = usize::try_from(*packed_sounds::OFFS.get(idx)?).ok()?;
    let end = usize::try_from(*packed_sounds::OFFS.get(idx.checked_add(1)?)?).ok()?;
    let blob = packed_sounds::DATA.get(start..end)?;
    decode_blob(blob)
}

fn decode_blob(blob: &[u8]) -> Option<Box<[u8]>> {
    let (&mode, rest) = blob.split_first()?;
    match mode {
        MODE_RAW => (!rest.is_empty()).then(|| Box::<[u8]>::from(rest)),
        MODE_PCM16 => decode_pcm16(rest),
        _ => None,
    }
}

fn read_u32_le(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let (head, rest) = bytes.split_first_chunk::<4>()?;
    Some((u32::from_le_bytes(*head), rest))
}

fn decode_pcm16(src: &[u8]) -> Option<Box<[u8]>> {
    let (head_len, rest) = read_u32_le(src)?;
    let (sample_count, rest) = read_u32_le(rest)?;
    let (tail_len, rest) = read_u32_le(rest)?;
    let head_len = usize::try_from(head_len).ok()?;
    let sample_count = usize::try_from(sample_count).ok()?;
    let tail_len = usize::try_from(tail_len).ok()?;
    if sample_count == 0 {
        return None;
    }
    let pcm_len = sample_count.checked_mul(2)?;
    let total_len = head_len.checked_add(pcm_len)?.checked_add(tail_len)?;
    if total_len > MAX_WAV_BYTES {
        return None;
    }
    let (head, rest) = rest.split_at_checked(head_len)?;
    let (tail, bits) = rest.split_at_checked(tail_len)?;
    if sample_count.div_ceil(BLOCK_LEN) > bits.len().saturating_mul(8) {
        return None;
    }
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(head);
    let mut reader = BitReader::new(bits);
    let mut hist = [0i16; 3];
    let mut remaining = sample_count;
    while remaining > 0 {
        let count = remaining.min(BLOCK_LEN);
        decode_block(&mut reader, count, &mut hist, &mut out)?;
        remaining -= count;
    }
    if !reader.is_exhausted() {
        return None;
    }
    out.extend_from_slice(tail);
    Some(out.into_boxed_slice())
}

fn predict(order: u32, hist: [i16; 3]) -> i32 {
    let p1 = i32::from(hist[0]);
    let p2 = i32::from(hist[1]);
    let p3 = i32::from(hist[2]);
    match order {
        0 => 0,
        1 => p1,
        2 => 2 * p1 - p2,
        _ => 3 * p1 - 3 * p2 + p3,
    }
}

fn decode_block(
    reader: &mut BitReader<'_>,
    count: usize,
    hist: &mut [i16; 3],
    out: &mut Vec<u8>,
) -> Option<()> {
    if reader.read_bits(1)? == 0 {
        out.resize(out.len().checked_add(count.checked_mul(2)?)?, 0);
        for _ in 0..count.min(3) {
            *hist = [0, hist[0], hist[1]];
        }
        return Some(());
    }
    let order = reader.read_bits(2)?;
    let k = reader.read_bits(4)?;
    for _ in 0..count {
        let sample = if k == RICE_RAW_K {
            reader.read_bits(16)? as i16
        } else {
            let u = reader.read_rice(k)?;
            let d16 = ((u >> 1) as i16) ^ -((u & 1) as i16);
            predict(order, *hist).wrapping_add(i32::from(d16)) as i16
        };
        out.extend_from_slice(&sample.to_le_bytes());
        *hist = [sample, hist[0], hist[1]];
    }
    Some(())
}

struct BitReader<'a> {
    bytes: &'a [u8],
    buf: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, buf: 0, bits: 0 }
    }

    fn refill(&mut self) {
        while self.bits <= 56
            && let Some((&byte, rest)) = self.bytes.split_first()
        {
            self.buf = (self.buf << 8) | u64::from(byte);
            self.bytes = rest;
            self.bits += 8;
        }
    }

    fn read_bits(&mut self, n: u32) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        if self.bits < n {
            self.refill();
            if self.bits < n {
                return None;
            }
        }
        self.bits -= n;
        let mask = (1u64 << n) - 1;
        Some(((self.buf >> self.bits) & mask) as u32)
    }

    fn read_rice(&mut self, k: u32) -> Option<u16> {
        let mut q = 0u32;
        while q < RICE_ESC && self.read_bits(1)? == 1 {
            q += 1;
        }
        if q == RICE_ESC {
            return Some(self.read_bits(16)? as u16);
        }
        let rem = self.read_bits(k)?;
        u16::try_from((q << k) | rem).ok()
    }

    fn is_exhausted(&self) -> bool {
        self.bytes.is_empty() && self.bits < 8 && (self.buf & ((1u64 << self.bits) - 1)) == 0
    }
}
