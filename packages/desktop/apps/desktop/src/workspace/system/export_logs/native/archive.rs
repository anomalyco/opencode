//! The debug archive: the zip's path, its manifest, and the last day's log files in it.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::collect::{collect, collect_named};
use super::zip::Zip;

/// Files older than this stay out (`EXPORT_WINDOW`).
const WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// A larger file exports its tail (`MAX_EXPORT_FILE_SIZE`): server logs grow without rotation.
const MAX_FILE: u64 = 50 * 1024 * 1024;

pub(super) fn write_archive(
    now: i64,
    attempt: u64,
    downloads: &Path,
    logs: Option<&Path>,
    server_logs: &[PathBuf],
    engine_profile: Option<&Path>,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(downloads)?;
    let iso = crate::motion_log::iso(now as f64);
    let stamp_str = stamp(&iso);
    let output = unique_output(downloads, &stamp_str);
    let temp = downloads.join(format!(
        ".opencode-debug-{stamp_str}-{}-{attempt}.zip.part",
        std::process::id()
    ));
    let write_result = write_zip(&temp, now, &iso, logs, server_logs, engine_profile);
    if let Err(e) = write_result {
        drop(std::fs::remove_file(&temp));
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&temp, &output) {
        // If another export claimed `output` in the same instant, try one fresh suffix.
        let fallback = unique_output(downloads, &stamp_str);
        if fallback != output && std::fs::rename(&temp, &fallback).is_ok() {
            return Ok(fallback);
        }
        drop(std::fs::remove_file(&temp));
        return Err(e);
    }
    Ok(output)
}

fn unique_output(downloads: &Path, stamp_str: &str) -> PathBuf {
    let base = ["opencode-debug-", stamp_str].concat();
    let first = downloads.join([base.as_str(), ".zip"].concat());
    if !first.exists() {
        return first;
    }
    for n in 2..=999 {
        let candidate = downloads.join(format!("{base}-{n}.zip"));
        if !candidate.exists() {
            return candidate;
        }
    }
    downloads.join(format!("{base}-{}.zip", std::process::id()))
}

fn write_zip(
    dest: &Path,
    now: i64,
    iso: &str,
    logs: Option<&Path>,
    server_logs: &[PathBuf],
    engine_profile: Option<&Path>,
) -> std::io::Result<()> {
    let cutoff = now - WINDOW_MS;
    let mut files = Vec::new();
    if let Some(dir) = logs {
        collect(dir, "desktop", cutoff, &mut files);
    }
    for (i, dir) in server_logs.iter().enumerate() {
        collect(dir, &format!("server-{}", i + 1), cutoff, &mut files);
    }
    // Include only the host-side engine lifecycle logs (never Chromium debug.log / stderr, which can hold URLs).
    if let Some(profile) = engine_profile {
        collect_named(profile, "browser-engine", &["engine-host.log", "engine-host.prev.log"], cutoff, &mut files);
    }
    let mut zip = Zip::new(BufWriter::new(File::create(dest)?), dos_time(iso));
    let mut truncated: Vec<&str> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    // Reserve one slot for `manifest.json` so `Zip::count` (u16) never overflows.
    let max_files = usize::from(u16::MAX) - 1;
    for f in files.iter().take(max_files) {
        match read_tail(&f.path) {
            Ok((data, was_truncated)) => {
                if was_truncated {
                    truncated.push(f.name.as_str());
                }
                zip.add(&f.name, &data)?;
            }
            Err(e) => {
                skipped.push(json!({ "file": f.name, "error": e.to_string() }));
            }
        }
    }
    let manifest = json!({
        "generated": iso,
        "version": crate::updater::build_version(),
        "channel": crate::updater::build_channel(),
        "name": "OpenCode (Rune)",
        "packaged": !cfg!(debug_assertions),
        "platform": platform(),
        "arch": arch(),
        "userData": crate::dirs::data().map(|d| d.display().to_string()),
        "logs": logs.map(|d| d.display().to_string()),
        "serverLogs": server_logs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>(),
        "truncated": truncated,
        "skipped": skipped,
    });
    zip.add("manifest.json", serde_json::to_string_pretty(&manifest).unwrap_or_default().as_bytes())?;
    zip.finish()
}

/// Reads up to the last `MAX_FILE` bytes of `path`, returning `(bytes, truncated)`.
fn read_tail(path: &Path) -> std::io::Result<(Vec<u8>, bool)> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let offset = len.saturating_sub(MAX_FILE);
    if offset > 0 {
        file.seek(SeekFrom::Start(offset))?;
    }
    let mut data = Vec::with_capacity((len.min(MAX_FILE) as usize).saturating_add(1));
    file.take(MAX_FILE).read_to_end(&mut data)?;
    Ok((data, offset > 0))
}
/// `20261108T031502`: the UTC time without separators (`stamp()`).
fn stamp(iso: &str) -> String {
    let prefix = &iso[..iso.len().min(19)];
    let mut out = String::with_capacity(prefix.len());
    for b in prefix.bytes() {
        if b != b'-' && b != b':' {
            out.push(b as char);
        }
    }
    out
}

/// The UTC time `iso` as a zip entry's DOS time and date.
fn dos_time(iso: &str) -> [u16; 2] {
    let n = |r: std::ops::Range<usize>| iso.get(r).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
    let (y, mo, d, h, mi, s) = (n(0..4).max(1980), n(5..7), n(8..10), n(11..13), n(14..16), n(17..19));
    [h << 11 | mi << 5 | (s / 2), (y - 1980) << 9 | mo << 5 | d]
}

/// Node's `process.platform` and `process.arch` names, as Desktop's manifest has them.
fn platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    }
}