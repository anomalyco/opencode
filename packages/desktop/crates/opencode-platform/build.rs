//! Losslessly compresses the 45 desktop sound clips into `sounds.pack` with zero build
//! dependencies: embedded via `OUT_DIR/sounds.pack` on native non-bundle builds, staged beside the
//! executable (with `DATA = &[]` and populated `OFFS`) on packaged macOS `bundle_assets` builds,
//! and omitted on `wasm32` (matching `apps/desktop/build.rs`).

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const SOUNDS_DIR: &str = "../../apps/desktop/assets/sounds";
const BLOCK_LEN: usize = 128;
const FRAME_LEN: usize = 512;
const MAX_SUBBLOCKS: usize = FRAME_LEN / BLOCK_LEN;
const MAX_LPC_ORDER: usize = 12;
const LPC_SHIFT: u32 = 10;
const CANONICAL_HDR_LEN: usize = 44;
const RICE_ESC: u32 = 16;
const RICE_RAW_K: u32 = 15;
const MODE_RAW: u8 = 0;
const MODE_PCM16: u8 = 1;
const MODE_CANONICAL_LPC16: u8 = 2;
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
    if !is_wasm {
        let hann = build_hann();
        let mut packed = Vec::new();
        for (idx, id) in SOUND_IDS.iter().enumerate() {
            let rel = format!("{SOUNDS_DIR}/{id}.wav");
            println!("cargo:rerun-if-changed={rel}");
            let wav = fs::read(&rel).map_err(|err| io::Error::other(format!("{rel}: {err}")))?;
            packed.extend_from_slice(&encode_clip(&wav, &hann)?);
            offs[idx + 1] = to_u32(packed.len(), "packed sound archive")?;
        }
        if embed {
            write_if_changed(&out_dir.join("sounds.pack"), &packed)?;
        } else {
            let profile_dir = out_dir.ancestors().nth(3).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("could not derive target profile directory from OUT_DIR={}", out_dir.display()),
                )
            })?;
            // Leave any existing `sounds.pack` untouched on unbundled builds so sibling cached
            // bundled builds keep their staged file and Cargo never hits an mtime rebuild loop.
            write_if_changed_atomic(&profile_dir.join("sounds.pack"), &packed)?;
        }
    }

    write_if_changed(&out_dir.join("sounds_table.rs"), build_table(embed, &offs).as_bytes())
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).ok().as_deref() != Some(bytes) {
        fs::write(path, bytes)?;
    }
    Ok(())
}

fn write_if_changed_atomic(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(dest).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = dest
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid staging path"))?;
    let tmp = dest.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    if let Err(err) = fs::write(&tmp, bytes) {
        fs::remove_file(&tmp).ok();
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, dest) {
        fs::remove_file(&tmp).ok();
        if fs::read(dest).ok().as_deref() != Some(bytes) {
            return Err(err);
        }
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

/// Builds the canonical 44-byte RIFF header for mono 16-bit 44.1 kHz PCM with `sample_count`
/// samples (`44 + sample_count * 2 <= MAX_WAV_BYTES`).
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

fn encode_clip(wav: &[u8], hann: &[f64; FRAME_LEN]) -> io::Result<Vec<u8>> {
    if wav.len() <= MAX_WAV_BYTES
        && let Some((data_offset, sample_count)) = find_mono_pcm16(wav)
        && let Some(pcm_end) = sample_count.checked_mul(2).and_then(|n| data_offset.checked_add(n))
        && let Some(head) = wav.get(..data_offset)
        && let Some(pcm) = wav.get(data_offset..pcm_end)
        && let Some(tail) = wav.get(pcm_end..)
    {
        let sample_count_u32 = to_u32(sample_count, "wav sample count")?;
        let mut best = encode_pcm16(head, sample_count_u32, pcm, tail)?;
        if data_offset == CANONICAL_HDR_LEN
            && tail.is_empty()
            && head == canonical_wav_header(sample_count_u32)
        {
            let lpc = encode_canonical_lpc16(sample_count_u32, pcm, hann);
            if lpc.len() <= best.len() {
                best = lpc;
            }
        }
        if best.len() < 1 + wav.len() {
            return Ok(best);
        }
    }
    let mut raw = Vec::with_capacity(1 + wav.len());
    raw.push(MODE_RAW);
    raw.extend_from_slice(wav);
    Ok(raw)
}

fn encode_pcm16(head: &[u8], sample_count: u32, pcm: &[u8], tail: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(13 + head.len() + tail.len() + pcm.len() / 2);
    out.push(MODE_PCM16);
    out.extend_from_slice(&to_u32(head.len(), "wav header")?.to_le_bytes());
    out.extend_from_slice(&sample_count.to_le_bytes());
    out.extend_from_slice(&to_u32(tail.len(), "wav trailer")?.to_le_bytes());
    out.extend_from_slice(head);
    out.extend_from_slice(tail);
    let mut writer = BitWriter::new();
    let mut hist = [0i16; 3];
    let mut samples = [0i16; BLOCK_LEN];
    for block_bytes in pcm.chunks(BLOCK_LEN * 2) {
        let n = decode_le_i16(block_bytes, &mut samples);
        encode_block(&samples[..n], &mut hist, &mut writer);
    }
    out.extend_from_slice(&writer.finish());
    Ok(out)
}

fn encode_canonical_lpc16(sample_count: u32, pcm: &[u8], hann: &[f64; FRAME_LEN]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + pcm.len() / 2);
    out.push(MODE_CANONICAL_LPC16);
    out.extend_from_slice(&sample_count.to_le_bytes());
    let mut writer = BitWriter::new();
    let mut hist = [0i16; MAX_LPC_ORDER];
    let mut frame = [0i16; FRAME_LEN];
    for frame_bytes in pcm.chunks(FRAME_LEN * 2) {
        let n = decode_le_i16(frame_bytes, &mut frame);
        encode_lpc16_frame(&frame[..n], &mut hist, hann, &mut writer);
    }
    out.extend_from_slice(&writer.finish());
    out
}

fn decode_le_i16(bytes: &[u8], dst: &mut [i16]) -> usize {
    let n = (bytes.len() / 2).min(dst.len());
    let mut i = 0;
    while i < n {
        let b = i * 2;
        dst[i] = i16::from_le_bytes([bytes[b], bytes[b + 1]]);
        i += 1;
    }
    n
}

fn zigzag_i16(d16: i16) -> u16 {
    let v = i32::from(d16);
    ((v << 1) ^ (v >> 15)) as u16
}

fn fixed_predict(order: u32, p1: i32, p2: i32, p3: i32) -> i32 {
    match order {
        0 => 0,
        1 => p1,
        2 => 2 * p1 - p2,
        _ => 3 * p1 - 3 * p2 + p3,
    }
}

fn shift_zeros(hist: &mut [i16; MAX_LPC_ORDER], count: usize) {
    let keep = MAX_LPC_ORDER.saturating_sub(count);
    hist.copy_within(MAX_LPC_ORDER - keep.., 0);
    hist[keep..].fill(0);
}

fn build_hann() -> [f64; FRAME_LEN] {
    let mut win = [0.0f64; FRAME_LEN];
    let scale = std::f64::consts::TAU / (FRAME_LEN - 1) as f64;
    let mut i = 0;
    while i < FRAME_LEN {
        win[i] = 0.5 - 0.5 * (scale * i as f64).cos();
        i += 1;
    }
    win
}

struct LpcModels {
    coefs: [[i16; MAX_LPC_ORDER]; MAX_LPC_ORDER],
    count: usize,
}

fn fit_lpc(frame: &[i16], hann: &[f64; FRAME_LEN]) -> LpcModels {
    let mut models = LpcModels { coefs: [[0i16; MAX_LPC_ORDER]; MAX_LPC_ORDER], count: 0 };
    let n = frame.len();
    let max_order = MAX_LPC_ORDER.min(n.saturating_sub(1));
    if max_order == 0 {
        return models;
    }
    let mut windowed = [0.0f64; FRAME_LEN];
    if n == FRAME_LEN {
        let mut i = 0;
        while i < n {
            windowed[i] = f64::from(frame[i]) * hann[i];
            i += 1;
        }
    } else {
        let scale = std::f64::consts::TAU / (n - 1) as f64;
        let mut i = 0;
        while i < n {
            windowed[i] = f64::from(frame[i]) * (0.5 - 0.5 * (scale * i as f64).cos());
            i += 1;
        }
    }
    let mut r = [0.0f64; MAX_LPC_ORDER + 1];
    let mut lag = 0;
    while lag <= max_order {
        let mut sum = 0.0;
        let mut i = lag;
        while i < n {
            sum += windowed[i] * windowed[i - lag];
            i += 1;
        }
        r[lag] = sum;
        lag += 1;
    }
    if r[0] <= 0.0 || !r[0].is_finite() {
        return models;
    }
    let mut a = [0.0f64; MAX_LPC_ORDER];
    let mut next = [0.0f64; MAX_LPC_ORDER];
    let mut err = r[0];
    let scale = f64::from(1u16 << LPC_SHIFT);
    let min_c = f64::from(i16::MIN);
    let max_c = f64::from(i16::MAX);
    let mut order = 1;
    while order <= max_order {
        if err <= 1e-12 || !err.is_finite() {
            break;
        }
        let mut acc = r[order];
        let mut j = 0;
        while j + 1 < order {
            acc -= a[j] * r[order - 1 - j];
            j += 1;
        }
        let rc = acc / err;
        if !rc.is_finite() || rc.abs() >= 1.0 - 1e-6 {
            break;
        }
        j = 0;
        while j + 1 < order {
            next[j] = a[j] - rc * a[order - 2 - j];
            j += 1;
        }
        next[order - 1] = rc;
        a[..order].copy_from_slice(&next[..order]);
        err *= 1.0 - rc * rc;
        let mut finite = true;
        let mut row = [0i16; MAX_LPC_ORDER];
        j = 0;
        while j < order {
            let scaled = a[j] * scale;
            if !scaled.is_finite() {
                finite = false;
                break;
            }
            row[j] = scaled.round().clamp(min_c, max_c) as i16;
            j += 1;
        }
        if !finite {
            break;
        }
        models.coefs[order - 1] = row;
        models.count = order;
        order += 1;
    }
    models
}

fn score_subblocks(
    n: usize,
    sub_count: usize,
    sub_zero: &[bool; MAX_SUBBLOCKS],
    zz: &[u16; FRAME_LEN],
    sums: &[u32; MAX_SUBBLOCKS],
    ks: &mut [u32; MAX_SUBBLOCKS],
) -> u32 {
    let mut total = 0u32;
    let mut sb = 0;
    while sb < sub_count {
        if sub_zero[sb] {
            total += 1;
        } else {
            let start = sb * BLOCK_LEN;
            let len = (n - start).min(BLOCK_LEN);
            let (k, cost) = select_rice_k(&zz[start..start + len], sums[sb]);
            ks[sb] = k;
            total += 5 + cost;
        }
        sb += 1;
    }
    total
}

fn encode_lpc16_frame(
    frame: &[i16],
    hist: &mut [i16; MAX_LPC_ORDER],
    hann: &[f64; FRAME_LEN],
    writer: &mut BitWriter,
) {
    let n = frame.len();
    if n == 0 {
        return;
    }
    let sub_count = n.div_ceil(BLOCK_LEN);
    let mut sub_zero = [false; MAX_SUBBLOCKS];
    let mut all_zero = true;
    let mut sb = 0;
    while sb < sub_count {
        let start = sb * BLOCK_LEN;
        let end = (start + BLOCK_LEN).min(n);
        let mut is_zero = true;
        let mut i = start;
        while i < end {
            if frame[i] != 0 {
                is_zero = false;
                break;
            }
            i += 1;
        }
        sub_zero[sb] = is_zero;
        all_zero &= is_zero;
        sb += 1;
    }
    if all_zero {
        writer.write_bits(0, 1);
        shift_zeros(hist, n);
        return;
    }

    let mut win = [0i16; MAX_LPC_ORDER + FRAME_LEN];
    win[..MAX_LPC_ORDER].copy_from_slice(hist);
    win[MAX_LPC_ORDER..MAX_LPC_ORDER + n].copy_from_slice(frame);
    hist.copy_from_slice(&win[n..n + MAX_LPC_ORDER]);

    let mut cand_zz = [0u16; FRAME_LEN];
    let mut best_zz = [0u16; FRAME_LEN];
    let mut cand_ks = [0u32; MAX_SUBBLOCKS];
    let mut best_ks = [0u32; MAX_SUBBLOCKS];
    let mut best_coefs = [0i16; MAX_LPC_ORDER];
    let mut best_tag = 0u32;
    let mut best_bits = u32::MAX;

    let mut tag = 0u32;
    while tag < 4 {
        let mut cand_sums = [0u32; MAX_SUBBLOCKS];
        sb = 0;
        while sb < sub_count {
            if !sub_zero[sb] {
                let start = sb * BLOCK_LEN;
                let end = (start + BLOCK_LEN).min(n);
                let mut sum = 0u32;
                let mut i = start;
                while i < end {
                    let base = MAX_LPC_ORDER - 1 + i;
                    let pred = fixed_predict(
                        tag,
                        i32::from(win[base]),
                        i32::from(win[base - 1]),
                        i32::from(win[base - 2]),
                    );
                    let u = zigzag_i16((i32::from(win[MAX_LPC_ORDER + i]) - pred) as i16);
                    cand_zz[i] = u;
                    sum += u32::from(u);
                    i += 1;
                }
                cand_sums[sb] = sum;
            }
            sb += 1;
        }
        let cost = score_subblocks(n, sub_count, &sub_zero, &cand_zz, &cand_sums, &mut cand_ks);
        if cost < best_bits {
            best_bits = cost;
            best_tag = tag;
            best_zz[..n].copy_from_slice(&cand_zz[..n]);
            best_ks = cand_ks;
        }
        tag += 1;
    }

    let models = fit_lpc(frame, hann);
    let mut order = 1usize;
    while order <= models.count {
        let coefs = &models.coefs[order - 1];
        let mut cand_sums = [0u32; MAX_SUBBLOCKS];
        sb = 0;
        while sb < sub_count {
            if !sub_zero[sb] {
                let start = sb * BLOCK_LEN;
                let end = (start + BLOCK_LEN).min(n);
                let mut sum = 0u32;
                let mut i = start;
                while i < end {
                    let base = MAX_LPC_ORDER - 1 + i;
                    let mut acc = 0i64;
                    let mut j = 0;
                    while j < order {
                        acc += i64::from(coefs[j]) * i64::from(win[base - j]);
                        j += 1;
                    }
                    let pred = acc >> LPC_SHIFT;
                    let d16 = i64::from(win[MAX_LPC_ORDER + i]).wrapping_sub(pred) as i16;
                    let u = zigzag_i16(d16);
                    cand_zz[i] = u;
                    sum += u32::from(u);
                    i += 1;
                }
                cand_sums[sb] = sum;
            }
            sb += 1;
        }
        let cost = (order as u32) * 16
            + score_subblocks(n, sub_count, &sub_zero, &cand_zz, &cand_sums, &mut cand_ks);
        if cost < best_bits {
            best_bits = cost;
            best_tag = (order + 3) as u32;
            best_coefs = *coefs;
            best_zz[..n].copy_from_slice(&cand_zz[..n]);
            best_ks = cand_ks;
        }
        order += 1;
    }

    writer.write_bits(1, 1);
    writer.write_bits(best_tag, 4);
    if best_tag >= 4 {
        let win_order = (best_tag - 3) as usize;
        let mut j = 0;
        while j < win_order {
            writer.write_bits(u32::from(best_coefs[j] as u16), 16);
            j += 1;
        }
    }
    sb = 0;
    while sb < sub_count {
        if sub_zero[sb] {
            writer.write_bits(0, 1);
        } else {
            let start = sb * BLOCK_LEN;
            let end = (start + BLOCK_LEN).min(n);
            writer.write_bits(1, 1);
            write_rice_block(&frame[start..end], &best_zz[start..end], best_ks[sb], writer);
        }
        sb += 1;
    }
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
            let u = zigzag_i16((s - pred) as i16);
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
    let (best_k, _) = select_rice_k(res, sums[best_order]);
    writer.write_bits(1, 1);
    writer.write_bits(best_order as u32, 2);
    write_rice_block(block, res, best_k, writer);
}

fn select_rice_k(res: &[u16], sum: u32) -> (u32, u32) {
    let n = res.len() as u32;
    let k0 = (sum / n).checked_ilog2().unwrap_or(0);
    let mut best_k = RICE_RAW_K;
    let mut best_cost = n * 16;
    let mut k = k0.saturating_sub(1);
    let k_hi = (k0 + 1).min(RICE_RAW_K - 1);
    while k <= k_hi {
        let cost = rice_cost(res, k);
        if cost < best_cost {
            best_cost = cost;
            best_k = k;
        }
        k += 1;
    }
    (best_k, best_cost)
}

fn write_rice_block(samples: &[i16], res: &[u16], k: u32, writer: &mut BitWriter) {
    writer.write_bits(k, 4);
    if k == RICE_RAW_K {
        for &sample in samples {
            writer.write_bits(u32::from(sample as u16), 16);
        }
        return;
    }
    let mask = (1u32 << k) - 1;
    for &u in res {
        let val = u32::from(u);
        let q = val >> k;
        if q < RICE_ESC {
            writer.write_bits(((1u32 << q) - 1) << 1, q + 1);
            writer.write_bits(val & mask, k);
        } else {
            writer.write_bits((1u32 << RICE_ESC) - 1, RICE_ESC);
            writer.write_bits(val, 16);
        }
    }
}

fn rice_cost(res: &[u16], k: u32) -> u32 {
    let mut total = 0u32;
    let mut i = 0;
    while i < res.len() {
        let q = u32::from(res[i]) >> k;
        total += if q < RICE_ESC { q + 1 + k } else { RICE_ESC + 16 };
        i += 1;
    }
    total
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
