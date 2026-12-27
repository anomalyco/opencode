//! `rune_update::store::UpdateStore` backed by `opencode_platform::storage` (`plugin.updater`)
//! for legacy `v1`-compatible keys and an fsynced atomic `failed-apply.json` file inside
//! `updates_dir()` so `failed_apply` crash-quarantine and 2-strike counters are synchronously
//! durable before on-disk failure receipts are cleared.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_update::model::UpdateError;
use rune_update::store::{
    ApplyFailureKind, FailedApply, InstalledRelease, StoreData, UpdateStore,
};
use rune_update::trust::SequenceState;
use serde_json::{Map, Value};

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

fn decode_apply_failure_kind(val: &Value) -> Result<ApplyFailureKind, String> {
    match val.as_str() {
        Some("mechanism_blocked") => Ok(ApplyFailureKind::MechanismBlocked),
        Some("replacement_crashed") => Ok(ApplyFailureKind::ReplacementCrashed),
        Some("verification_failed") => Ok(ApplyFailureKind::VerificationFailed),
        Some("rollback_failed") => Ok(ApplyFailureKind::RollbackFailed),
        Some(other) => Err(format!("unknown ApplyFailureKind '{other}'")),
        None => Err("expected ApplyFailureKind string".to_owned()),
    }
}

fn req_str(obj: &Map<String, Value>, label: &str, key: &str) -> Result<String, String> {
    let val = obj
        .get(key)
        .ok_or_else(|| format!("{label}: missing field '{key}'"))?;
    val.as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{label}.{key}: expected string"))
}

fn opt_str(obj: &Map<String, Value>, label: &str, key: &str) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(val) => val
            .as_str()
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| format!("{label}.{key}: expected string")),
    }
}

fn req_u64(obj: &Map<String, Value>, label: &str, key: &str) -> Result<u64, String> {
    let val = obj
        .get(key)
        .ok_or_else(|| format!("{label}: missing field '{key}'"))?;
    val.as_u64()
        .ok_or_else(|| format!("{label}.{key}: expected u64 integer"))
}

fn opt_u64(obj: &Map<String, Value>, label: &str, key: &str) -> Result<Option<u64>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(val) => val
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("{label}.{key}: expected u64 integer")),
    }
}

fn decode_installed_release(val: &Value) -> Result<InstalledRelease, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "expected JSON object for InstalledRelease".to_owned())?;
    Ok(InstalledRelease {
        version: req_str(obj, "InstalledRelease", "version")?,
        sha256: req_str(obj, "InstalledRelease", "sha256")?,
        sequence: opt_u64(obj, "InstalledRelease", "sequence")?,
    })
}

fn encode_failed_apply(record: &FailedApply) -> Value {
    let mut obj = Map::with_capacity(if record.digest.is_some() { 4 } else { 3 });
    obj.insert("version".to_owned(), Value::String(record.version.clone()));
    if let Some(digest) = &record.digest {
        obj.insert("digest".to_owned(), Value::String(digest.clone()));
    }
    obj.insert("count".to_owned(), Value::from(record.count));
    obj.insert(
        "kind".to_owned(),
        Value::String(apply_failure_kind_str(record.kind).to_owned()),
    );
    Value::Object(obj)
}

fn decode_failed_apply(val: &Value) -> Result<FailedApply, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "expected JSON object for FailedApply".to_owned())?;
    let count = req_u64(obj, "FailedApply", "count")?;
    let count =
        u8::try_from(count).map_err(|_| "FailedApply.count: expected u8 integer".to_owned())?;
    let kind = match obj.get("kind") {
        None => ApplyFailureKind::default(),
        Some(v) => {
            decode_apply_failure_kind(v).map_err(|e| format!("FailedApply.kind: {e}"))?
        }
    };
    Ok(FailedApply {
        version: req_str(obj, "FailedApply", "version")?,
        digest: opt_str(obj, "FailedApply", "digest")?,
        count,
        kind,
    })
}

fn decode_failed_apply_slice(bytes: &[u8]) -> Result<FailedApply, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let val: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    decode_failed_apply(&val)
}

fn encode_sequence_state(state: &SequenceState) -> Value {
    let mut obj = Map::with_capacity(2);
    obj.insert("last_sequence".to_owned(), Value::from(state.last_sequence));
    obj.insert(
        "last_digest".to_owned(),
        Value::String(state.last_digest.clone()),
    );
    Value::Object(obj)
}

fn decode_sequence_state(val: &Value) -> Result<SequenceState, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "expected JSON object for SequenceState".to_owned())?;
    Ok(SequenceState {
        last_sequence: req_u64(obj, "SequenceState", "last_sequence")?,
        last_digest: req_str(obj, "SequenceState", "last_digest")?,
    })
}

fn encode_sequences_by_channel(map: &BTreeMap<String, SequenceState>) -> Value {
    let mut obj = Map::with_capacity(map.len());
    for (channel, state) in map {
        obj.insert(channel.clone(), encode_sequence_state(state));
    }
    Value::Object(obj)
}

fn decode_sequences_by_channel(val: &Value) -> Result<BTreeMap<String, SequenceState>, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "expected JSON object for sequences_by_channel".to_owned())?;
    let mut out = BTreeMap::new();
    for (channel, entry) in obj {
        out.insert(channel.clone(), decode_sequence_state(entry)?);
    }
    Ok(out)
}

fn serde_to_rune_value(val: &Value) -> Option<rune_json::Value> {
    let raw = serde_json::to_string(val).ok()?;
    rune_json::parse_owned(&raw).ok()
}

fn rune_to_serde_value(val: &rune_json::Value) -> Option<Value> {
    let raw = rune_json::to_string(val).ok()?;
    serde_json::from_str(&raw).ok()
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
    decode_installed_release(&val)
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
    read_non_null(KEY_FAILED_APPLY).and_then(|v| decode_failed_apply(&v).ok())
}

/// Reads `failed-apply.json` without renaming or quarantining corrupt files, falling back to the
/// `plugin.updater` KV mirror just like `read_failed_apply_durable`.
fn read_failed_apply_readonly(read_file: fn(&Path, u64) -> Option<Vec<u8>>) -> Option<FailedApply> {
    if let Some(dir) = crate::updates_dir()
        && !net_trust::sidecar::is_reparse_or_symlink(&dir)
        && let Some(bytes) = read_file(&dir.join(FAILED_APPLY_FILE), MAX_FAILED_APPLY_DIAG_BYTES)
        && let Ok(parsed) = decode_failed_apply_slice(&bytes)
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

fn read_failed_apply_durable() -> Result<Option<FailedApply>, UpdateError> {
    if let Some(dir) = crate::updates_dir() {
        let path = dir.join(FAILED_APPLY_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => match decode_failed_apply_slice(&bytes) {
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
    let encoded = encode_failed_apply(record);
    let bytes = serde_json::to_vec_pretty(&encoded)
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
        .and_then(|v| decode_sequence_state(&v).ok());
    let sequences_by_channel = read_non_null(KEY_SEQUENCES_BY_CHANNEL)
        .and_then(|v| decode_sequences_by_channel(&v).ok())
        .unwrap_or_default();
    let staged_bundle =
        read_non_null(KEY_STAGED_BUNDLE).and_then(|v| serde_to_rune_value(&v));
    let installed_bundle =
        read_non_null(KEY_INSTALLED_BUNDLE).and_then(|v| serde_to_rune_value(&v));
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
        data.last_sequence.as_ref().map(encode_sequence_state),
    );
    sync_key(
        KEY_SEQUENCES_BY_CHANNEL,
        (!data.sequences_by_channel.is_empty())
            .then(|| encode_sequences_by_channel(&data.sequences_by_channel)),
    );
    sync_key(
        KEY_STAGED_BUNDLE,
        data.staged_bundle
            .as_ref()
            .filter(|v| !v.is_null())
            .and_then(rune_to_serde_value),
    );
    sync_key(
        KEY_INSTALLED_BUNDLE,
        data.installed_bundle
            .as_ref()
            .filter(|v| !v.is_null())
            .and_then(rune_to_serde_value),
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
        data.failed_apply.as_ref().map(encode_failed_apply),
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
