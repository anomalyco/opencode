//! Store (values kept with the app, shared by every window), Contracts (delegated to
//! `opencode_plugin_runtime::contracts`) and Console (the Studio output and command bar).

use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;
use std::rc::{Rc, Weak};

use opencode_plugin_runtime::bindings::{
    Encoded, HostHandle,
    records::store_value as store_val_keys,
    services::{console as console_binding, contracts as contracts_binding, store as store_binding},
};
use opencode_plugin_spec as spec;
use rune_psychoscript::LogLevel;
use rustc_hash::FxHashMap;

use super::{
    Data, HostCtx, JsError, JsFn, JsResult, Key, Val, arg_data, arg_str, arg_val, call_fn_val,
    data_to_val, make_signal, method, spec_half, with_app,
};
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::plugin::Kind;
use crate::plugin_host::{console, vm::Vmx};

thread_local! {
    /// Each store value's version, by plugin then key: what memos and `Changed` follow. A session
    /// value's write also moves its store's (the bare name's), which `Version` and `Changed` read.
    static VERSIONS: RefCell<FxHashMap<String, FxHashMap<String, u64>>> = RefCell::default();
    /// Ephemeral process-memory store values (`Store.Memory`), keyed by `(plugin, name)`: survives
    /// plugin hot reload, never touches SQLite, and resets on app restart.
    static MEMORY: RefCell<FxHashMap<(String, String), Data>> = RefCell::default();
    /// Dedicated version counters for `Store.Memory`, isolated from persistent `VERSIONS`.
    static MEMORY_VERSIONS: RefCell<FxHashMap<String, FxHashMap<String, u64>>> = RefCell::default();
    /// Monotonic counter bumped on `store_changed` / `memory_changed` so watched-signal stamps
    /// and menubar checks notice store writes without bumping global `plugin_host::epoch()`.
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    /// Live per-store parsed JSON caches cleared and shrunk when the window rests.
    static PARSED_CACHES: RefCell<Vec<Weak<RefCell<ParsedCache>>>> = const { RefCell::new(Vec::new()) };
    static PARSED_REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

const MAX_PARSED_ENTRIES: usize = 64;

struct ParsedEntry {
    version: u64,
    data: Data,
    last_used: u64,
}

#[derive(Default)]
struct ParsedCache {
    map: FxHashMap<Rc<str>, ParsedEntry>,
    tick: u64,
}

impl ParsedCache {
    fn get(&mut self, key: &Rc<str>, version: u64) -> Option<&Data> {
        let entry = self.map.get_mut(key)?;
        if entry.version != version {
            return None;
        }
        self.tick = self.tick.wrapping_add(1);
        entry.last_used = self.tick;
        Some(&entry.data)
    }

    fn insert(&mut self, key: Rc<str>, version: u64, data: Data) {
        if self.map.len() >= MAX_PARSED_ENTRIES
            && !self.map.contains_key(&key)
            && let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| Rc::clone(k))
        {
            self.map.remove(&oldest);
        }
        self.tick = self.tick.wrapping_add(1);
        self.map.insert(key, ParsedEntry { version, data, last_used: self.tick });
        if self.map.capacity() > MAX_PARSED_ENTRIES * 2 {
            self.map.shrink_to(MAX_PARSED_ENTRIES);
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.map.shrink_to_fit();
    }
}

/// Clears and shrinks all live per-store parsed JSON caches on this UI thread.
pub(crate) fn rest_parsed_caches() {
    PARSED_CACHES.with_borrow_mut(|list| {
        list.retain(|weak| {
            let Some(rc) = weak.upgrade() else { return false };
            if let Ok(mut cache) = rc.try_borrow_mut() {
                cache.clear();
            }
            true
        });
        if list.is_empty() {
            list.shrink_to_fit();
        } else if list.capacity() > list.len().saturating_mul(2).max(16) {
            list.shrink_to(list.len());
        }
    });
}

fn register_parsed_cache(cache: &Rc<RefCell<ParsedCache>>) {
    PARSED_REST_REGISTERED.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(rest_parsed_caches);
        }
    });
    PARSED_CACHES.with_borrow_mut(|list| {
        list.retain(|w| w.strong_count() > 0);
        list.push(Rc::downgrade(cache));
    });
}

/// Monotonic version across all `Store` and `Store.Memory` writes.
pub fn generation() -> u64 {
    GENERATION.get()
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: &str, obj: Val) -> JsResult<()> {
    match name {
        "Store" => store(ctx, vmx, obj),
        "Contracts" => contracts(ctx, vmx, obj),
        _ => {
            struct ConsoleHost {
                own: Rc<str>,
            }
            impl ConsoleHost {
                fn push(&self, ctx: &mut HostCtx<'_>, level: LogLevel, args: Vec<Val>) -> JsResult<()> {
                    let parts: Vec<String> = args.into_iter().map(|v| ctx.format_val(v)).collect();
                    console::push(&self.own, level, &parts.join("\t"));
                    Ok(())
                }
            }
            impl console_binding::Service for ConsoleHost {
                fn log(&self, ctx: &mut HostCtx<'_>, arg0: Vec<Val>) -> JsResult<()> {
                    self.push(ctx, LogLevel::Info, arg0)
                }
                fn warn(&self, ctx: &mut HostCtx<'_>, arg0: Vec<Val>) -> JsResult<()> {
                    self.push(ctx, LogLevel::Warn, arg0)
                }
                fn error(&self, ctx: &mut HostCtx<'_>, arg0: Vec<Val>) -> JsResult<()> {
                    self.push(ctx, LogLevel::Error, arg0)
                }
                fn lines(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::ConsoleLine>>> {
                    cx::read(Dep::Console);
                    with_app("Console.Lines", |app| Ok(console::lines(app).into()))
                }
                fn clear(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
                    console::clear();
                    crate::plugin_host::bump();
                    Ok(())
                }
                fn eval(
                    &self,
                    ctx: &mut HostCtx<'_>,
                    plugin_id: String,
                    source: String,
                ) -> JsResult<Encoded<spec::ConsoleEvalResult>> {
                    let result = with_app("Console.Eval", |app| {
                        Ok(if !super::diag::debug_build() {
                            Err("The console's command bar runs in local and beta builds only".to_owned())
                        } else if *self.own == *plugin_id {
                            console::eval_here(ctx, &source)
                        } else {
                            console::eval(app, &plugin_id, &source)
                        })
                    })?;
                    let rec = match result {
                        Ok(value) => spec::ConsoleEvalResult { ok: true, value: Some(value), error: None },
                        Err(e) => spec::ConsoleEvalResult { ok: false, value: None, error: Some(e) },
                    };
                    Ok(rec.into())
                }
            }
            console_binding::register(
                ctx,
                obj,
                spec_half(vmx.half.kind),
                Rc::new(ConsoleHost { own: vmx.half.id.clone() }),
            )
        }
    }
}

/// The version of store `key` of `plugin`.
pub fn store_version(plugin: &str, key: &str) -> u64 {
    VERSIONS.with_borrow(|v| v.get(plugin).and_then(|keys| keys.get(key)).copied().unwrap_or(0))
}

/// Notes that store `key` of `plugin` changed (for a session's value, its store too).
pub fn store_changed(plugin: &str, key: &str) {
    VERSIONS.with_borrow_mut(|v| {
        let keys = match v.get_mut(plugin) {
            Some(keys) => keys,
            None => v.entry(plugin.to_owned()).or_default(),
        };
        let mut up = |k: &str| match keys.get_mut(k) {
            Some(n) => *n += 1,
            None => {
                keys.insert(k.to_owned(), 1);
            }
        };
        up(key);
        if let Some((name, _)) = key.split_once('@') {
            up(name);
        }
    });
    GENERATION.set(GENERATION.get().wrapping_add(1));
}

/// The version of ephemeral `Store.Memory` `name` for `plugin`.
pub fn memory_version(plugin: &str, name: &str) -> u64 {
    MEMORY_VERSIONS.with_borrow(|v| v.get(plugin).and_then(|keys| keys.get(name)).copied().unwrap_or(0))
}

fn memory_changed(plugin: &str, name: &str) {
    MEMORY_VERSIONS.with_borrow_mut(|v| {
        let keys = match v.get_mut(plugin) {
            Some(keys) => keys,
            None => v.entry(plugin.to_owned()).or_default(),
        };
        match keys.get_mut(name) {
            Some(n) => *n += 1,
            None => {
                keys.insert(name.to_owned(), 1);
            }
        }
    });
    GENERATION.set(GENERATION.get().wrapping_add(1));
}

/// Reads the current value of an ephemeral `Store.Memory` entry for `watch.rs` signal payloads.
pub(super) fn memory_value(plugin: &str, name: &str) -> Option<Data> {
    MEMORY.with_borrow(|m| m.get(&(plugin.to_owned(), name.to_owned())).cloned())
}

struct StoreHost(Rc<Vmx>);

impl store_binding::Service for StoreHost {
    fn value(
        &self,
        ctx: &mut HostCtx<'_>,
        name: String,
        default: Val,
    ) -> JsResult<HostHandle<spec::StoreValue>> {
        value(ctx, &self.0, name, default, false).map(HostHandle::new)
    }

    fn session_value(
        &self,
        ctx: &mut HostCtx<'_>,
        name: String,
        default: Val,
    ) -> JsResult<HostHandle<spec::SessionStoreValue>> {
        value(ctx, &self.0, name, default, true).map(HostHandle::new)
    }

    fn memory(
        &self,
        ctx: &mut HostCtx<'_>,
        name: String,
        initial: Val,
    ) -> JsResult<HostHandle<spec::StoreValue>> {
        memory_store(ctx, &self.0, name, initial).map(HostHandle::new)
    }
}

fn store(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    store_binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(StoreHost(vmx.clone())))
}

fn memory_store(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: String, initial: Val) -> JsResult<Val> {
    let plugin = vmx.half.id.clone();
    let default = Data::from_val(ctx, initial);
    let o = ctx.new_object(4);
    let name: Rc<str> = name.into();
    let (p, n, def) = (plugin.clone(), name.clone(), default.clone());
    method(ctx, o, "Get", move |ctx, _| {
        cx::read(Dep::MemoryStore(p.clone(), n.clone()));
        let val = MEMORY
            .with_borrow(|m| m.get(&(p.to_string(), n.to_string())).cloned())
            .unwrap_or_else(|| def.clone());
        Ok(data_to_val(ctx, &val))
    });
    let (p, n, def) = (plugin.clone(), name.clone(), default);
    method(ctx, o, "Set", move |ctx, args| {
        let data = arg_data(ctx, args, 0)?;
        let changed = MEMORY.with_borrow_mut(|m| {
            let entry_key = (p.to_string(), n.to_string());
            match m.entry(entry_key) {
                Entry::Occupied(mut e) => {
                    if e.get() == &data {
                        return false;
                    }
                    e.insert(data);
                    true
                }
                Entry::Vacant(v) => {
                    if def == data {
                        return false;
                    }
                    v.insert(data);
                    true
                }
            }
        });
        if changed {
            memory_changed(&p, &n);
        }
        Ok(Val::UNDEFINED)
    });
    let (p, n) = (plugin, name.clone());
    method(ctx, o, "Version", move |_, _| {
        cx::read(Dep::MemoryStore(p.clone(), n.clone()));
        Ok(Val::num(memory_version(&p, &n) as f64))
    });
    let sig = make_signal(ctx, vmx, &format!("MemoryStore.{name}.Changed"))?;
    ctx.obj_set(o, store_val_keys::KEY_CHANGED, sig);
    Ok(o)
}

fn value(
    ctx: &mut HostCtx<'_>,
    vmx: &Rc<Vmx>,
    name: String,
    default: Val,
    per_session: bool,
) -> JsResult<Val> {
    use crate::plugin_host::stores;
    let plugin = vmx.half.id.clone();
    let default = Data::from_val(ctx, default);
    let o = ctx.new_object(4);
    let name: Rc<str> = name.into();
    let ns: Rc<str> = opencode_storage::plugin_namespace(&plugin).into();
    let read = {
        let (plugin, ns, name, default) = (plugin.clone(), ns.clone(), name.clone(), default);
        // Bounded LRU of each key's value as last parsed, by its version: cleared on window rest.
        let parsed: Rc<RefCell<ParsedCache>> = Rc::default();
        register_parsed_cache(&parsed);
        move |ctx: &mut HostCtx<'_>, session: &str| -> JsResult<Val> {
            let key: Rc<str> = if per_session {
                with_app("Store", |app| {
                    let (scope, folder_known) = session_scope(app, session);
                    // A session the server hasn't listed yet (a subagent's page at launch) has no
                    // folder, and its values are kept under its folder: what read this reads
                    // again, under the session's own key, once the server lists it.
                    if !folder_known {
                        cx::read(Dep::Session(session.to_owned()));
                    }
                    Ok(stores::key(&name, &scope).into())
                })?
            } else {
                name.clone()
            };
            cx::read(Dep::Store(plugin.clone(), key.clone()));
            let version = store_version(&plugin, &key);
            if let Some(val) = parsed.borrow_mut().get(&key, version).map(|data| data_to_val(ctx, data)) {
                return Ok(val);
            }
            // A value saved before values were kept per server is under the bare session id.
            let text = if per_session {
                session_text(&plugin, &ns, &name, session, &key)
            } else {
                stores::text(&plugin, &ns, &key)
            };
            if per_session && text.is_some() {
                stores::touch(&plugin, &ns, &name, &key);
            }
            let data = text
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .map_or_else(|| default.clone(), |j| super::json_to_data(&j));
            parsed.borrow_mut().insert(key, version, data.clone());
            Ok(data_to_val(ctx, &data))
        }
    };
    let write = {
        let (plugin, ns, name) = (plugin.clone(), ns, name.clone());
        move |ctx: &HostCtx<'_>, session: &str, value: Val| -> JsResult<Val> {
            let json = Data::from_val(ctx, value).to_json().to_string();
            let key = if per_session {
                with_app("Store", |app| Ok(stores::key(&name, &scope_session(app, session))))?
            } else {
                name.to_string()
            };
            stores::set(&ns, &key, json);
            if per_session {
                stores::touch(&plugin, &ns, &name, &key);
            }
            store_changed(&plugin, &key);
            Ok(Val::UNDEFINED)
        }
    };
    if per_session {
        let r = read;
        method(ctx, o, "Get", move |ctx, args| {
            let session = arg_str(ctx, args, 0)?;
            r(ctx, &session)
        });
        let w = write;
        method(ctx, o, "Set", move |ctx, args| {
            let session = arg_str(ctx, args, 0)?;
            w(ctx, &session, arg_val(args, 1))
        });
    } else {
        method(ctx, o, "Get", move |ctx, _| read(ctx, ""));
        method(ctx, o, "Set", move |ctx, args| write(ctx, "", arg_val(args, 0)));
    }
    let (p, n) = (plugin, name.clone());
    method(ctx, o, "Version", move |_, _| {
        cx::read(Dep::Store(p.clone(), n.clone()));
        Ok(Val::num(store_version(&p, &n) as f64))
    });
    let sig = make_signal(ctx, vmx, &format!("Store.{name}.Changed"))?;
    ctx.obj_set(o, store_val_keys::KEY_CHANGED, sig);
    Ok(o)
}

/// Where session `session`'s values live (`SessionStateKey`): its server's scope (`local` for
/// the app's own), then its folder in base64 and its id; the session of a tab on another server
/// takes that tab's server. A global value (no session) stays as it is.
pub(crate) fn scope_session(app: &crate::App, session: &str) -> String {
    session_scope(app, session).0
}

/// [`scope_session`], and whether the session's folder is known: it isn't while the server
/// hasn't listed the session and no tab holds it, and the scope then names no folder.
fn session_scope(app: &crate::App, session: &str) -> (String, bool) {
    use opencode_kit::servers::key::{base64_url_encode, session_route_key, session_state_key};
    if session.is_empty() {
        return (String::new(), true);
    }
    let tab = app.tabs.iter().find(|t| t.id == session && !t.is_draft());
    let server =
        tab.map_or_else(|| crate::servers::runtime::active(app).clone(), |t| t.server.clone());
    let directory = app
        .session(session)
        .filter(|_| server == *crate::servers::runtime::active(app))
        .map(|s| s.directory.clone())
        .or_else(|| tab.map(|t| t.directory.clone()))
        .unwrap_or_default();
    (
        session_state_key(
            &server.scope(),
            &session_route_key(Some(&base64_url_encode(directory.as_bytes())), Some(session)),
        ),
        !directory.is_empty(),
    )
}

/// A session value under its scoped key or, for an older save, its bare session id.
pub(crate) fn session_text(
    plugin: &str,
    ns: &str,
    name: &str,
    session: &str,
    key: &str,
) -> Option<std::sync::Arc<str>> {
    use crate::plugin_host::stores;
    stores::text(plugin, ns, key).or_else(|| {
        let legacy = stores::key(name, session);
        (key != legacy).then(|| stores::text(plugin, ns, &legacy)).flatten()
    })
}

/// The generation of contract `id` (0 when nothing provides it).
pub fn contract_generation(id: &str) -> u64 {
    opencode_plugin_runtime::contracts::generation(id)
}

/// Forgets what plugin `owner`'s `kind` half provided from any VM but `keep`.
pub fn withdraw_owner(owner: &str, kind: Kind, keep: Option<u64>) {
    if opencode_plugin_runtime::contracts::withdraw_owner(owner, kind, keep) {
        crate::plugin_host::bump();
    }
}

/// Forgets what plugin `owner`'s `kind` half provided specifically from `vm`.
pub fn withdraw_vm(owner: &str, kind: Kind, vm: u64) {
    if opencode_plugin_runtime::contracts::withdraw_vm(owner, kind, vm) {
        crate::plugin_host::bump();
    }
}

/// Whether plugin `owner`'s `kind` half currently provides any contract from `vm`.
pub fn owns_contract_from_vm(owner: &str, kind: Kind, vm: u64) -> bool {
    opencode_plugin_runtime::contracts::owns_any_from_vm(owner, kind, vm)
}

fn invoke_contract_in_vm(vm_id: u64, f: &JsFn, args: &[Data]) -> Result<Data, String> {
    if let Some(res) = cx::with_app(|app| {
        app.plugins.list.iter().find_map(|p| {
            let script = p.script()?;
            (script.vm_id() == Some(vm_id))
                .then(|| script.eval_fn(f, args).map_err(|e| e.message))
        })
    })
    .flatten()
    {
        return res;
    }
    let found = crate::plugin_host::runtime::app_half::each(|a| {
        (a.script.vm_id() == Some(vm_id))
            .then(|| a.script.eval_fn(f, args).map_err(|e| e.message))
    });
    if let Some(res) = found.into_iter().next() {
        return res;
    }
    Err("contract provider VM is no longer running".to_owned())
}

fn contracts(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let v_vm = vmx.clone();
    let v_sig = vmx.clone();
    opencode_plugin_runtime::contracts::build(
        ctx,
        obj,
        vmx.half.id.clone(),
        vmx.half.kind,
        move || v_vm.vm.get(),
        move |ctx, name| make_signal(ctx, &v_sig, name),
        opencode_plugin_runtime::contracts::Hooks {
            on_read: |id| cx::read(Dep::Contract(id.to_owned())),
            on_change: crate::plugin_host::bump,
            trace_on: crate::files::trace::on,
            trace_call: |plugin, name, args, us| {
                crate::files::trace::plugin(plugin, "contract", name, args, us);
            },
            invoke_in_vm: invoke_contract_in_vm,
        },
    )?;
    // Reserve `"browser"` for the host-provided narrow contract (`UP-095-3P-CONTRACT`, official
    // `packages/plugin/src/gui/browser.ts`): third-party plugins cannot squat it and each consumer
    // gets isolated per-VM `ExperimentalBrowserTab` handles.
    let base_provide = ctx
        .obj_get(obj, contracts_binding::KEY_PROVIDE)
        .and_then(|v| JsFn::pin(ctx, v))
        .ok_or_else(|| JsError::runtime("Contracts.Provide missing"))?;
    let is_builtin_browser = vmx.half.is_builtin("browser");
    method(ctx, obj, contracts_binding::KEY_PROVIDE.as_str(), move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        if id == "browser" && !is_builtin_browser {
            return Err(JsError::runtime(
                "The built-in 'browser' contract is provided by the host and cannot be overridden.",
            ));
        }
        let target = base_provide.val(ctx);
        let id_val = arg_val(args, 0);
        let val = arg_val(args, 1);
        call_fn_val(ctx, target, args.this(), &[id_val, val])
    });

    let base_use = ctx
        .obj_get(obj, contracts_binding::KEY_USE)
        .and_then(|v| JsFn::pin(ctx, v))
        .ok_or_else(|| JsError::runtime("Contracts.Use missing"))?;
    let v_use = vmx.clone();
    method(ctx, obj, contracts_binding::KEY_USE.as_str(), move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        if id == "browser" {
            let v_s = v_use.clone();
            return super::browser_contract::use_handle(ctx, &v_use, move |ctx, name| {
                make_signal(ctx, &v_s, name)
            });
        }
        let target = base_use.val(ctx);
        let id_val = arg_val(args, 0);
        call_fn_val(ctx, target, args.this(), &[id_val])
    });

    let base_summary = ctx
        .obj_get(obj, contracts_binding::KEY_SUMMARY)
        .and_then(|v| JsFn::pin(ctx, v))
        .ok_or_else(|| JsError::runtime("Contracts.Summary missing"))?;
    method(ctx, obj, contracts_binding::KEY_SUMMARY.as_str(), move |ctx, args| {
        const KEY_BROWSER: Key = Key::new("browser");
        let target = base_summary.val(ctx);
        let out = call_fn_val(ctx, target, args.this(), &[])?;
        if super::browser_contract::available() && ctx.is_object(out) {
            let active = ctx.new_str(spec::LiveState::Active.as_str());
            ctx.obj_set(out, KEY_BROWSER, active);
        }
        Ok(out)
    });
    Ok(())
}
