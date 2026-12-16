//! `rune_update::store::UpdateStore` backed by `opencode_platform::storage` (`plugin.updater`)
//! for legacy `v1`-compatible keys and an fsynced atomic `failed-apply.json` file inside
//! `updates_dir()` so `failed_apply` crash-quarantine and 2-strike counters are synchronously
//! durable before on-disk failure receipts are cleared.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_update::model::UpdateError;
use rune_update::store::{
    ApplyFailureKind, FailedApply, InstalledRelease, StoreData, UpdateStore,
};
use rune_update::trust::SequenceState;
use serde_json::Value;

/// Storage namespace shared with `plugins/updater`.
pub const NAMESPACE: &str = "plugin.updater";

const KEY_READY: &str = "ready";
const KEY_ROLLOUT_BUCKET: &str = "rune.rolloutBucket";
const KEY_LAST_SEQUENCE: &str = "rune.lastSequence";
const KEY_SEQUENCES_BY_CHANNEL: &str = "rune.sequencesByChannel";
const KEY_STAGED_BUNDLE: &str = "rune.stagedBundle";
const KEY_INSTALLED_BUNDLE: &str = "rune.installedBundle";
const KEY_INSTALLED_RELEASE: &str = "rune.installedRelease";
const KEY_FAILED_APPLY: &str = "rune.failedApply";
const FAILED_APPLY_FILE: &str = "failed-apply.json";
const FAILED_APPLY_CORRUPT_FILE: &str = "failed-apply.json.corrupt";
/// Caps diagnostic reads of `failed-apply.json` (normal records are ~150 bytes).
const MAX_FAILED_APPLY_DIAG_BYTES: u64 = 16 * 1024;

/// Non-sensitive summary of the persisted `InstalledRelease` record (omits raw SHA-256).
#[derive(Clone, Debug)]
pub struct InstalledReleaseSummary {
    pub version: String,
    pub sequence: Option<u64>,
    pub has_sha256: bool,
}

/// Non-sensitive summary of the persisted `FailedApply` record (omits digests and raw text).
#[derive(Clone, Debug)]
pub struct FailedApplySummary {
    pub version: String,
    pub count: u32,
    pub kind: &'static str,
}

/// Strictly read-only, privacy-safe projection of persisted updater store state.
///
/// Explicitly omits `rollout_bucket`, raw bundle receipts (`(dev, ino)`), sequence payloads,
/// archive digests, and raw error strings.
#[derive(Clone, Debug, Default)]
pub struct StoreDiagnostic {
    pub ready_version: Option<String>,
    pub installed_release: Option<InstalledReleaseSummary>,
    pub has_staged_bundle: bool,
    pub has_installed_bundle: bool,
    pub failed_apply: Option<FailedApplySummary>,
}

const fn apply_failure_kind_str(kind: ApplyFailureKind) -> &'static str {
    match kind {
        ApplyFailureKind::MechanismBlocked => "mechanism_blocked",
        ApplyFailureKind::ReplacementCrashed => "replacement_crashed",
        ApplyFailureKind::VerificationFailed => "verification_failed",
        ApplyFailureKind::RollbackFailed => "rollback_failed",
    }
}

/// Process-wide serialization lock so concurrent `UpdateStore::modify` calls never interleave
/// read-modify-write cycles across `failed_apply`, `installed_release`, or `ready_version`.
static STORE_LOCK: Mutex<()> = Mutex::new(());
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Persistent store delegating legacy keys to OpenCode's `opencode_platform::storage` port and
/// persisting `failed_apply` synchronously with `sync_all()` + atomic rename (+ Unix dir sync).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OpenCodeUpdateStore;

fn read_non_null(key: &str) -> Option<Value> {
    opencode_platform::storage::read_json(NAMESPACE, key).filter(|v| !v.is_null())
}

fn parse_installed_release(val: Value) -> Option<InstalledRelease> {
    if let Some(raw) = val.as_str() {
        let (ver, sha) = raw.split_once(' ')?;
        let ver = ver.trim();
        let sha = sha.trim();
        if !ver.is_empty() && sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(InstalledRelease {
                version: ver.to_owned(),
                sha256: sha.to_ascii_lowercase(),
                sequence: None,
            });
        }
        return None;
    }
    serde_json::from_value::<InstalledRelease>(val)
        .ok()
        .filter(|r| !r.version.is_empty())
}

fn sync_key(key: &str, desired: Option<Value>) {
    let current = read_non_null(key);
    if current == desired {
        return;
    }
    match desired {
        Some(v) => opencode_platform::storage::write_json(NAMESPACE, key, &v),
        None => opencode_platform::storage::delete(NAMESPACE, key),
    }
}

#[cfg(unix)]
fn sync_parent_dir(dir: &Path) -> Result<(), UpdateError> {
    let handle = std::fs::File::open(dir)
        .map_err(|e| UpdateError::io(format!("opening {} for dir sync: {e}", dir.display())))?;
    handle
        .sync_all()
        .map_err(|e| UpdateError::io(format!("syncing directory {}: {e}", dir.display())))
}

#[cfg(not(unix))]
fn sync_parent_dir(_dir: &Path) -> Result<(), UpdateError> {
    Ok(())
}

fn read_failed_apply_mirror() -> Option<FailedApply> {
    read_non_null(KEY_FAILED_APPLY).and_then(|v| serde_json::from_value::<FailedApply>(v).ok())
}

fn read_regular_bounded(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FILE_FLAG_OPEN_REPARSE_POINT (0x0020_0000): opens the link itself instead of following.
        opts.custom_flags(0x0020_0000);
    }
    #[cfg(not(windows))]
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file()) {
        return None;
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.file_type().is_symlink() || meta.len() > max_bytes {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if (meta.file_attributes() & 0x0000_0400) != 0 {
            return None;
        }
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(4096));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    ((buf.len() as u64) <= max_bytes).then_some(buf)
}

/// Reads `failed-apply.json` without renaming or quarantining corrupt files, falling back to the
/// `plugin.updater` KV mirror just like `read_failed_apply_durable`.
fn read_failed_apply_readonly(read_file: fn(&Path, u64) -> Option<Vec<u8>>) -> Option<FailedApply> {
    if let Some(dir) = crate::updates_dir()
        && !net_trust::sidecar::is_reparse_or_symlink(&dir)
        && let Some(bytes) = read_file(&dir.join(FAILED_APPLY_FILE), MAX_FAILED_APPLY_DIAG_BYTES)
        && let Ok(parsed) = serde_json::from_slice::<FailedApply>(&bytes)
    {
        return Some(parsed);
    }
    read_failed_apply_mirror()
}

/// Worker-thread-safe, non-mutating read of persisted updater store diagnostics using a
/// caller-supplied bounded nofollow reader for `failed-apply.json`.
///
/// Unlike `UpdateStore::load`, this never quarantines or renames a corrupt `failed-apply.json`.
/// Returns `None` before `crate::configure` has registered host configuration.
pub fn read_store_diagnostic_with(
    read_file: fn(&Path, u64) -> Option<Vec<u8>>,
) -> Option<StoreDiagnostic> {
    crate::registered_config()?;
    let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ready_version = read_non_null(KEY_READY)
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty());
    let installed_release = read_non_null(KEY_INSTALLED_RELEASE)
        .and_then(parse_installed_release)
        .map(|r| InstalledReleaseSummary {
            version: r.version,
            sequence: r.sequence,
            has_sha256: !r.sha256.is_empty(),
        });
    let has_staged_bundle = read_non_null(KEY_STAGED_BUNDLE).is_some();
    let has_installed_bundle = read_non_null(KEY_INSTALLED_BUNDLE).is_some();
    let failed_apply = read_failed_apply_readonly(read_file).map(|f| FailedApplySummary {
        version: f.version,
        count: u32::from(f.count),
        kind: apply_failure_kind_str(f.kind),
    });
    Some(StoreDiagnostic {
        ready_version,
        installed_release,
        has_staged_bundle,
        has_installed_bundle,
        failed_apply,
    })
}

/// Worker-thread-safe, non-mutating read of persisted updater store diagnostics.
pub fn read_store_diagnostic() -> Option<StoreDiagnostic> {
    read_store_diagnostic_with(read_regular_bounded)
}

fn read_failed_apply_durable() -> Result<Option<FailedApply>, UpdateError> {
    if let Some(dir) = crate::updates_dir() {
        let path = dir.join(FAILED_APPLY_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<FailedApply>(&bytes) {
                Ok(parsed) => return Ok(Some(parsed)),
                Err(e) => {
                    opencode_kernel::diag_eprintln!("updater: quarantining corrupt {}: {e}", path.display());
                    let corrupt = dir.join(FAILED_APPLY_CORRUPT_FILE);
                    if std::fs::rename(&path, &corrupt).is_ok() {
                        sync_parent_dir(&dir).ok();
                    }
                    return Ok(read_failed_apply_mirror());
                }
            },
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                return Err(UpdateError::io(format!("reading {}: {e}", path.display())));
            }
        }
    }
    Ok(read_failed_apply_mirror())
}

fn write_failed_apply_durable(failed: Option<&FailedApply>) -> Result<(), UpdateError> {
    let dir = crate::updates_dir().ok_or_else(|| {
        UpdateError::io("updates directory unavailable for durable failed_apply persistence")
    })?;
    let path = dir.join(FAILED_APPLY_FILE);
    let Some(record) = failed else {
        return match std::fs::remove_file(&path) {
            Ok(()) => sync_parent_dir(&dir),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(UpdateError::io(format!("removing {}: {e}", path.display()))),
        };
    };

    std::fs::create_dir_all(&dir)
        .map_err(|e| UpdateError::io(format!("creating {}: {e}", dir.display())))?;
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|e| UpdateError::format(format!("encoding failed_apply: {e}")))?;

    let pid = std::process::id();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{FAILED_APPLY_FILE}.tmp-{pid}-{seq}"));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }

    let write_res = (|| -> std::io::Result<()> {
        let mut file = opts.open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        std::fs::remove_file(&tmp).ok();
        return Err(UpdateError::io(format!("writing {}: {e}", tmp.display())));
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        std::fs::remove_file(&tmp).ok();
        return Err(UpdateError::io(format!(
            "renaming {} into {}: {e}",
            tmp.display(),
            path.display()
        )));
    }
    sync_parent_dir(&dir)
}

fn load_unlocked() -> Result<StoreData, UpdateError> {
    let ready_version = read_non_null(KEY_READY)
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty());
    let rollout_bucket = read_non_null(KEY_ROLLOUT_BUCKET)
        .and_then(|v| v.as_u64())
        .and_then(|b| u8::try_from(b).ok())
        .filter(|&b| b < 100);
    let last_sequence = read_non_null(KEY_LAST_SEQUENCE)
        .and_then(|v| serde_json::from_value::<SequenceState>(v).ok());
    let sequences_by_channel = read_non_null(KEY_SEQUENCES_BY_CHANNEL)
        .and_then(|v| serde_json::from_value::<BTreeMap<String, SequenceState>>(v).ok())
        .unwrap_or_default();
    let staged_bundle = read_non_null(KEY_STAGED_BUNDLE);
    let installed_bundle = read_non_null(KEY_INSTALLED_BUNDLE);
    let installed_release = read_non_null(KEY_INSTALLED_RELEASE).and_then(parse_installed_release);
    let failed_apply = read_failed_apply_durable()?;

    Ok(StoreData {
        ready_version,
        rollout_bucket,
        installed_release,
        last_sequence,
        sequences_by_channel,
        staged_bundle,
        installed_bundle,
        failed_apply,
    })
}

fn save_unlocked(
    prev_failed_apply: Option<&FailedApply>,
    data: &StoreData,
) -> Result<(), UpdateError> {
    if prev_failed_apply != data.failed_apply.as_ref() {
        write_failed_apply_durable(data.failed_apply.as_ref())?;
    }
    sync_key(
        KEY_READY,
        data.ready_version
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| Value::String(s.to_owned())),
    );
    sync_key(
        KEY_ROLLOUT_BUCKET,
        data.rollout_bucket.filter(|&b| b < 100).map(Value::from),
    );
    sync_key(
        KEY_LAST_SEQUENCE,
        data.last_sequence
            .as_ref()
            .and_then(|s| serde_json::to_value(s).ok()),
    );
    sync_key(
        KEY_SEQUENCES_BY_CHANNEL,
        (!data.sequences_by_channel.is_empty())
            .then(|| serde_json::to_value(&data.sequences_by_channel).ok())
            .flatten(),
    );
    sync_key(
        KEY_STAGED_BUNDLE,
        data.staged_bundle.clone().filter(|v| !v.is_null()),
    );
    sync_key(
        KEY_INSTALLED_BUNDLE,
        data.installed_bundle.clone().filter(|v| !v.is_null()),
    );
    // Persist in v1-compatible `"<version> <sha256>"` string format so v2 -> v1 downgrades
    // can still read `rune.installedRelease` without schema breakage.
    sync_key(
        KEY_INSTALLED_RELEASE,
        data.installed_release.as_ref().and_then(|r| {
            (!r.version.is_empty() && !r.sha256.is_empty())
                .then(|| Value::String(format!("{} {}", r.version, r.sha256)))
        }),
    );
    sync_key(
        KEY_FAILED_APPLY,
        data.failed_apply
            .as_ref()
            .and_then(|f| serde_json::to_value(f).ok()),
    );
    Ok(())
}

impl UpdateStore for OpenCodeUpdateStore {
    fn load(&self) -> Result<StoreData, UpdateError> {
        let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        load_unlocked()
    }

    fn save(&self, data: &StoreData) -> Result<(), UpdateError> {
        let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = load_unlocked()?;
        save_unlocked(prev.failed_apply.as_ref(), data)
    }

    fn modify(&self, f: &mut dyn FnMut(&mut StoreData) -> bool) -> Result<bool, UpdateError> {
        let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut data = load_unlocked()?;
        let prev_failed = data.failed_apply.clone();
        if !f(&mut data) {
            return Ok(false);
        }
        save_unlocked(prev_failed.as_ref(), &data)?;
        Ok(true)
    }
}
