//! Pure-Rust, read-only LevelDB snapshot reader for Chromium `Local Storage` databases.
//!
//! Opens `CURRENT`, replays `MANIFEST-*` `VersionEdit` records, decodes live `.ldb`/`.sst`
//! tables (uncompressed or Snappy), and replays active `.log` write-ahead logs with sequence-number
//! resolution and tombstone shadowing. Never opens, creates, or locks `LOCK`.

#![forbid(unsafe_code)]

mod codec;
mod table;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::ops::Bound;
use std::path::Path;

use crate::codec::{
    VALUE_TYPE_DELETION, VALUE_TYPE_VALUE, for_each_record, invalid_data, read_len_prefixed,
    read_varint32, read_varint64,
};
use crate::table::read_table;

const DEFAULT_MAX_FILE_BYTES: usize = 256 * 1024 * 1024;
const DEFAULT_MAX_BLOCK_BYTES: usize = 64 * 1024 * 1024;
const DEFAULT_MAX_OUTPUT_BYTES: usize = 256 * 1024 * 1024;
const MAX_CURRENT_BYTES: usize = 4096;
const MAX_DIR_FILES: usize = 65_536;
const MAX_LIVE_FILES: usize = 65_536;
const MAX_EDIT_FILES: usize = 65_536;
const MAX_LOG_FILES: usize = 4_096;
const MAX_ENTRIES: usize = 1_048_576;
const WRITE_BATCH_HEADER_LEN: usize = 12;
const BYTEWISE_COMPARATOR: &str = "leveldb.BytewiseComparator";

/// Limits and filtering options for reading a LevelDB snapshot.
#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    /// Load only live entries whose user key starts with this prefix.
    pub prefix: Option<&'a [u8]>,
    /// When `false`, live entries store empty values while deletions are still resolved.
    pub include_values: bool,
    /// Maximum size in bytes of any single file (`CURRENT`, `MANIFEST-*`, `.ldb`/`.sst`, `.log`).
    pub max_file_bytes: usize,
    /// Maximum uncompressed size in bytes of any single SSTable block.
    pub max_block_bytes: usize,
    /// Maximum total bytes of retained keys (and values when `include_values` is `true`).
    pub max_output_bytes: usize,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            prefix: None,
            include_values: true,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_block_bytes: DEFAULT_MAX_BLOCK_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

/// Live key-value pairs recovered from a LevelDB directory, ordered bytewise by key.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    entries: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl Snapshot {
    /// Returns the value for `key`, if present.
    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        self.entries.get(key).map(Vec::as_slice)
    }

    /// Iterates over all live `(key, value)` pairs in bytewise key order.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.entries
            .iter()
            .map(|(k, v)| (k.as_slice(), v.as_slice()))
    }

    /// Iterates over all live keys in bytewise order.
    pub fn keys(&self) -> impl Iterator<Item = &[u8]> {
        self.entries.keys().map(Vec::as_slice)
    }

    /// Iterates over live `(key, value)` pairs whose key starts with `prefix`.
    pub fn prefix<'a>(&'a self, prefix: &'a [u8]) -> impl Iterator<Item = (&'a [u8], &'a [u8])> {
        self.entries
            .range::<[u8], _>((Bound::Included(prefix), Bound::Unbounded))
            .take_while(move |(k, _)| k.starts_with(prefix))
            .map(|(k, v)| (k.as_slice(), v.as_slice()))
    }

    /// Returns the number of live entries in the snapshot.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the snapshot contains no live entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Opens a LevelDB directory read-only using default limits without touching `LOCK`.
pub fn open(dir: &Path) -> io::Result<Snapshot> {
    open_with_options(dir, &Options::default())
}

/// Opens a LevelDB directory read-only with custom filtering and size limits without touching `LOCK`.
pub fn open_with_options(dir: &Path, options: &Options<'_>) -> io::Result<Snapshot> {
    open_source(&DirSource(dir), options)
}

/// Opens an in-memory LevelDB snapshot supplied as `(filename, bytes)` pairs.
pub fn open_memory(files: &[(String, Vec<u8>)], options: &Options<'_>) -> io::Result<Snapshot> {
    open_source(&MemSource(files), options)
}

trait Source {
    fn list_names(&self) -> io::Result<Vec<String>>;
    fn read_file(&self, name: &str, max_bytes: usize) -> io::Result<Cow<'_, [u8]>>;
}

struct DirSource<'a>(&'a Path);

impl Source for DirSource<'_> {
    fn list_names(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(self.0)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && let Some(name) = entry.file_name().to_str()
            {
                if names.len() >= MAX_DIR_FILES {
                    return Err(invalid_data("directory exceeds file count cap"));
                }
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }

    fn read_file(&self, name: &str, max_bytes: usize) -> io::Result<Cow<'_, [u8]>> {
        let path = self.0.join(name);
        // Check-then-open without `libc`/`O_NOFOLLOW`; browser caller copies into a private directory first.
        let meta = fs::symlink_metadata(&path)?;
        if !meta.file_type().is_file() {
            return Err(invalid_data("expected regular file"));
        }
        let file = File::open(&path)?;
        let hint = usize::try_from(meta.len())
            .unwrap_or(max_bytes)
            .min(max_bytes);
        let mut buf = Vec::with_capacity(hint);
        let limit = (max_bytes as u64).saturating_add(1);
        file.take(limit).read_to_end(&mut buf)?;
        if buf.len() > max_bytes {
            return Err(invalid_data("file exceeds size cap"));
        }
        Ok(Cow::Owned(buf))
    }
}

struct MemSource<'a>(&'a [(String, Vec<u8>)]);

impl Source for MemSource<'_> {
    fn list_names(&self) -> io::Result<Vec<String>> {
        if self.0.len() > MAX_DIR_FILES {
            return Err(invalid_data("directory exceeds file count cap"));
        }
        Ok(self.0.iter().map(|(name, _)| name.clone()).collect())
    }

    fn read_file(&self, name: &str, max_bytes: usize) -> io::Result<Cow<'_, [u8]>> {
        let Some((_, bytes)) = self.0.iter().find(|(entry, _)| entry == name) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("missing file: {name}"),
            ));
        };
        if bytes.len() > max_bytes {
            return Err(invalid_data("file exceeds size cap"));
        }
        Ok(Cow::Borrowed(bytes.as_slice()))
    }
}

pub(crate) struct EntryMap<'a> {
    prefix: Option<&'a [u8]>,
    include_values: bool,
    max_output_bytes: usize,
    stored_bytes: usize,
    entries: BTreeMap<Vec<u8>, (u64, Option<Vec<u8>>)>,
}

impl<'a> EntryMap<'a> {
    fn new(options: &Options<'a>) -> Self {
        Self {
            prefix: options.prefix,
            include_values: options.include_values,
            max_output_bytes: options.max_output_bytes,
            stored_bytes: 0,
            entries: BTreeMap::new(),
        }
    }

    pub(crate) fn insert(
        &mut self,
        user_key: &[u8],
        seq: u64,
        value: Option<&[u8]>,
    ) -> io::Result<()> {
        if let Some(prefix) = self.prefix
            && !user_key.starts_with(prefix)
        {
            return Ok(());
        }
        let new_vlen = value.map_or(0, |v| if self.include_values { v.len() } else { 0 });
        if let Some((existing_seq, existing_val)) = self.entries.get_mut(user_key) {
            if seq < *existing_seq {
                return Ok(());
            }
            let old_vlen = existing_val.as_ref().map_or(0, Vec::len);
            let next_bytes = self
                .stored_bytes
                .saturating_sub(old_vlen)
                .checked_add(new_vlen)
                .ok_or_else(|| invalid_data("snapshot size overflow"))?;
            if next_bytes > self.max_output_bytes {
                return Err(invalid_data("snapshot exceeds size cap"));
            }
            self.stored_bytes = next_bytes;
            *existing_seq = seq;
            *existing_val = value.map(|v| {
                if self.include_values {
                    v.to_vec()
                } else {
                    Vec::new()
                }
            });
            return Ok(());
        }
        if self.entries.len() >= MAX_ENTRIES {
            return Err(invalid_data("snapshot exceeds entry count cap"));
        }
        let next_bytes = self
            .stored_bytes
            .checked_add(user_key.len())
            .and_then(|n| n.checked_add(new_vlen))
            .ok_or_else(|| invalid_data("snapshot size overflow"))?;
        if next_bytes > self.max_output_bytes {
            return Err(invalid_data("snapshot exceeds size cap"));
        }
        self.stored_bytes = next_bytes;
        let stored_val = value.map(|v| {
            if self.include_values {
                v.to_vec()
            } else {
                Vec::new()
            }
        });
        self.entries.insert(user_key.to_vec(), (seq, stored_val));
        Ok(())
    }

    fn into_snapshot(self) -> Snapshot {
        let entries = self
            .entries
            .into_iter()
            .filter_map(|(k, (_, v))| v.map(|v| (k, v)))
            .collect();
        Snapshot { entries }
    }
}

#[derive(Default)]
struct Manifest {
    log_number: Option<u64>,
    prev_log_number: Option<u64>,
    next_file_number: Option<u64>,
    last_sequence: Option<u64>,
    live_files: BTreeSet<(u32, u64)>,
}

fn open_source(source: &dyn Source, options: &Options<'_>) -> io::Result<Snapshot> {
    let current_bytes =
        source.read_file("CURRENT", MAX_CURRENT_BYTES.min(options.max_file_bytes))?;
    let manifest_name = parse_manifest_name(&current_bytes)?;
    let manifest_bytes = source.read_file(manifest_name, options.max_file_bytes)?;

    // `for_each_record` ignores a truncated final record at EOF (matching LevelDB's `log::Reader`
    // and `VersionSet::Recover`), so require at least one complete `VersionEdit` alongside the
    // metadata checks below to avoid treating an empty or single-record truncated manifest as an
    // empty database.
    let mut manifest = Manifest::default();
    let mut records = 0usize;
    for_each_record(&manifest_bytes, options.max_file_bytes, |rec| {
        apply_version_edit(rec, &mut manifest)?;
        records += 1;
        Ok(())
    })?;
    if records == 0 {
        return Err(invalid_data("empty or truncated manifest"));
    }

    let log_number = manifest
        .log_number
        .ok_or_else(|| invalid_data("manifest missing log number"))?;
    if manifest.next_file_number.is_none() || manifest.last_sequence.is_none() {
        return Err(invalid_data("manifest missing required metadata"));
    }
    let prev_log_number = manifest.prev_log_number.unwrap_or(0);
    let live_tables: BTreeSet<u64> = manifest
        .live_files
        .into_iter()
        .map(|(_, num)| num)
        .collect();

    let mut tables: BTreeMap<u64, String> = BTreeMap::new();
    let mut logs: Vec<(u64, String)> = Vec::new();
    for name in source.list_names()? {
        match parse_numbered_file(&name) {
            Some((num, FileKind::Table { is_ldb })) => {
                if let Some(existing) = tables.get_mut(&num) {
                    if is_ldb {
                        *existing = name;
                    }
                } else {
                    if tables.len() >= MAX_LIVE_FILES {
                        return Err(invalid_data("directory exceeds table file cap"));
                    }
                    tables.insert(num, name);
                }
            }
            Some((num, FileKind::Log))
                if num >= log_number || (prev_log_number != 0 && num == prev_log_number) =>
            {
                if logs.len() >= MAX_LOG_FILES {
                    return Err(invalid_data("directory exceeds log file cap"));
                }
                logs.push((num, name));
            }
            Some((_, FileKind::Log)) | None => {}
        }
    }

    let mut table_names = Vec::with_capacity(live_tables.len());
    for num in live_tables {
        let name = tables
            .get(&num)
            .ok_or_else(|| invalid_data("missing live table file"))?;
        table_names.push(name.as_str());
    }
    logs.sort_unstable();

    let mut entries = EntryMap::new(options);
    for name in table_names {
        let data = source.read_file(name, options.max_file_bytes)?;
        read_table(&data, options, &mut entries)?;
    }
    for (_, name) in &logs {
        let data = source.read_file(name, options.max_file_bytes)?;
        for_each_record(&data, options.max_file_bytes, |rec| {
            apply_write_batch(rec, &mut entries)
        })?;
    }

    Ok(entries.into_snapshot())
}

fn parse_manifest_name(raw: &[u8]) -> io::Result<&str> {
    let text = std::str::from_utf8(raw).map_err(|_| invalid_data("CURRENT is not valid UTF-8"))?;
    let name = text.trim_end_matches(['\r', '\n']);
    let rest = name
        .strip_prefix("MANIFEST-")
        .ok_or_else(|| invalid_data("CURRENT does not name a MANIFEST file"))?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) || rest.parse::<u64>().is_err()
    {
        return Err(invalid_data("CURRENT manifest number is invalid"));
    }
    Ok(name)
}

enum FileKind {
    Table { is_ldb: bool },
    Log,
}

fn parse_numbered_file(name: &str) -> Option<(u64, FileKind)> {
    let (stem, ext) = name.split_once('.')?;
    if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = stem.parse::<u64>().ok()?;
    let kind = match ext {
        "ldb" => FileKind::Table { is_ldb: true },
        "sst" => FileKind::Table { is_ldb: false },
        "log" => FileKind::Log,
        _ => return None,
    };
    Some((num, kind))
}

fn apply_version_edit(rec: &[u8], manifest: &mut Manifest) -> io::Result<()> {
    let mut pos = 0usize;
    let mut deleted = Vec::new();
    let mut added = Vec::new();
    let mut log_number = None;
    let mut prev_log_number = None;
    let mut next_file_number = None;
    let mut last_sequence = None;

    while pos < rec.len() {
        let tag =
            read_varint32(rec, &mut pos).ok_or_else(|| invalid_data("truncated manifest tag"))?;
        match tag {
            // Comparator
            1 => {
                let raw = read_len_prefixed(rec, &mut pos)
                    .ok_or_else(|| invalid_data("truncated comparator"))?;
                let name = std::str::from_utf8(raw)
                    .map_err(|_| invalid_data("invalid comparator UTF-8"))?;
                if name != BYTEWISE_COMPARATOR {
                    return Err(invalid_data("unsupported comparator"));
                }
            }
            // LogNumber
            2 => {
                log_number = Some(
                    read_varint64(rec, &mut pos)
                        .ok_or_else(|| invalid_data("truncated log number"))?,
                );
            }
            // NextFileNumber
            3 => {
                next_file_number = Some(
                    read_varint64(rec, &mut pos)
                        .ok_or_else(|| invalid_data("truncated next file number"))?,
                );
            }
            // LastSequence
            4 => {
                last_sequence = Some(
                    read_varint64(rec, &mut pos)
                        .ok_or_else(|| invalid_data("truncated last sequence"))?,
                );
            }
            // CompactPointer (level, internal_key)
            5 => {
                if read_varint32(rec, &mut pos).is_none()
                    || read_len_prefixed(rec, &mut pos).is_none()
                {
                    return Err(invalid_data("truncated compact pointer"));
                }
            }
            // DeletedFile (level, file_number)
            6 => {
                let level = read_varint32(rec, &mut pos)
                    .ok_or_else(|| invalid_data("truncated deleted file level"))?;
                let num = read_varint64(rec, &mut pos)
                    .ok_or_else(|| invalid_data("truncated deleted file number"))?;
                if deleted.len() >= MAX_EDIT_FILES {
                    return Err(invalid_data("manifest edit exceeds deleted file cap"));
                }
                deleted.push((level, num));
            }
            // NewFile (level, file_number, file_size, smallest, largest)
            7 => {
                let level = read_varint32(rec, &mut pos)
                    .ok_or_else(|| invalid_data("truncated new file level"))?;
                let num = read_varint64(rec, &mut pos)
                    .ok_or_else(|| invalid_data("truncated new file number"))?;
                if read_varint64(rec, &mut pos).is_none()
                    || read_len_prefixed(rec, &mut pos).is_none()
                    || read_len_prefixed(rec, &mut pos).is_none()
                {
                    return Err(invalid_data("truncated new file entry"));
                }
                if added.len() >= MAX_EDIT_FILES {
                    return Err(invalid_data("manifest edit exceeds added file cap"));
                }
                added.push((level, num));
            }
            // PrevLogNumber
            9 => {
                prev_log_number = Some(
                    read_varint64(rec, &mut pos)
                        .ok_or_else(|| invalid_data("truncated prev log number"))?,
                );
            }
            _ => return Err(invalid_data("unknown manifest tag")),
        }
    }

    if let Some(v) = log_number {
        manifest.log_number = Some(v);
    }
    if let Some(v) = prev_log_number {
        manifest.prev_log_number = Some(v);
    }
    if let Some(v) = next_file_number {
        manifest.next_file_number = Some(v);
    }
    if let Some(v) = last_sequence {
        manifest.last_sequence = Some(v);
    }
    // Apply deletions before additions, matching LevelDB's `VersionSet::Builder::Apply`.
    for entry in deleted {
        manifest.live_files.remove(&entry);
    }
    for entry in added {
        if !manifest.live_files.contains(&entry) && manifest.live_files.len() >= MAX_LIVE_FILES {
            return Err(invalid_data("manifest exceeds live file cap"));
        }
        manifest.live_files.insert(entry);
    }
    Ok(())
}

fn apply_write_batch(rec: &[u8], entries: &mut EntryMap<'_>) -> io::Result<()> {
    if rec.len() < WRITE_BATCH_HEADER_LEN {
        return Err(invalid_data("truncated write batch header"));
    }
    let mut seq = u64::from_le_bytes([
        rec[0], rec[1], rec[2], rec[3], rec[4], rec[5], rec[6], rec[7],
    ]);
    let count = u32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]);
    let mut pos = WRITE_BATCH_HEADER_LEN;
    for _ in 0..count {
        let &tag = rec
            .get(pos)
            .ok_or_else(|| invalid_data("truncated write batch"))?;
        pos += 1;
        let key = read_len_prefixed(rec, &mut pos)
            .ok_or_else(|| invalid_data("truncated write batch key"))?;
        match tag {
            VALUE_TYPE_DELETION => entries.insert(key, seq, None)?,
            VALUE_TYPE_VALUE => {
                let value = read_len_prefixed(rec, &mut pos)
                    .ok_or_else(|| invalid_data("truncated write batch value"))?;
                entries.insert(key, seq, Some(value))?;
            }
            _ => return Err(invalid_data("unknown write batch tag")),
        }
        seq = seq
            .checked_add(1)
            .ok_or_else(|| invalid_data("write batch sequence overflow"))?;
    }
    if pos != rec.len() {
        return Err(invalid_data("write batch trailing bytes"));
    }
    Ok(())
}
