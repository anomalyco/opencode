//! `aarch64` NEON fast path for JSON string unescaping in [`super::fast_env`].
//!
//! Processes 32 bytes per iteration with fixed input stride (eliminating the ~50/50 branch
//! misprediction penalty of 8-byte SWAR on newline- and quote-dense transcripts), compacting out
//! backslash prefixes via a 2 KiB `COMPACT8` `vtbl1_u8` lookup table, tracking 7-bit ASCII
//! cleanliness across strictly in-string bytes so valid UTF-8 verification is skipped when ASCII,
//! and accumulating `\n` / `\r` counts for [`PlainAsciiScan`] in the same pass.
//!
//! The 32-byte vector lane handles `\n` and `\"` directly (rejecting `\\` to the scalar 32-byte
//! chunk fallback so no two backslashes are ever adjacent in the fast path, keeping `prev_bs`
//! unambiguous and preventing `\\"` from masking a closing quote). Any other escape, control
//! character (`< 0x20`), or unescaped closing `"` drops cleanly into the scalar handler with
//! identical semantics to [`super::fast_env`]'s pure-safe SWAR fallback.

use std::arch::aarch64::{
    uint8x16_t, vaddq_u8, vaddvq_u8, vandq_u8, vbicq_u8, vbslq_u8, vceqq_u8, vcltq_u8, vdupq_n_u8,
    vextq_u8, vget_high_u8, vget_low_u8, vgetq_lane_u32, vgetq_lane_u8, vld1_u8, vld1q_u8,
    vmaxvq_u32, vmaxvq_u8, vorrq_u8, vpaddq_u8, vreinterpretq_u32_u8, vst1_u8, vtbl1_u8,
};

use super::fast_env::{decode_escape, skip_ws};
use crate::model::tool::PlainAsciiScan;

/// Per-byte compaction shuffle indices for an 8-byte lane: bit `k` set in the index means drop
/// lane `k` (a backslash prefix already resolved onto its following byte).
const COMPACT8: [[u8; 8]; 256] = {
    let mut table = [[0_u8; 8]; 256];
    let mut mask = 0_usize;
    while mask < 256 {
        let mut out = 0_usize;
        let mut lane = 0_usize;
        while lane < 8 {
            if (mask & (1 << lane)) == 0 {
                table[mask][out] = lane as u8;
                out += 1;
            }
            lane += 1;
        }
        mask += 1;
    }
    table
};

/// Lane bit weights mapping each 8-byte half of a `uint8x16_t` mask to a compact byte via `vpaddq`.
const BIT_WEIGHTS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];

struct ScanDone {
    consumed: usize,
    written: usize,
    is_ascii: bool,
    has_cr: bool,
    lf: usize,
}

/// Unescapes a JSON string starting at the opening `"` into `scratch`, returning the validated
/// `&str` slice and optional [`PlainAsciiScan`] when `TRACK_FACTS` is true.
pub(super) fn unescape_str_into<'s, const TRACK_FACTS: bool>(
    bytes: &[u8],
    pos: &mut usize,
    scratch: &'s mut Vec<u8>,
) -> Option<(&'s str, Option<PlainAsciiScan>)> {
    skip_ws(bytes, pos);
    if *bytes.get(*pos)? != b'"' {
        return None;
    }
    let src = &bytes[*pos + 1..];
    let n = src.len();
    if scratch.len() < n {
        scratch.resize(n, 0);
    }
    // `scan_neon` keeps all raw-pointer writes strictly inside `&mut scratch[..n]` and finishes
    // before `scratch` is reborrowed as `&[u8]` below.
    // SAFETY: This module is gated on `cfg(all(target_arch = "aarch64", target_endian = "little",
    // target_feature = "neon"))`, so the `neon` target feature is enabled at compile time.
    #[allow(unsafe_code)]
    let done = unsafe { scan_neon::<TRACK_FACTS>(src, &mut scratch[..n]) }?;
    *pos += 1 + done.consumed;
    let out = &scratch[..done.written];
    let text = if done.is_ascii {
        // SAFETY: `scan_neon` sets `is_ascii` only when every byte written into `scratch[..written]`
        // came from a fast-path/scalar byte strictly `< 0x80` (verified via bitwise OR `hi_v`/`hi`)
        // or `decode_escape` (whose outputs are all `<= 0x5c`). All 7-bit ASCII is valid UTF-8.
        #[allow(unsafe_code)]
        unsafe {
            std::str::from_utf8_unchecked(out)
        }
    } else {
        std::str::from_utf8(out).ok()?
    };
    let pre = (TRACK_FACTS && !done.has_cr && done.is_ascii)
        .then_some(PlainAsciiScan { lf_count: done.lf });
    Some((text, pre))
}

#[target_feature(enable = "neon")]
#[allow(unsafe_code)]
fn scan_neon<const TRACK_FACTS: bool>(src: &[u8], dst: &mut [u8]) -> Option<ScanDone> {
    let n = src.len();
    debug_assert!(dst.len() >= n);
    let mut i = 0_usize;
    let mut w = 0_usize;
    let mut lf = 0_usize;
    let mut has_cr = false;
    let mut hi_s = 0_u8;

    let v_bs = vdupq_n_u8(b'\\');
    let v_qt = vdupq_n_u8(b'"');
    let v_sp = vdupq_n_u8(0x20);
    let v_n = vdupq_n_u8(b'n');
    let v_lf = vdupq_n_u8(b'\n');
    // SAFETY: `BIT_WEIGHTS` is a 16-byte static array; NEON is mandatory on `aarch64`.
    let bit_mask: uint8x16_t = unsafe { vld1q_u8(BIT_WEIGHTS.as_ptr()) };
    let mut hi_v = vdupq_n_u8(0);
    // `prev_bs` lane 15 is `0xff` iff the previous fast-path iteration ended with an unescaped `\`
    // at `src[i - 1]` (so `src[i]` is guaranteed to be `b'n'` or `b'"'` and `w <= i - 1`).
    let mut prev_bs = vdupq_n_u8(0);
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();
    let ct = COMPACT8.as_ptr();

    // `i + 33 <= n` guarantees `src[i..i + 33]` is readable (`v0`, `v1`, `vn1`) and, because the
    // loop maintains `w <= i` (unescaping never expands), `dst[w..w + 32]` is writable.
    while i + 33 <= n {
        // SAFETY: `i + 33 <= n == src.len()`, so offsets `i..i+16`, `i+16..i+32`, and `i+17..i+33`
        // lie strictly inside `src`.
        let (v0, v1, vn1) = unsafe {
            (
                vld1q_u8(sp.add(i)),
                vld1q_u8(sp.add(i + 16)),
                vld1q_u8(sp.add(i + 17)),
            )
        };
        let vn0 = vextq_u8::<1>(v0, v1);
        let bs0 = vceqq_u8(v0, v_bs);
        let bs1 = vceqq_u8(v1, v_bs);
        let ab0 = vextq_u8::<15>(prev_bs, bs0);
        let ab1 = vextq_u8::<15>(bs0, bs1);
        let is_n0 = vceqq_u8(vn0, v_n);
        let is_n1 = vceqq_u8(vn1, v_n);
        let ok0 = vorrq_u8(is_n0, vceqq_u8(vn0, v_qt));
        let ok1 = vorrq_u8(is_n1, vceqq_u8(vn1, v_qt));
        let q0 = vbicq_u8(vceqq_u8(v0, v_qt), ab0);
        let q1 = vbicq_u8(vceqq_u8(v1, v_qt), ab1);
        let bad0 = vorrq_u8(vorrq_u8(q0, vcltq_u8(v0, v_sp)), vbicq_u8(bs0, ok0));
        let bad1 = vorrq_u8(vorrq_u8(q1, vcltq_u8(v1, v_sp)), vbicq_u8(bs1, ok1));

        if vmaxvq_u32(vreinterpretq_u32_u8(vorrq_u8(bad0, bad1))) != 0 {
            if vgetq_lane_u8::<15>(prev_bs) != 0 {
                // SAFETY: `i < n` and `w <= i - 1 < dst.len()`; previous iteration verified
                // `src[i]` is `b'n'` or `b'"'` (and already counted `lf` if `b'n'`).
                unsafe {
                    *dp.add(w) = if *sp.add(i) == b'n' { b'\n' } else { b'"' };
                }
                w += 1;
                i += 1;
                prev_bs = vdupq_n_u8(0);
                continue;
            }
            let end = i + 32;
            while i < end {
                // SAFETY: `i < end = old_i + 32 <= n - 1`, so `i` and `i + 1` are inside `src`,
                // and `w <= i < dst.len()`.
                let b = unsafe { *sp.add(i) };
                if b == b'"' {
                    return Some(ScanDone {
                        consumed: i + 1,
                        written: w,
                        is_ascii: (hi_s | vmaxvq_u8(hi_v)) < 0x80,
                        has_cr,
                        lf,
                    });
                }
                if b < 0x20 {
                    return None;
                }
                if b == b'\\' {
                    // SAFETY: `i + 1 <= end <= n - 1 < src.len()`.
                    let esc = unsafe { *sp.add(i + 1) };
                    let dec = decode_escape(esc)?;
                    // SAFETY: `w <= i < dst.len()`.
                    unsafe { *dp.add(w) = dec };
                    if TRACK_FACTS {
                        lf += usize::from(esc == b'n');
                        has_cr |= esc == b'r';
                    }
                    i += 2;
                    w += 1;
                } else {
                    hi_s |= b;
                    // SAFETY: `w <= i < dst.len()`.
                    unsafe { *dp.add(w) = b };
                    i += 1;
                    w += 1;
                }
            }
            continue;
        }

        // Accumulate `hi_v` only after `bad == 0` so bytes past a closing `"` are never mixed in.
        hi_v = vorrq_u8(hi_v, vorrq_u8(v0, v1));
        let r0 = vbslq_u8(vandq_u8(ab0, vceqq_u8(v0, v_n)), v_lf, v0);
        let r1 = vbslq_u8(vandq_u8(ab1, vceqq_u8(v1, v_n)), v_lf, v1);
        prev_bs = bs1;

        let p1 = vpaddq_u8(vandq_u8(bs0, bit_mask), vandq_u8(bs1, bit_mask));
        let p2 = vpaddq_u8(p1, p1);
        let mask4 = vgetq_lane_u32::<0>(vreinterpretq_u32_u8(vpaddq_u8(p2, p2)));
        let m0 = (mask4 & 0xff) as usize;
        let m1 = ((mask4 >> 8) & 0xff) as usize;
        let m2 = ((mask4 >> 16) & 0xff) as usize;
        let m3 = (mask4 >> 24) as usize;
        let o1 = w + 8 - m0.count_ones() as usize;
        let o2 = o1 + 8 - m1.count_ones() as usize;
        let o3 = o2 + 8 - m2.count_ones() as usize;
        let o4 = o3 + 8 - m3.count_ones() as usize;

        // SAFETY: `m0..=m3 < 256` index into `COMPACT8`, and `o3 + 8 <= w + 32 <= i + 32 < n <= dst.len()`.
        // Each overlapping 8-byte store's slack tail is overwritten by the following store or lies
        // past `done.written`.
        unsafe {
            vst1_u8(dp.add(w), vtbl1_u8(vget_low_u8(r0), vld1_u8((*ct.add(m0)).as_ptr())));
            vst1_u8(dp.add(o1), vtbl1_u8(vget_high_u8(r0), vld1_u8((*ct.add(m1)).as_ptr())));
            vst1_u8(dp.add(o2), vtbl1_u8(vget_low_u8(r1), vld1_u8((*ct.add(m2)).as_ptr())));
            vst1_u8(dp.add(o3), vtbl1_u8(vget_high_u8(r1), vld1_u8((*ct.add(m3)).as_ptr())));
        }
        if TRACK_FACTS {
            let nb = vaddq_u8(vandq_u8(bs0, is_n0), vandq_u8(bs1, is_n1));
            // Each lane of `nb` is `0`, `0xff` (`-1`), or `0xfe` (`-2`), so the sum of 16 lanes is
            // `-k` mod 256 with `0 <= k <= 32`.
            lf += 0_u8.wrapping_sub(vaddvq_u8(nb)) as usize;
        }
        w = o4;
        i += 32;
    }

    if vgetq_lane_u8::<15>(prev_bs) != 0 {
        // SAFETY: `prev_bs` is nonzero only after a fast-path iteration where `old_i + 33 <= n`, so
        // `i = old_i + 32 < n` and `w <= i - 1 < dst.len()`.
        unsafe {
            *dp.add(w) = if *sp.add(i) == b'n' { b'\n' } else { b'"' };
        }
        w += 1;
        i += 1;
    }

    let mut hi = hi_s | vmaxvq_u8(hi_v);
    while i < n {
        let b = src[i];
        if b == b'"' {
            return Some(ScanDone {
                consumed: i + 1,
                written: w,
                is_ascii: hi < 0x80,
                has_cr,
                lf,
            });
        }
        if b < 0x20 {
            return None;
        }
        if b == b'\\' {
            let esc = *src.get(i + 1)?;
            dst[w] = decode_escape(esc)?;
            if TRACK_FACTS {
                lf += usize::from(esc == b'n');
                has_cr |= esc == b'r';
            }
            i += 2;
            w += 1;
        } else {
            hi |= b;
            dst[w] = b;
            i += 1;
            w += 1;
        }
    }
    None
}
