//! Low-level LevelDB binary framing: masked CRC32C (Castagnoli), LEB128 varints, and 32 KiB
//! write-ahead log record reassembly shared by `MANIFEST-*` and `.log` files.

use std::borrow::Cow;
use std::io;

pub(crate) const VALUE_TYPE_DELETION: u8 = 0;
pub(crate) const VALUE_TYPE_VALUE: u8 = 1;

const LOG_BLOCK_SIZE: usize = 32 * 1024;
const LOG_HEADER_SIZE: usize = 7;
const CRC_MASK_DELTA: u32 = 0xa282_ead8;
const CRC32C_POLY: u32 = 0x82f6_3b78;

const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ CRC32C_POLY
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

fn crc32c_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc = (crc >> 8) ^ CRC32C_TABLE[((crc as u8) ^ b) as usize];
    }
    crc
}

/// Computes the CRC32C (Castagnoli) checksum of `first || second`.
pub(crate) fn crc32c_two(first: &[u8], second: &[u8]) -> u32 {
    !crc32c_update(crc32c_update(!0u32, first), second)
}

/// Reverses LevelDB's `Mask(crc) = ((crc >> 15) | (crc << 17)) + 0xa282ead8`.
pub(crate) fn unmask_crc(masked: u32) -> u32 {
    masked.wrapping_sub(CRC_MASK_DELTA).rotate_right(17)
}

#[cold]
#[inline(never)]
pub(crate) fn invalid_data(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Decodes an unsigned 64-bit LEB128 varint, rejecting truncated or overflowing encodings.
pub(crate) fn read_varint_u64(src: &[u8], pos: &mut usize) -> Option<u64> {
    let mut out = 0u64;
    let mut shift = 0u32;
    while let Some(&b) = src.get(*pos) {
        *pos += 1;
        if shift == 63 && b > 1 {
            return None;
        }
        out |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(out);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
    None
}

pub(crate) fn read_varint_usize(src: &[u8], pos: &mut usize) -> Option<usize> {
    usize::try_from(read_varint_u64(src, pos)?).ok()
}

pub(crate) fn read_len_prefixed<'a>(src: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let len = read_varint_usize(src, pos)?;
    let end = pos.checked_add(len)?;
    let slice = src.get(*pos..end)?;
    *pos = end;
    Some(slice)
}

enum FragmentState {
    Idle,
    Assembling(Vec<u8>),
}

enum FragmentEffect<'a> {
    Continue,
    Emit(Cow<'a, [u8]>),
    Stop,
}

impl FragmentState {
    fn step<'a>(
        &mut self,
        kind: u8,
        payload: &'a [u8],
        max_bytes: usize,
    ) -> io::Result<FragmentEffect<'a>> {
        match kind {
            // Full
            1 => {
                *self = Self::Idle;
                Ok(FragmentEffect::Emit(Cow::Borrowed(payload)))
            }
            // First
            2 => {
                if payload.len() > max_bytes {
                    *self = Self::Idle;
                    return Err(invalid_data("log record exceeds size cap"));
                }
                *self = Self::Assembling(payload.to_vec());
                Ok(FragmentEffect::Continue)
            }
            // Middle
            3 => {
                if let Self::Assembling(buf) = self {
                    if buf.len().saturating_add(payload.len()) > max_bytes {
                        *self = Self::Idle;
                        return Err(invalid_data("log record exceeds size cap"));
                    }
                    buf.extend_from_slice(payload);
                }
                Ok(FragmentEffect::Continue)
            }
            // Last
            4 => {
                let Self::Assembling(mut buf) = std::mem::replace(self, Self::Idle) else {
                    return Ok(FragmentEffect::Continue);
                };
                if buf.len().saturating_add(payload.len()) > max_bytes {
                    return Err(invalid_data("log record exceeds size cap"));
                }
                buf.extend_from_slice(payload);
                Ok(FragmentEffect::Emit(Cow::Owned(buf)))
            }
            _ => {
                *self = Self::Idle;
                Ok(FragmentEffect::Stop)
            }
        }
    }
}

/// Iterates checksum-verified logical records in a LevelDB WAL or `MANIFEST-*` file.
///
/// Stops cleanly on a truncated, checksum-mismatched, or unknown-type trailing fragment so
/// snapshots taken from a live or previously crashed Chromium profile keep committed records.
pub(crate) fn for_each_record(
    data: &[u8],
    max_record_bytes: usize,
    mut on_record: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut state = FragmentState::Idle;
    let mut block_off = 0usize;
    while block_off < data.len() {
        let block_end = block_off.saturating_add(LOG_BLOCK_SIZE).min(data.len());
        let mut pos = block_off;
        while block_end - pos >= LOG_HEADER_SIZE {
            let stored_crc =
                u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
            let len = usize::from(u16::from_le_bytes([data[pos + 4], data[pos + 5]]));
            let kind = data[pos + 6];
            if stored_crc == 0 && len == 0 && kind == 0 {
                // Zero-filled block trailer or preallocated tail.
                state = FragmentState::Idle;
                break;
            }
            let payload_start = pos + LOG_HEADER_SIZE;
            if len > block_end - payload_start {
                return Ok(());
            }
            let payload = &data[payload_start..payload_start + len];
            if crc32c_two(&[kind], payload) != unmask_crc(stored_crc) {
                return Ok(());
            }
            pos = payload_start + len;
            match state.step(kind, payload, max_record_bytes)? {
                FragmentEffect::Continue => {}
                FragmentEffect::Emit(record) => on_record(&record)?,
                FragmentEffect::Stop => return Ok(()),
            }
        }
        block_off = block_end;
    }
    Ok(())
}
