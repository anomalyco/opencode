//! OS-backed per-plugin encrypted keyring storage (`Secrets` service), backed by upstream
//! [`rune::credentials::Credentials::system`]:
//! - Windows: Credential Manager generic credentials (`CredReadW` / `CredWriteW` / `CredDeleteW`).
//! - macOS / iOS: Keychain generic passwords via Security.framework (no subprocess).
//! - Linux (`dbus` feature): freedesktop Secret Service over session D-Bus (no `secret-tool`).
//! - Headless (`rune::is_headless()`, scoped headless runtimes, `RUNE_CREDENTIALS=memory`):
//!   isolated process-local in-memory store (never touches the host OS keyring).
//! - `wasm32` and other unsupported targets: fail-closed (`CredentialError::Unsupported`).
//!
//! Strictly namespaced per plugin (`opencode.plugin.<id>/<key>`) and fail-closed: NEVER falls
//! back to plaintext files, SQLite, or environment variables, and NEVER passes secret values via
//! command arguments or environment variables.
//!
//! Because `rune::credentials::Credentials` stores one item per service name, each plugin entry
//! maps to `opencode.plugin.<plugin_id>/<key>` with `account = <key>`. Both `plugin_id` and
//! `key` are restricted to `[A-Za-z0-9._-]` (no `/`), so the mapping is injective across all
//! plugins and keys and preserves the existing Windows Credential Manager target layout.
//!
//! Secret buffers are overwritten with volatile zeros on replace, remove, and drop (inside
//! `rune::credentials` via `zeroize`, and across this crate's boundary via [`SecretValue`]
//! wrapping `rune::edit::Wiped`), and `Debug` output is always redacted.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt;
use std::ops::Deref;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, PoisonError};

pub use rune::credentials::Credentials;
use rune::edit::Wiped;

#[cfg(not(target_arch = "wasm32"))]
const MAX_PLUGIN_ID_LEN: usize = 128;
#[cfg(not(target_arch = "wasm32"))]
const MAX_KEY_LEN: usize = 128;
/// Uniform cross-platform maximum secret value size in bytes: matches Windows Credential Manager's
/// 2560-byte `CRED_MAX_CREDENTIAL_BLOB_SIZE`.
pub const MAX_SECRET_BYTES: usize = 2560;

/// Heap-allocated secret string whose full capacity (including spare capacity) is overwritten with
/// volatile zeros on drop via `rune::edit::Wiped`, and whose `Debug` output is always redacted.
#[derive(Clone, Default)]
pub struct SecretValue(Wiped);

impl SecretValue {
    /// Wraps `value` so its allocation (including spare capacity) is wiped on drop.
    pub fn new(value: impl Into<String>) -> Self {
        Self(Wiped(value.into()))
    }

    pub fn as_str(&self) -> &str {
        self.0.0.as_str()
    }

    /// Transfers the underlying `String` to a non-zeroizing boundary (such as a JS value) without
    /// cloning a second copy.
    pub fn into_unprotected_string(mut self) -> String {
        std::mem::take(&mut self.0.0)
    }
}

impl Deref for SecretValue {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for SecretValue {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for SecretValue {}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Resolves the default credential store for the current runtime context.
///
/// Call this on the UI/caller thread before spawning background worker threads so thread-local
/// headless scopes (`try_run*`) are captured instead of falling back to the host OS keyring.
pub fn default_store() -> Credentials {
    Credentials::system()
}

/// Validates an identifier strictly to `[A-Za-z0-9._-]` (1..=`max_len` bytes, no leading `-`,
/// no `..`). In particular, `/` is forbidden so `opencode.plugin.<id>/<key>` is injective.
#[cfg(not(target_arch = "wasm32"))]
fn valid_ident(s: &str, max_len: usize) -> bool {
    !s.is_empty()
        && s.len() <= max_len
        && !s.starts_with('-')
        && !s.contains("..")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Per-service mutation locks (`opencode.plugin.<id>/<key>` -> lock) that serialize `set_in` and
/// `delete_in` on the same credential without blocking unrelated plugins or keys. Entries are
/// removed as soon as the last in-flight caller for a service exits (including on unwind).
#[cfg(not(target_arch = "wasm32"))]
static SERVICE_LOCKS: Mutex<BTreeMap<String, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());

#[cfg(not(target_arch = "wasm32"))]
struct ServiceLockCleanup {
    service: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ServiceLockCleanup {
    fn drop(&mut self) {
        let mut map = SERVICE_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Entry::Occupied(e) = map.entry(std::mem::take(&mut self.service))
            && Arc::strong_count(e.get()) == 1
        {
            e.remove();
        }
    }
}

/// Runs `op` while holding the exclusive per-service lock for `service`.
#[cfg(not(target_arch = "wasm32"))]
fn with_service_lock<R>(service: String, op: impl FnOnce(&str) -> R) -> R {
    // Declaration order guarantees reverse drop order on both normal return and unwind:
    // `_guard` releases the per-service mutex, `entry` decrements the `Arc` count, and
    // `cleanup` prunes the map entry once only the map's own reference remains.
    let cleanup = ServiceLockCleanup { service };
    let entry = {
        let mut map = SERVICE_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(map.entry(cleanup.service.clone()).or_insert_with(|| Arc::new(Mutex::new(()))))
    };
    let _guard = entry.lock().unwrap_or_else(PoisonError::into_inner);
    op(&cleanup.service)
}

/// Validates `plugin_id` and `key` and builds the isolated keyring service name
/// `opencode.plugin.<plugin_id>/<key>`.
#[cfg(not(target_arch = "wasm32"))]
fn entry_service(plugin_id: &str, key: &str) -> Option<String> {
    if !valid_ident(plugin_id, MAX_PLUGIN_ID_LEN) || !valid_ident(key, MAX_KEY_LEN) {
        return None;
    }
    Some(format!("opencode.plugin.{plugin_id}/{key}"))
}

#[cfg(target_os = "linux")]
fn has_session_bus() -> bool {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return std::path::Path::new(&dir).join("bus").exists();
    }
    false
}

/// True when `store` can serve secrets on this platform (always true for ephemeral in-memory
/// stores used in headless runs).
#[cfg(not(target_arch = "wasm32"))]
pub fn available_in(store: &Credentials) -> bool {
    if !store.is_persistent() {
        return true;
    }
    #[cfg(any(target_os = "windows", target_vendor = "apple"))]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        has_session_bus()
    }
    #[cfg(not(any(target_os = "windows", target_vendor = "apple", target_os = "linux")))]
    {
        false
    }
}

/// True when an OS keyring backend (or Rune's headless in-memory store) is available on this
/// platform.
#[cfg(not(target_arch = "wasm32"))]
pub fn available() -> bool {
    available_in(&default_store())
}

/// Reads a secret in `plugin_id`'s isolated namespace from `store`. Fail-closed on invalid input,
/// non-UTF-8 payload, or backend error.
#[cfg(not(target_arch = "wasm32"))]
pub fn get_in(store: &Credentials, plugin_id: &str, key: &str) -> Option<SecretValue> {
    let service = entry_service(plugin_id, key)?;
    if !available_in(store) {
        return None;
    }
    let cred = store.read(&service).ok()??;
    std::str::from_utf8(cred.secret()).ok().map(SecretValue::new)
}

/// Reads a secret in `plugin_id`'s isolated namespace. Fail-closed on invalid input or backend
/// error.
#[cfg(not(target_arch = "wasm32"))]
pub fn get(plugin_id: &str, key: &str) -> Option<SecretValue> {
    get_in(&default_store(), plugin_id, key)
}

/// Stores a secret in `plugin_id`'s isolated namespace inside `store`. Fail-closed on invalid
/// input, oversized value, or backend error.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_in(store: &Credentials, plugin_id: &str, key: &str, value: &str) -> bool {
    if value.len() > MAX_SECRET_BYTES {
        return false;
    }
    let Some(service) = entry_service(plugin_id, key) else {
        return false;
    };
    if !available_in(store) {
        return false;
    }
    with_service_lock(service, |service| store.write(service, key, value.as_bytes()).is_ok())
}

/// Stores a secret in `plugin_id`'s isolated namespace. Fail-closed on invalid input or backend
/// error.
#[cfg(not(target_arch = "wasm32"))]
pub fn set(plugin_id: &str, key: &str, value: &str) -> bool {
    set_in(&default_store(), plugin_id, key, value)
}

/// Deletes a secret in `plugin_id`'s isolated namespace from `store`. Returns `false` if absent,
/// invalid, unavailable, or on backend error.
///
/// Uses atomic `Credentials::delete -> Result<bool, CredentialError>` without reading secret bytes
/// while keeping per-service serialization with `set_in`.
#[cfg(not(target_arch = "wasm32"))]
pub fn delete_in(store: &Credentials, plugin_id: &str, key: &str) -> bool {
    let Some(service) = entry_service(plugin_id, key) else {
        return false;
    };
    if !available_in(store) {
        return false;
    }
    with_service_lock(service, |service| store.delete(service).unwrap_or(false))
}

/// Deletes a secret in `plugin_id`'s isolated namespace. Returns `false` if absent, invalid, or
/// the backend is unavailable.
#[cfg(not(target_arch = "wasm32"))]
pub fn delete(plugin_id: &str, key: &str) -> bool {
    delete_in(&default_store(), plugin_id, key)
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn available_in(_store: &Credentials) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn available() -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn get_in(_store: &Credentials, _plugin_id: &str, _key: &str) -> Option<SecretValue> {
    None
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn get(_plugin_id: &str, _key: &str) -> Option<SecretValue> {
    None
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn set_in(_store: &Credentials, _plugin_id: &str, _key: &str, _value: &str) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn set(_plugin_id: &str, _key: &str, _value: &str) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn delete_in(_store: &Credentials, _plugin_id: &str, _key: &str) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn delete(_plugin_id: &str, _key: &str) -> bool {
    false
}
