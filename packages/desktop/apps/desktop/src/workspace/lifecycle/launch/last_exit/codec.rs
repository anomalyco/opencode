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
    let sum = crc32(&buf[0..60]);
    buf[60..64].copy_from_slice(&sum.to_le_bytes());
    buf
}

pub(super) type RawFields = (u8, u8, u32, u32, u64, u64, u64, u64, u32);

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
    Some((
        buf[6],
        buf[7],
        u32::from_le_bytes(buf[8..12].try_into().ok()?),
        u32::from_le_bytes(buf[12..16].try_into().ok()?),
        u64::from_le_bytes(buf[16..24].try_into().ok()?),
        u64::from_le_bytes(buf[24..32].try_into().ok()?),
        u64::from_le_bytes(buf[32..40].try_into().ok()?),
        u64::from_le_bytes(buf[40..48].try_into().ok()?),
        u32::from_le_bytes(buf[48..52].try_into().ok()?),
    ))
}

pub(crate) fn decode_record(buf: &[u8; RECORD_BYTES], opened_home: bool) -> Option<(Previous, u64)> {
    let (tag, flags, code, pid, requested_bytes, avail_commit_bytes, seq, session_hash, consecutive) =
        decode_raw_fields(buf)?;
    let reason = match tag {
        TAG_CLEAN => return Some((Previous::Clean, seq)),
        TAG_RUNNING => return Some((Previous::Interrupted { pid, seq }, seq)),
        TAG_OUT_OF_MEMORY => Reason::OutOfMemory,
        TAG_STACK_OVERFLOW => Reason::StackOverflow,
        TAG_FATAL => Reason::Fatal,
        _ => return None,
    };
    Some((
        Previous::Ended {
            reason,
            flags,
            code,
            pid,
            requested_bytes,
            avail_commit_bytes,
            seq,
            session_hash,
            consecutive: consecutive.max(1),
            opened_home,
        },
        seq,
    ))
}
