//! `opencode-desktop --write-plugin-types <dir>`: writes what a plugin author's editor needs
//! beside their plugins (`opencode.d.ts`, `types/*.d.ts`, `tsconfig.json`, `plugin.schema.json`),
//! generated from the contract this app implements, and exits.

use std::path::Path;

/// Relative paths copied from `Contents/Resources/plugin-types/` when `cfg(bundle_assets)` is set.
/// Keep in sync with `opencode_plugin_spec::AUTHOR_FILES` and `apps/desktop/scripts/build-app.sh`.
#[cfg(bundle_assets)]
const AUTHOR_FILE_NAMES: &[&str] = &[
    "tsconfig.json",
    "opencode.d.ts",
    "types/ui.d.ts",
    "types/plugin.d.ts",
    "plugin.schema.json",
];

fn ensure_parent(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| path_err(parent, &e))?;
    }
    Ok(())
}

/// Writes the files into `dir`; the paths written, or why it stopped.
#[cfg(all(not(bundle_assets), debug_assertions))]
pub fn write(dir: &Path) -> Result<Vec<String>, String> {
    let mut wrote = Vec::new();
    for (rel, content) in opencode_plugin_spec::AUTHOR_FILES {
        let path = dir.join(rel);
        ensure_parent(&path)?;
        std::fs::write(&path, content).map_err(|e| path_err(&path, &e))?;
        wrote.push(path.display().to_string());
    }
    Ok(wrote)
}

/// Writes the files into `dir`; the paths written, or why it stopped.
#[cfg(all(not(bundle_assets), not(debug_assertions)))]
pub fn write(dir: &Path) -> Result<Vec<String>, String> {
    let decoded = packed::decompress()?;
    let mut wrote = Vec::with_capacity(packed::FILE_META.len());
    let mut off = 0;
    for (rel, len) in packed::FILE_META {
        let path = dir.join(rel);
        ensure_parent(&path)?;
        std::fs::write(&path, &decoded[off..off + len]).map_err(|e| path_err(&path, &e))?;
        wrote.push(path.display().to_string());
        off += len;
    }
    Ok(wrote)
}

/// Writes the files into `dir`; the paths written, or why it stopped.
#[cfg(bundle_assets)]
pub fn write(dir: &Path) -> Result<Vec<String>, String> {
    let src_root = crate::bundle::path("plugin-types")
        .ok_or_else(|| "plugin-types directory missing from app bundle".to_owned())?;
    let mut wrote = Vec::new();
    for rel in AUTHOR_FILE_NAMES {
        let src = src_root.join(rel);
        let content = std::fs::read(&src).map_err(|e| path_err(&src, &e))?;
        let path = dir.join(rel);
        ensure_parent(&path)?;
        std::fs::write(&path, content).map_err(|e| path_err(&path, &e))?;
        wrote.push(path.display().to_string());
    }
    Ok(wrote)
}

/// The `<path>: <error>` line for a failed write, kept out of the loop above.
#[cold]
#[inline(never)]
fn path_err(path: &Path, e: &std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

/// Handles `--write-plugin-types <dir>` at launch: true when it ran (the app then exits).
pub fn from_args() -> bool {
    let Some(dir) = crate::arg("--write-plugin-types") else { return false };
    match write(Path::new(&dir)) {
        Ok(paths) => {
            for p in paths {
                println!("wrote {p}");
            }
            println!("contract {}", opencode_plugin_spec::CONTRACT);
        }
        Err(e) => eprintln!("--write-plugin-types: {e}"),
    }
    true
}

/// Compile-time RFC 1951 raw DEFLATE (fixed Huffman, `BTYPE = 01`) packer for embedded release
/// payloads (`opencode_plugin_spec::AUTHOR_FILES` when non-bundled, plus `status_traces`).
///
/// Splits each payload into `64 KiB` sync-flushed blocks (`Block::<I>::DATA`), each evaluated under
/// its own CTFE `long_running_const_eval` counter (`~160k` vs `2,000,000`) while warming the
/// `32 KiB` lookback window across block boundaries so the packed stream decodes in one
/// `rune_deflate::decompress_raw_limit` call and no uncompressed bytes reach `.rdata`.
#[cfg(all(not(debug_assertions), any(not(bundle_assets), feature = "stories")))]
pub(crate) mod packed {
    #[cfg(not(bundle_assets))]
    const FILE_COUNT: usize = opencode_plugin_spec::AUTHOR_FILES.len();
    #[cfg(not(bundle_assets))]
    const RAW_LEN: usize = {
        let mut total = 0;
        let mut i = 0;
        while i < FILE_COUNT {
            total += opencode_plugin_spec::AUTHOR_FILES[i].1.len();
            i += 1;
        }
        total
    };

    /// `(relative_path, raw_byte_len)` extracted at compile time so the uncompressed slices in
    /// `opencode_plugin_spec::AUTHOR_FILES` are never referenced at runtime.
    #[cfg(not(bundle_assets))]
    pub(super) const FILE_META: [(&str, usize); FILE_COUNT] = {
        let mut meta = [("", 0); FILE_COUNT];
        let mut i = 0;
        while i < FILE_COUNT {
            meta[i] = (
                opencode_plugin_spec::AUTHOR_FILES[i].0,
                opencode_plugin_spec::AUTHOR_FILES[i].1.len(),
            );
            i += 1;
        }
        meta
    };

    pub(crate) const BLOCK_LEN: usize = 65_536;
    #[cfg(not(bundle_assets))]
    const MAX_BLOCKS: usize = 32;
    // Worst case: 3-bit header + 9-bit literals + 7-bit EOB + 3-bit empty stored block + 7-bit pad + 4-byte LEN/NLEN.
    const MAX_BLOCK_OUT: usize = BLOCK_LEN * 9 / 8 + 16;
    const MAX_DIST: usize = 32_768;
    const MAX_MATCH: usize = 258;
    const HASH_BITS: u32 = 14;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    const HASH_MASK: u32 = HASH_SIZE as u32 - 1;
    const WAYS: usize = 4;
    const EMPTY: u32 = u32::MAX;

    #[cfg(not(bundle_assets))]
    const _: () = assert!(
        RAW_LEN <= MAX_BLOCKS * BLOCK_LEN,
        "opencode_plugin_spec::AUTHOR_FILES exceeds MAX_BLOCKS * BLOCK_LEN; extend BLOCK_SLOTS",
    );

    #[cfg(not(bundle_assets))]
    const NUM_BLOCKS: usize = if RAW_LEN == 0 { 1 } else { RAW_LEN.div_ceil(BLOCK_LEN) };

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

    pub(crate) struct BlockBuf {
        pub(crate) bytes: [u8; MAX_BLOCK_OUT],
        pub(crate) len: usize,
    }

    #[cfg(not(bundle_assets))]
    struct Block<const I: usize>;

    #[cfg(not(bundle_assets))]
    impl<const I: usize> Block<I> {
        const DATA: BlockBuf = pack_block(I);
    }

    #[cfg(not(bundle_assets))]
    const BLOCK_SLOTS: [&BlockBuf; MAX_BLOCKS] = [
        &Block::<0>::DATA,
        &Block::<1>::DATA,
        &Block::<2>::DATA,
        &Block::<3>::DATA,
        &Block::<4>::DATA,
        &Block::<5>::DATA,
        &Block::<6>::DATA,
        &Block::<7>::DATA,
        &Block::<8>::DATA,
        &Block::<9>::DATA,
        &Block::<10>::DATA,
        &Block::<11>::DATA,
        &Block::<12>::DATA,
        &Block::<13>::DATA,
        &Block::<14>::DATA,
        &Block::<15>::DATA,
        &Block::<16>::DATA,
        &Block::<17>::DATA,
        &Block::<18>::DATA,
        &Block::<19>::DATA,
        &Block::<20>::DATA,
        &Block::<21>::DATA,
        &Block::<22>::DATA,
        &Block::<23>::DATA,
        &Block::<24>::DATA,
        &Block::<25>::DATA,
        &Block::<26>::DATA,
        &Block::<27>::DATA,
        &Block::<28>::DATA,
        &Block::<29>::DATA,
        &Block::<30>::DATA,
        &Block::<31>::DATA,
    ];

    #[cfg(not(bundle_assets))]
    const PACKED_LEN: usize = {
        let mut total = 0;
        let mut i = 0;
        while i < MAX_BLOCKS {
            total += BLOCK_SLOTS[i].len;
            i += 1;
        }
        total
    };

    #[cfg(not(bundle_assets))]
    static AUTHOR_DEFLATE: [u8; PACKED_LEN] = {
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

    #[cfg(not(bundle_assets))]
    const fn load_window(win_start: usize, win_end: usize, win: &mut [u8]) {
        let mut file_start = 0;
        let mut fi = 0;
        while fi < FILE_COUNT {
            let bytes = opencode_plugin_spec::AUTHOR_FILES[fi].1.as_bytes();
            let file_end = file_start + bytes.len();
            if file_end > win_start && file_start < win_end {
                let copy_start = if file_start > win_start { file_start } else { win_start };
                let copy_end = if file_end < win_end { file_end } else { win_end };
                let len = copy_end - copy_start;
                let (_, src_tail) = bytes.split_at(copy_start - file_start);
                let (src, _) = src_tail.split_at(len);
                let (_, dst_tail) = win.split_at_mut(copy_start - win_start);
                let (dst, _) = dst_tail.split_at_mut(len);
                dst.copy_from_slice(src);
            }
            file_start = file_end;
            fi += 1;
        }
    }

    #[cfg(not(bundle_assets))]
    const fn pack_block(index: usize) -> BlockBuf {
        if index >= NUM_BLOCKS {
            return BlockBuf { bytes: [0; MAX_BLOCK_OUT], len: 0 };
        }
        let start = index * BLOCK_LEN;
        let end = if RAW_LEN - start < BLOCK_LEN { RAW_LEN } else { start + BLOCK_LEN };
        let win_start = start.saturating_sub(MAX_DIST);
        let mut win = [0; MAX_DIST + BLOCK_LEN];
        load_window(win_start, end, &mut win);
        let (slice, _) = win.split_at(end - win_start);
        pack_window(slice, start - win_start, end == RAW_LEN)
    }

    /// Packs one `64 KiB` sync-flushed chunk of `raw` with up to `32 KiB` of prior lookback.
    #[cfg(feature = "stories")]
    pub(crate) const fn pack_slice_block(raw: &[u8], index: usize) -> BlockBuf {
        let raw_len = raw.len();
        let num_blocks = if raw_len == 0 { 1 } else { raw_len.div_ceil(BLOCK_LEN) };
        if index >= num_blocks {
            return BlockBuf { bytes: [0; MAX_BLOCK_OUT], len: 0 };
        }
        let start = index * BLOCK_LEN;
        let end = if raw_len - start < BLOCK_LEN { raw_len } else { start + BLOCK_LEN };
        let win_start = start.saturating_sub(MAX_DIST);
        let (_, tail) = raw.split_at(win_start);
        let (slice, _) = tail.split_at(end - win_start);
        pack_window(slice, start - win_start, end == raw_len)
    }

    const fn pack_window(win: &[u8], prefix_len: usize, is_final: bool) -> BlockBuf {
        let mut out = [0; MAX_BLOCK_OUT];
        let win_len = win.len();

        let mut tab = [[EMPTY; WAYS]; HASH_SIZE];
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
                let b0 = win[p];
                let b1 = win[p + 1];
                let b2 = win[p + 2];
                let b3 = win[p + 3];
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
                let di = if dd < 256 {
                    DIST_CODE[dd] as usize
                } else {
                    DIST_CODE[256 + (dd >> 7)] as usize
                };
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
        BlockBuf { bytes: out, len: out_pos }
    }

    #[cfg(not(bundle_assets))]
    #[cold]
    #[inline(never)]
    pub(super) fn decompress() -> Result<Vec<u8>, String> {
        let decoded = rune_deflate::decompress_raw_limit(&AUTHOR_DEFLATE, RAW_LEN)
            .map_err(|e| format!("failed to decompress embedded plugin types: {e}"))?;
        if decoded.len() != RAW_LEN {
            return Err(format!(
                "embedded plugin types length mismatch: expected {RAW_LEN} bytes, got {}",
                decoded.len(),
            ));
        }
        Ok(decoded)
    }
}
