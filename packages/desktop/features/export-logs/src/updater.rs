//! `updater.json` diagnostic builder and allowlisted `updater/` log collector for `Export Logs`.
//!
//! Runs on the export worker thread after [`super::diagnostics::capture`] snapshots the UI-thread
//! updater state. Explicitly omits feed URLs, `rolloutBucket`, raw `(dev, ino)` bundle receipts,
//! archive digests, and raw free-text error strings. Collects strictly `apply.log` (256 KiB tail)
//! and `apply-timing.json` (64 KiB cap) from the top level of the updates directory without
//! recursion, symlink/junction traversal, 24-hour `mtime` cutoff, or line-level window filtering.
#![forbid(unsafe_code)]

use std::io::{ErrorKind, Read as _};
use std::path::Path;

use net_trust::sidecar::is_reparse_or_symlink;
use serde_json::{Value, json};

use super::archive::{open_regular_nofollow, read_small_file_nofollow, read_tail_capped};
use super::diagnostics::sanitize_version_str;
use super::host::{UpdaterDiagnostic, WorkerHooks};
use super::redact::Redactor;

/// Tail cap for `<updates>/apply.log` (`256 KiB`).
const MAX_APPLY_LOG_BYTES: u64 = 256 * 1024;
/// Whole-file cap for `<updates>/apply-timing.json` (`64 KiB`) so valid JSON is never truncated.
const MAX_APPLY_TIMING_BYTES: u64 = 64 * 1024;

/// A single redacted updater file ready to write into the export archive.
pub(super) struct UpdaterFile {
    pub(super) entry_name: &'static str,
    pub(super) bytes: Vec<u8>,
    pub(super) truncated: bool,
}

/// Strictly allowlisted updater files collected from the top level of `<updates>/`.
#[derive(Default)]
pub(super) struct UpdaterFiles {
    pub(super) files: Vec<UpdaterFile>,
    pub(super) excluded_binary_count: usize,
}

/// Builds the anonymized `opencode.export.updater.v1` JSON payload on the export worker thread.
///
/// The returned `Value` still runs through [`Redactor::redact_json`] in `diagnostics::finalize`.
pub(super) fn build_updater_json(
    ui: &UpdaterDiagnostic,
    iso: &str,
    worker: WorkerHooks,
) -> Value {
    let store = (worker.read_updater_store)(read_small_file_nofollow).map(|s| {
        let installed_release = s.installed_release.map(|r| {
            json!({
                "version": sanitize_version_str(&r.version),
                "sequence": r.sequence,
                "hasSha256": r.has_sha256,
            })
        });
        let failed_apply = s.failed_apply.map(|f| {
            json!({
                "version": sanitize_version_str(&f.version),
                "count": f.count,
                "kind": f.kind,
            })
        });
        json!({
            "readyVersion": s.ready_version.as_deref().and_then(sanitize_version_str),
            "installedRelease": installed_release,
            "hasStagedBundle": s.has_staged_bundle,
            "hasInstalledBundle": s.has_installed_bundle,
            "failedApply": failed_apply,
        })
    });
    // Explicitly omit feed URLs, `rolloutBucket`, raw `(dev, ino)` receipts, and raw error text.
    json!({
        "schema": "opencode.export.updater.v1",
        "capturedAt": iso,
        "channel": worker.build.channel,
        "version": worker.build.version,
        "commit": worker.build.commit,
        "phase": ui.phase,
        "targetVersion": ui.version.as_deref().and_then(sanitize_version_str),
        "stagingVersion": ui.staging_version.as_deref().and_then(sanitize_version_str),
        "stage": ui.stage,
        "progress": ui.progress.filter(|p| p.is_finite()),
        "bytesDownloaded": ui.bytes_downloaded,
        "totalBytes": ui.total_bytes,
        "hasError": ui.has_error,
        "startDecision": ui.start_decision,
        "suppressed": ui.suppressed,
        "autoCheck": ui.auto_check,
        "installOnQuit": ui.install_on_quit,
        "supportsInstallOnQuit": ui.supports_install_on_quit,
        "customFeedConfigured": ui.custom_feed_configured,
        "store": store,
    })
}

/// Collects only top-level `apply.log` and `apply-timing.json` from `updates_dir` without
/// recursing into `ready-*` / `stage-*` subdirectories or touching binary/receipt payloads.
///
/// Both files are exempt from the 24-hour `mtime` cutoff and `window::filter_log` so a
/// post-weekend update failure retains its full apply trace.
pub(super) fn collect_updater_files(
    updates_dir: &Path,
    redactor: &Redactor,
    skipped: &mut Vec<Value>,
) -> UpdaterFiles {
    let mut out = UpdaterFiles::default();
    if is_reparse_or_symlink(updates_dir) {
        skipped.push(json!({
            "file": "updater/",
            "root": redactor.redact_path(updates_dir),
            "reason": "symlink_or_junction_root",
        }));
        return out;
    }
    collect_apply_log(updates_dir, redactor, &mut out, skipped);
    collect_apply_timing(updates_dir, redactor, &mut out, skipped);
    out
}

fn collect_apply_log(
    updates_dir: &Path,
    redactor: &Redactor,
    out: &mut UpdaterFiles,
    skipped: &mut Vec<Value>,
) {
    const ENTRY: &str = "updater/apply.log";
    match read_tail_capped(&updates_dir.join("apply.log"), MAX_APPLY_LOG_BYTES) {
        Ok(Some((raw, was_truncated))) => {
            let Some(cleaned) = redactor.redact_log_file(ENTRY, &raw, was_truncated) else {
                out.excluded_binary_count += 1;
                skipped.push(json!({ "file": ENTRY, "reason": "binary_excluded" }));
                return;
            };
            let cleaned = scrub_process_exit_pids(cleaned);
            out.files.push(UpdaterFile { entry_name: ENTRY, bytes: cleaned, truncated: was_truncated });
        }
        Ok(None) => skipped.push(json!({ "file": ENTRY, "reason": "non_regular_or_symlink" })),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => skipped.push(json!({ "file": ENTRY, "error": redactor.redact_str(&e.to_string()) })),
    }
}

const fn is_ascii_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Scrubs waited-on PIDs in `rune-update` supervisor lines (`process <N> exited` /
/// `process <N> did not exit`), matching `1..=10` ASCII digits with ASCII word boundaries.
///
/// Strictly `O(n)`, preserves UTF-8 (all matched tokens are pure ASCII), and returns `cleaned`
/// without allocating when nothing matches.
fn scrub_process_exit_pids(cleaned: Vec<u8>) -> Vec<u8> {
    const PREFIX: &[u8] = b"process ";
    const SUFFIX_EXITED: &[u8] = b" exited";
    const SUFFIX_NOT_EXIT: &[u8] = b" did not exit";
    const REPLACEMENT: &[u8] = b"<REDACTED>";

    let mut out: Option<Vec<u8>> = None;
    let mut copied = 0;
    let mut i = 0;
    while i + PREFIX.len() <= cleaned.len() {
        if cleaned[i..].starts_with(PREFIX) && (i == 0 || !is_ascii_word(cleaned[i - 1])) {
            let digits_start = i + PREFIX.len();
            let mut digits_end = digits_start;
            while digits_end < cleaned.len() && cleaned[digits_end].is_ascii_digit() {
                digits_end += 1;
            }
            if (1..=10).contains(&(digits_end - digits_start)) {
                let tail = &cleaned[digits_end..];
                let suffix_len = if tail.starts_with(SUFFIX_EXITED) {
                    Some(SUFFIX_EXITED.len())
                } else if tail.starts_with(SUFFIX_NOT_EXIT) {
                    Some(SUFFIX_NOT_EXIT.len())
                } else {
                    None
                };
                if let Some(slen) = suffix_len {
                    let after = digits_end + slen;
                    if after == cleaned.len() || !is_ascii_word(cleaned[after]) {
                        let buf = out.get_or_insert_with(|| Vec::with_capacity(cleaned.len() + 32));
                        buf.extend_from_slice(&cleaned[copied..digits_start]);
                        buf.extend_from_slice(REPLACEMENT);
                        copied = digits_end;
                        i = after;
                        continue;
                    }
                }
            }
            // Advance past scanned digits; `PREFIX` cannot begin on a digit or inside itself.
            i = digits_end;
            continue;
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.extend_from_slice(&cleaned[copied..]);
            buf
        }
        None => cleaned,
    }
}

fn collect_apply_timing(
    updates_dir: &Path,
    redactor: &Redactor,
    out: &mut UpdaterFiles,
    skipped: &mut Vec<Value>,
) {
    const ENTRY: &str = "updater/apply-timing.json";
    let (file, len) = match open_regular_nofollow(&updates_dir.join("apply-timing.json")) {
        Ok(Some(pair)) => pair,
        Ok(None) => {
            skipped.push(json!({ "file": ENTRY, "reason": "non_regular_or_symlink" }));
            return;
        }
        Err(e) if e.kind() == ErrorKind::NotFound => return,
        Err(e) => {
            skipped.push(json!({ "file": ENTRY, "error": redactor.redact_str(&e.to_string()) }));
            return;
        }
    };
    if len > MAX_APPLY_TIMING_BYTES {
        skipped.push(json!({ "file": ENTRY, "reason": "oversized_updater_timing" }));
        return;
    }
    let mut raw = Vec::with_capacity((len as usize).min(16 * 1024));
    if let Err(e) = file.take(MAX_APPLY_TIMING_BYTES.saturating_add(1)).read_to_end(&mut raw) {
        skipped.push(json!({ "file": ENTRY, "error": redactor.redact_str(&e.to_string()) }));
        return;
    }
    if (raw.len() as u64) > MAX_APPLY_TIMING_BYTES {
        skipped.push(json!({ "file": ENTRY, "reason": "oversized_updater_timing" }));
        return;
    }
    if raw.contains(&0) {
        out.excluded_binary_count += 1;
        skipped.push(json!({ "file": ENTRY, "reason": "invalid_or_binary" }));
        return;
    }
    let Some(mut val) = std::str::from_utf8(&raw)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
    else {
        skipped.push(json!({ "file": ENTRY, "reason": "invalid_or_binary" }));
        return;
    };
    redactor.redact_json(&mut val);
    let bytes = serde_json::to_vec_pretty(&val).unwrap_or_default();
    out.files.push(UpdaterFile { entry_name: ENTRY, bytes, truncated: false });
}
