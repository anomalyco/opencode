//! Bounded-retry macOS background prewarm of Rune's Metal binary archive (`MTLBinaryArchive`).
//!
//! The live process keeps `PrewarmEffects::NONE` (`appearance::launch_prewarm_effects`) so the
//! Metal shader compiler stays out of the app's RSS. Packaged macOS DMG installs skip the updater's
//! `--stage-warm` step, and `rune-update` invokes `--stage-warm` on the staged bundle path before
//! swap (whose canonical `current_exe` identity differs from the installed path). After launch
//! settles and a 3 s delay (past Rune's 2 s `REST_AFTER` delay since the last draw when idle;
//! continued drawing postpones release), this spawns a detached ephemeral `<exe> --stage-warm`
//! child for the installed `(version, channel, commit, exe)` build. The child enters
//! `rune::handoff::stage_warm_macos_if_asked` and runs `rune::warm_gpu_cache()` (pinned,
//! compact-glyph, `PrewarmEffects::ALL`, and synchronous 5 s flush budget, bounded by a 3 s
//! `_exit(0)` watchdog, banner discarded via `Stdio::null()`) before initializing `NSApplication`,
//! storage, single-instance locking, or the local server.
//!
//! Rune exposes no public query for whether the exact `mtl-<key>.metalar` archive already contains
//! `PrewarmEffects::ALL`, `~/Library/Caches/rune/pipeline-cache` keeps up to 8 archives from
//! earlier builds plus the pinned-only startup archive, and the 3 s watchdog can exit `0` before the
//! 5 s flush finishes on a busy cold launch. `dirs::cache()/gpu-archive-warm` therefore caps
//! unconfirmed attempts at `MAX_ATTEMPTS` (3) per build (`"<tag> <1..=3>\n"`) and promotes to
//! `"<tag> done\n"` only after the child exits with either a new/changed non-empty `mtl-*.metalar`
//! archive or a `< 2.5 s` exit `0` when a non-empty archive already exists (heuristic for
//! Rune's dirty-gated 100%-warm hit path; fast failures in `stage_warm.rs:87-94` also exit `0`).
//! Legacy bare `"<tag>"` sentinels count as attempt `1` so previously timed-out installs can
//! retry. Each read-modify-write holds a non-blocking exclusive `File::try_lock()` (skipped
//! fail-closed on contention and released before spawning) so concurrent updates cannot clobber
//! a newer build's tag; same-build promotion is monotonic.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use rune_sha::{Sha256, hex_lower};

/// Wait past Rune's 2 s `REST_AFTER` delay (since the last draw) so an idle live process has
/// typically dropped its initial `MTLBinaryArchive` handle before the child writes. Continued user
/// activity postpones release and this delay does not guarantee it; Rune replaces `.metalar` and
/// `.bin` sidecars atomically and individually, so concurrent writes may overwrite warmed pipelines
/// or cause a cache miss on the next launch rather than corruption.
const START_DELAY: Duration = Duration::from_secs(3);

/// Per-channel sentinel storing the build's 64-hex SHA-256 tag and prewarm state (`1..=3` or `done`).
const SENTINEL_FILE: &str = "gpu-archive-warm";

/// Upper bound when reading an existing sentinel file; larger files fail closed without truncation.
const MAX_SENTINEL_BYTES: u64 = 256;

/// Expected byte length of a SHA-256 hex digest (`"<tag> done\n"` is 70 B, `"<tag> 3\n"` is 67 B).
const TAG_HEX_LEN: usize = 64;

/// Maximum prewarm attempts per installed build before skipping further spawns (single ASCII digit).
const MAX_ATTEMPTS: u8 = 3;
const MAX_ATTEMPT_BYTE: u8 = b'0' + MAX_ATTEMPTS;

/// Maximum child elapsed time for an exit-`0` run with unchanged archives to count as a warm hit,
/// staying strictly below Rune's 3 s `_exit(0)` stage-warm watchdog.
const WARM_HIT_MAX_ELAPSED: Duration = Duration::from_millis(2500);

/// Cap on directory entries inspected while snapshotting Rune's shared pipeline-cache directory.
const MAX_CACHE_ENTRIES: usize = 256;

/// Filename markers matching Rune's macOS Metal binary archive naming (`mtl-<16 hex>.metalar`).
const METAL_ARCHIVE_PREFIX: &str = "mtl-";
const METAL_ARCHIVE_SUFFIX: &str = ".metalar";

static SCHEDULED: AtomicBool = AtomicBool::new(false);

/// Deterministic, SipHash-free snapshot of regular `mtl-*.metalar` `(len, modified)` entries.
type ArchiveSnapshot = BTreeMap<OsString, (u64, Option<SystemTime>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SentinelState {
    Done,
    Attempt(u8),
    Other,
}

struct WarmAttempt {
    cache_dir: PathBuf,
    pipeline_dir: PathBuf,
    tag: String,
    before: ArchiveSnapshot,
    spawned_at: Instant,
}

/// Schedules the macOS GPU shader-archive prewarm child once per process after launch settles
/// (`launch::engine_fetch`). No-op in headless, Drive, demo, fixture, isolated-root, CI,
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

/// Resolves `$HOME/Library/Caches/rune/pipeline-cache` matching Rune's `resolve_macos_cache_dir`.
fn pipeline_cache_dir() -> Option<PathBuf> {
    let raw = std::env::var_os("HOME").and_then(|value| value.into_string().ok())?;
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let mut path = PathBuf::from(raw);
    if !path.is_absolute() {
        return None;
    }
    path.extend(["Library", "Caches", "rune", "pipeline-cache"]);
    Some(path)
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

fn is_valid_tag(tag: &str) -> bool {
    tag.len() == TAG_HEX_LEN
        && tag.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn parse_sentinel(raw: &[u8], tag: &str) -> SentinelState {
    let Some(rest) = raw.strip_prefix(tag.as_bytes()) else {
        return SentinelState::Other;
    };
    let rest = rest.strip_suffix(b"\n").unwrap_or(rest);
    if rest.is_empty() {
        return SentinelState::Attempt(1);
    }
    let Some(state) = rest.strip_prefix(b" ") else {
        return SentinelState::Other;
    };
    match state {
        b"done" => SentinelState::Done,
        [digit] if (b'1'..=MAX_ATTEMPT_BYTE).contains(digit) => {
            SentinelState::Attempt(*digit - b'0')
        }
        _ => SentinelState::Other,
    }
}

fn open_sentinel(cache_dir: &Path, create: bool) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(cache_dir.join(SENTINEL_FILE))
        .ok()
}

fn read_sentinel(file: &File) -> Option<Vec<u8>> {
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_SENTINEL_BYTES {
        return None;
    }
    let mut existing = Vec::with_capacity(meta.len() as usize + 1);
    file.take(MAX_SENTINEL_BYTES + 1).read_to_end(&mut existing).ok()?;
    (existing.len() <= MAX_SENTINEL_BYTES as usize).then_some(existing)
}

fn write_sentinel(file: &mut File, content: &[u8]) -> bool {
    file.set_len(0).is_ok()
        && file.seek(SeekFrom::Start(0)).is_ok()
        && file.write_all(content).is_ok()
}

fn claim_sentinel(cache_dir: &Path, tag: &str) -> bool {
    if fs::create_dir_all(cache_dir).is_err() { return false; }
    let Some(mut file) = open_sentinel(cache_dir, true) else { return false; };
    if file.try_lock().is_err() { return false; }
    let Some(existing) = read_sentinel(&file) else { return false; };
    let next_attempt = match parse_sentinel(&existing, tag) {
        SentinelState::Done | SentinelState::Attempt(MAX_ATTEMPTS..) => return false,
        SentinelState::Attempt(attempt) => attempt + 1,
        SentinelState::Other => 1,
    };
    let payload = format!("{tag} {next_attempt}\n");
    write_sentinel(&mut file, payload.as_bytes())
}

fn promote_sentinel(cache_dir: &Path, tag: &str) {
    let Some(mut file) = open_sentinel(cache_dir, false) else { return; };
    if file.try_lock().is_err() { return; }
    let Some(existing) = read_sentinel(&file) else { return; };
    if matches!(parse_sentinel(&existing, tag), SentinelState::Attempt(_)) {
        let payload = format!("{tag} done\n");
        write_sentinel(&mut file, payload.as_bytes());
    }
}

fn is_metal_archive_name(name: &OsStr) -> bool {
    name.to_str().is_some_and(|text| {
        text.strip_prefix(METAL_ARCHIVE_PREFIX)
            .and_then(|rest| rest.strip_suffix(METAL_ARCHIVE_SUFFIX))
            .is_some_and(|stem| !stem.is_empty())
    })
}

fn snapshot_metal_archives(dir: &Path) -> ArchiveSnapshot {
    let mut entries = ArchiveSnapshot::new();
    let Ok(read_dir) = fs::read_dir(dir) else { return entries; };
    for entry in read_dir.take(MAX_CACHE_ENTRIES).flatten() {
        let name = entry.file_name();
        if !is_metal_archive_name(&name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else { continue; };
        if !meta.file_type().is_file() {
            continue;
        }
        entries.insert(name, (meta.len(), meta.modified().ok()));
    }
    entries
}

fn finish_attempt(attempt: &WarmAttempt, status: ExitStatus) {
    let after = snapshot_metal_archives(&attempt.pipeline_dir);
    let updated = after
        .iter()
        .any(|(name, entry)| entry.0 > 0 && attempt.before.get(name) != Some(entry));
    // `stage_warm.rs:87-94` also exits `0` on watchdog-spawn failure, missing Metal, or
    // `warm_gpu_cache()` error, so an older non-empty archive can satisfy this heuristic.
    let confirmed = updated
        || (status.code() == Some(0)
            && attempt.spawned_at.elapsed() < WARM_HIT_MAX_ELAPSED
            && after.values().any(|entry| entry.0 > 0));
    if confirmed {
        promote_sentinel(&attempt.cache_dir, &attempt.tag);
    }
}

fn spawn_reaper(child: Child, attempt: WarmAttempt) {
    let slot = Arc::new(Mutex::new(Some((child, attempt))));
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

fn wait_slot(slot: &Mutex<Option<(Child, WarmAttempt)>>) {
    let Some((mut child, attempt)) = slot.lock().ok().and_then(|mut guard| guard.take()) else {
        return;
    };
    if let Ok(status) = child.wait() {
        finish_attempt(&attempt, status);
    }
}

fn run() {
    let Some(pipeline_dir) = pipeline_cache_dir() else { return; };
    let Some(cache_dir) = crate::dirs::cache() else { return; };
    let Ok(raw_exe) = std::env::current_exe() else { return; };
    if is_translocated(&raw_exe) { return; }
    let exe = fs::canonicalize(&raw_exe).unwrap_or(raw_exe);
    if is_translocated(&exe) { return; }
    let tag = build_tag(&exe);
    // Claim before spawning and fail closed on any error so a broken cache never loop-spawns.
    if !is_valid_tag(&tag) || !claim_sentinel(&cache_dir, &tag) { return; }
    let before = snapshot_metal_archives(&pipeline_dir);
    let spawned_at = Instant::now();
    let mut cmd = Command::new(exe);
    cmd.arg("--stage-warm")
        .env("RUNE_STAGE_WARM", "1")
        .env("OPENCODE_STAGE_WARM", "1")
        .env_remove("OPENCODE_SSH_ASKPASS_PORT")
        .env_remove("OPENCODE_SSH_ASKPASS_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir(&cache_dir)
        .process_group(0);
    let Ok(mut child) = cmd.spawn() else { return; };
    let attempt = WarmAttempt { cache_dir, pipeline_dir, tag, before, spawned_at };
    if let Some(status) = child.try_wait().ok().flatten() {
        finish_attempt(&attempt, status);
        return;
    }
    spawn_reaper(child, attempt);
}
