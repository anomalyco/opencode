//! Native-only embedded storage for Settings › About's Anomaly brush SVG mark.
//!
//! Debug builds embed `anomaly-brush.svg.body` directly (`0 ms` CTFE overhead). Release builds
//! compress it at compile time into an RFC 1951 raw DEFLATE stream (fixed Huffman `BTYPE = 01`
//! with `64 KiB` sync-flushed `BTYPE = 00` chunk boundaries) and lazily inflate it once on first
//! render into a `OnceLock<Option<Icon>>`, avoiding both extra `Cargo.toml` dependencies and
//! eager uncompressed `.rdata` bytes.

#![forbid(unsafe_code)]

use rune::Icon;

const NAME: &str = "about-anomaly-brush";
const VIEW: f32 = 110.0;

#[cfg(debug_assertions)]
static BRUSH: Icon = Icon { name: NAME, view: VIEW, body: include_str!("../../../assets/anomaly-brush.svg.body") };

#[cfg(debug_assertions)]
pub(super) fn icon() -> Option<&'static Icon> {
    Some(&BRUSH)
}

#[cfg(not(debug_assertions))]
pub(super) fn icon() -> Option<&'static Icon> {
    packed::icon()
}

#[cfg(not(debug_assertions))]
mod packed {
    use std::sync::OnceLock;

    use super::{Icon, NAME, VIEW};

    const RAW: &[u8] = include_str!("../../../assets/anomaly-brush.svg.body").as_bytes();
    const RAW_LEN: usize = RAW.len();
    const BLOCK_LEN: usize = 65_536;
    const MAX_BLOCKS: usize = 8;
    // Worst case: 3-bit header + 9-bit literals + 7-bit EOB + 3-bit empty stored block + 7-bit pad + 4-byte LEN/NLEN.
    const MAX_BLOCK_OUT: usize = BLOCK_LEN * 9 / 8 + 16;
    const MAX_DIST: usize = 32_768;
    const MAX_MATCH: usize = 258;
    const HASH_BITS: u32 = 14;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    const HASH_MASK: u32 = HASH_SIZE as u32 - 1;
    const WAYS: usize = 4;
    const EMPTY: u32 = u32::MAX;
    const NUM_BLOCKS: usize = if RAW_LEN == 0 { 1 } else { RAW_LEN.div_ceil(BLOCK_LEN) };

    const _: () = assert!(
        RAW_LEN <= MAX_BLOCKS * BLOCK_LEN,
        "anomaly-brush.svg.body exceeds MAX_BLOCKS * BLOCK_LEN; extend BLOCK_SLOTS",
    );

    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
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
            let mut k = 0;
            if base < 256 {
                while k < span {
                    lut[base + k] = code as u8;
                    k += 1;
                }
            } else {
                let start = 256 + (base >> 7);
                let count = span >> 7;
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

    struct BlockBuf {
        bytes: [u8; MAX_BLOCK_OUT],
        len: usize,
    }

    struct Block<const I: usize>;

    impl<const I: usize> Block<I> {
        const DATA: BlockBuf = pack_block(I);
    }

    const BLOCK_SLOTS: [&BlockBuf; MAX_BLOCKS] = [
        &Block::<0>::DATA,
        &Block::<1>::DATA,
        &Block::<2>::DATA,
        &Block::<3>::DATA,
        &Block::<4>::DATA,
        &Block::<5>::DATA,
        &Block::<6>::DATA,
        &Block::<7>::DATA,
    ];

    const PACKED_LEN: usize = {
        let mut total = 0;
        let mut i = 0;
        while i < MAX_BLOCKS {
            total += BLOCK_SLOTS[i].len;
            i += 1;
        }
        total
    };

    static DATA: [u8; PACKED_LEN] = {
        let mut out = [0; PACKED_LEN];
        let mut off = 0;
        let mut i = 0;
        while i < MAX_BLOCKS {
            let block = BLOCK_SLOTS[i];
            if block.len > 0 {
                let (src, _) = block.bytes.split_at(block.len);
                let (_, tail) = out.split_at_mut(off);
                let (dst, _) = tail.split_at_mut(block.len);
                dst.copy_from_slice(src);
                off += block.len;
            }
            i += 1;
        }
        assert!(off == PACKED_LEN);
        out
    };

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

    const fn pack_block(index: usize) -> BlockBuf {
        if index >= NUM_BLOCKS {
            return BlockBuf { bytes: [0; MAX_BLOCK_OUT], len: 0 };
        }
        let start = index * BLOCK_LEN;
        let end = if RAW_LEN - start < BLOCK_LEN { RAW_LEN } else { start + BLOCK_LEN };
        let is_final = end == RAW_LEN;
        let win_start = start.saturating_sub(MAX_DIST);
        let (_, tail) = RAW.split_at(win_start);
        let (win, _) = tail.split_at(end - win_start);
        let prefix_len = start - win_start;
        let win_len = win.len();

        let mut tab = [[EMPTY; WAYS]; HASH_SIZE];
        let mut w = 0;
        while w < prefix_len && w + 4 <= win_len {
            let h = hash4!(win[w], win[w + 1], win[w + 2], win[w + 3]);
            let prev = tab[h];
            tab[h] = [w as u32, prev[0], prev[1], prev[2]];
            w += 1;
        }

        let mut out = [0; MAX_BLOCK_OUT];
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
        BlockBuf { bytes: out, len: out_pos }
    }

    struct BitReader<'a> {
        src: &'a [u8],
        pos: usize,
        buf: u64,
        bits: u32,
    }

    impl BitReader<'_> {
        fn refill(&mut self) {
            while self.bits <= 56 && self.pos < self.src.len() {
                self.buf |= u64::from(self.src[self.pos]) << self.bits;
                self.bits += 8;
                self.pos += 1;
            }
        }

        fn take(&mut self, n: u32) -> Option<u32> {
            if n == 0 {
                return Some(0);
            }
            if self.bits < n {
                self.refill();
                if self.bits < n {
                    return None;
                }
            }
            let val = (self.buf & ((1u64 << n) - 1)) as u32;
            self.buf >>= n;
            self.bits -= n;
            Some(val)
        }

        fn align_byte(&mut self) {
            let skip = self.bits & 7;
            self.buf >>= skip;
            self.bits -= skip;
        }

        fn decode_litlen(&mut self) -> Option<usize> {
            if self.bits < 9 {
                self.refill();
            }
            if self.bits < 7 {
                return None;
            }
            let rev9 = ((self.buf & 0x1FF) as u16).reverse_bits() >> 7;
            let top7 = rev9 >> 2;
            if top7 <= 0x17 {
                self.buf >>= 7;
                self.bits -= 7;
                return Some(256 + usize::from(top7));
            }
            if self.bits < 8 {
                return None;
            }
            let top8 = rev9 >> 1;
            if top8 <= 0xBF {
                self.buf >>= 8;
                self.bits -= 8;
                return Some(usize::from(top8 - 0x30));
            }
            if top8 <= 0xC5 {
                self.buf >>= 8;
                self.bits -= 8;
                return Some(280 + usize::from(top8 - 0xC0));
            }
            if top8 <= 0xC7 || self.bits < 9 {
                return None;
            }
            self.buf >>= 9;
            self.bits -= 9;
            Some(144 + usize::from(rev9 - 0x190))
        }
    }

    #[cold]
    #[inline(never)]
    fn inflate_fixed(src: &[u8], raw_len: usize) -> Option<Vec<u8>> {
        let mut reader = BitReader { src, pos: 0, buf: 0, bits: 0 };
        let mut out = Vec::with_capacity(raw_len);
        loop {
            let bfinal = reader.take(1)?;
            match reader.take(2)? {
                0 => {
                    reader.align_byte();
                    let len = reader.take(16)? as u16;
                    let nlen = reader.take(16)? as u16;
                    if len != !nlen {
                        return None;
                    }
                    let len = usize::from(len);
                    if len > raw_len - out.len() {
                        return None;
                    }
                    let mut i = 0;
                    while i < len {
                        out.push(reader.take(8)? as u8);
                        i += 1;
                    }
                }
                1 => loop {
                    let sym = reader.decode_litlen()?;
                    if sym < 256 {
                        if out.len() == raw_len {
                            return None;
                        }
                        out.push(sym as u8);
                        continue;
                    }
                    if sym == 256 {
                        break;
                    }
                    let li = sym - 257;
                    let len = usize::from(LEN_BASE[li]) + reader.take(u32::from(LEN_EXTRA[li]))? as usize;
                    let di = usize::from((reader.take(5)? as u8).reverse_bits() >> 3);
                    if di >= 30 || len > raw_len - out.len() {
                        return None;
                    }
                    let dist = usize::from(DIST_BASE[di]) + reader.take(u32::from(DIST_EXTRA[di]))? as usize;
                    if dist == 0 || dist > out.len() {
                        return None;
                    }
                    let start = out.len() - dist;
                    let mut i = 0;
                    while i < len {
                        let b = out[start + i];
                        out.push(b);
                        i += 1;
                    }
                },
                _ => return None,
            }
            if bfinal == 1 {
                break;
            }
        }
        reader.align_byte();
        if reader.bits != 0 || reader.pos != src.len() || out.len() != raw_len {
            return None;
        }
        Some(out)
    }

    #[cold]
    #[inline(never)]
    fn decode() -> Option<&'static str> {
        let bytes = inflate_fixed(&DATA, RAW_LEN)?;
        let text = String::from_utf8(bytes).ok()?;
        Some(Box::leak(text.into_boxed_str()))
    }

    pub(super) fn icon() -> Option<&'static Icon> {
        static ICON: OnceLock<Option<Icon>> = OnceLock::new();
        ICON.get_or_init(|| decode().map(|body| Icon { name: NAME, view: VIEW, body })).as_ref()
    }
}
