//! Validates the central directory, local file headers, and trailer before extraction.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;

use icu_normalizer::DecomposingNormalizerBorrowed;
use rune_deflate::{Decoder, Format};

use super::{
    MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_SEEN_DIRS, MAX_TOTAL_BYTES, ZipEntry, entry_path,
    has_windows_83_collision,
};

/// Flag bits that must agree between central directory and local file header:
/// bit 0 (encrypted), bit 3 (data descriptor), bit 6 (strong encryption), bit 11 (UTF-8).
const CRITICAL_FLAG_MASK: u16 = (1 << 0) | (1 << 3) | (1 << 6) | (1 << 11);

// Shared compiled-data NFD normalizer reused across all non-ASCII ZIP path segments.
static NFD: DecomposingNormalizerBorrowed<'static> = DecomposingNormalizerBorrowed::new_nfd();

/// Parses and validates all entries of `zip` before touching disk (`extensions.ts:394-445`).
pub fn read_zip(zip: &[u8]) -> Option<Vec<ZipEntry>> {
    let eocd = find_eocd(zip)?;
    if eocd.checked_add(22)? > zip.len() {
        return None;
    }
    let comment_len = read_u16_le(zip, eocd + 20)? as usize;
    if eocd.checked_add(22)?.checked_add(comment_len)? != zip.len() {
        return None;
    }
    let disk_num = read_u16_le(zip, eocd + 4)?;
    let cd_disk = read_u16_le(zip, eocd + 6)?;
    let disk_entries = read_u16_le(zip, eocd + 8)?;
    let total_entries = read_u16_le(zip, eocd + 10)?;
    let cd_size = read_u32_le(zip, eocd + 12)?;
    let cd_offset = read_u32_le(zip, eocd + 16)?;
    // Reject multi-disk archives and ZIP64 sentinels.
    if disk_num != 0
        || cd_disk != 0
        || disk_entries != total_entries
        || total_entries == u16::MAX
        || cd_size == u32::MAX
        || cd_offset == u32::MAX
    {
        return None;
    }
    let count = total_entries as usize;
    if count > MAX_ENTRIES {
        return None;
    }
    let cd_start = cd_offset as usize;
    let cd_end = cd_start.checked_add(cd_size as usize)?;
    // Require central directory to sit flush against EOCD (or a verified single-disk ZIP64
    // EOCD + Locator trailer for small archives written with forced ZIP64; zero unreferenced gaps).
    if !valid_zip64_trailer(zip, cd_start, cd_size, count, cd_end, eocd) {
        return None;
    }

    let mut list = Vec::with_capacity(count);
    let mut offset = cd_start;
    let mut total_uncompressed: u64 = 0;
    // Full Unicode case-folded + NFD-normalized collision detection (catches NTFS Unicode case
    // collisions and macOS APFS/HFS+ NFC/NFD collisions before touching disk).
    let mut seen_kind: HashMap<String, bool> = HashMap::with_capacity(count);
    let mut seen_dirs: HashSet<String> = HashSet::new();
    // Per-directory raw leaf names for collision-only Windows 8.3 short-name checking.
    let mut dir_children: HashMap<String, Vec<String>> = HashMap::new();
    // Reusable scratch for the canonical `/`-joined key and its ancestor slash byte offsets.
    let mut key = String::new();
    let mut prefix_ends: Vec<usize> = Vec::new();

    for _ in 0..count {
        let (entry, next) = parse_cd_entry(zip, offset, cd_start)?;
        if next > cd_end {
            return None;
        }
        total_uncompressed = total_uncompressed.checked_add(entry.size)?;
        if total_uncompressed > MAX_TOTAL_BYTES {
            return None;
        }
        if !entry.segments.is_empty() {
            key.clear();
            prefix_ends.clear();
            for (i, seg) in entry.segments.iter().enumerate() {
                if i > 0 {
                    prefix_ends.push(key.len());
                    key.push('/');
                }
                if seg.is_ascii() {
                    // Every ASCII byte (`0x00..=0x7F`) is already in NFD and lowercases in place.
                    let start = key.len();
                    key.push_str(seg);
                    key[start..].make_ascii_lowercase();
                } else {
                    let lower = seg.to_lowercase();
                    key.reserve(lower.len());
                    key.extend(NFD.normalize_iter(lower.chars()));
                }
            }
            if let Some(&prev_is_dir) = seen_kind.get(key.as_str()) {
                // Allow duplicate directory records, refuse duplicate files or dir/file clash.
                if !entry.directory || !prev_is_dir {
                    return None;
                }
            } else {
                seen_kind.insert(key.clone(), entry.directory);
                let parent = prefix_ends.last().map_or("", |&end| &key[..end]);
                if let Some(leaf) = entry.segments.last() {
                    if let Some(children) = dir_children.get_mut(parent) {
                        children.push(leaf.clone());
                    } else {
                        dir_children.insert(parent.to_owned(), vec![leaf.clone()]);
                    }
                }
            }
            // Ensure no ancestor prefix was already declared as a file; insert only unseen prefixes.
            for &end in &prefix_ends {
                let prefix = &key[..end];
                if seen_kind.get(prefix) == Some(&false) {
                    return None;
                }
                if !seen_dirs.contains(prefix) {
                    if seen_dirs.len() >= MAX_SEEN_DIRS {
                        return None;
                    }
                    seen_dirs.insert(prefix.to_owned());
                }
            }
            if !entry.directory && seen_dirs.contains(key.as_str()) {
                return None;
            }
        }
        list.push(entry);
        offset = next;
    }
    if offset != cd_end {
        return None;
    }
    // Reject only actual Windows 8.3 short-name collisions within the same directory (e.g.
    // `background.js` + `BACKGR~1.JS`), allowing non-colliding filenames like Webpack `app~1.js`.
    if dir_children.values().any(|names| has_windows_83_collision(names)) {
        return None;
    }
    Some(list)
}

fn find_eocd(data: &[u8]) -> Option<usize> {
    if data.len() < 22 {
        return None;
    }
    let min_pos = data.len().saturating_sub(22 + 65_535);
    let mut pos = data.len() - 22;
    loop {
        if &data[pos..pos + 4] == b"PK\x05\x06" {
            let comment = read_u16_le(data, pos + 20)? as usize;
            if pos.checked_add(22)?.checked_add(comment)? == data.len() {
                return Some(pos);
            }
        }
        if pos == min_pos {
            return None;
        }
        pos -= 1;
    }
}

fn parse_cd_entry(data: &[u8], at: usize, cd_start: usize) -> Option<(ZipEntry, usize)> {
    if at.checked_add(46)? > data.len() || read_u32_le(data, at)? != 0x0201_4b50 {
        return None;
    }
    let version_made_by = read_u16_le(data, at + 4)?;
    let flags = read_u16_le(data, at + 8)?;
    let method = read_u16_le(data, at + 10)?;
    let crc32 = read_u32_le(data, at + 16)?;
    let compressed_u32 = read_u32_le(data, at + 20)?;
    let size_u32 = read_u32_le(data, at + 24)?;
    let name_len = read_u16_le(data, at + 28)? as usize;
    let extra_len = read_u16_le(data, at + 30)? as usize;
    let comment_len = read_u16_le(data, at + 32)? as usize;
    let disk_start = read_u16_le(data, at + 34)?;
    let ext_attr = read_u32_le(data, at + 38)?;
    let local_u32 = read_u32_le(data, at + 42)?;

    if disk_start != 0 || compressed_u32 == u32::MAX || size_u32 == u32::MAX || local_u32 == u32::MAX {
        return None;
    }
    let next = at
        .checked_add(46)?
        .checked_add(name_len)?
        .checked_add(extra_len)?
        .checked_add(comment_len)?;
    if next > data.len() {
        return None;
    }
    let name_bytes = &data[at + 46..at + 46 + name_len];
    let name = std::str::from_utf8(name_bytes).ok()?;
    let segments = entry_path(name)?;
    let directory = name.ends_with('/');

    // Reject encrypted (bit 0) and strongly encrypted (bit 6) entries.
    if (flags & ((1 << 0) | (1 << 6))) != 0 {
        return None;
    }
    // Reject Unix (3) and macOS (19) symlinks & special device/FIFO/socket file types.
    let host_os = version_made_by >> 8;
    if host_os == 3 || host_os == 19 {
        let mode = (ext_attr >> 16) & 0o170_000;
        if mode != 0 && mode != 0o100_000 && mode != 0o040_000 {
            return None;
        }
    }
    // Reject Windows/DOS/NTFS reparse points (symlinks / junctions, FILE_ATTRIBUTE_REPARSE_POINT).
    if matches!(host_os, 0 | 10 | 11 | 14) && (ext_attr & 0x0400) != 0 {
        return None;
    }
    if !directory && segments.is_empty() {
        return None;
    }
    if method != 0 && method != 8 {
        return None;
    }
    let size = u64::from(size_u32);
    let compressed = compressed_u32 as usize;
    if directory {
        if size != 0 || crc32 != 0 {
            return None;
        }
        // Google CWS stores empty Deflate directory entries (`compressed == 2` for `[0x03, 0x00]`);
        // allow only tiny Deflate streams that actually inflate to 0 bytes, and 0 for Store.
        if method == 0 && compressed != 0 {
            return None;
        }
        if method == 8 && compressed > 16 {
            return None;
        }
    } else if size > MAX_ENTRY_BYTES || (method == 0 && compressed_u32 != size_u32) {
        return None;
    }

    // Strict local-file-header consistency check (blocks Janus / differential ZIP parsers).
    let local = local_u32 as usize;
    if local.checked_add(30)? > cd_start || read_u32_le(data, local)? != 0x0403_4b50 {
        return None;
    }
    let local_flags = read_u16_le(data, local + 6)?;
    let local_method = read_u16_le(data, local + 8)?;
    let local_crc32 = read_u32_le(data, local + 14)?;
    let local_comp = read_u32_le(data, local + 18)?;
    let local_size = read_u32_le(data, local + 22)?;
    if (local_flags & ((1 << 0) | (1 << 6))) != 0
        || (local_flags & CRITICAL_FLAG_MASK) != (flags & CRITICAL_FLAG_MASK)
        || local_method != method
    {
        return None;
    }
    // When data-descriptor bit 3 is unset, local CRC and sizes must match central directory.
    if (flags & (1 << 3)) == 0
        && (local_crc32 != crc32 || local_comp != compressed_u32 || local_size != size_u32)
    {
        return None;
    }

    let local_name_len = read_u16_le(data, local + 26)? as usize;
    let local_extra_len = read_u16_le(data, local + 28)? as usize;
    let local_name_end = local.checked_add(30)?.checked_add(local_name_len)?;
    if local_name_end > cd_start || &data[local + 30..local_name_end] != name_bytes {
        return None;
    }
    let data_start = local_name_end.checked_add(local_extra_len)?;
    let data_end = data_start.checked_add(compressed)?;
    if data_end > cd_start {
        return None;
    }
    // Verify Deflate directory entries genuinely decompress to 0 bytes (zero hidden payload).
    if directory && method == 8 && compressed > 0 {
        let mut probe = Vec::new();
        Decoder::new(&data[data_start..data_end], Format::Raw)
            .take(1)
            .read_to_end(&mut probe)
            .ok()?;
        if !probe.is_empty() {
            return None;
        }
    }

    Some((
        ZipEntry { segments, directory, method, crc32, data_start, compressed, size },
        next,
    ))
}

/// Validates an optional ZIP64 EOCD + Locator sitting cleanly between `cd_end` and `eocd`
/// (accepts small archives written with forced ZIP64 while requiring every ZIP64 EOCD field to
/// agree exactly with the 32-bit EOCD, and rejecting unreferenced gaps and multi-disk / >4 GiB
/// archives).
fn valid_zip64_trailer(
    zip: &[u8],
    cd_start: usize,
    cd_size: u32,
    count: usize,
    cd_end: usize,
    eocd: usize,
) -> bool {
    if cd_end == eocd {
        return true;
    }
    // ZIP64 EOCD Locator is 20 bytes immediately preceding EOCD (`PK\x06\x07`).
    let Some(loc_off) = eocd.checked_sub(20) else {
        return false;
    };
    if loc_off < cd_end || read_u32_le(zip, loc_off) != Some(0x0706_4b50) {
        return false;
    }
    let Some(z64_disk) = read_u32_le(zip, loc_off + 4) else { return false };
    let Some(z64_off) = read_u64_le(zip, loc_off + 8) else { return false };
    let Some(total_disks) = read_u32_le(zip, loc_off + 16) else { return false };
    if z64_disk != 0 || total_disks != 1 || z64_off != cd_end as u64 {
        return false;
    }
    // ZIP64 EOCD record starts at `cd_end` (`PK\x06\x06`, minimum 56 bytes) and ends flush at `loc_off`.
    if read_u32_le(zip, cd_end) != Some(0x0606_4b50) {
        return false;
    }
    let Some(rec_len_tail) = read_u64_le(zip, cd_end + 4) else { return false };
    let Some(rec_end) = (cd_end as u64).checked_add(12).and_then(|v| v.checked_add(rec_len_tail)) else {
        return false;
    };
    if rec_len_tail < 44 || rec_end != loc_off as u64 {
        return false;
    }
    let Some(z64_disk_num) = read_u32_le(zip, cd_end + 16) else { return false };
    let Some(z64_cd_disk) = read_u32_le(zip, cd_end + 20) else { return false };
    let Some(z64_disk_entries) = read_u64_le(zip, cd_end + 24) else { return false };
    let Some(z64_total_entries) = read_u64_le(zip, cd_end + 32) else { return false };
    let Some(z64_cd_size) = read_u64_le(zip, cd_end + 40) else { return false };
    let Some(z64_cd_offset) = read_u64_le(zip, cd_end + 48) else { return false };
    z64_disk_num == 0
        && z64_cd_disk == 0
        && z64_disk_entries == count as u64
        && z64_total_entries == count as u64
        && z64_cd_size == u64::from(cd_size)
        && z64_cd_offset == cd_start as u64
}

fn read_u16_le(data: &[u8], off: usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    let b = data.get(off..end)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let b = data.get(off..end)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64_le(data: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    let b = data.get(off..end)?;
    Some(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}
