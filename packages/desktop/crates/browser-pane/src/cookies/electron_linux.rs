//! Non-unlocking Linux Secret Service (`org.freedesktop.secrets`) reader for silent Electron
//! browser cookie migration.
//!
//! Safety invariants:
//! - Talks directly to the session D-Bus in-process over a private blocking
//!   `rune_dbus::Connection` so the `plain` Secret Service session stays bound to the same unique
//!   bus sender across `OpenSession` -> `GetSecrets` -> `Session.Close`, and explicitly closes and
//!   drops the connection afterward so `dbus-daemon` reclaims any session owned by it.
//! - Resolves `org.freedesktop.DBus.GetNameOwner("org.freedesktop.secrets")` first and pins every
//!   subsequent call (`SearchItems`, `OpenSession`, `GetSecrets`, `Session.Close`) to the returned
//!   unique bus name (`:1.xxx`, verified against the D-Bus unique bus-name syntax). Calling a
//!   unique bus name can never D-Bus-activate a dormant Secret Service daemon even if the owner
//!   exits mid-call.
//! - Calls ONLY `SearchItems`, `OpenSession("plain")`, `GetSecrets`, and `Session.Close` —
//!   NEVER calls `Service.Unlock` and NEVER spawns `secret-tool`.
//! - Inspects ONLY the first (`unlocked`) list returned by `SearchItems`; locked items fail
//!   closed silently. If an unlocked item relocks before `GetSecrets`, `GetSecrets` returns empty
//!   or `IsLocked` with zero GUI prompt.
//! - Uses a best-effort 2-second budget across D-Bus call timeouts (`rune-dbus` dispatches
//!   incoming calls while waiting using its own 5-second reply timeout, so worst-case wall time is
//!   not strictly bounded if a peer sends inbound calls), reserves tail budget for `Session.Close`
//!   + `Connection::close` (capping `GetSecrets` to `min(remaining, 1700ms)`), caps secret
//!   payloads at 4 KiB, sets `zeroize_buffers = true` on `GetSecrets` to ask `rune-dbus` to
//!   zeroize the copied reply `Message` body on drop (not its internal receive scratch/frame
//!   buffers in `connection/io.rs`), and explicitly wipes all decoded secret/parameter byte
//!   buffers before returning.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rune_dbus::{Connection, Error, ObjectPath, Value};

use super::chromium::derive_cbc_key;
use super::sources::{trim_trailing_newlines, zeroize_bytes};

const SECRET_SERVICE_TIMEOUT: Duration = Duration::from_secs(2);
const GET_SECRETS_MAX_TIMEOUT: Duration = Duration::from_millis(1700);
const SESSION_CLOSE_RESERVE: Duration = Duration::from_millis(300);
const CONN_CLOSE_RESERVE: Duration = Duration::from_millis(50);
const SECRET_SERVICE_WELL_KNOWN: &str = "org.freedesktop.secrets";
const SECRET_SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SECRET_SERVICE_IFACE: &str = "org.freedesktop.secrets.Service";
const SECRET_SESSION_IFACE: &str = "org.freedesktop.secrets.Session";
const SECRET_SESSION_PREFIX: &str = "/org/freedesktop/secrets/session/";
const SECRET_OBJECT_PREFIX: &str = "/org/freedesktop/secrets/";
const MAX_DBUS_NAME_LEN: usize = 255;
const MAX_SEARCH_ITEMS: usize = 8;
const MAX_SECRET_BYTES: usize = 4096;

/// Freedesktop Secret Service `Secret` struct `(session: o, parameters: ay, value: ay, content_type: s)`.
type SecretTuple = (ObjectPath, Vec<u8>, Vec<u8>, String);

enum SecretRead {
    Key([u8; 16]),
    Missing,
    TimedOut,
}

fn remaining_until(deadline: Instant) -> Option<Duration> {
    let rem = deadline.saturating_duration_since(Instant::now());
    (!rem.is_zero()).then_some(rem)
}

/// Validates a D-Bus unique bus name (`:1.xxx`) per the D-Bus specification: leading `:`,
/// total length `<= 255`, and at least one `.` separating non-empty `[A-Za-z0-9_-]+` elements
/// (elements in unique connection names may begin with a digit).
fn is_valid_unique_bus_name(name: &str) -> bool {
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

fn is_valid_item_path(path: &str) -> bool {
    is_valid_dbus_object_path(path) && path.starts_with(SECRET_OBJECT_PREFIX)
}

/// Resolves the current unique bus owner (`:1.xxx`) of `org.freedesktop.secrets` without
/// activating any dormant daemon. Subsequent calls sent directly to this unique bus name can
/// never trigger D-Bus activation even if the owner exits mid-call.
fn get_secret_service_owner(conn: &Connection, timeout: Duration) -> Option<String> {
    let owner: String = conn
        .call(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &(SECRET_SERVICE_WELL_KNOWN,),
            timeout,
        )
        .ok()?;
    is_valid_unique_bus_name(&owner).then_some(owner)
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

fn read_item_secret_key(
    conn: &Connection,
    owner: &str,
    item_path: &ObjectPath,
    session_path: &ObjectPath,
    timeout: Duration,
) -> SecretRead {
    let items = std::slice::from_ref(item_path);
    // Ask `rune-dbus` to zeroize the copied reply `Message` body on drop (not its internal receive
    // scratch/frame buffers in `connection/io.rs`); decoded secret buffers are wiped below.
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
        zeroize_bytes(&mut params);
        zeroize_bytes(&mut value);
    }
    derived.map_or(SecretRead::Missing, SecretRead::Key)
}

fn query_secret_service(
    conn: &Connection,
    candidates: &[&str],
    work_deadline: Instant,
    deadline: Instant,
) -> Option<[u8; 16]> {
    let owner = get_secret_service_owner(conn, remaining_until(work_deadline)?)?;

    let mut session_path: Option<ObjectPath> = None;
    let mut found: Option<[u8; 16]> = None;

    'outer: for &app in candidates {
        let Some(search_rem) = remaining_until(work_deadline) else {
            break;
        };
        let mut attrs: HashMap<&str, &str> = HashMap::with_capacity(1);
        attrs.insert("application", app);
        // `SearchItems` returns `(unlocked, locked)` without ever requesting unlock.
        // Inspect ONLY `unlocked`; never pass `locked` items to `Service.Unlock`.
        let Ok((unlocked, _locked)) = conn.call::<_, (Vec<ObjectPath>, Vec<ObjectPath>)>(
            Some(owner.as_str()),
            SECRET_SERVICE_PATH,
            Some(SECRET_SERVICE_IFACE),
            "SearchItems",
            &(attrs,),
            search_rem,
        ) else {
            break;
        };
        let valid_unlocked: Vec<ObjectPath> = unlocked
            .into_iter()
            .filter(|p| is_valid_item_path(p.as_str()))
            .take(MAX_SEARCH_ITEMS)
            .collect();
        if valid_unlocked.is_empty() {
            continue;
        }
        if session_path.is_none() {
            let Some(open_rem) = remaining_until(work_deadline) else {
                break;
            };
            let Some(opened) = open_plain_session(conn, &owner, open_rem) else {
                break;
            };
            session_path = Some(opened);
        }
        let Some(session) = session_path.as_ref() else {
            break;
        };
        for item_path in &valid_unlocked {
            let Some(remaining) = remaining_until(work_deadline) else {
                break 'outer;
            };
            let get_timeout = remaining.min(GET_SECRETS_MAX_TIMEOUT);
            match read_item_secret_key(conn, &owner, item_path, session, get_timeout) {
                SecretRead::Key(key) => {
                    found = Some(key);
                    break 'outer;
                }
                SecretRead::Missing => {}
                SecretRead::TimedOut => {
                    // GetSecrets hit its timeout margin; break so Session.Close runs cleanly.
                    break 'outer;
                }
            }
        }
    }

    if let Some(session) = &session_path {
        let close_deadline = deadline.checked_sub(CONN_CLOSE_RESERVE).unwrap_or(deadline);
        if let Some(close_rem) = remaining_until(close_deadline) {
            close_session(conn, &owner, session, close_rem);
        }
    }
    found
}

fn lookup_silent_dbus(candidates: &[&str], deadline: Instant) -> Option<[u8; 16]> {
    let work_deadline = deadline
        .checked_sub(SESSION_CLOSE_RESERVE)
        .unwrap_or(deadline);
    let conn = Connection::session_timeout(remaining_until(work_deadline)?).ok()?;
    let key = query_secret_service(&conn, candidates, work_deadline, deadline);
    // Explicitly close and drop the private session-bus connection so dbus-daemon reclaims
    // any Secret Service session owned by this connection even if Session.Close timed out.
    conn.close();
    key
}

/// Non-unlocking Linux Secret Service lookup for automatic Electron cookie migration.
/// Resolves `org.freedesktop.secrets` via `GetNameOwner` and pins `SearchItems` ->
/// `OpenSession("plain")` -> `GetSecrets` -> `Session.Close` to the unique bus name (`:1.xxx`)
/// without ever calling `Unlock`, activating a dormant daemon, or spawning `secret-tool`.
pub(super) fn lookup_silent(candidates: &[&str]) -> Option<[u8; 16]> {
    if candidates.is_empty() {
        return None;
    }
    let deadline = Instant::now() + SECRET_SERVICE_TIMEOUT;
    lookup_silent_dbus(candidates, deadline)
}
