//! Binds psychoscript setup, reads, effects, waits, `client`, `console`, and `view.memo` to the linked SDK.
//!
//! The host functions are made once per build ([`bindings`]) and must be `Send + Sync + 'static`, while the host's
//! per-call borrows (`Read`, `Host`, `Setup`, `View`) and the plugin that runs live only for the active call on the UI
//! thread, reached via thread-local slots (`CURRENT` and `PLUGIN`) entered for each call and restored on drop.
//!
//! A wait (`host.fetch`, `sleep`, a `client` call) is a direct call that starts it and returns its id; its outcome
//! reaches the program through the activation's inbox ([`Activation::settle`]), which settles the prelude's promise.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::{self, Rc};
use std::sync::{Arc, OnceLock, Weak, mpsc};
use std::time::Duration;

use opencode_plugin_abi::interact::{self, Handled};
use opencode_plugin_abi::{self as abi, v2};
use psychoscript::{HostError, HostFunction, HostResult, HostString, HostValue, Val};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::value;
use super::vm::{self, Activation, CallOutcome, Compiled, HostBindings};
use crate::client;
use crate::current::{ChangedSlot, Current, Enter, EnterChanged, Slot};

/// Maximum per-location entries kept for cached `models` / `providers` snapshots.
const MAX_LOC_CACHE: usize = 8;

/// The host-provided `opencode:plugin` module source.
pub(crate) const PRELUDE: &str = include_str!("prelude.js");

/// The most of one `console.*` line the log keeps, in bytes of the plugin's text.
pub(crate) const PRINT: usize = 4 << 10;

/// The most tasks a script plugin may have parked at once across fetches, foreground runs, dialogs, timers, `all`, and
/// `client` calls.
const PARKED: usize = 256;

/// The most JSON values freed synchronously on the UI thread; larger replies drop off-thread.
const DROP_HERE: usize = 64;

thread_local! {
    static CURRENT: Slot = const { Slot::new() };
    static CURRENT_CHANGED: ChangedSlot = const { ChangedSlot::new() };
    static PLUGIN: RefCell<Option<Rc<Plugin>>> = const { RefCell::new(None) };
}

/// Makes a plugin the one whose activation runs until dropped, restoring the one it interrupted.
struct Entered(Option<Rc<Plugin>>);

impl Entered {
    fn new(plugin: &Rc<Plugin>) -> Self {
        Self(PLUGIN.with_borrow_mut(|slot| slot.replace(plugin.clone())))
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        PLUGIN.with_borrow_mut(|slot| *slot = self.0.take());
    }
}

#[derive(serde::Deserialize)]
struct Placement {
    path: String,
    #[serde(default = "append")]
    kind: abi::SlotKind,
}

fn append() -> abi::SlotKind {
    abi::SlotKind::Append
}

#[derive(serde::Deserialize)]
struct SurfaceSpec {
    name: String,
    place: abi::SurfacePlace,
    #[serde(default)]
    layers: Vec<interact::Layer>,
    #[serde(default)]
    mounts: bool,
    #[serde(default)]
    palette: bool,
}

#[derive(Default)]
struct TaskState {
    parked: usize,
    can_wait: bool,
    waits: HashMap<abi::RequestId, PendingWait>,
}

enum ReplyKind {
    Value,
    Void,
    Client(client::Reply),
}

struct PendingWait {
    reply: ReplyKind,
    owner: u64,
    /// The registration whose task started the wait.
    running: String,
}

struct CatalogEntry<T> {
    location: Option<abi::LocationRef>,
    value: Weak<[T]>,
    stamp: u64,
}

#[derive(Default)]
struct ListEntry<R> {
    revision: Option<R>,
    stamp: u64,
}

#[derive(Default)]
struct ReadCache {
    next_stamp: u64,
    models: Vec<CatalogEntry<abi::types::ModelInfo>>,
    providers: Vec<CatalogEntry<abi::types::ProviderInfo>>,
    sessions: ListEntry<u64>,
    tabs: ListEntry<(u64, u64, u64, bool)>,
}

enum SnapshotReply {
    Missing,
    Unchanged,
    Fresh(u64, HostValue),
}

fn bump_stamp(next: &mut u64) -> u64 {
    *next = next.wrapping_add(1).max(1);
    *next
}

fn check_catalog<T: Serialize>(
    next: &mut u64,
    entries: &mut Vec<CatalogEntry<T>>,
    location: Option<abi::LocationRef>,
    current: Option<Arc<[T]>>,
    seen: u64,
) -> Result<SnapshotReply, HostValue> {
    let pos = entries.iter().position(|entry| entry.location == location);
    let Some(arc) = current else {
        if let Some(index) = pos {
            entries.remove(index);
        }
        return Ok(SnapshotReply::Missing);
    };
    if let Some(index) = pos
        && entries[index].value.upgrade().is_some_and(|prev| Arc::ptr_eq(&prev, &arc))
    {
        let stamp = entries[index].stamp;
        if seen != 0 && stamp == seen {
            return Ok(SnapshotReply::Unchanged);
        }
        return Ok(SnapshotReply::Fresh(stamp, out(arc.as_ref())?));
    }
    let stamp = bump_stamp(next);
    let entry = CatalogEntry { location, value: Arc::downgrade(&arc), stamp };
    match pos {
        Some(index) => entries[index] = entry,
        None => {
            if entries.len() >= MAX_LOC_CACHE {
                entries.remove(0);
            }
            entries.push(entry);
        }
    }
    Ok(SnapshotReply::Fresh(stamp, out(arc.as_ref())?))
}

fn check_list<T: Serialize, R: Copy + PartialEq>(
    next: &mut u64,
    entry: &mut ListEntry<R>,
    revision: Option<R>,
    seen: u64,
    fetch: impl FnOnce() -> T,
) -> Result<SnapshotReply, HostValue> {
    let Some(revision) = revision else {
        *entry = ListEntry { revision: None, stamp: 0 };
        return Ok(SnapshotReply::Fresh(0, out(&fetch())?));
    };
    if entry.revision == Some(revision) && seen != 0 && entry.stamp == seen {
        return Ok(SnapshotReply::Unchanged);
    }
    let stamp = bump_stamp(next);
    *entry = ListEntry { revision: Some(revision), stamp };
    Ok(SnapshotReply::Fresh(stamp, out(&fetch())?))
}

/// A live script plugin activation held by its registered host callbacks.
pub(crate) struct Plugin {
    pub(crate) vm: RefCell<Option<Activation>>,
    tasks: RefCell<TaskState>,
    /// `[setup id, options]`, which the prelude's `tasked` reads.
    setup: HostValue,
    host: Option<rc::Weak<dyn crate::Host>>,
    snapshots: RefCell<ReadCache>,
}

impl Plugin {
    fn run<R>(self: &Rc<Self>, current: Current, f: impl FnOnce(&mut Activation) -> Result<R, String>) -> R {
        let called = CURRENT.with(|slot| {
            let _enter = Enter::new(slot, current);
            let _entered = Entered::new(self);
            let result = match self.vm.try_borrow_mut() {
                Ok(mut guard) => match guard.as_mut() {
                    Some(vm) => f(vm),
                    None => Err("the plugin has ended".to_owned()),
                },
                Err(_) => Err("re-entrant call into a running script plugin".to_owned()),
            };
            if let Ok(host) = current.host() {
                host.set_owner(None);
            }
            result
        });
        called.unwrap_or_else(|error| self.fail(error))
    }

    fn fail(&self, error: String) -> ! {
        self.vm.borrow_mut().take();
        if let Ok(mut snapshots) = self.snapshots.try_borrow_mut() {
            *snapshots = ReadCache::default();
        }
        std::panic::resume_unwind(Box::new(error))
    }
}

/// Starts a script plugin activation for `compiled`, runs its `setup` against `setup`, and returns the `Plugin` held
/// by the registered callbacks.
pub(crate) fn setup(
    compiled: &Compiled,
    setup: &mut abi::Setup<'_>,
    limit: Duration,
    memory: usize,
    options: Option<&str>,
) -> Result<Rc<Plugin>, String> {
    setup_with_host(compiled, setup, limit, memory, options, None)
}

/// As [`setup`], keeping a weak reference to `host` so heavy list reads can reuse snapshots by O(1) revision.
pub(crate) fn setup_with_host(
    compiled: &Compiled,
    setup: &mut abi::Setup<'_>,
    limit: Duration,
    memory: usize,
    options: Option<&str>,
    host: Option<rc::Weak<dyn crate::Host>>,
) -> Result<Rc<Plugin>, String> {
    let options = match options {
        Some(text) => {
            let parsed: serde_json::Value =
                serde_json::from_str(text).map_err(|error| format!("the plugin's options: {error}"))?;
            value::to_host(&parsed).map_err(|error| format!("the plugin's options: {error}"))?
        }
        None => HostValue::Undefined,
    };
    let setup_id = HostValue::from(setup.id());
    let plugin = Rc::new(Plugin {
        vm: RefCell::new(None),
        tasks: RefCell::default(),
        setup: HostValue::Array(vec![Some(setup_id), Some(options)]),
        host,
        snapshots: RefCell::default(),
    });
    let activation = CURRENT.with(|slot| {
        let _enter = Enter::new(slot, Current::setting_up(setup));
        let _entered = Entered::new(&plugin);
        Activation::start(compiled, limit, memory)
    })?;
    *plugin.vm.borrow_mut() = Some(activation);
    plugin.tasks.borrow_mut().can_wait = true;
    register_wait_callbacks(setup, &plugin);
    Ok(plugin)
}

/// Compiles plugin `id`'s `sources` from `entry` against the prelude and the host functions.
pub(crate) fn compile(sources: &crate::source::Sources, id: &str, entry: &str) -> Result<Compiled, String> {
    Compiled::new(sources, id, entry, PRELUDE, bindings(id))
}

/// The host functions `opencode:host` exports for the prelude, and the `console` global, for plugin `plugin_id`.
pub(super) fn bindings(plugin_id: &str) -> HostBindings {
    let read = |&(name, f): &(&'static str, ReadFn)| {
        let read = vm::direct(move |args| f(CURRENT.with(Slot::get).read().map_err(located)?, args));
        (HostString::from(name), HostValue::from(read))
    };
    let effect = |&(name, f): &(&'static str, EffectFn)| {
        let effect = vm::direct(move |args| f(CURRENT.with(Slot::get).host().map_err(located)?, args));
        (HostString::from(name), HostValue::from(effect))
    };
    let reads: Vec<_> = READS.iter().map(read).collect();
    let host = READS.iter().map(read).chain(EFFECTS.iter().map(effect)).collect();
    let id = plugin_id.to_owned();
    let functions = [
        ("rawSetup", vm::direct(|_| Ok(active()?.setup.clone()))),
        (
            "rawFetch",
            vm::direct(|args| {
                start_wait("host.fetch", |host| {
                    Ok(host.try_fetch(decode(arg(args, 0))?).map(|id| (id, ReplyKind::Value)))
                })
            }),
        ),
        (
            "rawForeground",
            vm::direct(|args| {
                start_wait("host.foreground", |host| {
                    Ok(host.try_foreground(decode(arg(args, 0))?).map(|id| (id, ReplyKind::Value)))
                })
            }),
        ),
        (
            "rawSleep",
            vm::direct(|args| {
                start_wait("sleep", |host| {
                    let delay = match decode::<f64>(arg(args, 0))? {
                        ms if ms.is_nan() || ms <= 0.0 => Duration::ZERO,
                        ms => Duration::try_from_secs_f64(ms / 1000.0).unwrap_or(Duration::MAX),
                    };
                    Ok(host.try_timer(delay).map(|id| (id, ReplyKind::Void)))
                })
            }),
        ),
        (
            "rawClient",
            vm::direct(|args| {
                let name: String = decode(arg(args, 0))?;
                start_wait(&format!("client.{name}"), |host| {
                    let input = match arg(args, 1) {
                        HostValue::Undefined | HostValue::Null => serde_json::Value::Object(serde_json::Map::new()),
                        other => decode::<serde_json::Value>(other)?,
                    };
                    Ok(client::request(&name, &input)
                        .and_then(|(fetch, reply)| host.try_fetch(fetch).map(|id| (id, ReplyKind::Client(reply)))))
                })
            }),
        ),
        (
            "clientKeys",
            vm::direct(|args| {
                let path: String = decode(arg(args, 0))?;
                let prefix = if path.is_empty() { path } else { format!("{path}.") };
                let keys: BTreeSet<&str> =
                    client::names().filter_map(|op| op.strip_prefix(&prefix)?.split('.').next()).collect();
                out(&keys)
            }),
        ),
        (
            "memoSame",
            vm::direct(|args| {
                let key: String = decode(arg(args, 0))?;
                let val: serde_json::Value = decode(arg(args, 1))?;
                let view = CURRENT.with(Slot::get).view().ok_or_else(|| located("view.memo runs only in a view"))?;
                Ok(HostValue::Bool(view.memo_same(&key, &val)))
            }),
        ),
        (
            "rawOwner",
            vm::direct(|_| Ok(HostValue::Number(CURRENT.with(Slot::get).host().map_err(located)?.owner() as f64))),
        ),
        (
            "rawSetOwner",
            vm::direct(|args| {
                let owner: Option<u64> = decode_optional(arg(args, 0))?;
                CURRENT.with(Slot::get).host().map_err(located)?.set_owner(owner);
                Ok(HostValue::Undefined)
            }),
        ),
        (
            "setCanWait",
            vm::direct(|args| {
                let plugin = active()?;
                let mut tasks = plugin.tasks.borrow_mut();
                let prev = tasks.can_wait;
                tasks.can_wait = matches!(arg(args, 0), HostValue::Bool(true));
                Ok(HostValue::Bool(prev))
            }),
        ),
        (
            "parkTry",
            vm::direct(|args| {
                let name: String = decode(arg(args, 0))?;
                let park = !matches!(arg(args, 1), HostValue::Bool(false));
                let plugin = active()?;
                let mut tasks = plugin.tasks.borrow_mut();
                check_can_wait(&tasks, &name, park)?;
                tasks.parked += usize::from(park);
                Ok(HostValue::Undefined)
            }),
        ),
        (
            "parkDone",
            vm::direct(|_| {
                let plugin = active()?;
                let mut tasks = plugin.tasks.borrow_mut();
                tasks.parked = tasks.parked.saturating_sub(1);
                Ok(HostValue::Undefined)
            }),
        ),
        (
            "taskEnded",
            vm::direct(move |args| {
                let name = arg(args, 0).as_str().unwrap_or("Error");
                let message = arg(args, 1).as_str().unwrap_or("");
                log::warn!("plugin {id}: task ended with {name}: {message}");
                Ok(HostValue::Undefined)
            }),
        ),
        (
            "rawChanged",
            vm::direct(|args| {
                CURRENT_CHANGED.with(|slot| {
                    let Some(changed) = slot.get() else { return Ok(HostValue::Undefined) };
                    match arg(args, 0).as_f64().map(|n| n as u32) {
                        Some(0) => out(&changed.sessions),
                        Some(1) => out(&changed.lists),
                        Some(2) => out(&changed.messages),
                        Some(3) => out(&changed.locations),
                        _ => Ok(HostValue::Undefined),
                    }
                })
            }),
        ),
        (
            "rawSnapshot",
            vm::direct_mapped(
                |args| {
                    let read = CURRENT.with(Slot::get).read().map_err(located)?;
                    let plugin = active()?;
                    let kind = arg(args, 0).as_f64().unwrap_or(-1.0) as i32;
                    let seen = arg(args, 1).as_f64().map_or(0, |n| n.max(0.0) as u64);
                    let location =
                        if kind == 0 || kind == 1 { decode_optional::<abi::LocationRef>(arg(args, 2))? } else { None };
                    let revisions =
                        || plugin.host.as_ref().and_then(rc::Weak::upgrade).and_then(|host| host.read_revisions());
                    let cache = &mut *plugin.snapshots.borrow_mut();
                    match kind {
                        0 => {
                            let current = read.models(location.as_ref());
                            check_catalog(&mut cache.next_stamp, &mut cache.models, location, current, seen)
                        }
                        1 => {
                            let current = read.providers(location.as_ref());
                            check_catalog(&mut cache.next_stamp, &mut cache.providers, location, current, seen)
                        }
                        2 => check_list(
                            &mut cache.next_stamp,
                            &mut cache.sessions,
                            revisions().map(|r| r.sessions),
                            seen,
                            || read.sessions(),
                        ),
                        3 => check_list(
                            &mut cache.next_stamp,
                            &mut cache.tabs,
                            revisions().map(|r| r.tabs),
                            seen,
                            || read.tabs(),
                        ),
                        _ => Err(located("unknown snapshot read")),
                    }
                },
                |ctx, reply| match reply {
                    SnapshotReply::Missing => Ok(Val::undefined()),
                    SnapshotReply::Unchanged => Ok(Val::bool(true)),
                    SnapshotReply::Fresh(stamp, val) => {
                        let frozen = value::to_val_frozen(ctx, val)?;
                        Ok(ctx.array(&[Val::num(*stamp as f64), frozen]))
                    }
                },
            ),
        ),
    ];
    let registrations = REGISTRATIONS.iter().map(|&(export, name, f)| {
        let register = vm::direct(move |args| {
            let refused = || located(format!("setup.{name} registers only while setup runs"));
            let plugin = PLUGIN.with_borrow(Clone::clone).ok_or_else(refused)?;
            f(args, &plugin, CURRENT.with(Slot::get).setup().ok_or_else(refused)?)?;
            Ok(HostValue::Undefined)
        });
        (export, register)
    });
    let internal = functions
        .into_iter()
        .chain(registrations)
        .map(|(name, f)| (name.to_owned(), HostValue::from(f)))
        .chain([("rawRead".to_owned(), HostValue::Object(reads)), ("rawHost".to_owned(), HostValue::Object(host))])
        .collect();
    HostBindings { globals: vec![("console".to_owned(), console_object(plugin_id))], internal }
}

// --- Conversion and error helpers ---

fn located(message: impl Into<HostString>) -> HostValue {
    HostError::located("Error", message)
}

/// The plugin whose activation runs.
fn active() -> Result<Rc<Plugin>, HostValue> {
    PLUGIN.with_borrow(Clone::clone).ok_or_else(|| located("no script plugin runs"))
}

fn out<T: Serialize + ?Sized>(value: &T) -> HostResult {
    value::to_host(value).map_err(|error| located(error.to_string()))
}

fn arg(args: &[HostValue], index: usize) -> &HostValue {
    static UNDEF: HostValue = HostValue::Undefined;
    args.get(index).unwrap_or(&UNDEF)
}

/// Decodes a host call's argument; a value past the decoder's bounds refuses the plugin ([`vm::refuse`]).
fn decode<T: DeserializeOwned>(value: &HostValue) -> Result<T, HostValue> {
    value::from_host(value).map_err(|error| match error {
        value::Error::Limit(reason) => vm::refuse(reason),
        value::Error::Message(reason) => located(reason),
    })
}

fn decode_optional<T: DeserializeOwned>(value: &HostValue) -> Result<Option<T>, HostValue> {
    match value {
        HostValue::Undefined | HostValue::Null => Ok(None),
        other => decode(other).map(Some),
    }
}

fn decode_str(args: &[HostValue], index: usize) -> Result<String, HostValue> {
    decode::<String>(arg(args, index))
}

fn decode_opt_str(args: &[HostValue], index: usize) -> Result<Option<String>, HostValue> {
    decode_optional::<String>(arg(args, index))
}

fn handler_id(args: &[HostValue], index: usize) -> u32 {
    arg(args, index).as_f64().unwrap_or(0.0) as u32
}

fn decode_callback_opt<T: DeserializeOwned>(value: &HostValue) -> Result<Option<T>, String> {
    match value {
        HostValue::Undefined | HostValue::Null => Ok(None),
        other => value::from_host(other).map(Some).map_err(|error| error.to_string()),
    }
}

/// Drops large JSON replies on a background thread so freeing thousands of small allocations stays off the UI thread.
fn drop_later(value: serde_json::Value) {
    static DROPS: OnceLock<Option<mpsc::Sender<serde_json::Value>>> = OnceLock::new();
    let mut left = DROP_HERE;
    if !larger(&value, &mut left) {
        return;
    }
    let drops = DROPS.get_or_init(|| {
        let (send, receive) = mpsc::channel::<serde_json::Value>();
        std::thread::Builder::new()
            .name("plugin-drop".to_owned())
            .spawn(move || receive.into_iter().for_each(drop))
            .ok()
            .map(|_| send)
    });
    if let Some(drops) = drops {
        drop(drops.send(value));
    }
}

fn larger(value: &serde_json::Value, left: &mut usize) -> bool {
    let Some(rest) = left.checked_sub(1) else { return true };
    *left = rest;
    match value {
        serde_json::Value::Array(items) => items.iter().any(|item| larger(item, left)),
        serde_json::Value::Object(fields) => fields.values().any(|field| larger(field, left)),
        _ => false,
    }
}

// --- Waits ---

fn check_can_wait(tasks: &TaskState, name: &str, check_limit: bool) -> Result<(), HostValue> {
    if !tasks.can_wait {
        return Err(located(format!(
            "{name} waits, and only a task can: a command's, an event's, a mount's, a layer's or a surface's handler, or spawn"
        )));
    }
    if check_limit && tasks.parked >= PARKED {
        return Err(located(format!("{name}: more than {PARKED} tasks of the plugin wait")));
    }
    Ok(())
}

/// Starts a wait: its id, which the prelude's promise waits on, or the host's reason it could not start, which
/// rejects it.
fn start_wait(
    name: &str,
    start: impl FnOnce(&dyn abi::Host) -> Result<Result<(abi::RequestId, ReplyKind), String>, HostValue>,
) -> HostResult {
    let plugin = active()?;
    check_can_wait(&plugin.tasks.borrow(), name, true)?;
    let host = CURRENT.with(Slot::get).host().map_err(located)?;
    let (id, reply) = match start(host)? {
        Ok(started) => started,
        Err(why) => return Ok(HostValue::from(why)),
    };
    let mut tasks = plugin.tasks.borrow_mut();
    tasks.parked += 1;
    tasks.waits.insert(id, PendingWait { reply, owner: host.owner(), running: vm::running() });
    Ok(HostValue::Number(id.0 as f64))
}

fn register_wait_callbacks(setup: &mut abi::Setup<'_>, plugin: &Rc<Plugin>) {
    let replied = plugin.clone();
    setup.on_reply(move |host, id, result| {
        let Some(pending) = take_wait(&replied, id) else {
            if let Ok(value) = result {
                drop_later(value);
            }
            return;
        };
        let outcome = match &result {
            Ok(body) => match pending.reply {
                ReplyKind::Void | ReplyKind::Client(client::Reply::Empty) => Ok(HostValue::Undefined),
                ReplyKind::Client(client::Reply::Data) => match body.as_object() {
                    Some(obj) => obj.get("data").map_or(Ok(HostValue::Undefined), |data| {
                        value::to_host(data).map_err(|error| error.to_string())
                    }),
                    None => Err("the reply is not an object with data".to_owned()),
                },
                ReplyKind::Value | ReplyKind::Client(_) => value::to_host(body).map_err(|error| error.to_string()),
            },
            Err(err) => Err(err.clone()),
        };
        if let Ok(value) = result {
            drop_later(value);
        }
        finish_wait(&replied, host, id, pending, outcome.map_err(|message| ("HostError", message)));
    });

    let cancelled = plugin.clone();
    setup.on_cancelled(move |host, id| {
        let Some(pending) = take_wait(&cancelled, id) else { return };
        finish_wait(&cancelled, host, id, pending, Err(("AbortError", "cancelled".to_owned())));
    });
}

fn take_wait(plugin: &Plugin, id: abi::RequestId) -> Option<PendingWait> {
    let mut tasks = plugin.tasks.borrow_mut();
    let pending = tasks.waits.remove(&id)?;
    tasks.parked = tasks.parked.saturating_sub(1);
    Some(pending)
}

fn finish_wait(
    plugin: &Rc<Plugin>,
    host: &dyn abi::Host,
    id: abi::RequestId,
    pending: PendingWait,
    outcome: Result<HostValue, (&str, String)>,
) {
    let outcome = match outcome {
        Ok(value) => [HostValue::Bool(true), value, HostValue::Undefined],
        Err((name, message)) => [HostValue::Bool(false), HostValue::from(message), HostValue::from(name)],
    };
    host.set_owner(Some(pending.owner));
    plugin.run(Current::acting(host), |vm| vm.settle(id.0, &pending.running, outcome));
}

// --- Registrations ---

type RegFn = fn(&[HostValue], &Rc<Plugin>, &mut abi::Setup<'static>) -> Result<(), HostValue>;

fn call_render(
    vm: &mut Activation,
    handler: u32,
    running: &str,
    mut args: Vec<HostValue>,
    changed: &abi::Changed,
) -> Result<abi::Render, String> {
    let flags = u32::from(changed.all)
        | (u32::from(changed.local) << 1)
        | (u32::from(changed.size) << 2)
        | (u32::from(changed.woken) << 3)
        | (u32::from(!changed.sessions.is_empty()) << 4)
        | (u32::from(!changed.lists.is_empty()) << 5)
        | (u32::from(!changed.messages.is_empty()) << 6)
        | (u32::from(!changed.locations.is_empty()) << 7);
    args.push(HostValue::Number(f64::from(flags)));
    let val = CURRENT_CHANGED.with(|slot| {
        let _guard = EnterChanged::new(slot, changed);
        vm.call_sync(handler, running, args, "render")
    })?;
    Ok(decode_callback_opt::<abi::Render>(&val)?.unwrap_or(abi::Render::Hide))
}

fn handle_event(
    plugin: &Rc<Plugin>,
    handler: u32,
    running: &str,
    host: &dyn abi::Host,
    event: &interact::Event,
) -> Handled {
    plugin.run(Current::acting(host), |vm| {
        let event_val = value::to_host(event).map_err(|error| error.to_string())?;
        match vm.call(handler, running, vec![event_val])? {
            CallOutcome::Done(val) => Ok(decode_callback_opt::<Handled>(&val)?.unwrap_or(Handled::Pass)),
            CallOutcome::Waiting => Ok(Handled::Consume),
        }
    })
}

const REGISTRATIONS: &[(&str, &str, RegFn)] = &[
    ("regStorageKey", "storageKey", |args, _, setup| {
        setup.storage_key(&decode_str(args, 0)?);
        Ok(())
    }),
    ("regCommand", "command", |args, plugin, setup| {
        let serde_json::Value::Object(given) = decode::<serde_json::Value>(arg(args, 0))? else {
            return Err(located("setup.command spec must be an object"));
        };
        let mut whole = serde_json::to_value(abi::Command::default()).map_err(|e| located(e.to_string()))?;
        if let Some(whole) = whole.as_object_mut() {
            whole.extend(given);
        }
        let command: abi::Command = serde_json::from_value(whole).map_err(|e| located(e.to_string()))?;
        let handler = handler_id(args, 1);
        let plugin = plugin.clone();
        let running = format!("command {}", command.name);
        setup.command(command, move |host, input| {
            plugin.run(Current::acting(host), |vm| {
                let arg = input.map(HostValue::from).unwrap_or(HostValue::Undefined);
                match vm.call(handler, &running, vec![arg])? {
                    CallOutcome::Done(val) => Ok(decode_callback_opt::<Handled>(&val)?.unwrap_or(Handled::Consume)),
                    CallOutcome::Waiting => Ok(Handled::Consume),
                }
            })
        });
        Ok(())
    }),
    ("regSlot", "slot", |args, plugin, setup| {
        let at: Placement = decode(arg(args, 0))?;
        let handler = handler_id(args, 1);
        let plugin = plugin.clone();
        let running = format!("slot {}", at.path);
        setup.slot(abi::Placement::new(at.kind, at.path), move |read, slot, changed| {
            plugin.run(Current::reading(read), |vm| {
                let slot_val = value::to_host(slot).map_err(|e| e.to_string())?;
                call_render(vm, handler, &running, vec![slot_val], changed)
            })
        });
        Ok(())
    }),
    ("regOnMount", "onMount", |args, plugin, setup| {
        let at: Placement = decode(arg(args, 0))?;
        let handler = handler_id(args, 1);
        let plugin = plugin.clone();
        let running = format!("onMount {}", at.path);
        setup.on_mount(abi::Placement::new(at.kind, at.path), move |host, slot, mounted| {
            plugin.run(Current::acting(host), |vm| {
                let slot_val = value::to_host(slot).map_err(|e| e.to_string())?;
                vm.call(handler, &running, vec![slot_val, HostValue::Bool(mounted)]).map(drop)
            });
        });
        Ok(())
    }),
    ("regRoute", "route", |args, plugin, setup| {
        let name = decode_str(args, 0)?;
        let handler = handler_id(args, 1);
        let plugin = plugin.clone();
        let running = format!("route {name}");
        setup.route(&name, move |read, changed| {
            plugin.run(Current::reading(read), |vm| call_render(vm, handler, &running, Vec::new(), changed))
        });
        Ok(())
    }),
    ("regOnRouteMount", "onRouteMount", |args, plugin, setup| {
        let name = decode_str(args, 0)?;
        let handler = handler_id(args, 1);
        let plugin = plugin.clone();
        let running = format!("onRouteMount {name}");
        setup.on_route_mount(&name, move |host, mounted| {
            plugin
                .run(Current::acting(host), |vm| vm.call(handler, &running, vec![HostValue::Bool(mounted)]).map(drop));
        });
        Ok(())
    }),
    ("regCodeBlock", "codeBlock", |args, plugin, setup| {
        let language = decode_str(args, 0)?;
        let handler = handler_id(args, 1);
        let plugin = plugin.clone();
        let running = format!("codeBlock {language}");
        setup.code_block(&language, move |read, fence| {
            plugin.run(Current::reading(read), |vm| {
                let fence_val = value::to_host(fence).map_err(|e| e.to_string())?;
                let val = vm.call_sync(handler, &running, vec![fence_val], "codeBlock")?;
                Ok(decode_callback_opt::<abi::Fenced>(&val)?.unwrap_or(abi::Fenced::Code))
            })
        });
        Ok(())
    }),
    ("regOnEvent", "onEvent", |args, plugin, setup| {
        let types: Vec<String> = decode(arg(args, 0))?;
        let handler = handler_id(args, 1);
        let plugin = plugin.clone();
        let refs: Vec<&str> = types.iter().map(String::as_str).collect();
        let running = format!("onEvent {}", types.join(","));
        setup.on_event(&refs, move |host, event| {
            plugin.run(Current::acting(host), |vm| {
                let event_val = value::to_host(event).map_err(|e| e.to_string())?;
                vm.call(handler, &running, vec![event_val]).map(drop)
            });
        });
        Ok(())
    }),
    ("regOnDispose", "onDispose", |args, plugin, setup| {
        let handler = handler_id(args, 0);
        let plugin = plugin.clone();
        setup.on_dispose(move |host| {
            plugin.run(Current::acting(host), |vm| vm.call_sync(handler, "onDispose", vec![], "onDispose").map(drop));
        });
        Ok(())
    }),
    ("regLayer", "layer", |args, plugin, setup| {
        let layer: interact::Layer = decode(arg(args, 0))?;
        let handler = handler_id(args, 1);
        let plugin = plugin.clone();
        setup.layer(layer, move |host, event| handle_event(&plugin, handler, "layer", host, event));
        Ok(())
    }),
    ("regSurface", "surface", |args, plugin, setup| {
        let spec: SurfaceSpec = decode(arg(args, 0))?;
        let view_handler = handler_id(args, 1);
        let event_handler = match arg(args, 2) {
            HostValue::Undefined | HostValue::Null => None,
            _ => Some(handler_id(args, 2)),
        };
        let viewing = plugin.clone();
        let running = format!("surface {}", spec.name);
        let view_running = running.clone();
        let mut surface = v2::Surface::new(spec.name, (&spec.place).into(), move |surface| {
            let surface_input = surface.input;
            let raw = viewing.run(Current::viewing(surface), |vm| {
                let input_val = value::to_host(surface_input).map_err(|e| e.to_string())?;
                vm.call_sync(view_handler, &view_running, vec![input_val], "view")
            });
            let decoded = if has_memo(&raw, 0) { decode_memo_node(surface, &raw, 0) } else { value::from_host(&raw) };
            decoded.unwrap_or_else(|error| viewing.fail(error.to_string()))
        })
        .layers(spec.layers);
        if spec.mounts {
            surface = surface.mounts();
        }
        if spec.palette {
            surface = surface.palette();
        }
        if let Some(handler) = event_handler {
            let acting = plugin.clone();
            surface = surface.on(move |host, event| handle_event(&acting, handler, &running, host, event));
        }
        setup.surface(surface);
        Ok(())
    }),
];

// --- View memo replay ---

fn has_memo(value: &HostValue, depth: usize) -> bool {
    if depth > value::MAX_DEPTH {
        return false;
    }
    let HostValue::Object(_) = value else { return false };
    if value.get("type").and_then(HostValue::as_str) == Some("memo") {
        return true;
    }
    if let Some(HostValue::Array(list)) = value.get("children")
        && list.iter().flatten().any(|child| has_memo(child, depth + 1))
    {
        return true;
    }
    if let Some(HostValue::Array(list)) = value.get("items") {
        return list.iter().flatten().any(|item| item.get("node").is_some_and(|node| has_memo(node, depth + 1)));
    }
    false
}

fn with_field(fields: &[(HostString, HostValue)], name: &str, replacement: HostValue) -> HostValue {
    HostValue::Object(
        fields
            .iter()
            .map(|(k, v)| if k == name { (k.clone(), replacement.clone()) } else { (k.clone(), v.clone()) })
            .collect(),
    )
}

fn decode_memo_node(surface: &mut v2::View<'_>, raw: &HostValue, depth: usize) -> Result<v2::Node, value::Error> {
    if depth > value::MAX_DEPTH {
        return Err(value::Error::Limit(format!(
            "the plugin's value is refused: nested deeper than {} levels",
            value::MAX_DEPTH
        )));
    }
    let HostValue::Object(fields) = raw else {
        return value::from_host(raw);
    };
    let kind = raw.get("type").and_then(HostValue::as_str);
    if kind == Some("memo") {
        let key: String = value::from_host(raw.get("key").unwrap_or(&HostValue::Undefined))?;
        let val: serde_json::Value = value::from_host(raw.get("value").unwrap_or(&HostValue::Undefined))?;
        let inner_node = raw.get("node");
        let mut failed: Option<value::Error> = None;
        let node = surface.memo(key, val, |inner| match inner_node {
            Some(node_val) => decode_memo_node(inner, node_val, depth + 1).unwrap_or_else(|error| {
                failed = Some(error);
                v2::Node::column(Vec::new())
            }),
            None => {
                failed = Some(value::Error::Message("memo placeholder is missing its built node".to_owned()));
                v2::Node::column(Vec::new())
            }
        });
        return match failed {
            Some(error) => Err(error),
            None => Ok(node),
        };
    }

    if matches!(kind, Some("box" | "scroll"))
        && let Some(HostValue::Array(raw_children)) = raw.get("children")
        && raw_children.iter().flatten().any(|child| has_memo(child, depth + 1))
    {
        let mut decoded_children = Vec::with_capacity(raw_children.len());
        for child in raw_children {
            decoded_children.push(decode_memo_node(
                surface,
                child.as_ref().unwrap_or(&HostValue::Undefined),
                depth + 1,
            )?);
        }
        let mut parent: v2::Node = value::from_host(&with_field(fields, "children", HostValue::Array(Vec::new())))?;
        if let v2::Node::Box { children, .. } | v2::Node::Scroll { children, .. } = &mut parent {
            *children = decoded_children;
        }
        return Ok(parent);
    }

    if kind == Some("list")
        && let Some(HostValue::Array(raw_items)) = raw.get("items")
        && raw_items.iter().flatten().any(|item| item.get("node").is_some_and(|node| has_memo(node, depth + 1)))
    {
        let placeholder = HostValue::object([("type", HostValue::from("keep")), ("key", HostValue::from(""))]);
        let mut decoded_nodes = Vec::with_capacity(raw_items.len());
        let mut shell_items = Vec::with_capacity(raw_items.len());
        for item in raw_items {
            let item_val = item.as_ref().unwrap_or(&HostValue::Undefined);
            let HostValue::Object(item_fields) = item_val else {
                return value::from_host(raw);
            };
            decoded_nodes.push(decode_memo_node(
                surface,
                item_val.get("node").unwrap_or(&HostValue::Undefined),
                depth + 1,
            )?);
            shell_items.push(Some(with_field(item_fields, "node", placeholder.clone())));
        }
        let mut list: v2::Node = value::from_host(&with_field(fields, "items", HostValue::Array(shell_items)))?;
        if let v2::Node::List { items, .. } = &mut list {
            for (item, node) in items.iter_mut().zip(decoded_nodes) {
                item.node = node;
            }
        }
        return Ok(list);
    }

    value::from_host(raw)
}

// --- 34 reads & 27 sync effects ---

type ReadFn = fn(&dyn abi::Read, &[HostValue]) -> HostResult;
type EffectFn = fn(&dyn abi::Host, &[HostValue]) -> HostResult;

const READS: &[(&str, ReadFn)] = &[
    ("themeMode", |r, _| {
        out(match r.theme_mode() {
            abi::ThemeMode::Dark => "dark",
            abi::ThemeMode::Light => "light",
        })
    }),
    ("color", |r, a| out(&r.color(&decode_str(a, 0)?))),
    ("storageGet", |r, a| out(&r.storage_get(&decode_str(a, 0)?))),
    ("session", |r, a| out(&r.session(&decode_str(a, 0)?))),
    ("sessions", |r, _| out(&r.sessions())),
    ("family", |r, a| out(&r.family(&decode_str(a, 0)?))),
    ("messages", |r, a| {
        let id = decode_str(a, 0)?;
        let mut result = Ok(HostValue::Null);
        r.messages(&id, &mut |messages| result = out(messages));
        result
    }),
    ("pending", |r, a| out(&r.pending(&decode_str(a, 0)?))),
    ("models", |r, a| out(&r.models(decode_optional::<abi::LocationRef>(arg(a, 0))?.as_ref()).as_deref())),
    ("providers", |r, a| out(&r.providers(decode_optional::<abi::LocationRef>(arg(a, 0))?.as_ref()).as_deref())),
    ("limits", |r, _| out(&r.limits())),
    ("model", |r, _| out(&r.model())),
    ("info", |r, _| out(&r.info())),
    ("route", |r, _| out(&r.route())),
    ("interactive", |r, _| out(&r.interactive())),
    ("shortcut", |r, a| out(&r.shortcut(&decode_str(a, 0)?))),
    ("dialogOpen", |r, a| out(&r.dialog_open(&decode_str(a, 0)?))),
    ("keymapPending", |r, _| out(&r.keymap_pending())),
    ("composer", |r, _| out(&r.composer())),
    ("tabs", |r, _| out(&r.tabs())),
    ("tabsEnabled", |r, _| out(&r.tabs_enabled())),
    ("theme", |r, _| out(&r.theme())),
    ("themes", |r, _| out(&r.themes())),
    ("selection", |r, _| out(&r.selection())),
    ("rect", |r, a| out(&r.rect(&decode_str(a, 0)?))),
    ("focused", |r, _| out(&r.focused())),
    ("mode", |r, _| out(&r.mode())),
    ("mount", |r, _| out(&r.mount())),
    ("setting", |r, a| out(&r.setting(&decode_str(a, 0)?))),
    ("plugins", |r, _| out(&r.plugins())),
    ("abi", |r, _| {
        let abi = r.abi();
        out(&serde_json::json!({ "major": abi.major, "minor": abi.minor, "features": abi.features }))
    }),
    ("hasFeature", |r, a| out(&r.abi().has_feature(&decode_str(a, 0)?))),
    ("utcOffset", |r, a| out(&r.utc_offset(decode::<f64>(arg(a, 0))? as i64))),
    ("measure", |r, a| out(&r.measure(&decode_str(a, 0)?))),
];

macro_rules! void_effect {
    ($name:literal, |$h:ident, $a:pat_param| $body:expr) => {
        ($name, |$h, $a| {
            $body;
            Ok(HostValue::Undefined)
        })
    };
}

const EFFECTS: &[(&str, EffectFn)] = &[
    void_effect!("storageSet", |h, a| h.storage_set(&decode_str(a, 0)?, decode(arg(a, 1))?)),
    void_effect!("storageMerge", |h, a| h.storage_merge(&decode_str(a, 0)?, decode(arg(a, 1))?)),
    void_effect!("dispatch", |h, a| h.dispatch(&decode_str(a, 0)?, decode_opt_str(a, 1)?.as_deref())),
    void_effect!("setEnabled", |h, a| h.set_enabled(&decode_str(a, 0)?, decode(arg(a, 1))?)),
    void_effect!("toast", |h, a| h.toast(decode(arg(a, 0))?)),
    void_effect!("attention", |h, a| h.attention(decode(arg(a, 0))?)),
    void_effect!("openRoute", |h, a| h.open_route(&decode_str(a, 0)?)),
    void_effect!("navigate", |h, a| h.navigate(decode(arg(a, 0))?)),
    void_effect!("dialog", |h, a| h.dialog(decode(arg(a, 0))?)),
    void_effect!("copy", |h, a| h.copy(&decode_str(a, 0)?, decode_optional(arg(a, 1))?)),
    void_effect!("editComposer", |h, a| h.edit_composer(decode(arg(a, 0))?)),
    void_effect!("setTitle", |h, a| h.set_title(&decode_str(a, 0)?)),
    ("setVariant", |h, a| Ok(HostValue::Bool(h.set_variant(decode_opt_str(a, 0)?.as_deref())))),
    void_effect!("setModel", |h, a| h.set_model(&decode_str(a, 0)?, &decode_str(a, 1)?)),
    ("editTab", |h, a| Ok(HostValue::Bool(h.edit_tab(decode(arg(a, 0))?)))),
    void_effect!("clearSelection", |h, _| h.clear_selection()),
    ("setTheme", |h, a| Ok(HostValue::Bool(h.set_theme(&decode_str(a, 0)?)))),
    void_effect!("setSetting", |h, a| h.set_setting(&decode_str(a, 0)?, decode(arg(a, 1))?)),
    void_effect!("scroll", |h, a| h.scroll(decode(arg(a, 0))?, decode(arg(a, 1))?)),
    void_effect!("openPanel", |h, a| h.open_panel(decode(arg(a, 0))?)),
    void_effect!("closePanel", |h, a| h.close_panel(&decode_str(a, 0)?)),
    void_effect!("overlay", |h, a| h.overlay(decode(arg(a, 0))?)),
    void_effect!("closeOverlay", |h, a| h.close_overlay(&decode_str(a, 0)?)),
    void_effect!("focus", |h, a| h.focus(&decode_str(a, 0)?)),
    void_effect!("blur", |h, _| h.blur()),
    void_effect!("setMode", |h, a| h.set_mode(decode_opt_str(a, 0)?.as_deref())),
    void_effect!("releaseKeys", |h, _| h.release_keys()),
];

// --- console ---

fn console_object(id: &str) -> HostValue {
    let method = |name: &str| {
        let id = id.to_owned();
        // Each value is formatted where it is, bounded and safe on a circular one, and never crosses whole.
        let log = HostFunction::direct(move |ctx, args| {
            let (mut kept, mut total) = (Vec::new(), 0usize);
            // Whether the line is full.
            let mut keep = |part: &[u8]| {
                kept.extend_from_slice(&part[..part.len().min(PRINT - kept.len())]);
                total += part.len();
                kept.len() >= PRINT
            };
            // A string is borrowed where it is; once the line is full, the rest is not read.
            let mut full = false;
            let unread = (0..args.len()).any(|at| {
                if full {
                    return true;
                }
                if at > 0 {
                    keep(b" ");
                }
                let value = args.get(at);
                full = ctx
                    .with_str(value, |text| keep(text.as_bytes()))
                    .unwrap_or_else(|| keep(ctx.format_val(value).as_bytes()));
                false
            });
            log_console(&id, &kept, total, unread);
            Ok(Val::undefined())
        });
        (HostString::from(name), HostValue::from(log))
    };
    HostValue::Object(["log", "info", "warn", "error", "debug"].into_iter().map(method).collect())
}

/// Logs the `kept` bytes of a `total`-byte line, escaped, or of a longer one when values are `unread`.
fn log_console(id: &str, kept: &[u8], total: usize, unread: bool) {
    let line: String = String::from_utf8_lossy(kept)
        .chars()
        .flat_map(|ch| if ch.is_control() { ch.escape_default().collect::<Vec<_>>() } else { vec![ch] })
        .collect();
    if unread {
        log::info!("plugin {id} printed: {line}... (more than {total} bytes, cut at {PRINT})");
        return;
    }
    if total > PRINT {
        log::info!("plugin {id} printed: {line}... ({total} bytes, cut at {PRINT})");
        return;
    }
    log::info!("plugin {id} printed: {line}");
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    const WAITS: &[&str] = &["fetch", "foreground", "select", "prompt", "confirm", "alert"];

    #[test]
    fn script_stub_matches_bindings() {
        let stub = include_str!("opencode-plugin.d.ts");
        let reads = ts_interface_methods(stub, "export interface Read {");
        let host = ts_interface_methods(stub, "export interface Host extends Read {");

        let expected_reads: BTreeSet<&str> = READS.iter().map(|&(name, _)| name).collect();
        let expected_host: BTreeSet<&str> =
            EFFECTS.iter().map(|&(name, _)| name).chain(WAITS.iter().copied()).collect();
        assert_eq!(expected_reads.len(), READS.len(), "duplicate name in READS");
        assert_eq!(expected_host.len(), EFFECTS.len() + WAITS.len(), "duplicate name in EFFECTS + WAITS");
        assert_eq!(reads, expected_reads, "Read interface in opencode-plugin.d.ts drifted from READS");
        assert_eq!(host, expected_host, "Host interface in opencode-plugin.d.ts drifted from EFFECTS + WAITS");
    }

    fn ts_interface_methods<'a>(stub: &'a str, header: &str) -> BTreeSet<&'a str> {
        let mut lines = stub.lines();
        assert!(lines.any(|line| line.trim() == header), "missing `{header}` in opencode-plugin.d.ts");
        let mut names = BTreeSet::new();
        for line in lines {
            if line == "  }" {
                break;
            }
            if let Some(rest) = line.strip_prefix("    ")
                && let Some((name, _)) = rest.split_once('(')
                && !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                assert!(names.insert(name), "duplicate method `{name}` in `{header}`");
            }
        }
        names
    }
}
