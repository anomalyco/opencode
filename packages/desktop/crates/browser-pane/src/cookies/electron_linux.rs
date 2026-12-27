//! In-process Linux Secret Service (`org.freedesktop.secrets`) reader and Linux key-backend
//! orchestration (Secret Service + KDE Wallet) for Chromium and Electron cookie import.
//!
//! Safety invariants:
//! - Talks directly to the session D-Bus in-process over a private blocking
//!   `rune_dbus::Connection` so the `plain` Secret Service session stays bound to the same unique
//!   bus sender across `OpenSession` -> `GetSecrets` -> `Session.Close`, and explicitly closes and
//!   drops the connection afterward so `dbus-daemon` reclaims any session owned by it.
//! - Resolves `org.freedesktop.DBus.GetNameOwner` first and pins every subsequent call to the
//!   returned unique bus name (`:1.xxx`, verified against D-Bus unique bus-name syntax). In silent
//!   mode (`allow_ui == false`), never activates a dormant daemon, never calls `Service.Unlock`
//!   or `org.kde.KWallet.open` (reporting an enabled, existing KDE wallet via `saw_locked`), and
//!   never spawns `secret-tool`.
//! - In interactive mode (`allow_ui == true`), activates only services advertised by
//!   `ListActivatableNames`, subscribes to `org.freedesktop.Secret.Prompt.Completed` (pinned to
//!   the unique owner and prompt path) before invoking `Prompt("")`, and unconditionally
//!   unsubscribes afterward.
//! - Silent lookups share a best-effort 2-second budget across both backends (reserving tail
//!   budget for `Session.Close` / handle close + `Connection::close`). Caps secret payloads at
//!   4 KiB, sets `zeroize_buffers = true` on `GetSecrets` (zeroizing the copied reply `Message`
//!   body on drop; note `rune-dbus`'s internal receive scratch buffers in `connection/io.rs` are
//!   not zeroized), and explicitly wipes all decoded secret/parameter `Vec<u8>` buffers across
//!   their full capacity before returning.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rune_dbus::{Connection, Error, MatchRule, ObjectPath, Value};

use super::chromium::{ChromiumDecryptStats, ChromiumKey, derive_cbc_key};
use super::sources::{trim_trailing_newlines, zeroize_bytes};
use super::{CookieRead, ImportFailure};

pub(super) const RPC_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const PROMPT_TIMEOUT: Duration = Duration::from_secs(45);
pub(super) const SILENT_BUDGET: Duration = Duration::from_secs(2);
pub(super) const CONN_CLOSE_RESERVE: Duration = Duration::from_millis(50);
pub(super) const MAX_DBUS_NAME_LEN: usize = 255;
pub(super) const MAX_SEARCH_ITEMS: usize = 8;
pub(super) const MAX_SECRET_BYTES: usize = 4096;

const GET_SECRETS_MAX_TIMEOUT: Duration = Duration::from_millis(1700);
const SESSION_CLOSE_RESERVE: Duration = Duration::from_millis(300);
const DBUS_SERVICE: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const SECRET_SERVICE_WELL_KNOWN: &str = "org.freedesktop.secrets";
const SECRET_SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SECRET_SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
const SECRET_COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
const SECRET_PROMPT_IFACE: &str = "org.freedesktop.Secret.Prompt";
const SECRET_SESSION_IFACE: &str = "org.freedesktop.Secret.Session";
const SECRET_SESSION_PREFIX: &str = "/org/freedesktop/secrets/session/";
const SECRET_OBJECT_PREFIX: &str = "/org/freedesktop/secrets/";

/// Freedesktop Secret Service `Secret` struct `(session: o, parameters: ay, value: ay, content_type: s)`.
type SecretTuple = (ObjectPath, Vec<u8>, Vec<u8>, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyBackend {
    KWallet,
    SecretService,
}

pub(super) enum BackendOutcome {
    Keys {
        keys: Vec<[u8; 16]>,
        saw_locked: bool,
    },
    Denied,
    Unavailable {
        bus_connected: bool,
    },
}

enum SecretRead {
    Key([u8; 16]),
    Missing,
    TimedOut,
}

enum UnlockOutcome {
    Unlocked(Vec<ObjectPath>),
    Denied,
    Failed,
}

/// RAII wrapper around a private `rune_dbus::Connection` that closes it on drop.
pub(super) struct ConnectionGuard(Connection);

impl ConnectionGuard {
    pub(super) fn open(timeout: Duration) -> Option<Self> {
        Connection::session_timeout(timeout).ok().map(Self)
    }

    pub(super) fn conn(&self) -> &Connection {
        &self.0
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Zeroizes a byte `Vec` across its entire allocated capacity and clears it.
pub(super) fn zeroize_vec(buf: &mut Vec<u8>) {
    buf.resize(buf.capacity(), 0);
    zeroize_bytes(buf.as_mut_slice());
    buf.clear();
}

/// Zeroizes a slice-backed key `Vec` across its entire allocated capacity and clears it.
pub(super) fn zeroize_keys(keys: &mut Vec<[u8; 16]>) {
    keys.resize(keys.capacity(), [0u8; 16]);
    for key in keys.iter_mut() {
        zeroize_bytes(key);
    }
    keys.clear();
}

/// Appends `key` to `keys` if not already present.
pub(super) fn push_unique_key(keys: &mut Vec<[u8; 16]>, key: [u8; 16]) {
    if !keys.contains(&key) {
        keys.push(key);
    }
}

fn merge_unique_keys(dst: &mut Vec<[u8; 16]>, mut src: Vec<[u8; 16]>) {
    for key in &src {
        if !dst.contains(key) {
            dst.push(*key);
        }
    }
    zeroize_keys(&mut src);
}

pub(super) fn remaining_until(deadline: Instant) -> Option<Duration> {
    let rem = deadline.saturating_duration_since(Instant::now());
    (!rem.is_zero()).then_some(rem)
}

pub(super) fn next_rpc_timeout(work_deadline: Option<Instant>) -> Option<Duration> {
    match work_deadline {
        Some(dl) => remaining_until(dl).map(|rem| rem.min(RPC_TIMEOUT)),
        None => Some(RPC_TIMEOUT),
    }
}

/// Validates a D-Bus unique bus name (`:1.xxx`) per the D-Bus specification: leading `:`,
/// total length `<= 255`, and at least one `.` separating non-empty `[A-Za-z0-9_-]+` elements
/// (elements in unique connection names may begin with a digit).
pub(super) fn is_valid_unique_bus_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(':') else {
        return false;
    };
    if name.len() > MAX_DBUS_NAME_LEN {
        return false;
    }
    let mut elements = 0usize;
    for elem in rest.split('.') {
        if elem.is_empty()
            || !elem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return false;
        }
        elements += 1;
    }
    elements >= 2
}

fn is_valid_dbus_object_path(path: &str) -> bool {
    path.len() > 1
        && path.starts_with('/')
        && !path.ends_with('/')
        && !path.contains("//")
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_'))
}

fn is_valid_session_path(path: &str) -> bool {
    is_valid_dbus_object_path(path) && path.starts_with(SECRET_SESSION_PREFIX)
}

fn is_valid_secret_path(path: &str) -> bool {
    is_valid_dbus_object_path(path) && path.starts_with(SECRET_OBJECT_PREFIX)
}

fn get_name_owner(conn: &Connection, service: &str, timeout: Duration) -> Option<String> {
    let owner: String = conn
        .call(
            Some(DBUS_SERVICE),
            DBUS_PATH,
            Some(DBUS_SERVICE),
            "GetNameOwner",
            &(service,),
            timeout,
        )
        .ok()?;
    is_valid_unique_bus_name(&owner).then_some(owner)
}

/// Resolves the current unique bus owner (`:1.xxx`) of `service`. When `allow_activate` is `false`,
/// never activates a dormant daemon. When `true`, starts `service` only if `ListActivatableNames`
/// lists it, then re-reads `GetNameOwner`.
pub(super) fn resolve_bus_owner(
    conn: &Connection,
    service: &str,
    allow_activate: bool,
    work_deadline: Option<Instant>,
) -> Option<String> {
    let t = next_rpc_timeout(work_deadline)?;
    if let Some(owner) = get_name_owner(conn, service, t) {
        return Some(owner);
    }
    if !allow_activate {
        return None;
    }
    let t = next_rpc_timeout(work_deadline)?;
    let activatable: Vec<String> = conn
        .call(
            Some(DBUS_SERVICE),
            DBUS_PATH,
            Some(DBUS_SERVICE),
            "ListActivatableNames",
            &(),
            t,
        )
        .ok()?;
    if !activatable.iter().any(|name| name == service) {
        return None;
    }
    let t = next_rpc_timeout(work_deadline)?;
    conn.call::<_, u32>(
        Some(DBUS_SERVICE),
        DBUS_PATH,
        Some(DBUS_SERVICE),
        "StartServiceByName",
        &(service, 0u32),
        t,
    )
    .ok()?;
    let t = next_rpc_timeout(work_deadline)?;
    get_name_owner(conn, service, t)
}

fn open_plain_session(conn: &Connection, owner: &str, timeout: Duration) -> Option<ObjectPath> {
    let (_output, session_path): (Value, ObjectPath) = conn
        .call(
            Some(owner),
            SECRET_SERVICE_PATH,
            Some(SECRET_SERVICE_IFACE),
            "OpenSession",
            &("plain", Value::Str(String::new())),
            timeout,
        )
        .ok()?;
    is_valid_session_path(session_path.as_str()).then_some(session_path)
}

fn close_session(conn: &Connection, owner: &str, session_path: &ObjectPath, timeout: Duration) {
    conn.call::<_, ()>(
        Some(owner),
        session_path.as_str(),
        Some(SECRET_SESSION_IFACE),
        "Close",
        &(),
        timeout,
    )
    .ok();
}

fn unlock_objects(
    conn: &Connection,
    owner: &str,
    objects: &[ObjectPath],
    work_deadline: Option<Instant>,
) -> UnlockOutcome {
    let Some(t) = next_rpc_timeout(work_deadline) else {
        return UnlockOutcome::Failed;
    };
    let Ok((mut unlocked_now, prompt)) = conn.call::<_, (Vec<ObjectPath>, ObjectPath)>(
        Some(owner),
        SECRET_SERVICE_PATH,
        Some(SECRET_SERVICE_IFACE),
        "Unlock",
        &(objects,),
        t,
    ) else {
        return UnlockOutcome::Failed;
    };
    if prompt.as_str() == "/" {
        return UnlockOutcome::Unlocked(unlocked_now);
    }
    if !is_valid_secret_path(prompt.as_str()) {
        return UnlockOutcome::Failed;
    }
    let Some(t) = next_rpc_timeout(work_deadline) else {
        return UnlockOutcome::Failed;
    };
    let rule = MatchRule::signal()
        .sender(owner)
        .path(prompt.as_str())
        .interface(SECRET_PROMPT_IFACE)
        .member("Completed");
    let Ok(sub) = conn.subscribe(rule, t) else {
        return UnlockOutcome::Failed;
    };
    let Some(t) = next_rpc_timeout(work_deadline) else {
        conn.unsubscribe(sub);
        return UnlockOutcome::Failed;
    };
    if conn
        .call::<_, ()>(
            Some(owner),
            prompt.as_str(),
            Some(SECRET_PROMPT_IFACE),
            "Prompt",
            &("",),
            t,
        )
        .is_err()
    {
        conn.unsubscribe(sub);
        return UnlockOutcome::Failed;
    }
    let wait_res = conn.wait_signal(sub, Some(PROMPT_TIMEOUT), None);
    conn.unsubscribe(sub);
    let msg = match wait_res {
        Ok(msg) => msg,
        Err(Error::TimedOut) => return UnlockOutcome::Denied,
        Err(_) => return UnlockOutcome::Failed,
    };
    let Ok((dismissed, result)) = msg.decode_body::<(bool, Value)>() else {
        return UnlockOutcome::Failed;
    };
    if dismissed {
        return UnlockOutcome::Denied;
    }
    if let Value::Array(sig, items) = result.into_unwrapped()
        && sig.as_str() == "o"
    {
        for item in items {
            if let Ok(path) = ObjectPath::try_from(item) {
                unlocked_now.push(path);
            }
        }
    }
    UnlockOutcome::Unlocked(unlocked_now)
}

fn read_item_secret_key(
    conn: &Connection,
    owner: &str,
    item_path: &ObjectPath,
    session_path: &ObjectPath,
    timeout: Duration,
) -> SecretRead {
    let items = std::slice::from_ref(item_path);
    let secrets = match conn.call_with_options::<_, HashMap<ObjectPath, SecretTuple>>(
        Some(owner),
        SECRET_SERVICE_PATH,
        Some(SECRET_SERVICE_IFACE),
        "GetSecrets",
        &(items, session_path),
        timeout,
        None,
        true,
    ) {
        Ok(secrets) => secrets,
        Err(Error::TimedOut) => return SecretRead::TimedOut,
        Err(_) => return SecretRead::Missing,
    };
    let mut derived: Option<[u8; 16]> = None;
    for (returned_item, (_session, mut params, mut value, _content_type)) in secrets {
        if derived.is_none() && returned_item == *item_path && value.len() <= MAX_SECRET_BYTES {
            let len = trim_trailing_newlines(&value).len();
            if len > 0 {
                derived = Some(derive_cbc_key(&value[..len], 1));
            }
        }
        zeroize_vec(&mut params);
        zeroize_vec(&mut value);
    }
    derived.map_or(SecretRead::Missing, SecretRead::Key)
}

struct SearchState {
    work_deadline: Option<Instant>,
    session_path: Option<ObjectPath>,
    seen_items: Vec<ObjectPath>,
    keys: Vec<[u8; 16]>,
    saw_locked: bool,
    saw_any_item: bool,
    denied: bool,
    aborted: bool,
}

fn search_and_read(
    conn: &Connection,
    owner: &str,
    candidates: &[&str],
    allow_unlock: bool,
    state: &mut SearchState,
) {
    for &app in candidates {
        if state.keys.len() >= MAX_SEARCH_ITEMS {
            return;
        }
        let Some(t) = next_rpc_timeout(state.work_deadline) else {
            state.aborted = true;
            return;
        };
        let mut attrs: HashMap<&str, &str> = HashMap::with_capacity(1);
        attrs.insert("application", app);
        let Ok((unlocked, locked)) = conn.call::<_, (Vec<ObjectPath>, Vec<ObjectPath>)>(
            Some(owner),
            SECRET_SERVICE_PATH,
            Some(SECRET_SERVICE_IFACE),
            "SearchItems",
            &(attrs,),
            t,
        ) else {
            state.aborted = true;
            return;
        };
        if !unlocked.is_empty() || !locked.is_empty() {
            state.saw_any_item = true;
        }
        let mut valid_unlocked: Vec<ObjectPath> = unlocked
            .into_iter()
            .filter(|p| is_valid_secret_path(p.as_str()))
            .take(MAX_SEARCH_ITEMS)
            .collect();
        let valid_locked: Vec<ObjectPath> = locked
            .into_iter()
            .filter(|p| is_valid_secret_path(p.as_str()))
            .take(MAX_SEARCH_ITEMS)
            .collect();
        if valid_unlocked.is_empty() && !valid_locked.is_empty() {
            if allow_unlock && state.keys.is_empty() {
                match unlock_objects(conn, owner, &valid_locked, state.work_deadline) {
                    UnlockOutcome::Unlocked(now_unlocked) => {
                        valid_unlocked = now_unlocked
                            .into_iter()
                            .filter(|p| is_valid_secret_path(p.as_str()))
                            .take(MAX_SEARCH_ITEMS)
                            .collect();
                        if valid_unlocked.is_empty() {
                            state.saw_locked = true;
                        }
                    }
                    UnlockOutcome::Denied => {
                        state.denied = true;
                        return;
                    }
                    UnlockOutcome::Failed => state.saw_locked = true,
                }
            } else {
                state.saw_locked = true;
            }
        } else if !valid_locked.is_empty() {
            state.saw_locked = true;
        }
        if valid_unlocked.is_empty() {
            continue;
        }
        if state.session_path.is_none() {
            let Some(t) = next_rpc_timeout(state.work_deadline) else {
                state.aborted = true;
                return;
            };
            let Some(opened) = open_plain_session(conn, owner, t) else {
                state.aborted = true;
                return;
            };
            state.session_path = Some(opened);
        }
        let Some(session) = state.session_path.as_ref() else {
            return;
        };
        for item_path in &valid_unlocked {
            if state.keys.len() >= MAX_SEARCH_ITEMS {
                return;
            }
            if state.seen_items.contains(item_path) {
                continue;
            }
            state.seen_items.push(item_path.clone());
            let Some(rem) = next_rpc_timeout(state.work_deadline) else {
                state.aborted = true;
                return;
            };
            let get_timeout = rem.min(GET_SECRETS_MAX_TIMEOUT);
            match read_item_secret_key(conn, owner, item_path, session, get_timeout) {
                SecretRead::Key(mut key) => {
                    push_unique_key(&mut state.keys, key);
                    zeroize_bytes(&mut key);
                }
                SecretRead::Missing => {}
                SecretRead::TimedOut => {
                    state.aborted = true;
                    return;
                }
            }
        }
    }
}

fn check_locked_default_collection(
    conn: &Connection,
    owner: &str,
    candidates: &[&str],
    allow_ui: bool,
    state: &mut SearchState,
) {
    let Some(t) = next_rpc_timeout(state.work_deadline) else {
        return;
    };
    let Ok(coll) = conn.call::<_, ObjectPath>(
        Some(owner),
        SECRET_SERVICE_PATH,
        Some(SECRET_SERVICE_IFACE),
        "ReadAlias",
        &("default",),
        t,
    ) else {
        return;
    };
    if coll.as_str() == "/" || !is_valid_secret_path(coll.as_str()) {
        return;
    }
    let Some(t) = next_rpc_timeout(state.work_deadline) else {
        return;
    };
    let Ok(true) =
        conn.get_property::<bool>(owner, coll.as_str(), SECRET_COLLECTION_IFACE, "Locked", t)
    else {
        return;
    };
    if !allow_ui {
        state.saw_locked = true;
        return;
    }
    match unlock_objects(conn, owner, std::slice::from_ref(&coll), state.work_deadline) {
        UnlockOutcome::Unlocked(_) => search_and_read(conn, owner, candidates, false, state),
        UnlockOutcome::Denied => state.denied = true,
        UnlockOutcome::Failed => state.saw_locked = true,
    }
}

fn lookup_secret_service(
    candidates: &[&str],
    allow_ui: bool,
    deadline: Option<Instant>,
) -> BackendOutcome {
    if candidates.is_empty() {
        return BackendOutcome::Keys {
            keys: Vec::new(),
            saw_locked: false,
        };
    }
    let effective_deadline = if allow_ui { None } else { deadline };
    let work_deadline =
        effective_deadline.map(|dl| dl.checked_sub(SESSION_CLOSE_RESERVE).unwrap_or(dl));
    let Some(connect_timeout) = next_rpc_timeout(work_deadline) else {
        return BackendOutcome::Keys {
            keys: Vec::new(),
            saw_locked: false,
        };
    };
    let Some(conn_guard) = ConnectionGuard::open(connect_timeout) else {
        return BackendOutcome::Unavailable {
            bus_connected: false,
        };
    };
    let conn = conn_guard.conn();
    let Some(owner) = resolve_bus_owner(conn, SECRET_SERVICE_WELL_KNOWN, allow_ui, work_deadline)
    else {
        return BackendOutcome::Unavailable {
            bus_connected: true,
        };
    };
    let mut state = SearchState {
        work_deadline,
        session_path: None,
        seen_items: Vec::new(),
        keys: Vec::new(),
        saw_locked: false,
        saw_any_item: false,
        denied: false,
        aborted: false,
    };
    search_and_read(conn, &owner, candidates, allow_ui, &mut state);
    if !state.saw_any_item && !state.denied && !state.aborted {
        check_locked_default_collection(conn, &owner, candidates, allow_ui, &mut state);
    }
    if let Some(session) = &state.session_path {
        let close_timeout = match effective_deadline {
            Some(dl) => remaining_until(dl.checked_sub(CONN_CLOSE_RESERVE).unwrap_or(dl)),
            None => Some(SESSION_CLOSE_RESERVE.saturating_sub(CONN_CLOSE_RESERVE)),
        };
        if let Some(t) = close_timeout.filter(|d| !d.is_zero()) {
            close_session(conn, &owner, session, t);
        }
    }
    if state.denied {
        zeroize_keys(&mut state.keys);
        BackendOutcome::Denied
    } else {
        BackendOutcome::Keys {
            keys: state.keys,
            saw_locked: state.saw_locked,
        }
    }
}

/// Returns the preferred Linux key-store backend order for the current desktop session.
pub(super) fn backend_order() -> [KeyBackend; 2] {
    if super::kwallet_linux::is_kde_session() {
        [KeyBackend::KWallet, KeyBackend::SecretService]
    } else {
        [KeyBackend::SecretService, KeyBackend::KWallet]
    }
}

/// Queries a single Linux key-store backend (either silently or interactively).
pub(super) fn lookup_backend(
    backend: KeyBackend,
    keyring_apps: &[&str],
    kwallet_entries: &[(&str, &str)],
    allow_ui: bool,
    deadline: Option<Instant>,
) -> BackendOutcome {
    match backend {
        KeyBackend::KWallet => super::kwallet_linux::lookup(kwallet_entries, allow_ui, deadline),
        KeyBackend::SecretService => lookup_secret_service(keyring_apps, allow_ui, deadline),
    }
}

/// Non-interactive lookup across both Linux key backends under one shared 2-second deadline.
/// Returns all distinct derived `v11` keys and whether either backend requires interactive unlock
/// or authorization (including an enabled, existing KDE wallet, since `KWallet.open` can prompt).
pub(super) fn lookup_silent_all(
    keyring_apps: &[&str],
    kwallet_entries: &[(&str, &str)],
) -> (Vec<[u8; 16]>, bool) {
    let deadline = Instant::now() + SILENT_BUDGET;
    let mut keys = Vec::new();
    let mut saw_locked = false;
    for backend in backend_order() {
        if remaining_until(deadline).is_none() {
            break;
        }
        match lookup_backend(backend, keyring_apps, kwallet_entries, false, Some(deadline)) {
            BackendOutcome::Keys {
                keys: found,
                saw_locked: locked,
            } => {
                merge_unique_keys(&mut keys, found);
                saw_locked |= locked;
            }
            BackendOutcome::Unavailable {
                bus_connected: false,
            } => break,
            BackendOutcome::Unavailable {
                bus_connected: true,
            }
            | BackendOutcome::Denied => {}
        }
    }
    (keys, saw_locked)
}

/// Two-stage interactive Linux Chromium cookie read across the primary and secondary key backends.
/// Runs the primary backend interactively, silently peeks the secondary backend without activating
/// dormant daemons, reads the DB once, and only activates/prompts the secondary backend (or runs
/// `secret_tool_fallback` when the session bus is unreachable) if non-probe `v11` rows still fail
/// to decrypt. Stops immediately on user denial and preserves readable plain-text cookies.
pub(super) fn read_chromium_interactive<F>(
    keyring_apps: &[&str],
    kwallet_entries: &[(&str, &str)],
    mut read_with: F,
    secret_tool_fallback: impl FnOnce() -> Option<[u8; 16]>,
) -> Result<CookieRead, (ImportFailure, Option<i32>)>
where
    F: FnMut(&ChromiumKey) -> Result<(CookieRead, ChromiumDecryptStats), (ImportFailure, Option<i32>)>,
{
    let peanuts = derive_cbc_key(b"peanuts", 1);
    let [primary, secondary] = backend_order();
    let mut keys: Vec<[u8; 16]> = Vec::new();
    let primary_bus = match lookup_backend(primary, keyring_apps, kwallet_entries, true, None) {
        BackendOutcome::Denied => return Err((ImportFailure::Key, None)),
        BackendOutcome::Keys { keys: found, .. } => {
            keys = found;
            true
        }
        BackendOutcome::Unavailable { bus_connected } => bus_connected,
    };
    let primary_empty = keys.is_empty();
    let mut retry_secondary = false;
    if primary_bus {
        let peek_dl = Some(Instant::now() + SILENT_BUDGET);
        match lookup_backend(secondary, keyring_apps, kwallet_entries, false, peek_dl) {
            BackendOutcome::Keys { keys: found, saw_locked } => {
                merge_unique_keys(&mut keys, found);
                retry_secondary = saw_locked;
            }
            BackendOutcome::Unavailable { bus_connected } => {
                retry_secondary = primary_empty && bus_connected;
            }
            BackendOutcome::Denied => {}
        }
    }
    let key = ChromiumKey::Cbc { v10: peanuts, v11: keys };
    let (mut read, mut stats) = read_with(&key)?;
    if stats.v11_seen > 0 && stats.v11_decrypted == 0 {
        let mut extra = if primary_bus && retry_secondary {
            match lookup_backend(secondary, keyring_apps, kwallet_entries, true, None) {
                BackendOutcome::Denied => return Err((ImportFailure::Key, None)),
                BackendOutcome::Keys { keys: found, .. } => found,
                BackendOutcome::Unavailable { .. } => Vec::new(),
            }
        } else if !primary_bus {
            let mut out = Vec::new();
            if let Some(mut fallback) = secret_tool_fallback() {
                out.push(fallback);
                zeroize_bytes(&mut fallback);
            }
            out
        } else {
            Vec::new()
        };
        let existing = match &key {
            ChromiumKey::Cbc { v11, .. } => v11.as_slice(),
            ChromiumKey::Gcm(_) => &[],
        };
        let fresh: Vec<[u8; 16]> = extra
            .iter()
            .copied()
            .filter(|k| !existing.contains(k))
            .collect();
        zeroize_keys(&mut extra);
        if !fresh.is_empty() {
            let retry_key = ChromiumKey::Cbc { v10: peanuts, v11: fresh };
            (read, stats) = read_with(&retry_key)?;
        }
    }
    if stats.v11_seen > 0
        && stats.v11_decrypted == 0
        && stats.v10_decrypted == 0
        && read.cookies.iter().all(super::electron::is_probe_cookie)
    {
        return Err((ImportFailure::Key, None));
    }
    Ok(read)
}
