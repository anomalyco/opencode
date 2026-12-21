//! Losslessly compresses the 45 embedded desktop sound clips into `OUT_DIR/sounds.pack` with
//! zero build dependencies, emitting empty slices on `wasm32` and packaged macOS `bundle_assets`
//! builds (matching `apps/desktop/build.rs`).

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const SOUNDS_DIR: &str = "../../apps/desktop/assets/sounds";
const BLOCK_LEN: usize = 128;
const RICE_ESC: u32 = 16;
const RICE_RAW_K: u32 = 15;
const MODE_RAW: u8 = 0;
const MODE_PCM16: u8 = 1;
const MAX_WAV_BYTES: usize = 16 * 1024 * 1024;

const SOUND_IDS: [&str; 45] = [
    "alert-01", "alert-02", "alert-03", "alert-04", "alert-05", "alert-06", "alert-07", "alert-08", "alert-09", "alert-10",
    "bip-bop-01", "bip-bop-02", "bip-bop-03", "bip-bop-04", "bip-bop-05", "bip-bop-06", "bip-bop-07", "bip-bop-08", "bip-bop-09", "bip-bop-10",
    "staplebops-01", "staplebops-02", "staplebops-03", "staplebops-04", "staplebops-05", "staplebops-06", "staplebops-07",
    "nope-01", "nope-02", "nope-03", "nope-04", "nope-05", "nope-06", "nope-07", "nope-08", "nope-09", "nope-10", "nope-11", "nope-12",
    "yup-01", "yup-02", "yup-03", "yup-04", "yup-05", "yup-06",
];

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=OPENCODE_RUNE_BUNDLE_ASSETS");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("OUT_DIR is not set"))?);
    let is_wasm = env::var_os("CARGO_CFG_TARGET_ARCH").is_some_and(|v| v == "wasm32");
    // Must stay in exact parity with `apps/desktop/build.rs`: Windows and Linux keep sounds
    // embedded even when `OPENCODE_RUNE_BUNDLE_ASSETS=1` externalizes locales.
    let bundle_assets = env::var_os("CARGO_CFG_TARGET_OS").is_some_and(|v| v == "macos")
        && env::var_os("OPENCODE_RUNE_BUNDLE_ASSETS").is_some_and(|v| v == "1");
    let embed = !is_wasm && !bundle_assets;

    let mut offs = [0u32; SOUND_IDS.len() + 1];
    if embed {
        let mut packed = Vec::new();
        for (idx, id) in SOUND_IDS.iter().enumerate() {
            let rel = format!("{SOUNDS_DIR}/{id}.wav");
            println!("cargo:rerun-if-changed={rel}");
            let wav = fs::read(&rel).map_err(|err| io::Error::other(format!("{rel}: {err}")))?;
            packed.extend_from_slice(&encode_clip(&wav)?);
            offs[idx + 1] = to_u32(packed.len(), "packed sound archive")?;
        }
        write_if_changed(&out_dir.join("sounds.pack"), &packed)?;
    }

    write_if_changed(&out_dir.join("sounds_table.rs"), build_table(embed, &offs).as_bytes())
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).ok().as_deref() != Some(bytes) {
        fs::write(path, bytes)?;
    }
    Ok(())
}

fn build_table(embed: bool, offs: &[u32; SOUND_IDS.len() + 1]) -> String {
    let names = SOUND_IDS.join("\\0");
    let data = if embed { "include_bytes!(concat!(env!(\"OUT_DIR\"), \"/sounds.pack\"))" } else { "&[]" };
    let offsets = offs.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
    format!(
        "pub const COUNT: usize = {};\npub const NAMES: &str = \"{names}\";\npub static DATA: &[u8] = {data};\npub const OFFS: [u32; {}] = [{offsets}];\n",
        SOUND_IDS.len(),
        offs.len(),
    )
}

fn read_u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let (head, _) = bytes.get(offset..)?.split_first_chunk::<2>()?;
    Some(u16::from_le_bytes(*head))
}

fn to_u32(val: usize, label: &str) -> io::Result<u32> {
    u32::try_from(val).map_err(|_| io::Error::other(format!("{label} exceeds u32::MAX")))
}

fn find_mono_pcm16(wav: &[u8]) -> Option<(usize, usize)> {
    if !wav.starts_with(b"RIFF") || wav.get(8..12) != Some(b"WAVE".as_slice()) {
        return None;
    }
    let mut pos = 12usize;
    let mut is_mono_pcm16 = false;
    while let Some(header) = wav.get(pos..)
        && let Some((chunk_id, rest)) = header.split_first_chunk::<4>()
        && let Some((size_bytes, _)) = rest.split_first_chunk::<4>()
    {
        let size = usize::try_from(u32::from_le_bytes(*size_bytes)).ok()?;
        let body_start = pos.checked_add(8)?;
        let body_end = body_start.checked_add(size)?;
        let body = wav.get(body_start..body_end)?;
        if chunk_id == b"fmt " {
            is_mono_pcm16 = size >= 16
                && read_u16_at(body, 0) == Some(1)
                && read_u16_at(body, 2) == Some(1)
                && read_u16_at(body, 12) == Some(2)
                && read_u16_at(body, 14) == Some(16);
        } else if chunk_id == b"data" && is_mono_pcm16 && size > 0 && size.is_multiple_of(2) {
            return Some((body_start, size / 2));
        }
        pos = body_end.checked_add(size & 1)?;
    }
    None
}

fn encode_clip(wav: &[u8]) -> io::Result<Vec<u8>> {
    if wav.len() <= MAX_WAV_BYTES
        && let Some((data_offset, sample_count)) = find_mono_pcm16(wav)
        && let Some(pcm_end) = sample_count.checked_mul(2).and_then(|n| data_offset.checked_add(n))
        && let Some(head) = wav.get(..data_offset)
        && let Some(pcm) = wav.get(data_offset..pcm_end)
        && let Some(tail) = wav.get(pcm_end..)
    {
        let mut out = Vec::with_capacity(13 + head.len() + tail.len() + pcm.len() / 2);
        out.push(MODE_PCM16);
        out.extend_from_slice(&to_u32(head.len(), "wav header")?.to_le_bytes());
        out.extend_from_slice(&to_u32(sample_count, "wav sample count")?.to_le_bytes());
        out.extend_from_slice(&to_u32(tail.len(), "wav trailer")?.to_le_bytes());
        out.extend_from_slice(head);
        out.extend_from_slice(tail);
        let mut writer = BitWriter::new();
        let mut hist = [0i16; 3];
        let mut samples = [0i16; BLOCK_LEN];
        for block_bytes in pcm.chunks(BLOCK_LEN * 2) {
            let n = block_bytes.len() / 2;
            for (slot, pair) in samples.iter_mut().zip(block_bytes.chunks_exact(2)) {
                if let [lo, hi] = *pair {
                    *slot = i16::from_le_bytes([lo, hi]);
                }
            }
            encode_block(&samples[..n], &mut hist, &mut writer);
        }
        out.extend_from_slice(&writer.finish());
        if out.len() < 1 + wav.len() {
            return Ok(out);
        }
    }
    let mut raw = Vec::with_capacity(1 + wav.len());
    raw.push(MODE_RAW);
    raw.extend_from_slice(wav);
    Ok(raw)
}

fn encode_block(block: &[i16], hist: &mut [i16; 3], writer: &mut BitWriter) {
    if block.is_empty() {
        return;
    }
    if block.iter().all(|&sample| sample == 0) {
        writer.write_bits(0, 1);
        for _ in 0..block.len().min(3) {
            *hist = [0, hist[0], hist[1]];
        }
        return;
    }
    let mut zzs = [[0u16; BLOCK_LEN]; 4];
    let mut sums = [0u32; 4];
    let mut cur = *hist;
    for (i, &sample) in block.iter().enumerate() {
        let (s, p1, p2, p3) = (i32::from(sample), i32::from(cur[0]), i32::from(cur[1]), i32::from(cur[2]));
        let preds = [0, p1, 2 * p1 - p2, 3 * p1 - 3 * p2 + p3];
        for ((row, sum), pred) in zzs.iter_mut().zip(sums.iter_mut()).zip(preds) {
            let d16 = (s - pred) as i16;
            let u = ((i32::from(d16) << 1) ^ (i32::from(d16) >> 15)) as u16;
            if let Some(slot) = row.get_mut(i) {
                *slot = u;
            }
            *sum += u32::from(u);
        }
        cur = [sample, cur[0], cur[1]];
    }
    *hist = cur;

    let best_order = sums.iter().enumerate().min_by_key(|&(_, &sum)| sum).map_or(0, |(order, _)| order);
    let res = &zzs[best_order][..block.len()];
    let k0 = (sums[best_order] / (block.len() as u32)).checked_ilog2().unwrap_or(0);
    let mut best_k = RICE_RAW_K;
    let mut best_cost = (block.len() as u32) * 16;
    for k in k0.saturating_sub(1)..=(k0 + 1).min(RICE_RAW_K - 1) {
        let cost = rice_cost(res, k);
        if cost < best_cost {
            best_cost = cost;
            best_k = k;
        }
    }
    writer.write_bits(1, 1);
    writer.write_bits(best_order as u32, 2);
    writer.write_bits(best_k, 4);
    if best_k == RICE_RAW_K {
        for &sample in block {
            writer.write_bits(u32::from(sample as u16), 16);
        }
        return;
    }
    for &u in res {
        let q = u32::from(u) >> best_k;
        if q < RICE_ESC {
            writer.write_bits(((1u32 << q) - 1) << 1, q + 1);
            writer.write_bits(u32::from(u) & ((1u32 << best_k) - 1), best_k);
        } else {
            writer.write_bits((1u32 << RICE_ESC) - 1, RICE_ESC);
            writer.write_bits(u32::from(u), 16);
        }
    }
}

fn rice_cost(res: &[u16], k: u32) -> u32 {
    res.iter().fold(0u32, |total, &u| {
        let q = u32::from(u) >> k;
        total + if q < RICE_ESC { q + 1 + k } else { RICE_ESC + 16 }
    })
}

struct BitWriter {
    bytes: Vec<u8>,
    buf: u64,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self { Self { bytes: Vec::new(), buf: 0, bits: 0 } }

    fn write_bits(&mut self, val: u32, n: u32) {
        if n == 0 {
            return;
        }
        self.buf = (self.buf << n) | u64::from(val);
        self.bits += n;
        while self.bits >= 8 {
            self.bits -= 8;
            self.bytes.push((self.buf >> self.bits) as u8);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.buf << (8 - self.bits)) as u8);
        }
        self.bytes
    }
}
