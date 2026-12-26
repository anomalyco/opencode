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

/// Compile-time RFC 1951 raw DEFLATE packing for `opencode_plugin_spec::AUTHOR_FILES` in
/// non-bundled release builds, delegating the `64 KiB` sync-flushed fixed-Huffman encoder to
/// `opencode_kit::json::packed` so no uncompressed bytes reach `.rdata`.
#[cfg(all(not(debug_assertions), not(bundle_assets)))]
mod packed {
    use opencode_kit::json::packed::{BLOCK_LEN, BlockBuf, MAX_DIST, pack_window};

    const FILE_COUNT: usize = opencode_plugin_spec::AUTHOR_FILES.len();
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

    const MAX_BLOCKS: usize = 32;
    const _: () = assert!(
        RAW_LEN <= MAX_BLOCKS * BLOCK_LEN,
        "opencode_plugin_spec::AUTHOR_FILES exceeds MAX_BLOCKS * BLOCK_LEN; extend BLOCK_SLOTS",
    );

    const NUM_BLOCKS: usize = if RAW_LEN == 0 { 1 } else { RAW_LEN.div_ceil(BLOCK_LEN) };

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

    const PACKED_LEN: usize = {
        let mut total = 0;
        let mut i = 0;
        while i < MAX_BLOCKS {
            total += BLOCK_SLOTS[i].len;
            i += 1;
        }
        total
    };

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

    const fn pack_block(index: usize) -> BlockBuf {
        if index >= NUM_BLOCKS {
            return BlockBuf::EMPTY;
        }
        let start = index * BLOCK_LEN;
        let end = if RAW_LEN - start < BLOCK_LEN { RAW_LEN } else { start + BLOCK_LEN };
        let win_start = start.saturating_sub(MAX_DIST);
        let mut win = [0; MAX_DIST + BLOCK_LEN];
        load_window(win_start, end, &mut win);
        let (slice, _) = win.split_at(end - win_start);
        pack_window(slice, start - win_start, end == RAW_LEN)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn decompress() -> Result<Vec<u8>, String> {
        let decoded = opencode_kit::json::decompress_raw_limit(&AUTHOR_DEFLATE, RAW_LEN)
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
