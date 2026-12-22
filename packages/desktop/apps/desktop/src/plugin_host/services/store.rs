//! Store (values kept with the app, shared by every window), Contracts (delegated to
//! `opencode_plugin_runtime::contracts`) and Console (the Studio output and command bar).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::thread::LocalKey;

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
use crate::plugin_host::plugin::{Half, Kind};
use crate::plugin_host::{console, vm::Vmx};

/// Version counters by plugin then key.
type Versions = FxHashMap<String, FxHashMap<String, u64>>;

/// Ephemeral `Store.Memory` values by plugin then name.
type MemoryValues = FxHashMap<String, FxHashMap<String, Data>>;

thread_local! {
    /// Each store value's version, by plugin then key: what memos and `Changed` follow. A session
    /// value's write also moves its store's (the bare name's), which `Version` and `Changed` read.
    static VERSIONS: RefCell<Versions> = RefCell::default();
    /// Ephemeral process-memory store values (`Store.Memory`), keyed by plugin then name: survives
    /// plugin hot reload, never touches SQLite, and resets on app restart.
    static MEMORY: RefCell<MemoryValues> = RefCell::default();
    /// Dedicated version counters for `Store.Memory`, isolated from persistent `VERSIONS`.
    static MEMORY_VERSIONS: RefCell<Versions> = RefCell::default();
    /// Monotonic counter bumped on every `Store` / `Store.Memory` write so watched-signal stamps
    /// and menubar checks notice store writes without bumping global `plugin_host::epoch()`.
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    /// Live per-store parsed JSON caches cleared and shrunk when the window rests.
    static PARSED_CACHES: RefCell<Vec<Weak<RefCell<ParsedCache>>>> = const { RefCell::new(Vec::new()) };
    static PARSED_REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

const MAX_PARSED_ENTRIES: usize = 64;
const MAX_STORE_DEFAULTS: usize = 256;
const MAX_STORE_DEFAULT_KEY_LEN: usize = 256;
const MAX_STORE_DEFAULT_BYTES: usize = 64 * 1024;
const MAX_STORE_DEFAULT_NODES: usize = 1_024;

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
            && let Some(oldest) = self.map.iter().min_by_key(|(_, e)| e.last_used).map(|(k, _)| Rc::clone(k))
        {
            self.map.remove(&oldest);
        }
        self.tick = self.tick.wrapping_add(1);
        self.map.insert(key, ParsedEntry { version, data, last_used: self.tick });
        if self.map.capacity() > MAX_PARSED_ENTRIES * 2 {
            self.map.shrink_to(MAX_PARSED_ENTRIES);
        }
    }
}

/// Clears and shrinks all live per-store parsed JSON caches on this UI thread.
pub(crate) fn rest_parsed_caches() {
    PARSED_CACHES.with_borrow_mut(|list| {
        list.retain(|weak| {
            let Some(rc) = weak.upgrade() else { return false };
            if let Ok(mut cache) = rc.try_borrow_mut() {
                cache.map.clear();
                cache.map.shrink_to_fit();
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
    if !PARSED_REST_REGISTERED.replace(true) {
        rune::register_thread_rest_hook(rest_parsed_caches);
    }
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
        "Store" => store_binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(StoreHost(vmx.clone()))),
        "Contracts" => contracts(ctx, vmx, obj),
        _ => {
            struct ConsoleHost {
                own: Rc<str>,
                privileged: bool,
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
                    if !self.privileged {
                        return Ok(Vec::new().into());
                    }
                    cx::read(Dep::Console);
                    with_app("Console.Lines", |app| Ok(console::lines(app).into()))
                }
                fn clear(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
                    if !self.privileged {
                        return Ok(());
                    }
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
                    if !self.privileged {
                        return Ok(spec::ConsoleEvalResult {
                            ok: false,
                            value: None,
                            error: Some("Console.Eval requires a privileged or dev plugin tier".into()),
                        }
                        .into());
                    }
                    let result = with_app("Console.Eval", |app| {
                        Ok(if !super::diag::debug_build() {
                            Err("The console's command bar runs in local and beta builds only".to_owned())
                        } else if *self.own == *plugin_id {
                            console::eval_here(ctx, &source)
                        } else {
                            console::eval(app, &plugin_id, &source)
                        })
                    })?;
                    let (ok, value, error) = match result {
                        Ok(value) => (true, Some(value), None),
                        Err(e) => (false, None, Some(e)),
                    };
                    Ok(spec::ConsoleEvalResult { ok, value, error }.into())
                }
            }
            let privileged = vmx.half.kind == Kind::Window
                && opencode_plugin_runtime::capabilities::is_privileged_tier(vmx.half.tier);
            let host = Rc::new(ConsoleHost { own: vmx.half.id.clone(), privileged });
            console_binding::register(ctx, obj, spec_half(vmx.half.kind), host)
        }
    }
}

/// The version of `key` of `plugin` in `versions`.
fn version_in(versions: &'static LocalKey<RefCell<Versions>>, plugin: &str, key: &str) -> u64 {
    versions.with_borrow(|v| v.get(plugin).and_then(|keys| keys.get(key)).copied().unwrap_or(0))
}

/// Bumps each of `names` of `plugin` in `versions`, then the shared `GENERATION`.
fn bump_versions(versions: &'static LocalKey<RefCell<Versions>>, plugin: &str, names: &[&str]) {
    versions.with_borrow_mut(|v| {
        let keys = match v.get_mut(plugin) {
            Some(keys) => keys,
            None => v.entry(plugin.to_owned()).or_default(),
        };
        for &k in names {
            if let Some(n) = keys.get_mut(k) {
                *n += 1;
            } else {
                keys.insert(k.to_owned(), 1);
            }
        }
    });
    GENERATION.set(GENERATION.get().wrapping_add(1));
}

/// The version of store `key` of `plugin`.
pub fn store_version(plugin: &str, key: &str) -> u64 {
    version_in(&VERSIONS, plugin, key)
}

/// Notes that store `key` of `plugin` changed (for a session's value, its store too).
pub fn store_changed(plugin: &str, key: &str) {
    match key.split_once('@') {
        Some((name, _)) => bump_versions(&VERSIONS, plugin, &[key, name]),
        None => bump_versions(&VERSIONS, plugin, &[key]),
    }
}

/// Parses stored JSON text into [`Data`], falling back to `default` when absent or malformed.
fn parse_store_value(text: Option<Arc<str>>, default: impl FnOnce() -> Data) -> Data {
    text.and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .map_or_else(default, |j| super::json_to_data(&j))
}

fn default_within_cap(root: &Data) -> bool {
    if matches!(root, Data::Nil | Data::Bool(_) | Data::Integer(_) | Data::Number(_)) {
        return true;
    }
    let mut total = 0usize;
    let mut visited = 0usize;
    let mut stack = vec![root];
    while let Some(v) = stack.pop() {
        visited += 1;
        if visited > MAX_STORE_DEFAULT_NODES {
            return false;
        }
        let extra = match v {
            Data::String(s) => s.len(),
            Data::Bytes(b) => b.len(),
            Data::List(items) => {
                if visited.saturating_add(stack.len()).saturating_add(items.len()) > MAX_STORE_DEFAULT_NODES {
                    return false;
                }
                stack.extend(items.iter());
                items.len().saturating_mul(std::mem::size_of::<Data>())
            }
            Data::Map(map) => {
                if visited.saturating_add(stack.len()).saturating_add(map.len()) > MAX_STORE_DEFAULT_NODES {
                    return false;
                }
                let mut bytes = map.len().saturating_mul(std::mem::size_of::<(String, Data)>());
                for (k, val) in map.iter() {
                    bytes = bytes.saturating_add(k.len());
                    stack.push(val);
                }
                bytes
            }
            Data::Nil | Data::Bool(_) | Data::Integer(_) | Data::Number(_) => 0,
        };
        total = total.saturating_add(extra);
        if total > MAX_STORE_DEFAULT_BYTES {
            return false;
        }
    }
    true
}

fn record_store_default(half: &Half, vm: u64, name: &str, default: &Data) {
    let keep = name.len() <= MAX_STORE_DEFAULT_KEY_LEN && default_within_cap(default);
    let mut defaults = half.store_defaults.borrow_mut();
    if keep {
        let keys = defaults.entry(vm).or_default();
        if let Some(slot) = keys.get_mut(name) {
            *slot = default.clone();
        } else if keys.len() < MAX_STORE_DEFAULTS {
            keys.insert(name.to_owned(), default.clone());
        }
    } else if let Some(keys) = defaults.get_mut(&vm) {
        keys.remove(name);
        if keys.is_empty() {
            defaults.remove(&vm);
            if defaults.is_empty() {
                defaults.shrink_to_fit();
            }
        }
    }
}

/// Reads the current value of a persistent `Store.Value` entry for `watch.rs` signal payloads,
/// falling back to the active VM's bounded default (or `Data::Nil` when absent).
pub(super) fn store_value(half: &Half, vm: u64, plugin: &str, name: &str) -> Data {
    let ns = opencode_storage::plugin_namespace(plugin);
    parse_store_value(crate::plugin_host::stores::text(plugin, &ns, name), || {
        half.store_defaults.borrow().get(&vm).and_then(|keys| keys.get(name)).cloned().unwrap_or(Data::Nil)
    })
}

/// The version of ephemeral `Store.Memory` `name` for `plugin`.
pub fn memory_version(plugin: &str, name: &str) -> u64 {
    version_in(&MEMORY_VERSIONS, plugin, name)
}

/// Reads the current value of an ephemeral `Store.Memory` entry for `watch.rs` signal payloads.
pub(super) fn memory_value(plugin: &str, name: &str) -> Option<Data> {
    MEMORY.with_borrow(|m| m.get(plugin).and_then(|keys| keys.get(name)).cloned())
}

struct StoreHost(Rc<Vmx>);

impl store_binding::Service for StoreHost {
    fn value(&self, ctx: &mut HostCtx<'_>, name: String, default: Val) -> JsResult<HostHandle<spec::StoreValue>> {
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

    fn memory(&self, ctx: &mut HostCtx<'_>, name: String, init: Val) -> JsResult<HostHandle<spec::StoreValue>> {
        memory_store(ctx, &self.0, name, init).map(HostHandle::new)
    }
}

fn store_owner(vmx: &Rc<Vmx>) -> Rc<str> {
    match opencode_plugin_runtime::sources::secret_owner(&vmx.half.id, vmx.half.server.as_deref()) {
        std::borrow::Cow::Borrowed(_) => vmx.half.id.clone(),
        std::borrow::Cow::Owned(k) => Rc::from(k),
    }
}

fn memory_store(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: String, initial: Val) -> JsResult<Val> {
    let plugin = store_owner(vmx);
    let default = Data::from_val(ctx, initial);
    let o = ctx.new_object(4);
    let name: Rc<str> = name.into();
    let (p, n, def) = (plugin.clone(), name.clone(), default.clone());
    method(ctx, o, "Get", move |ctx, _| {
        cx::read(Dep::MemoryStore(p.clone(), n.clone()));
        let val = memory_value(&p, &n).unwrap_or_else(|| def.clone());
        Ok(data_to_val(ctx, &val))
    });
    let (p, n, def) = (plugin.clone(), name.clone(), default);
    method(ctx, o, "Set", move |ctx, args| {
        let data = arg_data(ctx, args, 0)?;
        let changed = MEMORY.with_borrow_mut(|m| {
            // An absent value reads as the default, so only a different one is a change.
            let (plugin, name): (&str, &str) = (&p, &n);
            if let Some(keys) = m.get_mut(plugin) {
                if let Some(slot) = keys.get_mut(name) {
                    if *slot == data {
                        return false;
                    }
                    *slot = data;
                    true
                } else if def == data {
                    false
                } else {
                    keys.insert(name.to_owned(), data);
                    true
                }
            } else if def == data {
                false
            } else {
                let mut keys = FxHashMap::default();
                keys.insert(name.to_owned(), data);
                m.insert(plugin.to_owned(), keys);
                true
            }
        });
        if changed {
            bump_versions(&MEMORY_VERSIONS, &p, &[&*n]);
        }
        Ok(Val::UNDEFINED)
    });
    finish_value(ctx, vmx, o, (plugin, name), Dep::MemoryStore, memory_version, "MemoryStore")
}

/// Adds `Version` (read through `dep`) and the `<signal>.<name>.Changed` signal to value `o`.
fn finish_value(
    ctx: &mut HostCtx<'_>,
    vmx: &Rc<Vmx>,
    o: Val,
    (plugin, name): (Rc<str>, Rc<str>),
    dep: fn(Rc<str>, Rc<str>) -> Dep,
    version: fn(&str, &str) -> u64,
    signal: &str,
) -> JsResult<Val> {
    let (p, n) = (plugin, name.clone());
    method(ctx, o, "Version", move |_, _| {
        cx::read(dep(p.clone(), n.clone()));
        Ok(Val::num(version(&p, &n) as f64))
    });
    let full = [signal, ".", &*name, ".Changed"].concat();
    let sig = make_signal(ctx, vmx, &full)?;
    if signal == "Store" {
        // What it follows now is its first value: a change from here on fires it.
        cx::with_app(|app| super::watch::baseline(app, &vmx.half, &full));
    }
    ctx.obj_set(o, store_val_keys::KEY_CHANGED, sig);
    Ok(o)
}

fn value(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: String, default: Val, per_session: bool) -> JsResult<Val> {
    use crate::plugin_host::stores;
    let plugin = store_owner(vmx);
    let default = Data::from_val(ctx, default);
    let o = ctx.new_object(4);
    let name: Rc<str> = name.into();
    let ns: Rc<str> = opencode_storage::plugin_namespace(&plugin).into();
    if !per_session {
        record_store_default(&vmx.half, vmx.vm.get(), &name, &default);
    }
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
            let data = parse_store_value(text, || default.clone());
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
        method(ctx, o, "Get", move |ctx, args| {
            let session = arg_str(ctx, args, 0)?;
            read(ctx, &session)
        });
        method(ctx, o, "Set", move |ctx, args| {
            let session = arg_str(ctx, args, 0)?;
            write(ctx, &session, arg_val(args, 1))
        });
    } else {
        method(ctx, o, "Get", move |ctx, _| read(ctx, ""));
        method(ctx, o, "Set", move |ctx, args| write(ctx, "", arg_val(args, 0)));
    }
    let signal = if per_session { "SessionStore" } else { "Store" };
    finish_value(ctx, vmx, o, (plugin, name), Dep::Store, store_version, signal)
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
pub(crate) fn session_text(plugin: &str, ns: &str, name: &str, session: &str, key: &str) -> Option<Arc<str>> {
    use crate::plugin_host::stores;
    stores::text(plugin, ns, key).or_else(|| {
        let legacy = stores::key(name, session);
        (key != legacy).then(|| stores::text(plugin, ns, &legacy)).flatten()
    })
}

/// The generation of contract `id` visible to `app` whose provider VM is still running (0 when none).
pub fn contract_generation(app: &crate::App, id: &str) -> u64 {
    opencode_plugin_runtime::contracts::live_generation(id, window_scope(app), |vm| {
        is_contract_vm_live_in(Some(app), vm)
    })
}

pub fn registry_generation(id: &str) -> u64 {
    opencode_plugin_runtime::contracts::registry_generation(id)
}

/// Forgets what plugin `owner`'s `kind` half provided from any VM but `keep`.
pub(crate) fn window_scope(app: &crate::App) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    app.window.id.hash(&mut h);
    if app.window.id.is_empty() {
        std::ptr::from_ref(&app.plugins.shared.images).addr().hash(&mut h);
    }
    h.finish().max(1)
}

pub fn withdraw_owner(owner: &str, kind: Kind, scope: u64, keep: Option<u64>) {
    if opencode_plugin_runtime::contracts::withdraw_owner(owner, kind, scope, keep) {
        crate::plugin_host::bump();
    }
}

/// Forgets what plugin `owner`'s `kind` half provided specifically from `vm`.
pub fn withdraw_vm(owner: &str, kind: Kind, vm: u64) {
    if opencode_plugin_runtime::contracts::withdraw_vm(owner, kind, vm) {
        crate::plugin_host::bump();
    }
}

/// Whether `matches_id(is_registry, id)` holds for any active contract or registry entry owned
/// by `(owner, kind, scope, vm)`.
pub fn any_contract_owned_in_scope(
    owner: &str,
    kind: Kind,
    scope: u64,
    vm: u64,
    matches_id: impl FnMut(bool, &str) -> bool,
) -> bool {
    opencode_plugin_runtime::contracts::any_owned_in_scope(owner, kind, scope, vm, matches_id)
}

fn is_contract_vm_live_in(app: Option<&crate::App>, vm_id: u64) -> bool {
    if let Some(app) = app
        && rune::Tracked::untracked(&app.plugins).list.iter().any(|p| {
            p.script()
                .and_then(crate::plugin_host::runtime::engine::as_script)
                .is_some_and(|s| s.vm_id() == Some(vm_id))
        })
    {
        return true;
    }
    crate::plugin_host::runtime::app_half::each(|a| {
        crate::plugin_host::runtime::engine::as_script(&*a.script)
            .is_some_and(|s| s.vm_id() == Some(vm_id))
            .then_some(())
    })
    .into_iter()
    .next()
    .is_some()
}

fn is_contract_vm_live(vm_id: u64) -> bool {
    cx::with_app(|app| is_contract_vm_live_in(Some(app), vm_id))
        .unwrap_or_else(|| is_contract_vm_live_in(None, vm_id))
}

fn invoke_contract_in_vm(vm_id: u64, f: &JsFn, args: &[Data]) -> Result<Data, String> {
    let in_window = cx::with_app(|app| {
        app.plugins.list.iter().find_map(|p| {
            let script = p.script().and_then(crate::plugin_host::runtime::engine::as_script)?;
            (script.vm_id() == Some(vm_id)).then(|| script.eval_fn(f, args).map_err(|e| e.message))
        })
    });
    in_window
        .flatten()
        .or_else(|| {
            let found = crate::plugin_host::runtime::app_half::each(|a| {
                let script = crate::plugin_host::runtime::engine::as_script(&*a.script)?;
                (script.vm_id() == Some(vm_id)).then(|| script.eval_fn(f, args).map_err(|e| e.message))
            });
            found.into_iter().next()
        })
        .unwrap_or_else(|| Err("contract provider VM is no longer running".to_owned()))
}

/// Pins built-in `Contracts` method `key` so its override can call through to it.
fn pin_base(ctx: &mut HostCtx<'_>, obj: Val, key: Key, missing: &'static str) -> JsResult<JsFn> {
    ctx.obj_get(obj, key).and_then(|v| JsFn::pin(ctx, v)).ok_or_else(|| JsError::runtime(missing))
}

fn contracts(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let v_vm = vmx.clone();
    let v_sig = vmx.clone();
    let scope = match vmx.half.kind {
        Kind::App => 0,
        Kind::Window => cx::with_app(window_scope).unwrap_or_else(|| std::rc::Rc::as_ptr(&vmx.half.token).addr() as u64 | 1),
    };
    opencode_plugin_runtime::contracts::build(
        ctx,
        obj,
        vmx.half.id.clone(),
        vmx.half.kind,
        scope,
        move || v_vm.vm.get(),
        move |ctx, name| make_signal(ctx, &v_sig, name),
        opencode_plugin_runtime::contracts::Hooks {
            on_read: |id| cx::read(Dep::Contract(id.to_owned())),
            on_registry_read: |id| cx::read(Dep::Registry(id.to_owned())),
            on_change: crate::plugin_host::bump,
            trace_on: crate::files::trace::on,
            trace_call: |plugin, name, args, us| {
                crate::files::trace::plugin(plugin, "contract", name, args, us);
            },
            invoke_in_vm: invoke_contract_in_vm,
            is_vm_live: is_contract_vm_live,
        },
    )?;
    // Reserve `"browser"` for the host-provided narrow contract (`UP-095-3P-CONTRACT`, official
    // `packages/plugin/src/gui/browser.ts`): third-party plugins cannot squat it and each consumer
    // gets isolated per-VM `ExperimentalBrowserTab` handles.
    let is_privileged_contract = |id: &str| {
        let ns = id.split('.').next().unwrap_or(id);
        ns == "opencode" || crate::plugin_host::runtime::sources::builtin_ids().any(|b| b == ns)
    };
    let base_provide = pin_base(ctx, obj, contracts_binding::KEY_PROVIDE, "Contracts.Provide missing")?;
    let v_prov = vmx.clone();
    method(ctx, obj, contracts_binding::KEY_PROVIDE.as_str(), move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        if id == "browser" && !v_prov.half.is_builtin("browser") {
            return Err(JsError::runtime(
                "The built-in 'browser' contract is provided by the host and cannot be overridden.",
            ));
        }
        if is_privileged_contract(&id) {
            v_prov.half.require_builtin_tier("Contracts.Provide")?;
        }
        let target = base_provide.val(ctx);
        call_fn_val(ctx, target, args.this(), &[arg_val(args, 0), arg_val(args, 1)])
    });

    let base_use = pin_base(ctx, obj, contracts_binding::KEY_USE, "Contracts.Use missing")?;
    let v_use = vmx.clone();
    method(ctx, obj, contracts_binding::KEY_USE.as_str(), move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        if id == "browser" {
            let v_s = v_use.clone();
            return super::browser_contract::use_handle(ctx, &v_use, move |ctx, name| {
                make_signal(ctx, &v_s, name)
            });
        }
        if is_privileged_contract(&id) {
            v_use.half.require_builtin_tier("Contracts.Use")?;
        }
        let target = base_use.val(ctx);
        call_fn_val(ctx, target, args.this(), &[arg_val(args, 0)])
    });

    let base_summary = pin_base(ctx, obj, contracts_binding::KEY_SUMMARY, "Contracts.Summary missing")?;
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
