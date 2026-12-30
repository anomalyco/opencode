//! Read-only LevelDB SSTable (`.ldb` / `.sst`) decoder with bounded Snappy decompression and
//! CRC32C verification.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io;

use crate::codec::{
    VALUE_TYPE_DELETION, VALUE_TYPE_VALUE, crc32c_two, invalid_data, read_varint32_usize,
    read_varint64_usize, unmask_crc,
};
use crate::{EntryMap, Options};

const FOOTER_LEN: usize = 48;
const FOOTER_BODY_LEN: usize = 40;
const TABLE_MAGIC: u64 = 0xdb47_7524_8b80_fb57;
const BLOCK_TRAILER_LEN: usize = 5;
const COMPRESSION_NONE: u8 = 0;
const COMPRESSION_SNAPPY: u8 = 1;
const INTERNAL_TAG_LEN: usize = 8;
const MAX_INDEX_BLOCKS: usize = 262_144;
const MAX_BLOCK_ENTRIES: usize = 262_144;

#[derive(Clone, Copy)]
struct BlockHandle {
    offset: usize,
    size: usize,
}

impl BlockHandle {
    fn decode(src: &[u8], pos: &mut usize) -> io::Result<Self> {
        let offset =
            read_varint64_usize(src, pos).ok_or_else(|| invalid_data("invalid block offset"))?;
        let size =
            read_varint64_usize(src, pos).ok_or_else(|| invalid_data("invalid block size"))?;
        Ok(Self { offset, size })
    }

    fn check_bounds(self, data_end: usize) -> io::Result<()> {
        let end = self
            .offset
            .checked_add(self.size)
            .and_then(|n| n.checked_add(BLOCK_TRAILER_LEN))
            .ok_or_else(|| invalid_data("block range overflow"))?;
        if end > data_end {
            return Err(invalid_data("block handle past end of table data"));
        }
        Ok(())
    }
}

/// Decodes one SSTable into `entries`, verifying footer magic, block bounds, and CRC32C checksums.
pub(crate) fn read_table(
    data: &[u8],
    options: &Options<'_>,
    entries: &mut EntryMap<'_>,
) -> io::Result<()> {
    if data.len() < FOOTER_LEN {
        return Err(invalid_data("truncated sstable"));
    }
    let data_end = data.len() - FOOTER_LEN;
    let body = &data[..data_end];
    let footer = &data[data_end..];
    let magic = u64::from_le_bytes([
        footer[40], footer[41], footer[42], footer[43], footer[44], footer[45], footer[46],
        footer[47],
    ]);
    if magic != TABLE_MAGIC {
        return Err(invalid_data("invalid sstable magic"));
    }

    let mut fpos = 0usize;
    let metaindex = BlockHandle::decode(&footer[..FOOTER_BODY_LEN], &mut fpos)?;
    let index = BlockHandle::decode(&footer[..FOOTER_BODY_LEN], &mut fpos)?;
    metaindex.check_bounds(data_end)?;

    let index_block = read_block(body, index, options.max_block_bytes)?;
    let mut seen_offsets = BTreeSet::new();
    let mut past_prefix = false;

    for_each_block_entry(&index_block, |sep_key, handle_bytes| {
        let mut hpos = 0usize;
        let handle = BlockHandle::decode(handle_bytes, &mut hpos)?;
        handle.check_bounds(data_end)?;
        if seen_offsets.len() >= MAX_INDEX_BLOCKS {
            return Err(invalid_data("sstable exceeds index block cap"));
        }
        if !seen_offsets.insert(handle.offset) {
            return Err(invalid_data("duplicate data block offset"));
        }
        if let Some(prefix) = options.prefix {
            if sep_key.len() < INTERNAL_TAG_LEN {
                return Err(invalid_data("truncated index key"));
            }
            let sep_user = &sep_key[..sep_key.len() - INTERNAL_TAG_LEN];
            if past_prefix || sep_user < prefix {
                return Ok(());
            }
            // The separator bounds this block from above; later blocks start strictly after it.
            if !sep_user.starts_with(prefix) {
                past_prefix = true;
            }
        }
        let data_block = read_block(body, handle, options.max_block_bytes)?;
        for_each_block_entry(&data_block, |internal_key, value| {
            if internal_key.len() < INTERNAL_TAG_LEN {
                return Err(invalid_data("truncated internal key"));
            }
            let split = internal_key.len() - INTERNAL_TAG_LEN;
            let user_key = &internal_key[..split];
            let tag = u64::from_le_bytes([
                internal_key[split],
                internal_key[split + 1],
                internal_key[split + 2],
                internal_key[split + 3],
                internal_key[split + 4],
                internal_key[split + 5],
                internal_key[split + 6],
                internal_key[split + 7],
            ]);
            let kind = (tag & 0xff) as u8;
            let seq = tag >> 8;
            match kind {
                VALUE_TYPE_DELETION => entries.insert(user_key, seq, None),
                VALUE_TYPE_VALUE => entries.insert(user_key, seq, Some(value)),
                _ => Err(invalid_data("unknown value type")),
            }
        })
    })
}

fn read_block(
    body: &[u8],
    handle: BlockHandle,
    max_block_bytes: usize,
) -> io::Result<Cow<'_, [u8]>> {
    handle.check_bounds(body.len())?;
    let payload_end = handle.offset + handle.size;
    let payload = &body[handle.offset..payload_end];
    let compression = body[payload_end];
    let crc_start = payload_end + 1;
    let stored_crc = u32::from_le_bytes([
        body[crc_start],
        body[crc_start + 1],
        body[crc_start + 2],
        body[crc_start + 3],
    ]);
    if crc32c_two(payload, &[compression]) != unmask_crc(stored_crc) {
        return Err(invalid_data("block checksum mismatch"));
    }
    match compression {
        COMPRESSION_NONE => {
            if payload.len() > max_block_bytes {
                return Err(invalid_data("block exceeds size cap"));
            }
            Ok(Cow::Borrowed(payload))
        }
        COMPRESSION_SNAPPY => {
            let dec_len = snap::raw::decompress_len(payload)
                .map_err(|_| invalid_data("invalid snappy block header"))?;
            if dec_len > max_block_bytes {
                return Err(invalid_data("snappy block exceeds size cap"));
            }
            let mut out = vec![0u8; dec_len];
            let written = snap::raw::Decoder::new()
                .decompress(payload, &mut out)
                .map_err(|_| invalid_data("corrupt snappy block"))?;
            out.truncate(written);
            Ok(Cow::Owned(out))
        }
        _ => Err(invalid_data("unsupported block compression")),
    }
}

fn for_each_block_entry(
    block: &[u8],
    mut on_entry: impl FnMut(&[u8], &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    if block.len() < 4 {
        return Err(invalid_data("truncated block"));
    }
    let tail = block.len() - 4;
    let n_restarts = u32::from_le_bytes([
        block[tail],
        block[tail + 1],
        block[tail + 2],
        block[tail + 3],
    ]) as usize;
    let restarts_bytes = n_restarts
        .checked_mul(4)
        .and_then(|n| n.checked_add(4))
        .ok_or_else(|| invalid_data("block restart array overflow"))?;
    if restarts_bytes > block.len() {
        return Err(invalid_data("block restarts exceed length"));
    }
    let entries_end = block.len() - restarts_bytes;
    let entries_slice = &block[..entries_end];
    let mut pos = 0usize;
    let mut count = 0usize;
    let mut key = Vec::new();
    while pos < entries_end {
        if count >= MAX_BLOCK_ENTRIES {
            return Err(invalid_data("block exceeds entry count cap"));
        }
        count += 1;
        let shared = read_varint32_usize(entries_slice, &mut pos)
            .ok_or_else(|| invalid_data("truncated block shared length"))?;
        let non_shared = read_varint32_usize(entries_slice, &mut pos)
            .ok_or_else(|| invalid_data("truncated block non-shared length"))?;
        let val_len = read_varint32_usize(entries_slice, &mut pos)
            .ok_or_else(|| invalid_data("truncated block value length"))?;
        if shared > key.len() {
            return Err(invalid_data(
                "block entry shared prefix exceeds previous key",
            ));
        }
        let key_end = pos
            .checked_add(non_shared)
            .ok_or_else(|| invalid_data("block key overflow"))?;
        let val_end = key_end
            .checked_add(val_len)
            .ok_or_else(|| invalid_data("block value overflow"))?;
        if val_end > entries_end {
            return Err(invalid_data("block entry exceeds block"));
        }
        key.truncate(shared);
        key.extend_from_slice(&entries_slice[pos..key_end]);
        on_entry(&key, &entries_slice[key_end..val_end])?;
        pos = val_end;
    }
    Ok(())
}
