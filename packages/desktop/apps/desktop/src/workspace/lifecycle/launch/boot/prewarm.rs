//! One-shot macOS background prewarm of Rune's Metal binary archive (`MTLBinaryArchive`).
//!
//! The live process keeps `PrewarmEffects::NONE` (`appearance::launch_prewarm_effects`) so the
//! Metal shader compiler stays out of the app's RSS. Packaged macOS DMG installs skip the updater's
//! `--stage-warm` step, and `rune-update` invokes `--stage-warm` against the staged bundle path
//! before swap (whose canonical `current_exe` identity differs from the installed path). After
//! launch settles and the first `REST_AFTER` (2 s) idle release window passes, this module spawns a
//! single detached ephemeral `<exe> --stage-warm` child once per installed `(version, channel,
//! commit, exe)` build so `rune::handoff::stage_warm_macos_if_asked` runs
//! `rune::warm_gpu_cache()` (pinned + compact-glyph + `PrewarmEffects::ALL` + synchronous archive
//! flush) under its 3 s `_exit(0)` watchdog and exits without initializing `NSApplication`,
//! storage, single-instance locking, or the local server.
//!
//! Rune does not expose a public query for whether the exact `mtl-<key>.metalar` archive for this
//! build and GPU already includes `PrewarmEffects::ALL`, and
//! `~/Library/Caches/rune/pipeline-cache` retains up to 8 archives from earlier builds plus the
//! pinned-only archive flushed during startup, so the sentinel file in `dirs::cache()` serves as
//! the once-per-build gate (including when the Metal cache cannot be persisted).

#![forbid(unsafe_code)]

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune_sha::{Sha256, hex_lower};

/// Wait past Rune's 2 s `REST_AFTER` idle release so the live process has dropped its initial
/// `MTLBinaryArchive` handle before the child writes, avoiding a last-writer-wins overwrite and
/// letting later lazy effect compiles in the same session reopen the populated archive.
const START_DELAY: Duration = Duration::from_secs(3);

/// Single-file per-channel sentinel storing the 64-byte SHA-256 hex digest of the last warmed
/// build.
const SENTINEL_FILE: &str = "gpu-archive-warm";

static SCHEDULED: AtomicBool = AtomicBool::new(false);

/// Schedules the one-shot macOS GPU shader-archive prewarm child once per process after launch
/// settles (`launch::engine_fetch`). No-op in headless, Drive, demo, fixture, isolated-root, CI,
/// CPU-renderer, disabled-cache, or recursive stage-warm runs.
pub(super) fn schedule() {
    if !should_schedule() || SCHEDULED.swap(true, Ordering::Relaxed) {
        return;
    }
    rune::task::spawn_after("gpu-archive-warm", START_DELAY, run).ok();
}

fn should_schedule() -> bool {
    if crate::headless()
        || super::super::drive::requested()
        || crate::demo::requested()
        || crate::arg("--fixture").is_some()
        || crate::dirs::rooted()
        || crate::appearance::effective_launch_renderer() == crate::settings::Renderer::Cpu
        || pipeline_cache_disabled()
    {
        return false;
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--stage-warm" || arg == "--warm-gpu")
    {
        return false;
    }
    !["CI", "RUNE_HEADLESS", "RUNE_VERIFY", "RUNE_STAGE_WARM", "OPENCODE_STAGE_WARM"]
        .into_iter()
        .any(env_active)
}

fn env_active(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| {
        let Some(text) = value.to_str() else {
            return true;
        };
        let trimmed = text.trim();
        !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
    })
}

fn pipeline_cache_disabled() -> bool {
    std::env::var_os("RUNE_PIPELINE_CACHE")
        .and_then(|value| value.into_string().ok())
        .is_some_and(|raw| {
            let trimmed = raw.trim();
            trimmed == "0"
                || trimmed.eq_ignore_ascii_case("false")
                || trimmed.eq_ignore_ascii_case("off")
                || trimmed.eq_ignore_ascii_case("no")
        })
}

fn has_valid_home_dir() -> bool {
    let Some(raw) = std::env::var_os("HOME").and_then(|value| value.into_string().ok()) else {
        return false;
    };
    !raw.is_empty() && !raw.contains('\0') && Path::new(&raw).is_absolute()
}

fn is_translocated(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == "AppTranslocation")
}

fn build_tag(exe: &Path) -> String {
    let version = crate::updater::build_version();
    let channel = crate::updater::build_channel();
    let commit = crate::updater::build_commit().unwrap_or_default();
    let exe_bytes = exe.as_os_str().as_encoded_bytes();
    let mut payload =
        Vec::with_capacity(version.len() + channel.len() + commit.len() + exe_bytes.len() + 3);
    payload.extend_from_slice(version.as_bytes());
    payload.push(0);
    payload.extend_from_slice(channel.as_bytes());
    payload.push(0);
    payload.extend_from_slice(commit.as_bytes());
    payload.push(0);
    payload.extend_from_slice(exe_bytes);
    hex_lower(&Sha256::digest(payload))
}

fn run() {
    if !has_valid_home_dir() {
        return;
    }
    let Some(cache_dir) = crate::dirs::cache() else {
        return;
    };
    let Ok(raw_exe) = std::env::current_exe() else {
        return;
    };
    if is_translocated(&raw_exe) {
        return;
    }
    let exe = fs::canonicalize(&raw_exe).unwrap_or(raw_exe);
    if is_translocated(&exe) {
        return;
    }
    let tag = build_tag(&exe);
    let sentinel = cache_dir.join(SENTINEL_FILE);
    if let Ok(meta) = fs::symlink_metadata(&sentinel) {
        if !meta.file_type().is_file() {
            return;
        }
        if meta.len() == tag.len() as u64 && fs::read_to_string(&sentinel).is_ok_and(|s| s == tag)
        {
            return;
        }
    }
    // Claim before spawning and fail closed if unwritable so a broken cache never loop-spawns.
    if fs::create_dir_all(&cache_dir).is_err() || fs::write(sentinel, tag).is_err() {
        return;
    }
    let mut cmd = Command::new(exe);
    cmd.arg("--stage-warm")
        .env("RUNE_STAGE_WARM", "1")
        .env("OPENCODE_STAGE_WARM", "1")
        .env_remove("OPENCODE_SSH_ASKPASS_PORT")
        .env_remove("OPENCODE_SSH_ASKPASS_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir(cache_dir)
        .process_group(0);
    let Ok(mut child) = cmd.spawn() else {
        return;
    };
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    // Reap outside the shared `rune::task` pool so the finished child never stays `<defunct>`.
    std::thread::Builder::new()
        .name("gpu-archive-reap".into())
        .spawn(move || {
            child.wait().ok();
        })
        .ok();
}
