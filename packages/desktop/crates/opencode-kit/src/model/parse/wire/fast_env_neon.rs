//! `aarch64` NEON fast path for JSON string unescaping in [`super::fast_env`].
//!
//! Processes 64 bytes per iteration with fixed input stride (eliminating branch mispredictions on
//! newline- and quote-dense transcripts), compacting out backslash prefixes via a 2 KiB `COMPACT8`
//! `vtbl1_u8` lookup table paired with a 256-byte `LEN8` output-length table (avoiding per-lane
//! GPR↔NEON `count_ones` round-trips).
//!
//! The primary hot loop assumes printable ASCII (`0x20..=0x7f`, checked in one signed `vcltq_s8`
//! per 16 bytes) with only `\n` escapes, so unescaped bytes need no separate `hi_v` accumulation
//! and newline count is simply `64 - written`. Any chunk containing `\"` or valid non-ASCII UTF-8
//! drops into [`scan_quote_utf8_loop`] (a `#[cold]` 64-byte SIMD loop that stays fast on
//! quote-heavy JSON and UTF-8 transcripts without inflating the primary loop's register pressure).
//! Rejecting `\\` in both SIMD loops guarantees no two backslashes are ever adjacent, keeping
//! `prev_bs` unambiguous across 64-byte boundaries. Any other escape, control byte (`< 0x20`), or
//! unescaped closing `"` drops cleanly into the scalar handler with identical semantics to
//! [`super::fast_env`]'s pure-safe SWAR fallback.

use std::arch::aarch64::{
    uint8x16_t, vaddq_u8, vaddvq_u8, vandq_u8, vbicq_u8, vbslq_u8, vceqq_u8, vcltq_s8, vcltq_u8,
    vdupq_n_s8, vdupq_n_u8, vextq_u8, vget_high_u8, vget_low_u8, vgetq_lane_u64, vgetq_lane_u8,
    vld1_u8, vld1q_u8, vmaxvq_u32, vmaxvq_u8, vorrq_u8, vpaddq_u8, vreinterpretq_s8_u8,
    vreinterpretq_u32_u8, vreinterpretq_u64_u8, vst1_u8, vtbl1_u8,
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

/// Surviving byte count (`8 - popcount(mask)`) for each 8-byte compaction mask in [`COMPACT8`].
const LEN8: [u8; 256] = {
    let mut table = [0_u8; 256];
    let mut mask = 0_usize;
    while mask < 256 {
        table[mask] = (8 - mask.count_ones()) as u8;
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
        // came from a fast-path/scalar byte strictly `< 0x80` (verified via signed `vcltq_s8`,
        // `vmaxvq_u8 < 0x80`, or `hi_s < 0x80`) or `decode_escape` (whose outputs are `<= 0x5c`).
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

/// Compacts 64 bytes `(r0..=r3)` by dropping lanes set in `(bs0..=bs3)`, writes them starting at
/// `dp.add(w)` via overlapping 8-byte stores, and returns the exact number of bytes written (`0..=64`).
///
/// # Safety
/// Caller must ensure `dp` is valid for writes across `w..w + 64`.
#[inline]
#[target_feature(enable = "neon")]
#[allow(unsafe_code, clippy::too_many_arguments)]
unsafe fn compact_write_64(
    dp: *mut u8,
    w: usize,
    r0: uint8x16_t,
    r1: uint8x16_t,
    r2: uint8x16_t,
    r3: uint8x16_t,
    bs0: uint8x16_t,
    bs1: uint8x16_t,
    bs2: uint8x16_t,
    bs3: uint8x16_t,
    bm: uint8x16_t,
) -> usize {
    let p01 = vpaddq_u8(vandq_u8(bs0, bm), vandq_u8(bs1, bm));
    let p23 = vpaddq_u8(vandq_u8(bs2, bm), vandq_u8(bs3, bm));
    let p = vpaddq_u8(p01, p23);
    let m = vgetq_lane_u64::<0>(vreinterpretq_u64_u8(vpaddq_u8(p, p)));
    let m0 = (m & 0xff) as usize;
    let m1 = ((m >> 8) & 0xff) as usize;
    let m2 = ((m >> 16) & 0xff) as usize;
    let m3 = ((m >> 24) & 0xff) as usize;
    let m4 = ((m >> 32) & 0xff) as usize;
    let m5 = ((m >> 40) & 0xff) as usize;
    let m6 = ((m >> 48) & 0xff) as usize;
    let m7 = (m >> 56) as usize;
    let ct = COMPACT8.as_ptr();
    let lt = LEN8.as_ptr();
    // SAFETY: `m0..=m7 < 256` index `LEN8` and `COMPACT8`. Each `l_k <= 8`, so the furthest
    // 8-byte store ends at `w + l0..=l6 + 8 <= w + 64`, within the caller's writable range.
    unsafe {
        let l0 = *lt.add(m0) as usize;
        let l1 = *lt.add(m1) as usize;
        let l2 = *lt.add(m2) as usize;
        let l3 = *lt.add(m3) as usize;
        let l4 = *lt.add(m4) as usize;
        let l5 = *lt.add(m5) as usize;
        let l6 = *lt.add(m6) as usize;
        let l7 = *lt.add(m7) as usize;
        let l01 = l0 + l1;
        let l23 = l2 + l3;
        let l45 = l4 + l5;
        let l67 = l6 + l7;
        vst1_u8(dp.add(w), vtbl1_u8(vget_low_u8(r0), vld1_u8((*ct.add(m0)).as_ptr())));
        vst1_u8(dp.add(w + l0), vtbl1_u8(vget_high_u8(r0), vld1_u8((*ct.add(m1)).as_ptr())));
        vst1_u8(dp.add(w + l01), vtbl1_u8(vget_low_u8(r1), vld1_u8((*ct.add(m2)).as_ptr())));
        vst1_u8(dp.add(w + l01 + l2), vtbl1_u8(vget_high_u8(r1), vld1_u8((*ct.add(m3)).as_ptr())));
        let w2 = w + l01 + l23;
        vst1_u8(dp.add(w2), vtbl1_u8(vget_low_u8(r2), vld1_u8((*ct.add(m4)).as_ptr())));
        vst1_u8(dp.add(w2 + l4), vtbl1_u8(vget_high_u8(r2), vld1_u8((*ct.add(m5)).as_ptr())));
        vst1_u8(dp.add(w2 + l45), vtbl1_u8(vget_low_u8(r3), vld1_u8((*ct.add(m6)).as_ptr())));
        vst1_u8(dp.add(w2 + l45 + l6), vtbl1_u8(vget_high_u8(r3), vld1_u8((*ct.add(m7)).as_ptr())));
        l01 + l23 + l45 + l67
    }
}

/// Secondary 64-byte SIMD loop handling chunks containing escaped `\"` or non-ASCII UTF-8 bytes.
/// Runs until a chunk hits an unsupported escape/control/closing `"`, a clean ASCII `\n`-only chunk
/// completes, or fewer than 64 bytes remain; returns `true` iff at least one 64-byte chunk advanced.
///
/// # Safety
/// Caller must ensure `sp` is readable for `n` bytes, `dp` is writable for `n` bytes, `*w <= *i <= n`,
/// and if lane 15 of `*prev_bs` is nonzero then `src[*i - 1]` is an unescaped `\` already dropped
/// and counted as `+1` in `*lf` (when `TRACK_FACTS` is true).
#[cold]
#[inline(never)]
#[target_feature(enable = "neon")]
#[allow(unsafe_code, clippy::too_many_arguments)]
unsafe fn scan_quote_utf8_loop<const TRACK_FACTS: bool>(
    sp: *const u8,
    dp: *mut u8,
    n: usize,
    i: &mut usize,
    w: &mut usize,
    lf: &mut usize,
    is_ascii: &mut bool,
    prev_bs: &mut uint8x16_t,
) -> bool {
    let v_bs = vdupq_n_u8(b'\\');
    let v_qt = vdupq_n_u8(b'"');
    let v_n = vdupq_n_u8(b'n');
    let v_lf = vdupq_n_u8(b'\n');
    let v_sp = vdupq_n_u8(0x20);
    // SAFETY: `BIT_WEIGHTS` is a 16-byte static array.
    let bm = unsafe { vld1q_u8(BIT_WEIGHTS.as_ptr()) };
    let mut ii = *i;
    let mut ww = *w;
    let mut cur_lf = *lf;
    let mut pb = *prev_bs;
    let mut handled_any = false;

    while ii + 64 <= n {
        // SAFETY: `ii + 64 <= n`, so `sp[ii..ii + 64]` is readable.
        let (v0, v1, v2, v3) = unsafe {
            (
                vld1q_u8(sp.add(ii)),
                vld1q_u8(sp.add(ii + 16)),
                vld1q_u8(sp.add(ii + 32)),
                vld1q_u8(sp.add(ii + 48)),
            )
        };
        let bs0 = vceqq_u8(v0, v_bs);
        let bs1 = vceqq_u8(v1, v_bs);
        let bs2 = vceqq_u8(v2, v_bs);
        let bs3 = vceqq_u8(v3, v_bs);
        let ab0 = vextq_u8::<15>(pb, bs0);
        let ab1 = vextq_u8::<15>(bs0, bs1);
        let ab2 = vextq_u8::<15>(bs1, bs2);
        let ab3 = vextq_u8::<15>(bs2, bs3);
        let qt0 = vceqq_u8(v0, v_qt);
        let qt1 = vceqq_u8(v1, v_qt);
        let qt2 = vceqq_u8(v2, v_qt);
        let qt3 = vceqq_u8(v3, v_qt);
        let n0 = vceqq_u8(v0, v_n);
        let n1 = vceqq_u8(v1, v_n);
        let n2 = vceqq_u8(v2, v_n);
        let n3 = vceqq_u8(v3, v_n);
        let bad01 = vorrq_u8(
            vorrq_u8(vorrq_u8(vbicq_u8(qt0, ab0), vcltq_u8(v0, v_sp)), vbicq_u8(ab0, vorrq_u8(n0, qt0))),
            vorrq_u8(vorrq_u8(vbicq_u8(qt1, ab1), vcltq_u8(v1, v_sp)), vbicq_u8(ab1, vorrq_u8(n1, qt1))),
        );
        let bad23 = vorrq_u8(
            vorrq_u8(vorrq_u8(vbicq_u8(qt2, ab2), vcltq_u8(v2, v_sp)), vbicq_u8(ab2, vorrq_u8(n2, qt2))),
            vorrq_u8(vorrq_u8(vbicq_u8(qt3, ab3), vcltq_u8(v3, v_sp)), vbicq_u8(ab3, vorrq_u8(n3, qt3))),
        );
        if vmaxvq_u32(vreinterpretq_u32_u8(vorrq_u8(bad01, bad23))) != 0 {
            *i = ii;
            *w = ww;
            *lf = cur_lf;
            *prev_bs = pb;
            return handled_any;
        }
        let or_v = vorrq_u8(vorrq_u8(v0, v1), vorrq_u8(v2, v3));
        let non_ascii = vmaxvq_u8(or_v) >= 0x80;
        if non_ascii {
            *is_ascii = false;
        }
        let r0 = vbslq_u8(vandq_u8(ab0, n0), v_lf, v0);
        let r1 = vbslq_u8(vandq_u8(ab1, n1), v_lf, v1);
        let r2 = vbslq_u8(vandq_u8(ab2, n2), v_lf, v2);
        let r3 = vbslq_u8(vandq_u8(ab3, n3), v_lf, v3);
        pb = bs3;
        // SAFETY: `ww <= ii` and `ii + 64 <= n`, so `dp[ww..ww + 64]` is writable.
        let written = unsafe { compact_write_64(dp, ww, r0, r1, r2, r3, bs0, bs1, bs2, bs3, bm) };
        let qt_sum = vaddq_u8(vaddq_u8(qt0, qt1), vaddq_u8(qt2, qt3));
        let qt_count = 0_u8.wrapping_sub(vaddvq_u8(qt_sum)) as usize;
        if TRACK_FACTS {
            // Every `"` in lanes `0..64` follows an unescaped `\` from `pb` lane 15 or `bs`
            // lanes `0..63`, so `cur_lf + (64 - written) >= qt_count` (and `>= 1` if `bs3[15] != 0`).
            // Add before subtracting because `64 - written` alone can be `0` when `\"` crosses in.
            cur_lf = cur_lf + (64 - written) - qt_count;
        }
        ww += written;
        ii += 64;
        handled_any = true;
        if !non_ascii && qt_count == 0 {
            break;
        }
    }
    *i = ii;
    *w = ww;
    *lf = cur_lf;
    *prev_bs = pb;
    handled_any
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
    let mut is_ascii = true;
    let mut hi_s = 0_u8;

    let v_bs = vdupq_n_u8(b'\\');
    let v_qt = vdupq_n_u8(b'"');
    let v_n = vdupq_n_u8(b'n');
    let v_lf = vdupq_n_u8(b'\n');
    let v_sp_s = vdupq_n_s8(0x20);
    // SAFETY: `BIT_WEIGHTS` is a 16-byte static array; NEON is mandatory on `aarch64`.
    let bm = unsafe { vld1q_u8(BIT_WEIGHTS.as_ptr()) };
    // Lane 15 is `0xff` iff the prior SIMD chunk ended with an unescaped `\` at `src[i - 1]`
    // already dropped (so `w <= i - 1` and, when `TRACK_FACTS`, `lf` already includes `+1` for it).
    let mut prev_bs = vdupq_n_u8(0);
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();

    while i + 64 <= n {
        // SAFETY: `i + 64 <= n == src.len()`, so `src[i..i + 64]` is readable.
        let (v0, v1, v2, v3) = unsafe {
            (
                vld1q_u8(sp.add(i)),
                vld1q_u8(sp.add(i + 16)),
                vld1q_u8(sp.add(i + 32)),
                vld1q_u8(sp.add(i + 48)),
            )
        };
        let bs0 = vceqq_u8(v0, v_bs);
        let bs1 = vceqq_u8(v1, v_bs);
        let bs2 = vceqq_u8(v2, v_bs);
        let bs3 = vceqq_u8(v3, v_bs);
        let ab0 = vextq_u8::<15>(prev_bs, bs0);
        let ab1 = vextq_u8::<15>(bs0, bs1);
        let ab2 = vextq_u8::<15>(bs1, bs2);
        let ab3 = vextq_u8::<15>(bs2, bs3);
        // Signed `< 0x20` flags both ASCII control bytes (`0x00..=0x1f`) and non-ASCII (`0x80..=0xff`).
        let bad01 = vorrq_u8(
            vorrq_u8(
                vorrq_u8(vceqq_u8(v0, v_qt), vcltq_s8(vreinterpretq_s8_u8(v0), v_sp_s)),
                vbicq_u8(ab0, vceqq_u8(v0, v_n)),
            ),
            vorrq_u8(
                vorrq_u8(vceqq_u8(v1, v_qt), vcltq_s8(vreinterpretq_s8_u8(v1), v_sp_s)),
                vbicq_u8(ab1, vceqq_u8(v1, v_n)),
            ),
        );
        let bad23 = vorrq_u8(
            vorrq_u8(
                vorrq_u8(vceqq_u8(v2, v_qt), vcltq_s8(vreinterpretq_s8_u8(v2), v_sp_s)),
                vbicq_u8(ab2, vceqq_u8(v2, v_n)),
            ),
            vorrq_u8(
                vorrq_u8(vceqq_u8(v3, v_qt), vcltq_s8(vreinterpretq_s8_u8(v3), v_sp_s)),
                vbicq_u8(ab3, vceqq_u8(v3, v_n)),
            ),
        );
        if vmaxvq_u32(vreinterpretq_u32_u8(vorrq_u8(bad01, bad23))) != 0 {
            // SAFETY: `i + 64 <= n`, `w <= i`, and `prev_bs` satisfies the loop invariant.
            if unsafe {
                scan_quote_utf8_loop::<TRACK_FACTS>(
                    sp,
                    dp,
                    n,
                    &mut i,
                    &mut w,
                    &mut lf,
                    &mut is_ascii,
                    &mut prev_bs,
                )
            } {
                continue;
            }
            if vgetq_lane_u8::<15>(prev_bs) != 0 {
                // SAFETY: `i < n` and `w <= i - 1 < dst.len()`.
                let esc = unsafe { *sp.add(i) };
                let dec = decode_escape(esc)?;
                // SAFETY: `w <= i - 1 < dst.len()`.
                unsafe { *dp.add(w) = dec };
                if TRACK_FACTS {
                    if esc != b'n' {
                        debug_assert!(lf >= 1);
                        lf -= 1;
                    }
                    has_cr |= esc == b'r';
                }
                w += 1;
                i += 1;
                prev_bs = vdupq_n_u8(0);
                continue;
            }
            let end = i + 64;
            while i < end {
                // SAFETY: `i < end = old_i + 64 <= n` and `w <= i < dst.len()`.
                let b = unsafe { *sp.add(i) };
                if b == b'"' {
                    return Some(ScanDone {
                        consumed: i + 1,
                        written: w,
                        is_ascii: is_ascii && hi_s < 0x80,
                        has_cr,
                        lf,
                    });
                }
                if b < 0x20 {
                    return None;
                }
                if b == b'\\' {
                    if i + 1 >= n {
                        return None;
                    }
                    // SAFETY: `i + 1 < n == src.len()` and `w <= i < dst.len()`.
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

        let r0 = vbslq_u8(ab0, v_lf, v0);
        let r1 = vbslq_u8(ab1, v_lf, v1);
        let r2 = vbslq_u8(ab2, v_lf, v2);
        let r3 = vbslq_u8(ab3, v_lf, v3);
        prev_bs = bs3;
        // SAFETY: `w <= i` and `i + 64 <= n`, so `dp[w..w + 64]` is writable.
        let written = unsafe { compact_write_64(dp, w, r0, r1, r2, r3, bs0, bs1, bs2, bs3, bm) };
        if TRACK_FACTS {
            lf += 64 - written;
        }
        w += written;
        i += 64;
    }

    if vgetq_lane_u8::<15>(prev_bs) != 0 {
        let esc = *src.get(i)?;
        dst[w] = decode_escape(esc)?;
        if TRACK_FACTS {
            if esc != b'n' {
                debug_assert!(lf >= 1);
                lf -= 1;
            }
            has_cr |= esc == b'r';
        }
        w += 1;
        i += 1;
    }

    while i < n {
        let b = src[i];
        if b == b'"' {
            return Some(ScanDone {
                consumed: i + 1,
                written: w,
                is_ascii: is_ascii && hi_s < 0x80,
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
            hi_s |= b;
            dst[w] = b;
            i += 1;
            w += 1;
        }
    }
    None
}
