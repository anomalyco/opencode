//! Restore row fingerprints and encoded draft journal fingerprints.

use serde_json::Value;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

/// Content digest `(byte_len, hash_lo, hash_hi)` of serialized JSON text, replacing full
/// `serde_json::Value` DOM trees and draft `String`s in [`Written`].
pub(crate) type Digest = (usize, u64, u64);

struct DigestWriter {
    len: usize,
    h1: DefaultHasher,
    h2: DefaultHasher,
}

impl DigestWriter {
    fn new() -> Self {
        let mut h2 = DefaultHasher::new();
        h2.write(&[0x5a, 0xa5, 0x3c, 0xc3, 0x96, 0x69, 0xf0, 0x0f]);
        Self {
            len: 0,
            h1: DefaultHasher::new(),
            h2,
        }
    }

    fn feed(&mut self, buf: &[u8]) {
        self.len = self.len.saturating_add(buf.len());
        self.h1.write(buf);
        self.h2.write(buf);
    }

    fn digest(self) -> Digest {
        (self.len, self.h1.finish(), self.h2.finish())
    }
}

impl std::io::Write for DigestWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.feed(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn digest_str(s: &str) -> Digest {
    let mut w = DigestWriter::new();
    w.feed(s.as_bytes());
    w.digest()
}

/// A draft read from storage compares against its encoded journal text. Window and global
/// rows compare Values directly, so only the storage write has to encode them.
pub(crate) trait ValueDigest {
    fn of(value: &Value) -> Self;
}

impl ValueDigest for Digest {
    fn of(value: &Value) -> Self {
        let mut writer = DigestWriter::new();
        opencode_kit::json::to_writer_dyn(&mut writer, value).expect("a JSON value is serializable");
        writer.digest()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RowDigest(Digest);

impl Hasher for DigestWriter {
    fn write(&mut self, bytes: &[u8]) {
        self.feed(bytes);
    }
    fn finish(&self) -> u64 {
        self.h1.finish()
    }
}

/// Hash JSON structurally, with a representation tag on every number (including nested
/// ones). Number's own hash normalizes signed zero, but feeds integers and float bits
/// into the same payload. Without the tag, e.g. 1.0 aliases its IEEE bits as an integer.
fn hash_value(value: &Value, writer: &mut DigestWriter) {
    std::mem::discriminant(value).hash(writer);
    match value {
        Value::Null => {}
        Value::Bool(v) => v.hash(writer),
        Value::Number(v) => {
            let tag = if v.is_u64() {
                b'u'
            } else if v.is_i64() {
                b'i'
            } else {
                b'f'
            };
            tag.hash(writer);
            v.hash(writer);
        }
        Value::String(v) => v.hash(writer),
        Value::Array(values) => {
            values.len().hash(writer);
            for item in values {
                hash_value(item, writer);
            }
        }
        Value::Object(map) => {
            // Preserve JSON object equality regardless of insertion order without allocating or
            // sorting a temporary entry Vec: fold each `(key, value)` digest through independent
            // SplitMix64-mixed XOR and wrapping-add accumulators.
            map.len().hash(writer);
            let mut xor1 = 0u64;
            let mut sum1 = 0u64;
            let mut xor2 = 0u64;
            let mut sum2 = 0u64;
            let mut len_sum = 0u64;
            for (key, value) in map {
                let mut entry = DigestWriter::new();
                key.hash(&mut entry);
                hash_value(value, &mut entry);
                let (elen, e1, e2) = entry.digest();
                let m1 = splitmix64(e1 ^ splitmix64((elen as u64).wrapping_add(0x9e37_79b9_7f4a_7c15)));
                let m2 = splitmix64(e2 ^ splitmix64(e1.wrapping_add(0x517c_c1b7_2722_0a95)));
                xor1 ^= m1;
                sum1 = sum1.wrapping_add(m1);
                xor2 ^= m2;
                sum2 = sum2.wrapping_add(m2);
                len_sum = len_sum.wrapping_add(elen as u64);
            }
            len_sum.hash(writer);
            xor1.hash(writer);
            sum1.hash(writer);
            xor2.hash(writer);
            sum2.hash(writer);
        }
    }
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

impl ValueDigest for RowDigest {
    fn of(value: &Value) -> Self {
        let mut writer = DigestWriter::new();
        hash_value(value, &mut writer);
        Self(writer.digest())
    }
}

pub(crate) fn digest_value<D: ValueDigest>(value: &Value) -> D {
    D::of(value)
}

/// Content digests of the rows this window last wrote (or read): its keys and each draft document.
#[derive(Default)]
pub(crate) struct Written {
    pub(crate) keys: HashMap<&'static str, RowDigest>,
    pub(crate) drafts: HashMap<String, Digest>,
}

impl Written {
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .keys
            .capacity()
            .saturating_mul(size_of::<&'static str>() + size_of::<RowDigest>() + 1)
            .saturating_add(
                self.drafts
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<Digest>() + 1),
            );
        for k in self.drafts.keys() {
            total = total.saturating_add(k.capacity());
        }
        total
    }
}
