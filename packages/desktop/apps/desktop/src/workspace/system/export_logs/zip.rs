//! Minimal PKZIP 2.0 deflated writer and timestamp helpers for `Export Logs`.

use std::io::Write;

/// `20261108T031502`: the UTC time without separators (`stamp()`).
pub(super) fn stamp(iso: &str) -> String {
    let prefix = &iso[..iso.floor_char_boundary(iso.len().min(19))];
    let mut out = String::with_capacity(prefix.len());
    for b in prefix.bytes() {
        if b != b'-' && b != b':' {
            out.push(b as char);
        }
    }
    out
}

/// The UTC time `iso` as a zip entry's DOS time and date.
pub(super) fn dos_time(iso: &str) -> [u16; 2] {
    let n = |r: std::ops::Range<usize>| iso.get(r).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
    let (y, mo, d, h, mi, s) =
        (n(0..4).max(1980), n(5..7), n(8..10), n(11..13), n(14..16), n(17..19));
    [h << 11 | mi << 5 | (s / 2), (y - 1980) << 9 | mo << 5 | d]
}

/// A zip writer for deflated entries (PKZIP 2.0, no data descriptors, so every unzipper and
/// macOS Archive Utility read it).
pub(super) struct Zip<W: Write> {
    out: W,
    time: [u16; 2],
    at: u64,
    central: Vec<u8>,
    count: u16,
}

impl<W: Write> Zip<W> {
    pub(super) fn new(out: W, time: [u16; 2]) -> Self {
        Zip { out, time, at: 0, central: Vec::new(), count: 0 }
    }

    pub(super) fn bytes_written(&self) -> u64 {
        self.at
    }

    pub(super) fn add(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        let mut enc =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(data)?;
        let packed = enc.finish()?;
        let crc = crc32fast::hash(data);
        let (name, offset) = (name.as_bytes(), u32::try_from(self.at).unwrap_or(u32::MAX));
        let sizes = [
            u32::try_from(packed.len()).unwrap_or(u32::MAX),
            u32::try_from(data.len()).unwrap_or(u32::MAX),
        ];
        let time = self.time;
        let common = |h: &mut Vec<u8>| {
            h.extend_from_slice(&20u16.to_le_bytes());
            h.extend_from_slice(&(1u16 << 11).to_le_bytes());
            h.extend_from_slice(&8u16.to_le_bytes());
            h.extend_from_slice(&time[0].to_le_bytes());
            h.extend_from_slice(&time[1].to_le_bytes());
            h.extend_from_slice(&crc.to_le_bytes());
            h.extend_from_slice(&sizes[0].to_le_bytes());
            h.extend_from_slice(&sizes[1].to_le_bytes());
            h.extend_from_slice(&(name.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes());
        };
        let mut local = Vec::with_capacity(30 + name.len());
        local.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        common(&mut local);
        local.extend_from_slice(name);
        self.out.write_all(&local)?;
        self.out.write_all(&packed)?;
        self.at += (local.len() + packed.len()) as u64;
        let c = &mut self.central;
        c.reserve(46 + name.len());
        c.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        c.extend_from_slice(&20u16.to_le_bytes());
        common(c);
        c.extend_from_slice(&[0u8; 10]);
        c.extend_from_slice(&offset.to_le_bytes());
        c.extend_from_slice(name);
        self.count += 1;
        Ok(())
    }

    pub(super) fn finish(mut self) -> std::io::Result<()> {
        let size = self.central.len() as u32;
        self.out.write_all(&self.central)?;
        let mut end = [0u8; 22];
        end[0..4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
        end[8..10].copy_from_slice(&self.count.to_le_bytes());
        end[10..12].copy_from_slice(&self.count.to_le_bytes());
        end[12..16].copy_from_slice(&size.to_le_bytes());
        end[16..20].copy_from_slice(&u32::try_from(self.at).unwrap_or(u32::MAX).to_le_bytes());
        self.out.write_all(&end)?;
        self.out.flush()
    }
}
