//! Pure-`core` `const fn` RFC 1951 raw DEFLATE (fixed Huffman, `BTYPE = 01`) block packer for cold
//! embedded release payloads and build-script asset tables.
//!
//! Splits input into `64 KiB` sync-flushed blocks (`BLOCK_LEN`), allowing each block in
//! `opencode_kit::pack_raw_deflate!` (or multi-file tables such as `AUTHOR_FILES`) to evaluate
//! under its own CTFE `long_running_const_eval` counter while warming the `32 KiB` lookback window
//! across block boundaries. Non-final blocks append an empty stored block (`BTYPE = 00`,
//! `00 00 FF FF`) to byte-align the stream without resetting the sliding window so callers decode
//! the concatenated output in one `decompress_raw_limit` call.
//!
//! Kept free of `std`, external crate imports, and `crate::` paths so build scripts (such as
//! `crates/opencode-ui/build_themes.rs`) can include it directly via `#[path]` without extra
//! `[build-dependencies]`.

#![forbid(unsafe_code)]

/// Uncompressed bytes encoded per sync-flushed DEFLATE block (`64 KiB`).
pub const BLOCK_LEN: usize = 65_536;
/// Worst-case output bytes per block: 3-bit header + 9-bit literals + 7-bit EOB + 3-bit empty
/// stored block + 7-bit pad + 4-byte `LEN`/`NLEN`.
pub const MAX_BLOCK_OUT: usize = BLOCK_LEN * 9 / 8 + 16;
/// Maximum LZ77 lookback distance (`32 KiB`).
pub const MAX_DIST: usize = 32_768;
/// Hash-table bucket count (`16,384` buckets).
pub const HASH_SIZE: usize = 1 << HASH_BITS;
/// Associativity of each LZ77 hash bucket.
pub const WAYS: usize = 4;
/// Sentinel entry for an unoccupied hash-table slot.
pub const EMPTY: u32 = u32::MAX;

const MAX_MATCH: usize = 258;
const HASH_BITS: u32 = 14;
const HASH_MASK: u32 = HASH_SIZE as u32 - 1;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

const LEN_CODE: [u8; 256] = {
    let mut lut = [0; 256];
    let mut code = 0;
    while code < 29 {
        let base = (LEN_BASE[code] - 3) as usize;
        let span = 1usize << LEN_EXTRA[code];
        let mut k = 0;
        while k < span && base + k < 256 {
            lut[base + k] = code as u8;
            k += 1;
        }
        code += 1;
    }
    lut
};

const DIST_CODE: [u8; 512] = {
    let mut lut = [0; 512];
    let mut code = 0;
    while code < 30 {
        let base = (DIST_BASE[code] - 1) as usize;
        let span = 1usize << DIST_EXTRA[code];
        if base < 256 {
            let mut k = 0;
            while k < span {
                lut[base + k] = code as u8;
                k += 1;
            }
        } else {
            let start = 256 + (base >> 7);
            let count = span >> 7;
            let mut k = 0;
            while k < count {
                lut[start + k] = code as u8;
                k += 1;
            }
        }
        code += 1;
    }
    lut
};

const LIT_CODE: [u16; 256] = {
    let mut lut = [0; 256];
    let mut i = 0;
    while i < 144 {
        lut[i] = (0x30 + i as u8).reverse_bits() as u16;
        i += 1;
    }
    while i < 256 {
        lut[i] = (0x190 + (i - 144) as u16).reverse_bits() >> 7;
        i += 1;
    }
    lut
};

const LIT_BITS: [u8; 256] = {
    let mut lut = [8; 256];
    let mut i = 144;
    while i < 256 {
        lut[i] = 9;
        i += 1;
    }
    lut
};

// Bit-reversed fixed Huffman codes for symbols 256..=285 (index `sym - 256`).
const SYM_CODE: [u8; 30] = {
    let mut lut = [0; 30];
    let mut i = 0;
    while i < 24 {
        lut[i] = (i as u8).reverse_bits() >> 1;
        i += 1;
    }
    while i < 30 {
        lut[i] = (0xC0 + (i - 24) as u8).reverse_bits();
        i += 1;
    }
    lut
};

const SYM_BITS: [u8; 30] = {
    let mut lut = [7; 30];
    let mut i = 24;
    while i < 30 {
        lut[i] = 8;
        i += 1;
    }
    lut
};

const DIST_REV: [u8; 30] = {
    let mut lut = [0; 30];
    let mut i = 0;
    while i < 30 {
        lut[i] = (i as u8).reverse_bits() >> 3;
        i += 1;
    }
    lut
};

/// Fixed-capacity buffer holding one packed RFC 1951 block (used in `const` evaluation).
pub struct BlockBuf {
    pub bytes: [u8; MAX_BLOCK_OUT],
    pub len: usize,
}

impl BlockBuf {
    /// Empty block buffer returned for unused trailing block slots.
    pub const EMPTY: Self = Self { bytes: [0; MAX_BLOCK_OUT], len: 0 };
}

macro_rules! hash4 {
    ($b0:expr, $b1:expr, $b2:expr, $b3:expr) => {{
        let mut v = $b0 as u32
            | (($b1 as u32) << 8)
            | (($b2 as u32) << 16)
            | (($b3 as u32) << 24);
        v ^= v >> 13;
        v ^= v << 7;
        v ^= v >> 11;
        (v & HASH_MASK) as usize
    }};
}

/// Packs one `64 KiB` sync-flushed chunk of `raw` with up to `32 KiB` of prior lookback into
/// `out`, using a caller-supplied hash table `tab` pre-filled with [`EMPTY`].
///
/// Runtime callers (such as build scripts at `-O0`) should heap-allocate `tab` and `out` and call
/// this function instead of [`pack_slice_block`] to keep thread stack usage small on Windows.
pub const fn pack_slice_block_into(
    raw: &[u8],
    index: usize,
    tab: &mut [[u32; WAYS]],
    out: &mut [u8],
) -> usize {
    let raw_len = raw.len();
    let num_blocks = if raw_len == 0 { 1 } else { raw_len.div_ceil(BLOCK_LEN) };
    if index >= num_blocks {
        return 0;
    }
    let start = index * BLOCK_LEN;
    let end = if raw_len - start < BLOCK_LEN { raw_len } else { start + BLOCK_LEN };
    let win_start = start.saturating_sub(MAX_DIST);
    let (_, tail) = raw.split_at(win_start);
    let (slice, _) = tail.split_at(end - win_start);
    pack_window_into(slice, start - win_start, end == raw_len, tab, out)
}

/// Packs one `64 KiB` sync-flushed chunk of `raw` with up to `32 KiB` of prior lookback, returning
/// [`BlockBuf::EMPTY`] when `index` is past the final block.
pub const fn pack_slice_block(raw: &[u8], index: usize) -> BlockBuf {
    let raw_len = raw.len();
    let num_blocks = if raw_len == 0 { 1 } else { raw_len.div_ceil(BLOCK_LEN) };
    if index >= num_blocks {
        return BlockBuf::EMPTY;
    }
    let mut out = [0; MAX_BLOCK_OUT];
    let mut tab = [[EMPTY; WAYS]; HASH_SIZE];
    let len = pack_slice_block_into(raw, index, &mut tab, &mut out);
    BlockBuf { bytes: out, len }
}

/// Packs `win[prefix_len..]` as one fixed-Huffman block, warming the hash table from
/// `win[..prefix_len]` (used by multi-file compile-time packers).
pub const fn pack_window(win: &[u8], prefix_len: usize, is_final: bool) -> BlockBuf {
    let mut out = [0; MAX_BLOCK_OUT];
    let mut tab = [[EMPTY; WAYS]; HASH_SIZE];
    let len = pack_window_into(win, prefix_len, is_final, &mut tab, &mut out);
    BlockBuf { bytes: out, len }
}

/// Packs `win[prefix_len..]` into `out` using a caller-supplied hash table `tab` of length
/// [`HASH_SIZE`] pre-filled with [`EMPTY`]. Returns the encoded byte count.
pub const fn pack_window_into(
    win: &[u8],
    prefix_len: usize,
    is_final: bool,
    tab: &mut [[u32; WAYS]],
    out: &mut [u8],
) -> usize {
    let win_len = win.len();
    assert!(tab.len() == HASH_SIZE);
    assert!(out.len() >= MAX_BLOCK_OUT);
    assert!(prefix_len <= MAX_DIST && prefix_len <= win_len && win_len - prefix_len <= BLOCK_LEN);

    let mut w = 0;
    while w < prefix_len && w + 4 <= win_len {
        let h = hash4!(win[w], win[w + 1], win[w + 2], win[w + 3]);
        let prev = tab[h];
        tab[h] = [w as u32, prev[0], prev[1], prev[2]];
        w += 1;
    }

    // BFINAL = is_final (bit 0), BTYPE = 01 fixed Huffman (bits 1..=2).
    let mut bit_buf: u64 = if is_final { 0b011 } else { 0b010 };
    let mut bit_len: u32 = 3;
    let mut out_pos = 0;
    let mut p = prefix_len;

    while p < win_len {
        let mut best_len = 0;
        let mut best_dist = 0;
        if p + 4 <= win_len {
            let (b0, b1, b2, b3) = (win[p], win[p + 1], win[p + 2], win[p + 3]);
            let h = hash4!(b0, b1, b2, b3);
            let bucket = tab[h];
            let max_len = if win_len - p < MAX_MATCH { win_len - p } else { MAX_MATCH };
            let mut slot = 0;
            while slot < WAYS {
                let cand = bucket[slot];
                if cand == EMPTY {
                    break;
                }
                let c = cand as usize;
                let dist = p - c;
                if dist > MAX_DIST {
                    break;
                }
                if win[c] == b0 && win[c + 1] == b1 && win[c + 2] == b2 && win[c + 3] == b3 {
                    let mut len = 4;
                    while len + 4 <= max_len
                        && win[c + len] == win[p + len]
                        && win[c + len + 1] == win[p + len + 1]
                        && win[c + len + 2] == win[p + len + 2]
                        && win[c + len + 3] == win[p + len + 3]
                    {
                        len += 4;
                    }
                    while len < max_len && win[c + len] == win[p + len] {
                        len += 1;
                    }
                    if len > best_len {
                        best_len = len;
                        best_dist = dist;
                        if len == max_len {
                            break;
                        }
                    }
                }
                slot += 1;
            }
            tab[h] = [p as u32, bucket[0], bucket[1], bucket[2]];
        }

        if best_len >= 4 {
            let li = LEN_CODE[best_len - 3] as usize;
            let dd = best_dist - 1;
            let di = if dd < 256 { DIST_CODE[dd] } else { DIST_CODE[256 + (dd >> 7)] } as usize;
            bit_buf |= (SYM_CODE[1 + li] as u64) << bit_len;
            bit_len += SYM_BITS[1 + li] as u32;
            bit_buf |= ((best_len - LEN_BASE[li] as usize) as u64) << bit_len;
            bit_len += LEN_EXTRA[li] as u32;
            bit_buf |= (DIST_REV[di] as u64) << bit_len;
            bit_len += 5;
            bit_buf |= ((best_dist - DIST_BASE[di] as usize) as u64) << bit_len;
            bit_len += DIST_EXTRA[di] as u32;

            let mut k = 1;
            while k < best_len && p + k + 4 <= win_len {
                let q = p + k;
                let hk = hash4!(win[q], win[q + 1], win[q + 2], win[q + 3]);
                let prev = tab[hk];
                tab[hk] = [q as u32, prev[0], prev[1], prev[2]];
                k += 1;
            }
            p += best_len;
        } else {
            let b = win[p] as usize;
            bit_buf |= (LIT_CODE[b] as u64) << bit_len;
            bit_len += LIT_BITS[b] as u32;
            p += 1;
        }

        if bit_len >= 32 {
            out[out_pos] = bit_buf as u8;
            out[out_pos + 1] = (bit_buf >> 8) as u8;
            out[out_pos + 2] = (bit_buf >> 16) as u8;
            out[out_pos + 3] = (bit_buf >> 24) as u8;
            out_pos += 4;
            bit_buf >>= 32;
            bit_len -= 32;
        }
    }

    // End-of-block (symbol 256), followed by an empty stored block on non-final chunks to
    // byte-align the bitstream without resetting the 32 KiB sliding window.
    bit_buf |= (SYM_CODE[0] as u64) << bit_len;
    bit_len += SYM_BITS[0] as u32;
    if !is_final {
        bit_len += 3;
    }
    while bit_len > 0 {
        out[out_pos] = bit_buf as u8;
        out_pos += 1;
        bit_buf >>= 8;
        bit_len = bit_len.saturating_sub(8);
    }
    if !is_final {
        out[out_pos] = 0x00;
        out[out_pos + 1] = 0x00;
        out[out_pos + 2] = 0xFF;
        out[out_pos + 3] = 0xFF;
        out_pos += 4;
    }
    out_pos
}
