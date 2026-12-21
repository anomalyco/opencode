//! Desktop JS server sources adapter over `opencode_plugin_runtime::server_sources`: persists
//! inventories via `crate::storage` and dispatches `connect`/`reconnect`/`remove` callbacks.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_plugin_runtime::js::{Data, JsError, JsFn, JsResult, Val};
use opencode_plugin_runtime::server_sources::{Registry, ServerRec};
use opencode_plugin_spec::{ServerEntry, ServerState};
use rune::Tx;
use opencode_plugin_runtime::machines::LiveVm;

use crate::App;

type CoverEntry = (String, i64, ServerRec);

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::default();
    static CACHED_VERSION: Cell<Option<u64>> = const { Cell::new(None) };
    /// Whether `Registry::ensure_known` has already loaded persisted inventories into `REGISTRY`.
    static KNOWN_LOADED: Cell<bool> = const { Cell::new(false) };
    /// Cached non-`Ready` `(plugin, order, rec)` entries from `all()`, invalidated on mutation.
    static COVER_ENTRIES: RefCell<Option<Vec<CoverEntry>>> = const { RefCell::new(None) };
}

fn with_registry_mut<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    CACHED_VERSION.set(None);
    COVER_ENTRIES.with_borrow_mut(|slot| *slot = None);
    let out = REGISTRY.with_borrow_mut(f);
    CACHED_VERSION.set(None);
    COVER_ENTRIES.with_borrow_mut(|slot| *slot = None);
    out
}

#[derive(Clone)]
struct SourceRunner(JsFn);

const SOURCE_RUN_JS: &str = r#"
return (function(f, id, done) {
  let settled = false;
  function finish(v) {
    if (!settled) {
      settled = true;
      done(v === true);
    }
  }
  try {
    const res = f(id);
    if (res && typeof res === "object" && typeof res.then === "function") {
      res.then(finish, function() { finish(false); });
    } else {
      finish(res);
    }
  } catch (_) {
    finish(false);
  }
});
"#;

fn load_stored() -> Option<serde_json::Value> {
    crate::storage::json("opencode.global.dat", "plugin.servers")
}

/// `AddServerSource`: source `source` of plugin `plugin`, in `order`, nothing listed yet.
pub fn add(plugin: &str, source: &str, order: i64) {
    with_registry_mut(|r| r.add(plugin, source, order));
    crate::plugin_host::bump();
}

/// `ServerSource.SetEntries`.
pub fn set_entries(plugin: &str, source: &str, entries: Vec<ServerEntry>, ready: bool) {
    let save = with_registry_mut(|r| r.set_entries(plugin, source, entries, ready, load_stored));
    if let Some(value) = save {
        crate::storage::set_json("opencode.global.dat", "plugin.servers", &value);
    }
    crate::plugin_host::bump();
}

/// Every listed server as `(plugin, source order, record)`: a plugin with a complete list lists
/// its sources' servers; one without lists what it has so far, else its last launch's, stopped.
pub fn all() -> Vec<(String, i64, ServerRec)> {
    // `Registry::all` only mutates on the first call when loading persisted inventories; once
    // loaded, keep `CACHED_VERSION` and `COVER_ENTRIES` intact.
    if KNOWN_LOADED.get() {
        return REGISTRY.with_borrow_mut(|r| r.all(load_stored));
    }
    let out = with_registry_mut(|r| r.all(load_stored));
    KNOWN_LOADED.set(true);
    out
}

/// Returns the first non-`Ready` server record whose `<plugin>:<id>` key equals `server_key` at
/// the lowest source `order` (matching a stable sort by `order`). Cached until the next registry
/// mutation so repeated `cover` checks skip cloning other records and preserve `CACHED_VERSION`.
pub(super) fn find_non_ready(server_key: &str) -> Option<ServerRec> {
    if let Some(found) = COVER_ENTRIES.with_borrow(|slot| slot.as_deref().map(|entries| select_non_ready(entries, server_key))) {
        return found;
    }
    let entries: Vec<CoverEntry> = all().into_iter().filter(|(_, _, rec)| rec.state != ServerState::Ready).collect();
    let found = select_non_ready(&entries, server_key);
    COVER_ENTRIES.with_borrow_mut(|slot| *slot = Some(entries));
    found
}

fn select_non_ready(entries: &[CoverEntry], server_key: &str) -> Option<ServerRec> {
    let mut best: Option<(i64, &ServerRec)> = None;
    for (plugin, order, rec) in entries {
        if server_key.strip_prefix(plugin.as_str()).and_then(|rest| rest.strip_prefix(':')) == Some(rec.id.as_str())
            && best.is_none_or(|(best_order, _)| *order < best_order)
        {
            best = Some((*order, rec));
        }
    }
    best.map(|(_, rec)| rec.clone())
}

/// Keys (`<plugin>:<id>`) of servers whose source may still list them: those of sources whose
/// list isn't complete keep what the host knows about them.
pub fn pending_sources() -> Vec<(String, String)> {
    REGISTRY.with_borrow(Registry::pending_sources)
}

/// A hash of every source's list and display order, for `Servers.Changed` and Home sync.
pub fn version() -> u64 {
    if let Some(version) = CACHED_VERSION.get() {
        return version;
    }
    let version = REGISTRY.with_borrow(Registry::version);
    CACHED_VERSION.set(Some(version));
    version
}

/// `ServerSource.Withdraw`: forgets source `source` of plugin `plugin` and what it listed.
pub fn withdraw(plugin: &str, source: &str) {
    with_registry_mut(|r| r.withdraw(plugin, source));
    crate::plugin_host::bump();
}

/// Forgets what plugin `plugin`'s sources listed; its last complete list stays, stopped.
pub fn forget(plugin: &str) {
    with_registry_mut(|r| r.forget(plugin));
    crate::plugin_host::bump();
}

/// Whether plugin `plugin`'s servers were listed at the last run, so their rows show before it starts.
pub fn remembers(plugin: &str) -> bool {
    with_registry_mut(|r| r.remembers(plugin, load_stored))
}

/// What a source function's task answers with: true when it returned/resolved to `true`.
pub type Settle = Box<dyn FnOnce(bool)>;

/// Runs source function `name` (`connect`, `reconnect`, `remove`) of the source that lists
/// server `key` with its entry's id, as a task: a window half's, else the app half's. `settle`
/// hears what it returned once it has (an error is false). False when the source has none.
pub fn call(app: &mut App, key: &str, name: &str, settle: Option<Settle>, tx: &mut Tx) -> bool {
    let Some((plugin, rec)) = all().into_iter().find(|(plugin, _, r)| format!("{plugin}:{}", r.id) == key).map(|(p, _, r)| (p, r)) else { return false };
    let is_running = app.plugins.find(&plugin).is_some_and(|i| app.plugins.list[i].running());
    if !is_running {
        let source_key = format!("{plugin}.{}", rec.source);
        let recorded = crate::plugin_host::dormant::recorded_fn(app, &plugin, "server_sources", &source_key, name);
        let deferred_action = name != "reconnect"
            && app.plugins.boot.later().iter().any(|f| f.manifest.id == plugin);
        if recorded || deferred_action {
            crate::plugin_host::ensure_plugin_running(app, &plugin);
        }
    }
    let window = app.plugins.running().find_map(|(i, pl)| {
        (pl.manifest.id == plugin && pl.script().is_some())
            .then(|| source_fn(&pl.half, &rec.source, name).map(|f| (i, f)))
            .flatten()
    });
    if let Some((i, f)) = window {
        crate::plugin_host::dormant::note_in_use(app, &plugin);
        if let (Some(eng), Some(script)) = (crate::plugin_host::runtime::engine::ready(app), app.plugins.list[i].script()) {
            super::cx::enter(app, || (eng.run_server_source)(script, &f, &rec.id, settle, tx));
        }
        super::requests::carry_out(app, tx);
        return true;
    }
    let mut settle = settle;
    let ran = crate::plugin_host::app_half::each(|a| {
        if *a.half.id != *plugin {
            return None;
        }
        let f = source_fn(&a.half, &rec.source, name)?;
        if let Some(eng) = crate::plugin_host::runtime::engine::ready(app) {
            super::cx::enter(app, || (eng.run_server_source)(&*a.script, &f, &rec.id, settle.take(), tx));
        }
        Some(())
    });
    super::requests::carry_out(app, tx);
    !ran.is_empty()
}

/// Ensures a `Settle` callback runs at most once and settles `false` if dropped unsettled.
struct SettleOnDrop(Option<Settle>);

impl SettleOnDrop {
    fn finish(guard: &RefCell<Self>, ok: bool) {
        let settle = guard.borrow_mut().0.take();
        if let Some(settle) = settle {
            settle(ok);
        }
    }
}

impl Drop for SettleOnDrop {
    fn drop(&mut self) {
        if let Some(settle) = self.0.take() {
            settle(false);
        }
    }
}

/// Spawns `f(id)`; with `settle`, catches throws and awaits Promises, telling it what came back.
pub(in crate::plugin_host) fn run_impl(script: &dyn LiveVm, f: &JsFn, id: &str, settle: Option<Settle>, tx: &mut Tx) {
    let Some(script) = crate::plugin_host::runtime::engine::as_script(script) else { return };
    let Some(settle) = settle else {
        script.spawn_fn(f, &[Data::String(id.to_owned())], Some(tx)).ok();
        return;
    };
    let guard = Rc::new(RefCell::new(SettleOnDrop(Some(settle))));
    let cb_guard = Rc::clone(&guard);
    let wrapped = script.with_ctx(|ctx| -> JsResult<(JsFn, JsFn)> {
        let wrapper = match ctx.get_user_data::<SourceRunner>() {
            Some(r) => r.0,
            None => {
                let w_val = opencode_plugin_runtime::chunk::eval(ctx, "=opencode.server_source", SOURCE_RUN_JS)?;
                let w = JsFn::pin(ctx, w_val).ok_or_else(|| JsError::runtime("server_source: runner not callable"))?;
                ctx.set_user_data(SourceRunner(w.clone()));
                w
            }
        };
        let done_val = ctx.new_once_local_fn("server_source.done", move |_, args| {
            SettleOnDrop::finish(&cb_guard, args.get(0).as_bool().unwrap_or(false));
            Ok(Val::UNDEFINED)
        });
        let done = JsFn::pin(ctx, done_val).ok_or_else(|| JsError::runtime("server_source: failed to pin done callback"))?;
        Ok((wrapper, done))
    });
    let spawned = match wrapped {
        Some(Ok((wrapper, done))) => script
            .spawn_fn_with(
                &wrapper,
                |ctx| [f.val(ctx), ctx.new_str(id), done.val(ctx)],
                Some(tx),
            )
            .is_ok(),
        _ => false,
    };
    if !spawned {
        SettleOnDrop::finish(&guard, false);
    }
}

fn source_fn(half: &crate::plugin_host::Half, source: &str, name: &str) -> Option<JsFn> {
    half.contribs.borrow().server_sources.iter().find(|c| c.spec.id == source).and_then(|c| c.f(name).cloned())
}
