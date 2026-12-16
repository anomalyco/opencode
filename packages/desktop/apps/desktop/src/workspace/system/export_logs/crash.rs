//! `crash.json` diagnostic builder and `<logs>/last-fault.txt` provenance reader for `Export Logs`.
//!
//! Runs on the export worker thread after [`super::diagnostics::capture`] snapshots the in-memory
//! previous-exit state. Explicitly omits raw PIDs and `session_hash` from exported JSON, and
//! inspects `last-fault.txt` through a single nofollow open so symlinks and reparse points are
//! never traversed.
#![forbid(unsafe_code)]

use std::fs::File;
use std::io::Read as _;
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde_json::{Value, json};

use super::archive::{open_regular_nofollow, read_small_file_nofollow};
use super::diagnostics::sanitize_version_str;
use crate::launch::last_exit::{
    self, FLAG_HEAP_ALLOC, FLAG_OS_EXCEPTION, FLAG_PANIC, Previous, RECORD_BYTES, Reason,
};

const LAST_FAULT_PROBE_BYTES: u64 = 512;

/// Provenance captured from `<logs>/last-fault.txt` via a single regular-file nofollow open.
struct LastFaultInfo {
    modified_at: Option<String>,
    bytes: u64,
    version: Option<String>,
}

/// Builds the anonymized `opencode.export.crash.v1` JSON payload for `Export Logs`.
pub(super) fn build_crash_json(
    previous_in_memory: Option<Previous>,
    iso: &str,
    data_dir: Option<&Path>,
    logs_dir: Option<&Path>,
) -> Value {
    let from_disk = || -> Option<Previous> {
        let path = data_dir?.join("last-exit.bin");
        let bytes = read_small_file_nofollow(&path, RECORD_BYTES as u64)?;
        let arr: [u8; RECORD_BYTES] = bytes.as_slice().try_into().ok()?;
        last_exit::decode_record(&arr, false).map(|(p, _)| p)
    };
    let holds = opencode_storage::holds_profile();
    let holds_profile = holds == Some(true);
    let (source, previous) = match previous_in_memory {
        Some(prev) => ("in_memory", Some(prev)),
        None => ("disk_fallback", from_disk()),
    };
    let last_fault = inspect_last_fault(logs_dir);
    // When this process does NOT hold the profile lease and reads a live `Running` record on disk,
    // label it as `active_peer_running` / `liveCurrentProcess` instead of a false `interrupted`.
    let peer_running = source == "disk_fallback"
        && !holds_profile
        && matches!(previous, Some(Previous::Interrupted { .. }));
    let (record_kind, live_current, previous_exit) = if peer_running
        && let Some(Previous::Interrupted { pid: _, seq, recorded_at_ms }) = previous
    {
        (
            "active_peer_running",
            json!({
                "status": "running",
                "seq": seq,
                "startedAt": recorded_at_ms.and_then(format_unix_ms),
            }),
            Value::Null,
        )
    } else {
        // Explicitly omit raw PIDs (`pid`) and `session_hash` from exported crash metadata.
        let record = match previous {
            None => json!({ "status": "none" }),
            Some(Previous::Clean) => json!({ "status": "clean" }),
            Some(Previous::Interrupted { pid: _, seq, recorded_at_ms }) => json!({
                "status": "interrupted",
                "seq": seq,
                "startedAt": recorded_at_ms.and_then(format_unix_ms),
            }),
            Some(Previous::Ended {
                reason,
                flags,
                code,
                pid: _,
                requested_bytes,
                avail_commit_bytes,
                seq,
                session_hash: _,
                consecutive,
                opened_home,
                recorded_at_ms,
            }) => {
                let reason_str = match reason {
                    Reason::OutOfMemory => "out_of_memory",
                    Reason::StackOverflow => "stack_overflow",
                    Reason::Fatal => "fatal",
                };
                let flag_kind = match flags {
                    FLAG_HEAP_ALLOC => "heap_alloc",
                    FLAG_OS_EXCEPTION => "os_exception",
                    FLAG_PANIC => "panic",
                    _ => "unknown",
                };
                let code_hex = (flags == FLAG_OS_EXCEPTION).then(|| format!("0x{code:08X}"));
                json!({
                    "status": "ended",
                    "reason": reason_str,
                    "flagKind": flag_kind,
                    "code": code,
                    "codeHex": code_hex,
                    "requestedBytes": requested_bytes,
                    "availCommitBytes": (avail_commit_bytes != u64::MAX).then_some(avail_commit_bytes),
                    "seq": seq,
                    "consecutive": consecutive,
                    "openedHome": opened_home,
                    "endedAt": recorded_at_ms.and_then(format_unix_ms),
                })
            }
        };
        let kind = if source == "in_memory" { "previous_exit" } else { "disk_record" };
        (kind, Value::Null, record)
    };
    json!({
        "schema": "opencode.export.crash.v1",
        "capturedAt": iso,
        "version": crate::updater::build_version(),
        "channel": crate::updater::build_channel(),
        "commit": crate::updater::build_commit(),
        "holdsProfile": holds_profile,
        "source": source,
        "recordKind": record_kind,
        "lastFaultLogPresent": last_fault.is_some(),
        "lastFaultModifiedAt": last_fault.as_ref().and_then(|f| f.modified_at.as_deref()),
        "lastFaultBytes": last_fault.as_ref().map(|f| f.bytes),
        "lastFaultVersion": last_fault.as_ref().and_then(|f| f.version.as_deref()),
        "liveCurrentProcess": live_current,
        "previousExit": previous_exit,
    })
}

/// Formats Unix epoch milliseconds as `YYYY-MM-DDTHH:MM:SS.sssZ`, matching `capturedAt` while
/// reusing [`last_exit::format_utc_iso`]'s bounded (`1970..=9999`, non-zero) UTC conversion.
fn format_unix_ms(ms: u64) -> Option<String> {
    let mut buf = [0u8; 20];
    if last_exit::format_utc_iso(ms, &mut buf) != buf.len() {
        return None;
    }
    let seconds = std::str::from_utf8(&buf[..19]).ok()?;
    Some(format!("{seconds}.{:03}Z", ms % 1_000))
}

fn inspect_last_fault(logs_dir: Option<&Path>) -> Option<LastFaultInfo> {
    let (file, bytes) = open_regular_nofollow(&logs_dir?.join("last-fault.txt")).ok()??;
    let modified_at = file
        .metadata()
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|dur| u64::try_from(dur.as_millis()).ok())
        .and_then(format_unix_ms);
    let version = read_last_fault_version(file);
    Some(LastFaultInfo { modified_at, bytes, version })
}

/// Parses the validated build version from a `last-fault.txt` header line (`opencode-rune <ver>:`).
fn read_last_fault_version(file: File) -> Option<String> {
    let mut buf = Vec::new();
    file.take(LAST_FAULT_PROBE_BYTES).read_to_end(&mut buf).ok()?;
    let line_end = buf.iter().position(|&b| b == b'\n' || b == b'\r').unwrap_or(buf.len());
    let rest = buf[..line_end].strip_prefix(b"opencode-rune ")?;
    let colon = rest.iter().position(|&b| b == b':')?;
    let before_colon = &rest[..colon];
    let token_end =
        before_colon.iter().position(u8::is_ascii_whitespace).unwrap_or(before_colon.len());
    let token = std::str::from_utf8(&before_colon[..token_end]).ok()?;
    sanitize_version_str(token)
}
