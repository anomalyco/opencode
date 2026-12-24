//! Minimal RFC 1951 raw-DEFLATE decoder for `i18n/locales.pack` payloads.
//!
//! Uses canonical Huffman tables (`MAX_BITS = 15`) with no `unsafe` code and an exact output cap
//! matching the compiled-in `BUNDLE_MANIFEST` length so corrupt or oversized entries fail before
//! allocating or writing past the expected size.

#![forbid(unsafe_code)]

const MAX_BITS: usize = 15;
const MAX_LIT_CODES: usize = 286;
const MAX_DIST_CODES: usize = 30;
const FIXED_LIT_CODES: usize = 288;
const FIXED_DIST_CODES: usize = 32;
const CODE_LEN_CODES: usize = 19;

const CODE_LEN_ORDER: [usize; CODE_LEN_CODES] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];
const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31,
    35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2,
    3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193,
    257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6,
    7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
];

#[derive(Clone, Copy)]
enum TreeKind {
    Complete,
    AllowSingle,
    AllowEmptyOrSingle,
}

struct Bits<'a> {
    src: &'a [u8],
    pos: usize,
    buf: u32,
    len: u32,
}

impl Bits<'_> {
    fn read(&mut self, n: u32) -> Result<u16, &'static str> {
        if n == 0 {
            return Ok(0);
        }
        while self.len < n {
            let &byte = self.src.get(self.pos).ok_or("unexpected end of deflate stream")?;
            self.pos += 1;
            self.buf |= u32::from(byte) << self.len;
            self.len += 8;
        }
        let val = (self.buf & ((1u32 << n) - 1)) as u16;
        self.buf >>= n;
        self.len -= n;
        Ok(val)
    }

    fn read_stored(&mut self, out: &mut Vec<u8>, limit: usize) -> Result<(), &'static str> {
        // `read` stops as soon as `self.len >= n`, so `self.len` is always in `0..=7`.
        self.buf = 0;
        self.len = 0;
        let hdr_end = self.pos.checked_add(4).ok_or("deflate stored header overflow")?;
        let hdr = self.src.get(self.pos..hdr_end).ok_or("unexpected end of stored block header")?;
        self.pos = hdr_end;
        let len = u16::from_le_bytes([hdr[0], hdr[1]]);
        let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
        if len != !nlen {
            return Err("stored deflate block length mismatch");
        }
        let count = usize::from(len);
        if out.len().checked_add(count).is_none_or(|end| end > limit) {
            return Err("deflate output exceeds expected length");
        }
        let end = self.pos.checked_add(count).ok_or("deflate stored block overflow")?;
        let slice = self.src.get(self.pos..end).ok_or("unexpected end of stored block")?;
        out.extend_from_slice(slice);
        self.pos = end;
        Ok(())
    }
}

struct Huffman<const N: usize> {
    count: [u16; MAX_BITS + 1],
    symbol: [u16; N],
}

impl<const N: usize> Huffman<N> {
    fn build(lengths: &[u8], kind: TreeKind) -> Result<Self, &'static str> {
        if lengths.len() > N {
            return Err("Huffman table overflow");
        }
        let mut count = [0u16; MAX_BITS + 1];
        for &bits in lengths {
            let slot = usize::from(bits);
            if slot > MAX_BITS {
                return Err("invalid Huffman code length");
            }
            count[slot] += 1;
        }
        let used = lengths.len() - usize::from(count[0]);
        if used == 0 {
            if matches!(kind, TreeKind::AllowEmptyOrSingle) {
                return Ok(Self { count, symbol: [0u16; N] });
            }
            return Err("empty Huffman tree");
        }
        let mut left: i32 = 1;
        let mut len = 1;
        while len <= MAX_BITS {
            left = (left << 1) - i32::from(count[len]);
            if left < 0 {
                return Err("oversubscribed Huffman tree");
            }
            len += 1;
        }
        if left > 0 {
            let single_ok = matches!(kind, TreeKind::AllowSingle | TreeKind::AllowEmptyOrSingle)
                && used == 1
                && count[1] == 1;
            if !single_ok {
                return Err("incomplete Huffman tree");
            }
        }
        let mut offs = [0usize; MAX_BITS + 1];
        len = 1;
        while len < MAX_BITS {
            offs[len + 1] = offs[len] + usize::from(count[len]);
            len += 1;
        }
        let mut symbol = [0u16; N];
        for (sym, &bits) in lengths.iter().enumerate() {
            if bits != 0 {
                let slot = usize::from(bits);
                symbol[offs[slot]] = sym as u16;
                offs[slot] += 1;
            }
        }
        Ok(Self { count, symbol })
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, &'static str> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index = 0usize;
        let mut len = 1;
        while len <= MAX_BITS {
            code |= i32::from(bits.read(1)?);
            let count = i32::from(self.count[len]);
            if code - count < first {
                let slot = index + (code - first) as usize;
                return self.symbol.get(slot).copied().ok_or("invalid Huffman symbol");
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
            len += 1;
        }
        Err("invalid Huffman code")
    }
}

fn fixed_trees() -> Result<(Huffman<FIXED_LIT_CODES>, Huffman<FIXED_DIST_CODES>), &'static str> {
    let mut lit = [8u8; FIXED_LIT_CODES];
    lit[144..256].fill(9);
    lit[256..280].fill(7);
    let dist = [5u8; FIXED_DIST_CODES];
    Ok((
        Huffman::build(&lit, TreeKind::Complete)?,
        Huffman::build(&dist, TreeKind::Complete)?,
    ))
}

fn decode_codes(
    bits: &mut Bits<'_>,
    lit_tree: &Huffman<FIXED_LIT_CODES>,
    dist_tree: &Huffman<FIXED_DIST_CODES>,
    out: &mut Vec<u8>,
    limit: usize,
) -> Result<(), &'static str> {
    loop {
        let sym = usize::from(lit_tree.decode(bits)?);
        if sym < 256 {
            if out.len() >= limit {
                return Err("deflate output exceeds expected length");
            }
            out.push(sym as u8);
            continue;
        }
        if sym == 256 {
            return Ok(());
        }
        let len_idx = sym - 257;
        let &base_len = LEN_BASE.get(len_idx).ok_or("invalid deflate length symbol")?;
        let copy_len = usize::from(base_len) + usize::from(bits.read(u32::from(LEN_EXTRA[len_idx]))?);
        let dist_idx = usize::from(dist_tree.decode(bits)?);
        let &base_dist = DIST_BASE.get(dist_idx).ok_or("invalid deflate distance symbol")?;
        let dist = usize::from(base_dist) + usize::from(bits.read(u32::from(DIST_EXTRA[dist_idx]))?);
        if dist > out.len() {
            return Err("deflate distance beyond start of output");
        }
        if out.len().checked_add(copy_len).is_none_or(|end| end > limit) {
            return Err("deflate output exceeds expected length");
        }
        let mut remaining = copy_len;
        while remaining > 0 {
            let byte = out[out.len() - dist];
            out.push(byte);
            remaining -= 1;
        }
    }
}

fn inflate_dynamic(bits: &mut Bits<'_>, out: &mut Vec<u8>, limit: usize) -> Result<(), &'static str> {
    let nlen = usize::from(bits.read(5)?) + 257;
    let ndist = usize::from(bits.read(5)?) + 1;
    let ncode = usize::from(bits.read(4)?) + 4;
    if nlen > MAX_LIT_CODES || ndist > MAX_DIST_CODES {
        return Err("too many Huffman lengths or distances");
    }
    let mut lengths = [0u8; MAX_LIT_CODES + MAX_DIST_CODES];
    for &slot in &CODE_LEN_ORDER[..ncode] {
        lengths[slot] = bits.read(3)? as u8;
    }
    let code_tree = Huffman::<CODE_LEN_CODES>::build(&lengths[..CODE_LEN_CODES], TreeKind::Complete)?;
    let total = nlen + ndist;
    let mut idx = 0usize;
    while idx < total {
        let sym = code_tree.decode(bits)?;
        if sym < 16 {
            lengths[idx] = sym as u8;
            idx += 1;
            continue;
        }
        let (val, repeat) = match sym {
            16 => {
                if idx == 0 {
                    return Err("repeat with no previous length");
                }
                (lengths[idx - 1], usize::from(bits.read(2)?) + 3)
            }
            17 => (0u8, usize::from(bits.read(3)?) + 3),
            _ => (0u8, usize::from(bits.read(7)?) + 11),
        };
        if idx + repeat > total {
            return Err("Huffman length repeat overflow");
        }
        lengths[idx..idx + repeat].fill(val);
        idx += repeat;
    }
    if lengths[256] == 0 {
        return Err("missing end-of-block code");
    }
    let lit_tree = Huffman::<FIXED_LIT_CODES>::build(&lengths[..nlen], TreeKind::AllowSingle)?;
    let dist_tree = Huffman::<FIXED_DIST_CODES>::build(&lengths[nlen..total], TreeKind::AllowEmptyOrSingle)?;
    decode_codes(bits, &lit_tree, &dist_tree, out, limit)
}

/// Inflates a raw RFC 1951 DEFLATE stream expected to decode to exactly `expected_len` bytes.
pub(super) fn inflate_raw(src: &[u8], expected_len: usize) -> Result<Vec<u8>, &'static str> {
    let mut bits = Bits { src, pos: 0, buf: 0, len: 0 };
    let mut out = Vec::with_capacity(expected_len);
    loop {
        let is_final = bits.read(1)? != 0;
        match bits.read(2)? {
            0 => bits.read_stored(&mut out, expected_len)?,
            1 => {
                let (lit, dist) = fixed_trees()?;
                decode_codes(&mut bits, &lit, &dist, &mut out, expected_len)?;
            }
            2 => inflate_dynamic(&mut bits, &mut out, expected_len)?,
            _ => return Err("reserved deflate block type"),
        }
        if is_final {
            break;
        }
    }
    if bits.buf != 0 || bits.pos != bits.src.len() {
        return Err("trailing data in deflate stream");
    }
    if out.len() != expected_len {
        return Err("deflate output length mismatch");
    }
    Ok(out)
}
