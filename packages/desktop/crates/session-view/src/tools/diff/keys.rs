//! Stack-allocated row/band key and decimal line-number formatting for inline tool diffs
//! (`tools::diff`).

use super::super::diff_cache::{GapSpan, Item};

/// Stack-allocated UTF-8 key buffer (max 61 ASCII bytes: `"d{16-hex}-l-{20-dec}-{20-dec}"`)
/// so per-row `rune::memo` lookups and non-virtual `.key(...)` calls perform zero `format!`
/// allocations.
pub(super) struct StackRowKey {
    buf: [u8; 64],
    len: usize,
}

impl StackRowKey {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            buf: [0; 64],
            len: 0,
        }
    }

    #[inline]
    pub(super) fn push_bytes(&mut self, src: &[u8]) {
        let end = self.len.saturating_add(src.len()).min(self.buf.len());
        let take = end - self.len;
        self.buf[self.len..end].copy_from_slice(&src[..take]);
        self.len = end;
    }

    #[inline]
    pub(super) fn push_dec(&mut self, mut n: usize) {
        let mut tmp = [0u8; 20];
        let mut i = tmp.len();
        loop {
            i -= 1;
            tmp[i] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        self.push_bytes(&tmp[i..]);
    }

    #[inline]
    pub(super) fn push_hex(&mut self, mut n: u64) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut tmp = [0u8; 16];
        let mut i = tmp.len();
        loop {
            i -= 1;
            tmp[i] = HEX[(n & 0xf) as usize];
            n >>= 4;
            if n == 0 {
                break;
            }
        }
        self.push_bytes(&tmp[i..]);
    }

    #[inline]
    pub(super) fn push_hex16(&mut self, n: u64) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut tmp = [0u8; 16];
        for (i, b) in tmp.iter_mut().enumerate() {
            *b = HEX[((n >> ((15 - i) * 4)) & 0xf) as usize];
        }
        self.push_bytes(&tmp);
    }

    #[inline]
    pub(super) fn gap_suffix(gap: GapSpan, patch_hash: u64) -> Self {
        let mut k = Self::new();
        k.push_dec(gap.old_start as usize);
        k.push_bytes(b"-");
        k.push_dec(gap.old_start.saturating_add(gap.len) as usize);
        k.push_bytes(b":");
        k.push_dec(gap.new_start as usize);
        k.push_bytes(b"-");
        k.push_dec(gap.new_start.saturating_add(gap.len) as usize);
        k.push_bytes(b":");
        k.push_hex16(patch_hash);
        k
    }

    #[inline]
    pub(super) fn unscoped(item: Item) -> Self {
        let mut k = Self::new();
        match item {
            Item::Separator(hi) => {
                k.push_bytes(b"sep-");
                k.push_dec(hi);
            }
            Item::Gap(gi) => {
                k.push_bytes(b"gap-");
                k.push_dec(gi);
            }
            Item::GapCollapse(gi) => {
                k.push_bytes(b"gapc-");
                k.push_dec(gi);
            }
            Item::GapLine(gi, off) => {
                k.push_bytes(b"gl-");
                k.push_dec(gi);
                k.push_bytes(b"-");
                k.push_dec(off);
            }
            Item::Line(hi, li) => {
                k.push_bytes(b"l-");
                k.push_dec(hi);
                k.push_bytes(b"-");
                k.push_dec(li);
            }
        }
        k
    }

    #[inline]
    pub(super) fn scoped(scope: u64, item: Item) -> Self {
        let mut k = Self::new();
        k.push_bytes(b"d");
        k.push_hex(scope);
        match item {
            Item::Separator(hi) => {
                k.push_bytes(b"-s-");
                k.push_dec(hi);
            }
            Item::Gap(gi) => {
                k.push_bytes(b"-g-");
                k.push_dec(gi);
            }
            Item::GapCollapse(gi) => {
                k.push_bytes(b"-gc-");
                k.push_dec(gi);
            }
            Item::GapLine(gi, off) => {
                k.push_bytes(b"-c-");
                k.push_dec(gi);
                k.push_bytes(b"-");
                k.push_dec(off);
            }
            Item::Line(hi, li) => {
                k.push_bytes(b"-l-");
                k.push_dec(hi);
                k.push_bytes(b"-");
                k.push_dec(li);
            }
        }
        k
    }

    #[inline]
    pub(super) fn card_root(scope: u64) -> Self {
        let mut k = Self::new();
        k.push_bytes(b"diff-");
        k.push_hex(scope);
        k
    }

    #[inline]
    pub(super) fn unscoped_band(first: Item, len: usize) -> Self {
        let mut k = Self::new();
        match first {
            Item::Line(hi, li) => {
                k.push_bytes(b"bl-");
                k.push_dec(hi);
                k.push_bytes(b"-");
                k.push_dec(li);
            }
            Item::GapLine(gi, off) => {
                k.push_bytes(b"bg-");
                k.push_dec(gi);
                k.push_bytes(b"-");
                k.push_dec(off);
            }
            _ => k.push_bytes(b"b"),
        }
        k.push_bytes(b"-");
        k.push_dec(len);
        k
    }

    #[inline]
    pub(super) fn scoped_band(scope: u64, first: Item, len: usize) -> Self {
        let mut k = Self::new();
        k.push_bytes(b"d");
        k.push_hex(scope);
        match first {
            Item::Line(hi, li) => {
                k.push_bytes(b"-bl-");
                k.push_dec(hi);
                k.push_bytes(b"-");
                k.push_dec(li);
            }
            Item::GapLine(gi, off) => {
                k.push_bytes(b"-bg-");
                k.push_dec(gi);
                k.push_bytes(b"-");
                k.push_dec(off);
            }
            _ => k.push_bytes(b"-b"),
        }
        k.push_bytes(b"-");
        k.push_dec(len);
        k
    }

    #[inline]
    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

/// Formats a `u32` line number into a stack buffer without heap allocation.
#[inline]
pub(super) fn fmt_line_no(n: u32, buf: &mut [u8; 16]) -> &str {
    let mut i = buf.len();
    let mut v = n;
    loop {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("")
}