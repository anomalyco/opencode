//! `rune_update::store::UpdateStore` backed by `opencode_platform::storage` (`plugin.updater`),
//! dual-reading legacy `v1` `"<version> <sha256>"` strings and JSON objects while writing
//! `v1`-compatible strings so `v2 -> v1` downgrades remain 100% compatible.

use std::sync::Mutex;

use rune_update::model::UpdateError;
use rune_update::store::{FailedApply, InstalledRelease, StoreData, UpdateStore};
use rune_update::trust::SequenceState;
use serde_json::Value;

/// Storage namespace shared with `plugins/updater`.
pub const NAMESPACE: &str = "plugin.updater";

const KEY_READY: &str = "ready";
const KEY_ROLLOUT_BUCKET: &str = "rune.rolloutBucket";
const KEY_LAST_SEQUENCE: &str = "rune.lastSequence";
const KEY_STAGED_BUNDLE: &str = "rune.stagedBundle";
const KEY_INSTALLED_BUNDLE: &str = "rune.installedBundle";
const KEY_INSTALLED_RELEASE: &str = "rune.installedRelease";
const KEY_FAILED_APPLY: &str = "rune.failedApply";

/// Process-wide serialization lock so concurrent `UpdateStore::modify` calls never interleave
/// read-modify-write cycles across `failed_apply`, `installed_release`, or `ready_version`.
static STORE_LOCK: Mutex<()> = Mutex::new(());

/// Persistent store delegating to OpenCode's `opencode_platform::storage` port.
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

fn load_unlocked() -> StoreData {
    let ready_version = read_non_null(KEY_READY)
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty());
    let rollout_bucket = read_non_null(KEY_ROLLOUT_BUCKET)
        .and_then(|v| v.as_u64())
        .and_then(|b| u8::try_from(b).ok())
        .filter(|&b| b < 100);
    let last_sequence = read_non_null(KEY_LAST_SEQUENCE)
        .and_then(|v| serde_json::from_value::<SequenceState>(v).ok());
    let staged_bundle = read_non_null(KEY_STAGED_BUNDLE);
    let installed_bundle = read_non_null(KEY_INSTALLED_BUNDLE);
    let installed_release = read_non_null(KEY_INSTALLED_RELEASE).and_then(parse_installed_release);
    let failed_apply =
        read_non_null(KEY_FAILED_APPLY).and_then(|v| serde_json::from_value::<FailedApply>(v).ok());

    StoreData {
        ready_version,
        rollout_bucket,
        installed_release,
        last_sequence,
        staged_bundle,
        installed_bundle,
        failed_apply,
    }
}

fn save_unlocked(data: &StoreData) {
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
}

impl UpdateStore for OpenCodeUpdateStore {
    fn load(&self) -> Result<StoreData, UpdateError> {
        let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Ok(load_unlocked())
    }

    fn save(&self, data: &StoreData) -> Result<(), UpdateError> {
        let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        save_unlocked(data);
        Ok(())
    }

    fn modify(&self, f: &mut dyn FnMut(&mut StoreData) -> bool) -> Result<bool, UpdateError> {
        let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut data = load_unlocked();
        if !f(&mut data) {
            return Ok(false);
        }
        save_unlocked(&data);
        Ok(true)
    }
}
