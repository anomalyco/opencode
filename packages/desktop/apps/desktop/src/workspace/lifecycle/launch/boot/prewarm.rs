//! One-shot macOS background prewarm of Rune's Metal binary archive (`MTLBinaryArchive`).
//!
//! The live process keeps `PrewarmEffects::NONE` (`appearance::launch_prewarm_effects`) so the
//! Metal shader compiler stays out of the app's RSS. Packaged macOS DMG installs skip the updater's
//! `--stage-warm` step, and `rune-update` invokes `--stage-warm` on the staged bundle path before
//! swap (whose canonical `current_exe` identity differs from the installed path). After launch
//! settles and a 3 s delay (past Rune's 2 s `REST_AFTER` delay since the last draw when idle;
//! continued drawing postpones release), this spawns one detached ephemeral `<exe> --stage-warm`
//! child per installed `(version, channel, commit, exe)` build. The child enters
//! `rune::handoff::stage_warm_macos_if_asked` and runs `rune::warm_gpu_cache()` (pinned,
//! compact-glyph, `PrewarmEffects::ALL`, and synchronous 5 s flush budget, bounded by a 3 s
//! `_exit(0)` watchdog, banner discarded via `Stdio::null()`) before initializing `NSApplication`,
//! storage, single-instance locking, or the local server.
//!
//! Rune exposes no public query for whether the exact `mtl-<key>.metalar` archive already contains
//! `PrewarmEffects::ALL`, and `~/Library/Caches/rune/pipeline-cache` keeps up to 8 archives from
//! earlier builds plus the pinned-only startup archive, so `dirs::cache()/gpu-archive-warm` records
//! the last attempted build (not guaranteed completion or an atomic cross-process lock).

#![forbid(unsafe_code)]

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_sha::{Sha256, hex_lower};

/// Wait past Rune's 2 s `REST_AFTER` delay (since the last draw) so an idle live process has
/// typically dropped its initial `MTLBinaryArchive` handle before the child writes. Continued user
/// activity postpones release and this delay does not guarantee it; Rune replaces `.metalar` and
/// `.bin` sidecars atomically and individually, so concurrent writes may overwrite warmed pipelines
/// or cause a cache miss on the next launch rather than corruption.
const START_DELAY: Duration = Duration::from_secs(3);

/// Per-channel sentinel storing the 64-byte SHA-256 hex digest of the last attempted build.
const SENTINEL_FILE: &str = "gpu-archive-warm";

/// Upper bound when reading an existing sentinel file; larger files fail closed without truncation.
const MAX_SENTINEL_BYTES: u64 = 256;

static SCHEDULED: AtomicBool = AtomicBool::new(false);

/// Schedules the one-shot macOS GPU shader-archive prewarm child once per process after launch
/// settles (`launch::engine_fetch`). No-op in headless, Drive, demo, fixture, isolated-root, CI,
/// CPU-renderer, disabled-cache, or recursive stage-warm runs.
pub(crate) fn schedule() {
    if !should_schedule() || SCHEDULED.swap(true, Ordering::Relaxed) { return; }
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
        let Some(text) = value.to_str() else { return true; };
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

fn claim_sentinel(cache_dir: &Path, tag: &str) -> bool {
    if fs::create_dir_all(cache_dir).is_err() { return false; }
    let Ok(mut file) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(cache_dir.join(SENTINEL_FILE))
    else {
        return false;
    };
    let Ok(meta) = file.metadata() else { return false; };
    if !meta.is_file() || meta.len() > MAX_SENTINEL_BYTES { return false; }
    let mut existing = Vec::with_capacity(meta.len() as usize);
    if file.read_to_end(&mut existing).is_err() || existing == tag.as_bytes() { return false; }
    file.set_len(0).is_ok()
        && file.seek(SeekFrom::Start(0)).is_ok()
        && file.write_all(tag.as_bytes()).is_ok()
}

fn spawn_reaper(child: Child) {
    let slot = Arc::new(Mutex::new(Some(child)));
    let thread_slot = Arc::clone(&slot);
    // Reap off the shared `rune::task` pool; wait inline on spawn failure (bounded by the child's
    // 3 s `_exit(0)` watchdog) so the child never lingers as `<defunct>`.
    if std::thread::Builder::new()
        .name("gpu-archive-reap".into())
        .spawn(move || wait_slot(&thread_slot))
        .is_err()
    {
        wait_slot(&slot);
    }
}

fn wait_slot(slot: &Mutex<Option<Child>>) {
    let Some(mut child) = slot.lock().ok().and_then(|mut guard| guard.take()) else { return; };
    drop(child.wait());
}

fn run() {
    if !has_valid_home_dir() { return; }
    let Some(cache_dir) = crate::dirs::cache() else { return; };
    let Ok(raw_exe) = std::env::current_exe() else { return; };
    if is_translocated(&raw_exe) { return; }
    let exe = fs::canonicalize(&raw_exe).unwrap_or(raw_exe);
    if is_translocated(&exe) { return; }
    let tag = build_tag(&exe);
    // Claim before spawning and fail closed on any error so a broken cache never loop-spawns.
    if !claim_sentinel(&cache_dir, &tag) { return; }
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
    let Ok(mut child) = cmd.spawn() else { return; };
    if child.try_wait().ok().flatten().is_some() { return; }
    spawn_reaper(child);
}
