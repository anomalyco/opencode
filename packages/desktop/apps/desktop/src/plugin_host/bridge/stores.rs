//! Each plugin's own values (the `Store` service): rows of `plugin.<id>` in the app's database,
//! as Desktop's main process keeps them (`plugin/storage.ts`). Side Question drafts belong
//! to a single window. Reads come from memory: the storage's cache once the plugin's namespace is loaded,
//! which happens before the plugin starts ([`load`]); the boot record for the plugins the first
//! frame starts, before anything else is read. Writes go behind with the rest of the app's state
//! (250 ms, and on hide, close and quit); an unchanged value writes nothing.
//!
//! Per-session values keep the [`MAX_SESSIONS`] sessions used last, per store (Desktop's
//! `MAX_SESSION_KEYS`): the order is a host row, `rune.recent:<name>`, written only when it
//! changes; a read of a session's value (once per change of it, as the value's memo reads) or a
//! write moves the session first. Values outside the list expire unless they contain local work.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use opencode_storage::{BootPacket, Lookup, plugin_namespace};
use rune::Tx;
use serde::Deserialize;

use crate::App;

/// The sessions a per-session store keeps.
pub const MAX_SESSIONS: usize = 50;
/// Warn when a synchronous [`load_now`] blocks the UI thread longer than one normal job slice.
const SLOW_LOAD_NOW_WARN: Duration = Duration::from_millis(2);

thread_local! {
    static STORES: RefCell<Stores> = RefCell::default();
}

#[derive(Default)]
struct Stores {
    /// The boot packet, while plugins started from it wait for their namespaces.
    boot: Option<Arc<BootPacket>>,
    /// Values read before anything could answer (stage B not in yet): read again once it is.
    provisional: Vec<(String, String)>,
    /// Each per-session store's sessions, most recent first, by namespace and store name.
    recent: HashMap<String, HashMap<String, Vec<String>>>,
    /// Sessions used before their plugin's namespace was in, in order.
    waiting: Vec<(String, String, String)>,
    /// Namespaces whose synchronous `load_now` timed out while the storage thread was busy;
    /// avoids blocking the UI thread for 2 s per key read in a single frame until the load lands.
    load_in_flight: std::collections::HashSet<String>,
}

/// The key of store `name`'s value for scoped session `session` (none: the global value).
pub fn key(name: &str, session: &str) -> String {
    if session.is_empty() { name.to_owned() } else { format!("{name}@{session}") }
}

/// The first window sets up: the plugins it starts before stage B read from the boot packet.
pub fn begin() {
    if let Some(boot) = crate::storage::boot_packet() {
        STORES.with_borrow_mut(|s| s.boot.get_or_insert(boot).clone());
    }
}

/// Value `key` of plugin `plugin` (namespace `ns`, [`plugin_namespace`]) as JSON text, from memory.
pub fn text(plugin: &str, ns: &str, key: &str) -> Option<Arc<str>> {
    if let Lookup::Ready(v) = crate::storage::plugin_value(ns, key) {
        return v;
    }
    // Started from the boot packet and its namespace still on its way.
    if let Some(Lookup::Ready(v)) = STORES.with_borrow(|s| s.boot.as_ref().map(|b| b.plugin_value(ns, key))) {
        return v;
    }
    // A value the record couldn't hold: stage B has it if it's in (never waited for).
    if crate::storage::need() {
        if !crate::storage::is_loaded(ns) {
            load_now(ns);
        }
        if let Lookup::Ready(v) = crate::storage::plugin_value(ns, key) {
            return v;
        }
    }
    STORES.with_borrow_mut(|s| s.provisional.push((plugin.to_owned(), key.to_owned())));
    None
}

/// Sets value `key` of namespace `ns` (JSON text); false when it already held it (nothing written).
pub fn set(ns: &str, key: &str, json: String) -> bool {
    let same = match crate::storage::plugin_value(ns, key) {
        Lookup::Ready(v) => v.is_some_and(|v| *v == *json),
        Lookup::Pending => STORES.with_borrow(|s| s.boot.as_ref().is_some_and(|b| matches!(b.plugin_value(ns, key), Lookup::Ready(Some(v)) if *v == *json))),
    };
    if same {
        return false;
    }
    crate::storage::set(ns, key, json);
    true
}

/// Session value `key` of store `name` was read (a render's first read of it, which the value's
/// memo keeps to once per change) or written: its session moves first in the store's order.
pub fn touch(plugin: &str, ns: &str, name: &str, key: &str) {
    // The usual case is two lookups: the session in use is first already.
    if STORES.with_borrow(|s| s.recent.get(ns).and_then(|r| r.get(name)).and_then(|l| l.first()).is_some_and(|k| k == key)) {
        return;
    }
    if !crate::storage::is_loaded(ns) {
        STORES.with_borrow_mut(|s| s.waiting.push((plugin.to_owned(), name.to_owned(), key.to_owned())));
        return;
    }
    move_first(plugin, ns, name, key);
}

/// Puts `key` first in store `name`'s sessions; the one past [`MAX_SESSIONS`] goes.
fn move_first(plugin: &str, ns: &str, name: &str, key: &str) {
    let index = format!("{}recent:{name}", opencode_storage::HOST_KEY_PREFIX);
    let (changed, evicted) = STORES.with_borrow_mut(|s| {
        let list = s.recent.entry(ns.to_owned()).or_default().entry(name.to_owned()).or_insert_with(|| stored_order(ns, name, &index));
        if list.len() <= MAX_SESSIONS && list.first().map(String::as_str) == Some(key) {
            return (None, Vec::new());
        }
        list.retain(|k| k != key);
        list.insert(0, key.to_owned());
        let evicted = if list.len() > MAX_SESSIONS { list.split_off(MAX_SESSIONS) } else { Vec::new() };
        (Some(serde_json::to_string(list).unwrap_or_default()), evicted)
    });
    if let Some(order) = changed {
        let ns_owned = ns.to_owned();
        crate::storage::with_storage(move |s| {
            s.state().set(&ns_owned, &index, order);
        });
    }
    for gone in evicted {
        if !crate::plugin_host::services::store::side::disposable(ns, &gone) {
            continue;
        }
        crate::storage::delete(ns, &gone);
        crate::plugin_host::services::store::store_changed(plugin, &gone);
    }
}

/// Release this thread's recent index for a closed window's store `name` in
/// namespace `ns`. Reopening the window reads the persisted order again.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn release(ns: &str, name: &str) {
    STORES.with_borrow_mut(|s| {
        if let Some(stores) = s.recent.get_mut(ns) {
            stores.remove(name);
            if stores.is_empty() { s.recent.remove(ns); }
        }
        s.waiting.retain(|(_, store, _)| store != name);
    });
}

/// Store `name`'s sessions as last saved, put right against the rows there are: a listed session
/// without a row drops out, a row the list doesn't name (an imported store) goes last.
fn stored_order(ns: &str, name: &str, index: &str) -> Vec<String> {
    // `k` starts with `{name}@` without building the prefix string.
    let mut keys: Vec<String> = crate::storage::keys(ns)
        .unwrap_or_default()
        .into_iter()
        .filter(|k| k.strip_prefix(name).is_some_and(|rest| rest.starts_with('@')))
        .collect();
    let mut list = crate::storage::json(ns, index).and_then(|v| Vec::<String>::deserialize(&v).ok()).unwrap_or_default();
    list.retain(|k| keys.contains(k));
    // Keep the unlisted rows in place and move them over, so no second `Vec` is built.
    keys.retain(|k| !list.contains(k));
    list.append(&mut keys);
    list
}

/// Loads plugins `ids`' namespaces on the storage thread (after stage B, never before), then runs
/// `then` on this window's thread. `boot_done`: the plugins started from the boot packet are among
/// them, so it's no longer needed.
#[track_caller]
pub fn load(app: &App, ids: Vec<String>, boot_done: bool, then: impl FnOnce(&mut App, &mut Tx) + Send + 'static) {
    let deliver = app.deliverer();
    let names: Vec<String> = ids.iter().map(|id| plugin_namespace(id)).collect();
    crate::storage::load_state(
        names,
        Box::new(move || {
            deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
                loaded(boot_done);
                then(app, tx);
            }))
        }),
    );
}

/// Namespaces came in: sessions used meanwhile move first, values read before anything could
/// answer are read again, and the boot packet goes once nothing reads from it.
fn loaded(boot_done: bool) {
    let waiting = STORES.with_borrow_mut(|s| std::mem::take(&mut s.waiting));
    let (ready, later): (Vec<_>, Vec<_>) = waiting.into_iter().partition(|(p, _, _)| crate::storage::is_loaded(&plugin_namespace(p)));
    for (plugin, name, key) in ready {
        move_first(&plugin, &plugin_namespace(&plugin), &name, &key);
    }
    let provisional = STORES.with_borrow_mut(|s| {
        s.waiting.extend(later);
        if boot_done {
            s.boot = None;
        }
        std::mem::take(&mut s.provisional)
    });
    for (plugin, key) in provisional {
        crate::plugin_host::services::store::store_changed(&plugin, &key);
    }
}

/// Reads namespace `ns` now, waiting for the storage thread (a value nothing in memory holds,
/// asked for by a running plugin): a rare path, bounded to one synchronous wait per namespace
/// while a load is already in flight so a stalled disk cannot compound into multi-minute UI stalls.
fn load_now(ns: &str) {
    if !STORES.with_borrow_mut(|s| s.load_in_flight.insert(ns.to_owned())) {
        return;
    }
    let started = rune::time::Instant::now();
    let (tx, rx) = std::sync::mpsc::channel();
    crate::storage::load_state(
        vec![ns.to_owned()],
        Box::new(move || {
            if tx.send(()).is_err() {
                crate::storage::wake_all();
            }
        }),
    );
    let result = rx.recv_timeout(Duration::from_secs(2));
    if result.is_ok() {
        STORES.with_borrow_mut(|s| s.load_in_flight.remove(ns));
    }
    let elapsed = started.elapsed();
    let suffix = match result {
        Ok(()) if elapsed <= SLOW_LOAD_NOW_WARN => None,
        Ok(()) => Some(""),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Some(" (timed out)"),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Some(" (disconnected)"),
    };
    if let Some(suffix) = suffix {
        log_slow_load_now(ns, elapsed, suffix);
    }
}

#[cold]
#[inline(never)]
fn log_slow_load_now(ns: &str, elapsed: Duration, suffix: &str) {
    crate::plugin_host::tasks::log(format!(
        "plugins: stores::load_now({ns}) blocked UI for {:.2} ms{suffix}",
        elapsed.as_secs_f64() * 1000.0
    ));
}

/// Whether plugin `id`'s first reads have its saved values: they're in memory, or the boot record
/// answers for them (before its namespace is read).
pub fn answers_for(id: &str) -> bool {
    crate::storage::is_loaded(&plugin_namespace(id)) || answers()
}

/// Whether the boot record answers for every plugin's values (or there's no record to wait for:
/// the storage is in memory).
pub fn answers() -> bool {
    STORES.with_borrow(|s| s.boot.as_ref().is_some_and(|b| b.plugins_covered())) || crate::storage::in_memory()
}
