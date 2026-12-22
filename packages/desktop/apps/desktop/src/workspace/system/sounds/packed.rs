//! On-demand, lossless decoder for WAV sound clips packed by `opencode-platform/build.rs`.
//!
//! Callers own the returned `Box<[u8]>` so this module retains zero persistent heap. Each clip
//! begins with a 1-byte mode tag (outputs capped at `MAX_WAV_BYTES = 16 MiB`):
//! - `0`: verbatim raw bytes (`1..=MAX_WAV_BYTES`).
//! - `1`: 16-bit mono little-endian PCM header (`head_len`, `sample_count`, `tail_len` as `u32`
//!   LE), raw `head` and `tail` bytes verbatim, then an MSB-first bitstream of 128-sample blocks
//!   (1-bit zero-block flag; otherwise 2-bit fixed predictor order `0..=3` and 4-bit Rice
//!   parameter `k` in `0..=14` with escape at unary quotient `16`, or `15` for literal 16-bit
//!   samples). Residuals wrap modulo `2^16` and are zigzag-coded for bit-exact reconstruction.
//! - `2`: canonical 44-byte RIFF/WAVE header (mono 16-bit 44.1 kHz PCM, zero trailer) omitted and
//!   stored as `sample_count` (`u32` LE), followed by an MSB-first bitstream of 512-sample frames
//!   (1-bit zero-frame flag; otherwise 4-bit predictor tag `0..=3` fixed or `4..=15` quantized
//!   `Q10` LPC of order `tag - 3` with signed 16-bit coefficients, then 128-sample Rice sub-blocks
//!   each starting with a 1-bit zero-subblock flag). LPC predictions use exact integer `i64`
//!   accumulation shifted right by `10` with modulo-`2^16` zigzag residuals.

#![forbid(unsafe_code)]

use opencode_platform::packed_sounds;

const BLOCK_LEN: usize = 128;
const FRAME_LEN: usize = 512;
const MAX_LPC_ORDER: usize = 12;
const LPC_SHIFT: u32 = 10;
const CANONICAL_HDR_LEN: usize = 44;
const RICE_ESC: u32 = 16;
const RICE_RAW_K: u32 = 15;
const MODE_RAW: u8 = 0;
const MODE_PCM16: u8 = 1;
const MODE_CANONICAL_LPC16: u8 = 2;
const MAX_WAV_BYTES: usize = 16 * 1024 * 1024;

/// Decodes clip `idx` into a freshly allocated `Box<[u8]>`, retaining zero persistent heap.
/// Returns `None` for out-of-range, empty, over-cap (`> MAX_WAV_BYTES`), or malformed entries.
pub(super) fn decode(idx: usize) -> Option<Box<[u8]>> {
    #[cfg(bundle_assets)]
    {
        decode_blob(&read_slot_blob(idx)?)
    }
    #[cfg(not(bundle_assets))]
    {
        decode_blob(slot_blob(idx)?)
    }
}

/// Returns the validated decoded byte length of clip `idx` without decoding audio samples.
#[cfg(not(target_os = "windows"))]
pub(super) fn decoded_len(idx: usize) -> Option<usize> {
    #[cfg(bundle_assets)]
    {
        decoded_len_blob(&read_slot_blob(idx)?)
    }
    #[cfg(not(bundle_assets))]
    {
        decoded_len_blob(slot_blob(idx)?)
    }
}

#[cfg(not(target_os = "windows"))]
fn decoded_len_blob(blob: &[u8]) -> Option<usize> {
    let (&mode, rest) = blob.split_first()?;
    match mode {
        MODE_RAW => (!rest.is_empty() && rest.len() <= MAX_WAV_BYTES).then_some(rest.len()),
        MODE_PCM16 => parse_pcm16(rest).map(|frame| frame.total_len),
        MODE_CANONICAL_LPC16 => parse_canonical_lpc16(rest).map(|frame| frame.total_len),
        _ => None,
    }
}

#[cfg(not(bundle_assets))]
fn slot_blob(idx: usize) -> Option<&'static [u8]> {
    let start = usize::try_from(*packed_sounds::OFFS.get(idx)?).ok()?;
    let end = usize::try_from(*packed_sounds::OFFS.get(idx.checked_add(1)?)?).ok()?;
    packed_sounds::DATA.get(start..end)
}

/// Reads only clip `idx`'s packed byte range from `Contents/Resources/sounds.pack`.
#[cfg(bundle_assets)]
fn read_slot_blob(idx: usize) -> Option<Vec<u8>> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let start = u64::from(*packed_sounds::OFFS.get(idx)?);
    let end = u64::from(*packed_sounds::OFFS.get(idx.checked_add(1)?)?);
    let total = u64::from(*packed_sounds::OFFS.last()?);
    let len = usize::try_from(end.checked_sub(start)?).ok()?;
    if end > total || len == 0 || len > 1 + MAX_WAV_BYTES {
        return None;
    }
    let mut file = std::fs::File::open(crate::bundle::path("sounds.pack")?).ok()?;
    if file.metadata().ok()?.len() != total {
        return None;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// Fallback for unbundled dev trees where `sounds.pack` is absent and raw WAVs remain in `sounds/`.
#[cfg(all(bundle_assets, not(target_os = "windows")))]
pub(super) fn raw_bundle_path(idx: usize) -> Option<std::path::PathBuf> {
    if crate::bundle::path("sounds.pack").is_some_and(|p| p.is_file()) {
        return None;
    }
    let id = packed_sounds::NAMES.split('\0').nth(idx)?;
    crate::bundle::path(&format!("sounds/{id}.wav")).filter(|p| p.is_file())
}

fn decode_blob(blob: &[u8]) -> Option<Box<[u8]>> {
    let (&mode, rest) = blob.split_first()?;
    match mode {
        MODE_RAW => (!rest.is_empty() && rest.len() <= MAX_WAV_BYTES).then(|| Box::<[u8]>::from(rest)),
        MODE_PCM16 => decode_pcm16(rest),
        MODE_CANONICAL_LPC16 => decode_canonical_lpc16(rest),
        _ => None,
    }
}

fn read_u32_le(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let (head, rest) = bytes.split_first_chunk::<4>()?;
    Some((u32::from_le_bytes(*head), rest))
}

fn canonical_wav_header(sample_count: u32) -> [u8; CANONICAL_HDR_LEN] {
    let data_bytes = sample_count.wrapping_mul(2);
    let riff_size = data_bytes.wrapping_add(36);
    let mut hdr = [0u8; CANONICAL_HDR_LEN];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&riff_size.to_le_bytes());
    hdr[8..16].copy_from_slice(b"WAVEfmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes());
    hdr[22..24].copy_from_slice(&1u16.to_le_bytes());
    hdr[24..28].copy_from_slice(&44_100u32.to_le_bytes());
    hdr[28..32].copy_from_slice(&88_200u32.to_le_bytes());
    hdr[32..34].copy_from_slice(&2u16.to_le_bytes());
    hdr[34..36].copy_from_slice(&16u16.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    hdr
}

struct Pcm16Frame<'a> {
    head: &'a [u8],
    tail: &'a [u8],
    bits: &'a [u8],
    sample_count: usize,
    total_len: usize,
}

fn parse_pcm16(src: &[u8]) -> Option<Pcm16Frame<'_>> {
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
    Some(Pcm16Frame { head, tail, bits, sample_count, total_len })
}

struct CanonicalLpc16<'a> {
    bits: &'a [u8],
    sample_count: usize,
    sample_count_u32: u32,
    total_len: usize,
}

fn parse_canonical_lpc16(src: &[u8]) -> Option<CanonicalLpc16<'_>> {
    let (sample_count_u32, bits) = read_u32_le(src)?;
    let sample_count = usize::try_from(sample_count_u32).ok()?;
    if sample_count == 0 {
        return None;
    }
    let total_len = CANONICAL_HDR_LEN.checked_add(sample_count.checked_mul(2)?)?;
    if total_len > MAX_WAV_BYTES {
        return None;
    }
    if sample_count.div_ceil(FRAME_LEN) > bits.len().saturating_mul(8) {
        return None;
    }
    Some(CanonicalLpc16 { bits, sample_count, sample_count_u32, total_len })
}

fn decode_pcm16(src: &[u8]) -> Option<Box<[u8]>> {
    let frame = parse_pcm16(src)?;
    let mut out = Vec::with_capacity(frame.total_len);
    out.extend_from_slice(frame.head);
    let mut reader = BitReader::new(frame.bits);
    let mut hist = [0i16; 3];
    let mut remaining = frame.sample_count;
    while remaining > 0 {
        let count = remaining.min(BLOCK_LEN);
        decode_block(&mut reader, count, &mut hist, &mut out)?;
        remaining -= count;
    }
    if !reader.is_exhausted() {
        return None;
    }
    out.extend_from_slice(frame.tail);
    Some(out.into_boxed_slice())
}

fn decode_canonical_lpc16(src: &[u8]) -> Option<Box<[u8]>> {
    let frame = parse_canonical_lpc16(src)?;
    let mut out = Vec::with_capacity(frame.total_len);
    out.extend_from_slice(&canonical_wav_header(frame.sample_count_u32));
    let mut reader = BitReader::new(frame.bits);
    let mut hist = [0i16; MAX_LPC_ORDER];
    let mut remaining = frame.sample_count;
    while remaining > 0 {
        let count = remaining.min(FRAME_LEN);
        decode_lpc16_frame(&mut reader, count, &mut hist, &mut out)?;
        remaining -= count;
    }
    if !reader.is_exhausted() {
        return None;
    }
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

fn decode_lpc16_frame(
    reader: &mut BitReader<'_>,
    count: usize,
    hist: &mut [i16; MAX_LPC_ORDER],
    out: &mut Vec<u8>,
) -> Option<()> {
    if reader.read_bits(1)? == 0 {
        out.resize(out.len().checked_add(count.checked_mul(2)?)?, 0);
        let keep = MAX_LPC_ORDER.saturating_sub(count);
        hist.copy_within(MAX_LPC_ORDER - keep.., 0);
        hist[keep..].fill(0);
        return Some(());
    }
    let tag = reader.read_bits(4)?;
    let order = usize::try_from(tag.saturating_sub(3)).ok()?;
    let mut coefs = [0i16; MAX_LPC_ORDER];
    for slot in coefs.get_mut(..order)? {
        *slot = reader.read_bits(16)? as i16;
    }
    let mut win = [0i16; MAX_LPC_ORDER + FRAME_LEN];
    win[..MAX_LPC_ORDER].copy_from_slice(hist);
    let mut pos = 0usize;
    while pos < count {
        let sub_count = (count - pos).min(BLOCK_LEN);
        if reader.read_bits(1)? == 0 {
            out.resize(out.len().checked_add(sub_count.checked_mul(2)?)?, 0);
            pos += sub_count;
            continue;
        }
        let k = reader.read_bits(4)?;
        let end = pos + sub_count;
        let mut i = pos;
        while i < end {
            let sample = if k == RICE_RAW_K {
                reader.read_bits(16)? as i16
            } else {
                let u = reader.read_rice(k)?;
                let d16 = ((u >> 1) as i16) ^ -((u & 1) as i16);
                let base = MAX_LPC_ORDER - 1 + i;
                let pred = if order == 0 {
                    i64::from(predict(tag, [*win.get(base)?, *win.get(base - 1)?, *win.get(base - 2)?]))
                } else {
                    let mut acc = 0i64;
                    for (j, &coef) in coefs.get(..order)?.iter().enumerate() {
                        acc += i64::from(coef) * i64::from(*win.get(base - j)?);
                    }
                    acc >> LPC_SHIFT
                };
                pred.wrapping_add(i64::from(d16)) as i16
            };
            *win.get_mut(MAX_LPC_ORDER + i)? = sample;
            out.extend_from_slice(&sample.to_le_bytes());
            i += 1;
        }
        pos = end;
    }
    hist.copy_from_slice(win.get(count..count + MAX_LPC_ORDER)?);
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
