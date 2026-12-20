//! Fixed 64-byte binary codec (`last-exit.bin`) and FNV-1a session ID hash for `last_exit`.

use super::{
    Previous, RECORD_BYTES, Reason, TAG_CLEAN, TAG_FATAL, TAG_OUT_OF_MEMORY, TAG_RUNNING,
    TAG_STACK_OVERFLOW,
};

const MAGIC: u32 = 0x4558_5431; // "EXT1"
const VERSION: u16 = 1;

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

pub(super) fn hash_session(id: &str) -> u64 {
    if id.is_empty() {
        return 0;
    }
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in id.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01B3);
    }
    h | 1
}

/// Encodes a 64-byte v1 `last-exit.bin` record on the stack (zero allocations, locks, or syscalls;
/// strictly async-signal-safe). Bytes `52..60` store `recorded_at_ms` (Unix UTC milliseconds, `0`
/// when unavailable or written by older builds), covered by the trailing CRC32 over `0..60`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_record(
    tag: u8,
    flags: u8,
    code: u32,
    pid: u32,
    requested_bytes: u64,
    avail_commit_bytes: u64,
    seq: u64,
    session_hash: u64,
    consecutive: u32,
    recorded_at_ms: u64,
) -> [u8; RECORD_BYTES] {
    let mut buf = [0u8; RECORD_BYTES];
    buf[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    buf[4..6].copy_from_slice(&VERSION.to_le_bytes());
    buf[6] = tag;
    buf[7] = flags;
    buf[8..12].copy_from_slice(&code.to_le_bytes());
    buf[12..16].copy_from_slice(&pid.to_le_bytes());
    buf[16..24].copy_from_slice(&requested_bytes.to_le_bytes());
    buf[24..32].copy_from_slice(&avail_commit_bytes.to_le_bytes());
    buf[32..40].copy_from_slice(&seq.to_le_bytes());
    buf[40..48].copy_from_slice(&session_hash.to_le_bytes());
    buf[48..52].copy_from_slice(&consecutive.to_le_bytes());
    buf[52..60].copy_from_slice(&recorded_at_ms.to_le_bytes());
    let sum = crc32(&buf[0..60]);
    buf[60..64].copy_from_slice(&sum.to_le_bytes());
    buf
}

#[derive(Clone, Copy)]
pub(super) struct RawFields {
    pub(super) tag: u8,
    pub(super) flags: u8,
    pub(super) code: u32,
    pub(super) pid: u32,
    pub(super) requested_bytes: u64,
    pub(super) avail_commit_bytes: u64,
    pub(super) seq: u64,
    pub(super) session_hash: u64,
    pub(super) consecutive: u32,
    pub(super) recorded_at_ms: u64,
}

pub(super) fn decode_raw_fields(buf: &[u8; RECORD_BYTES]) -> Option<RawFields> {
    if u32::from_le_bytes(buf[0..4].try_into().ok()?) != MAGIC {
        return None;
    }
    if u16::from_le_bytes(buf[4..6].try_into().ok()?) != VERSION {
        return None;
    }
    if u32::from_le_bytes(buf[60..64].try_into().ok()?) != crc32(&buf[0..60]) {
        return None;
    }
    Some(RawFields {
        tag: buf[6],
        flags: buf[7],
        code: u32::from_le_bytes(buf[8..12].try_into().ok()?),
        pid: u32::from_le_bytes(buf[12..16].try_into().ok()?),
        requested_bytes: u64::from_le_bytes(buf[16..24].try_into().ok()?),
        avail_commit_bytes: u64::from_le_bytes(buf[24..32].try_into().ok()?),
        seq: u64::from_le_bytes(buf[32..40].try_into().ok()?),
        session_hash: u64::from_le_bytes(buf[40..48].try_into().ok()?),
        consecutive: u32::from_le_bytes(buf[48..52].try_into().ok()?),
        recorded_at_ms: u64::from_le_bytes(buf[52..60].try_into().ok()?),
    })
}

pub(crate) fn decode_record(buf: &[u8; RECORD_BYTES], opened_home: bool) -> Option<(Previous, u64)> {
    let raw = decode_raw_fields(buf)?;
    let recorded_at_ms = (raw.recorded_at_ms != 0).then_some(raw.recorded_at_ms);
    let reason = match raw.tag {
        TAG_CLEAN => return Some((Previous::Clean, raw.seq)),
        TAG_RUNNING => {
            return Some((Previous::Interrupted { pid: raw.pid, seq: raw.seq, recorded_at_ms }, raw.seq));
        }
        TAG_OUT_OF_MEMORY => Reason::OutOfMemory,
        TAG_STACK_OVERFLOW => Reason::StackOverflow,
        TAG_FATAL => Reason::Fatal,
        _ => return None,
    };
    Some((
        Previous::Ended {
            reason,
            flags: raw.flags,
            code: raw.code,
            pid: raw.pid,
            requested_bytes: raw.requested_bytes,
            avail_commit_bytes: raw.avail_commit_bytes,
            seq: raw.seq,
            session_hash: raw.session_hash,
            consecutive: raw.consecutive.max(1),
            opened_home,
            recorded_at_ms,
        },
        raw.seq,
    ))
}
