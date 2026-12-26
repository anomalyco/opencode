//! One plugin half's state shared with its bindings: what its setup contributed, the signals
//! the host fires into it, its editors, its cached server reads and what its surfaces read.
//! The bindings hold it as `Rc<Half>`; the host holds the same `Rc` beside the script.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use opencode_plugin_runtime::capabilities::{
    self, CapabilitySet, builtin_only_error, denied_error, is_privileged_tier,
};
use opencode_plugin_spec::{Capability, Manifest};
use opencode_plugin_runtime::machines::{LiveVm, Ticket};
use rune_psychoscript::{Data, JsError, JsFn, JsVal};
use rustc_hash::FxHashMap;

pub use opencode_plugin_runtime::contribs::{Contrib, Contribs, Kind};
pub use opencode_plugin_runtime::js::Resource;

use crate::plugin_host::cx::Dep;
use crate::plugin_host::{Hot, Life, Origin, Tier, Trust};

static NEXT_HALF_INSTANCE: AtomicU64 = AtomicU64::new(1);
static NEXT_RECOVERY_GEN: AtomicU64 = AtomicU64::new(1);
static SERVER_RECOVERY_GEN: LazyLock<Mutex<FxHashMap<String, u64>>> = LazyLock::new(Mutex::default);

/// Current monotonic recovery generation for `server` (`0` until retried), updated on connect or
/// reconnect and removed on teardown so late failures from earlier in-flight fetches are dropped
/// only for the recovering server.
pub(in crate::plugin_host) fn resource_recovery_gen(server: &str) -> u64 {
    SERVER_RECOVERY_GEN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(server)
        .copied()
        .unwrap_or(0)
}

/// Identifies the exact plugin half and recovery generation that started a `Server.Resource` fetch.
#[derive(Clone, Copy)]
pub(in crate::plugin_host) struct ResourceOrigin {
    window: bool,
    instance_id: u64,
    pub(in crate::plugin_host) started_gen: u64,
}

impl ResourceOrigin {
    pub(in crate::plugin_host) fn capture(half: &Half, server: &str) -> Self {
        Self {
            window: half.kind == Kind::Window,
            instance_id: half.instance_id,
            started_gen: resource_recovery_gen(server),
        }
    }
}

pub struct Half {
    /// Monotonic process-wide ID unique to this `Half` instance (never reused across replacements).
    pub instance_id: u64,
    pub id: Rc<str>,
    pub kind: Kind,
    pub tier: crate::plugin_host::Tier,
    /// Effective capability bitmask (refreshed when an updated `plugin.toml` reloads).
    pub capabilities: Cell<CapabilitySet>,
    /// Package / host-supplied options merged with `opencode.json` for `ctx.options`.
    pub options: RefCell<Arc<serde_json::Value>>,
    /// Optional provenance label (e.g. npm package name/version) shown in trust UI and Settings.
    pub provenance: RefCell<Option<String>>,
    /// Originating server key for remote package plugins (None for local or built-in plugins).
    pub server: Option<Arc<str>>,
    /// Ownership token tracked by process-wide services (`askpass`) to prune entries when dropped.
    pub token: Rc<()>,
    /// A migrated bundled half explicitly invalidates its surfaces; other 1.0 plugins keep the implicit redraw.
    pub owns_redraw: bool,
    /// The VM whose setup filled `made`, waiting for the host to adopt it.
    pub made: RefCell<Option<(u64, Contribs)>>,
    /// The VM id whose contributions currently live in `contribs`.
    pub adopted_vm: Cell<Option<u64>>,
    /// What the running VM contributed.
    pub contribs: RefCell<Contribs>,
    /// Host signals by VM and name (`Sessions.Changed`), made as a field is first read.
    pub signals: RefCell<FxHashMap<u64, FxHashMap<String, JsVal>>>,
    /// Bitmask of hot watched signal categories present in `signals` (avoids per-frame lookups).
    pub signal_mask: Cell<u8>,
    /// VM ids with at least one active `Composer.TextChanged` listener (`Connect`/`Once`/`Wait`).
    composer_text_vms: RefCell<Vec<u64>>,
    /// `(vm_id, signal_name)` pairs with at least one active `Contracts.*.Changed` listener
    /// (`Connect`/`Once`/`Wait`).
    contract_signal_listeners: RefCell<Vec<(u64, String)>>,
    /// `Server.OnEvent(prefix, options?)` signals, by VM: `(vm_id, prefix, server_filter, signal)`.
    pub events: RefCell<Vec<(u64, String, Option<String>, JsVal)>>,
    /// Fires a script signal, by VM: `(signal, ...args) => signal.Fire(...args)`.
    pub fire: RefCell<FxHashMap<u64, JsFn>>,
    /// Per-VM count of unsettled host async Promises (`async_method` / `tracked_async_fn`).
    pub in_flight_async: RefCell<FxHashMap<u64, Arc<AtomicU32>>>,
    /// Optional `ctx.BindHotState` save hook for the active VM.
    pub hot_save: RefCell<Option<JsFn>>,
    /// Optional `ctx.BindHotState` load hook for the active VM.
    pub hot_load: RefCell<Option<JsFn>>,
    /// The editors the running setup made, by creation order: the n-th is the window's n-th
    /// field of this plugin, kept across reloads.
    pub editors_made: Cell<usize>,
    pub resources: RefCell<HashMap<String, Resource>>,
    /// Monotonic fetch attempt counter for `Server.Resource` (never reused across invalidations).
    pub resource_attempt: Cell<u64>,
    /// Monotonic answer generation counter for `Server.Resource` (never resets across invalidations).
    pub resource_generation: Cell<i64>,
    /// What each surface read when it last ran, by surface id.
    pub reads: RefCell<FxHashMap<String, Vec<Dep>>>,
    pub catalogs: Rc<RefCell<crate::plugin_host::Catalogs>>,
    /// Supervised processes (`Process.Spawn` and `Process.RunAsync`) owned by this half.
    #[cfg(not(target_arch = "wasm32"))]
    pub procs: Rc<opencode_plugin_runtime::process::service::Procs>,
    /// Live client WebSockets (`WebSocket.Connect`) owned by this half.
    pub sockets: Rc<opencode_plugin_runtime::websocket::WebSockets>,
    /// Workspace-confined filesystem watchers (`Workspace.WatchPath`) owned by this half.
    pub watchers: Rc<opencode_plugin_runtime::watcher::Watchers>,
    /// Last seen process-wide `App.HostWindowClosed` sequence watermark.
    pub host_window_closed_seq: Cell<u64>,
    /// Last seen process-wide `Workspace.Removed` sequence watermark.
    pub workspace_removed_seq: Cell<u64>,
    /// What the half holds of the host's process-wide services (display locks, prompt
    /// listeners), by VM, let go with the half.
    #[cfg(not(target_arch = "wasm32"))]
    pub held: RefCell<Vec<(u64, crate::plugin_host::services::Held)>>,
    /// Bumped when anything a surface may read from this half changes outside a render.
    pub epoch: Cell<u64>,
    /// What each watched signal saw last (`services::watch`).
    pub seen: RefCell<HashMap<String, u64>>,
    /// Registered `Store.Value` defaults by VM id then store name, for `Changed` payload fallback.
    pub store_defaults: RefCell<FxHashMap<u64, HashMap<String, Data>>>,
    /// What `Sessions.Changed` read when it last compared the sessions' versions.
    pub(crate) sessions_read: Cell<Option<crate::plugin_host::services::SessionInputs>>,
    /// Shell slots whose render failed in the running VM: they draw nothing until a reload.
    pub failed: RefCell<std::collections::HashSet<String>>,
    /// Slot surfaces whose latest render returned `null` / `undefined` (so memo hits skip host wrappers).
    pub empty: RefCell<std::collections::HashSet<String>>,
}

impl Half {
    pub const SIG_COMPOSER_TEXT: u8 = 1 << 0;
    pub const SIG_COMPOSER_FOCUS: u8 = 1 << 1;
    pub const SIG_TIMELINE_ACTIVE: u8 = 1 << 2;
    pub const SIG_COMMENTS: u8 = 1 << 3;
    pub const SIG_CUSTOM_DIFF: u8 = 1 << 4;
    pub const SIG_SESSIONS_CHANGED: u8 = 1 << 5;
    pub const SIG_TIMELINE_CHANGED: u8 = 1 << 6;
    pub const SIG_BROWSER_CHANGED: u8 = 1 << 7;

    pub fn signal_bit(name: &str) -> u8 {
        match name {
            "Composer.TextChanged" => Self::SIG_COMPOSER_TEXT,
            "Composer.FocusChanged" => Self::SIG_COMPOSER_FOCUS,
            "Timeline.ActiveMessageChanged" => Self::SIG_TIMELINE_ACTIVE,
            "Comments.Changed" => Self::SIG_COMMENTS,
            "Sessions.Changed" => Self::SIG_SESSIONS_CHANGED,
            "Timeline.Changed" => Self::SIG_TIMELINE_CHANGED,
            "Browser.Changed" => Self::SIG_BROWSER_CHANGED,
            n if n.starts_with("Diff.custom.") => Self::SIG_CUSTOM_DIFF,
            _ => 0,
        }
    }

    pub fn note_signal(&self, name: &str) {
        let bit = Self::signal_bit(name);
        if bit != 0 {
            self.signal_mask.set(self.signal_mask.get() | bit);
        }
    }

    /// Records whether `vm` currently holds at least one active `Composer.TextChanged` listener
    /// and updates `signal_mask` for the adopted VM. Returns `true` when `signal_mask` changed.
    pub fn set_composer_text_listening(&self, vm: u64, active: bool) -> bool {
        {
            let mut vms = self.composer_text_vms.borrow_mut();
            let pos = vms.iter().position(|&id| id == vm);
            match (active, pos) {
                (true, None) => vms.push(vm),
                (false, Some(i)) => { vms.swap_remove(i); }
                _ => return false,
            }
        }
        let before = self.signal_mask.get();
        if let Some(adopted) = self.adopted_vm.get() {
            self.recompute_signal_mask(Some(adopted));
        }
        self.signal_mask.get() != before
    }

    fn has_composer_text_listener(&self, vm: Option<u64>) -> bool {
        let vms = self.composer_text_vms.borrow();
        match vm {
            Some(want) => vms.contains(&want),
            None => !vms.is_empty(),
        }
    }

    /// Records whether `vm` currently holds at least one active listener on contract signal `name`.
    pub fn set_contract_signal_listening(&self, vm: u64, name: &str, active: bool) {
        let mut list = self.contract_signal_listeners.borrow_mut();
        let pos = list.iter().position(|(v, n)| *v == vm && n == name);
        match (active, pos) {
            (true, None) => list.push((vm, name.to_owned())),
            (false, Some(i)) => {
                list.swap_remove(i);
            }
            _ => {}
        }
    }

    /// True when `vm` has at least one active `Connect`/`Once`/`Wait` listener on the `.Changed`
    /// signal for contract or registry `id`.
    pub fn has_contract_signal_listener(&self, vm: u64, is_registry: bool, id: &str) -> bool {
        let Ok(list) = self.contract_signal_listeners.try_borrow() else {
            return false;
        };
        list.iter().any(|(v, name)| {
            if *v != vm {
                return false;
            }
            let rest = if is_registry {
                name.strip_prefix("Contracts.Registry.")
            } else if name.starts_with("Contracts.Registry.") {
                None
            } else {
                name.strip_prefix("Contracts.")
            };
            rest.and_then(|s| s.strip_suffix(".Changed")) == Some(id)
        })
    }

    /// Looks up a pinned host signal for `vm` and `name` without allocating.
    #[inline]
    pub fn signal(&self, vm: u64, name: &str) -> Option<JsVal> {
        self.signals.borrow().get(&vm).and_then(|m| m.get(name)).cloned()
    }

    /// True when `vm` has created host signal `name` without allocating.
    #[inline]
    pub fn has_signal(&self, vm: u64, name: &str) -> bool {
        self.signals.borrow().get(&vm).is_some_and(|m| m.contains_key(name))
    }

    /// Removes `name` from `vm`'s signal map, pruning empty VM entries.
    pub fn remove_signal(&self, vm: u64, name: &str) -> bool {
        let mut signals = self.signals.borrow_mut();
        let (removed, empty) = match signals.get_mut(&vm) {
            Some(map) => (map.remove(name).is_some(), map.is_empty()),
            None => return false,
        };
        if empty {
            signals.remove(&vm);
        }
        removed
    }

    /// Removes `name` across all VMs, pruning empty VM entries.
    pub fn remove_signal_all_vms(&self, name: &str) -> bool {
        let mut signals = self.signals.borrow_mut();
        let mut removed = false;
        signals.retain(|_, map| {
            removed |= map.remove(name).is_some();
            !map.is_empty()
        });
        removed
    }

    pub fn recompute_signal_mask(&self, vm: Option<u64>) {
        let mut mask = 0u8;
        let signals = self.signals.borrow();
        match vm {
            Some(want) => {
                if let Some(map) = signals.get(&want) {
                    for n in map.keys() {
                        mask |= Self::signal_bit(n);
                    }
                }
            }
            None => {
                for map in signals.values() {
                    for n in map.keys() {
                        mask |= Self::signal_bit(n);
                    }
                }
            }
        }
        if !self.has_composer_text_listener(vm) {
            mask &= !Self::SIG_COMPOSER_TEXT;
        }
        self.signal_mask.set(mask);
    }

    /// True when this half subscribes to timeline signals that observe raw per-token transcript
    /// deltas (`Timeline.Changed` or `Timeline.ActiveMessageChanged`).
    #[inline]
    pub fn watches_raw_transcript(&self) -> bool {
        (self.signal_mask.get() & (Self::SIG_TIMELINE_CHANGED | Self::SIG_TIMELINE_ACTIVE)) != 0
    }

    /// True when this half subscribes to `Sessions.Changed`, which observes only session-level
    /// transcript changes (`session_signal_version`) and ignores intra-step streaming deltas.
    #[inline]
    pub fn watches_session_transcript(&self) -> bool {
        (self.signal_mask.get() & Self::SIG_SESSIONS_CHANGED) != 0
    }

    #[inline]
    pub fn watches_transcript(&self) -> bool {
        self.watches_raw_transcript() || self.watches_session_transcript()
    }

    pub fn new(
        id: &str,
        kind: Kind,
        tier: crate::plugin_host::Tier,
        capabilities: CapabilitySet,
        options: Arc<serde_json::Value>,
        provenance: Option<String>,
        server: Option<Arc<str>>,
    ) -> Rc<Half> {
        Rc::new(Half {
            instance_id: NEXT_HALF_INSTANCE.fetch_add(1, Ordering::Relaxed),
            id: id.into(),
            kind,
            tier,
            capabilities: Cell::new(capabilities),
            options: RefCell::new(options),
            provenance: RefCell::new(provenance),
            server,
            token: Rc::new(()),
            owns_redraw: super::redraw::explicit(tier, id),
            made: RefCell::default(),
            adopted_vm: Cell::new(None),
            contribs: RefCell::default(),
            signals: RefCell::default(),
            signal_mask: Cell::new(0),
            composer_text_vms: RefCell::default(),
            contract_signal_listeners: RefCell::default(),
            events: RefCell::default(),
            fire: RefCell::default(),
            in_flight_async: RefCell::default(),
            hot_save: RefCell::default(),
            hot_load: RefCell::default(),
            editors_made: Cell::new(0),
            resources: RefCell::default(),
            resource_attempt: Cell::new(0),
            resource_generation: Cell::new(0),
            reads: RefCell::default(),
            catalogs: Rc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            procs: Rc::default(),
            sockets: Rc::default(),
            watchers: Rc::default(),
            host_window_closed_seq: Cell::new(crate::plugin_host::services::app_meta::host_window_closed_seq()),
            workspace_removed_seq: Cell::new(crate::plugin_host::services::app_meta::workspace_removed_seq()),
            #[cfg(not(target_arch = "wasm32"))]
            held: RefCell::default(),
            epoch: Cell::new(0),
            seen: RefCell::default(),
            store_defaults: RefCell::default(),
            sessions_read: Cell::default(),
            failed: RefCell::default(),
            empty: RefCell::default(),
        })
    }

    /// Whether the currently adopted VM has any unsettled host async Promises in flight.
    pub fn has_in_flight_async(&self) -> bool {
        let Some(vm) = self.adopted_vm.get() else { return false };
        self.in_flight_async.borrow().get(&vm).is_some_and(|c| c.load(Ordering::Relaxed) > 0)
    }

    /// Whether this half belongs to the genuinely bundled built-in plugin `id` (`Tier::Bundled`,
    /// never a user, override, or dev plugin replacing that id).
    pub fn is_builtin(&self, id: &str) -> bool {
        self.tier == crate::plugin_host::Tier::Bundled && &*self.id == id
    }

    /// Whether this half is either the bundled built-in plugin `id` or an explicit user-trusted
    /// `plugins-override/<id>` replacement.
    pub fn is_builtin_or_override(&self, id: &str) -> bool {
        matches!(
            self.tier,
            crate::plugin_host::Tier::Bundled | crate::plugin_host::Tier::Override
        ) && &*self.id == id
    }

    /// Whether this half is permitted to use `cap` (fail-closed default-deny on `User`/`Package`).
    #[inline]
    pub fn allows(&self, cap: Capability) -> bool {
        capabilities::allows(self.tier, self.capabilities.get(), cap)
    }

    /// Fails closed with a descriptive JS runtime error unless this half is allowed `cap`.
    pub fn require(&self, cap: Capability, api: &str) -> Result<(), JsError> {
        if self.allows(cap) {
            Ok(())
        } else {
            Err(JsError::runtime(denied_error(&self.id, api, cap)))
        }
    }

    /// Fails closed unless this half belongs to a built-in/dev/override tier.
    pub fn require_builtin_tier(&self, api: &str) -> Result<(), JsError> {
        if is_privileged_tier(self.tier) {
            Ok(())
        } else {
            Err(JsError::runtime(builtin_only_error(&self.id, api)))
        }
    }

    /// Refreshes effective capabilities from an updated `manifest`.
    pub fn set_capabilities(&self, manifest: &Manifest) {
        self.capabilities.set(CapabilitySet::from_manifest(manifest, self.tier));
    }

    /// Effective options JSON object for `ctx.options` and `App.PluginOptions()`: merges cached
    /// `opencode.json` / `/api/config` options with any package-supplied options on this half.
    pub fn resolved_options(&self) -> serde_json::Value {
        let mut merged = match crate::plugin_host::services::app_meta::plugin_options(&self.id) {
            serde_json::Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        if let serde_json::Value::Object(extra) = self.options.borrow().as_ref() {
            for (k, v) in extra {
                merged.insert(k.clone(), v.clone());
            }
        }
        serde_json::Value::Object(merged)
    }

    /// Retains `Store.Value` defaults belonging only to `keep_vm`, shrinking excess capacity.
    pub fn retain_store_defaults(&self, keep_vm: Option<u64>) {
        let mut defaults = self.store_defaults.borrow_mut();
        match keep_vm {
            Some(vm) => {
                defaults.retain(|v, map| *v == vm && !map.is_empty());
                if defaults.is_empty() {
                    defaults.shrink_to_fit();
                } else if defaults.capacity() > defaults.len().saturating_mul(2).max(4) {
                    let len = defaults.len();
                    defaults.shrink_to(len);
                }
            }
            None => {
                defaults.clear();
                defaults.shrink_to_fit();
            }
        }
    }

    /// Takes what VM `vm` contributed, if its setup is the one that ran last. Forgets the
    /// signals, events and cached values of the VM it replaces.
    pub fn adopt(&self, vm: Option<u64>) -> bool {
        let made = self.made.borrow_mut().take();
        match (made, vm) {
            (Some((made_by, contribs)), Some(vm)) if made_by == vm => {
                self.adopted_vm.set(Some(vm));
                *self.contribs.borrow_mut() = contribs;
                self.signals.borrow_mut().retain(|v, map| *v == vm && !map.is_empty());
                self.retain_store_defaults(Some(vm));
                self.composer_text_vms.borrow_mut().retain(|&v| v == vm);
                self.contract_signal_listeners
                    .borrow_mut()
                    .retain(|(v, _)| *v == vm);
                self.recompute_signal_mask(Some(vm));
                self.events.borrow_mut().retain(|(v, _, _, _)| *v == vm);
                self.fire.borrow_mut().retain(|v, _| *v == vm);
                self.in_flight_async.borrow_mut().retain(|v, _| *v == vm);
                self.hot_save.borrow_mut().take_if(|f| f.vm_id() != vm);
                self.hot_load.borrow_mut().take_if(|f| f.vm_id() != vm);
                self.resources.borrow_mut().retain(|_, r| r.reset_for_adopt());
                self.reads.borrow_mut().clear();
                crate::plugin_host::services::timeline::invalidate_reader_cache();
                self.failed.borrow_mut().clear();
                self.empty.borrow_mut().clear();
                self.epoch.set(self.epoch.get() + 1);
                crate::plugin_host::bump_signal_epoch();
                crate::plugin_host::contrib::bump();
                true
            }
            (Some((failed_vm, _)), _) if Some(failed_vm) != self.adopted_vm.get() => {
                let mut defaults = self.store_defaults.borrow_mut();
                defaults.remove(&failed_vm);
                if defaults.is_empty() {
                    defaults.shrink_to_fit();
                }
                false
            }
            _ => false,
        }
    }

    /// Releases all VM-bound GC roots, cached reads, and signal/event tables when this half's VM
    /// stops, sleeps, or disposes. Preserves dormant/static identity metadata (`id`, `kind`,
    /// `tier`, `capabilities`, `options`, `provenance`, `token`, `owns_redraw`, `catalogs`,
    /// monotonic resource counters, and broadcast sequence watermarks) so sleeping plugins wake
    /// cleanly without retaining dead VM roots.
    pub fn clear_stopped_vm(&self) {
        self.adopted_vm.set(None);
        self.made.borrow_mut().take();
        *self.contribs.borrow_mut() = Contribs::default();
        {
            let mut signals = self.signals.borrow_mut();
            signals.clear();
            signals.shrink_to_fit();
        }
        self.signal_mask.set(0);
        {
            let mut vms = self.composer_text_vms.borrow_mut();
            vms.clear();
            vms.shrink_to_fit();
        }
        {
            let mut list = self.contract_signal_listeners.borrow_mut();
            list.clear();
            list.shrink_to_fit();
        }
        {
            let mut events = self.events.borrow_mut();
            events.clear();
            events.shrink_to_fit();
        }
        {
            let mut fire = self.fire.borrow_mut();
            fire.clear();
            fire.shrink_to_fit();
        }
        {
            let mut in_flight = self.in_flight_async.borrow_mut();
            in_flight.clear();
            in_flight.shrink_to_fit();
        }
        self.hot_save.borrow_mut().take();
        self.hot_load.borrow_mut().take();
        {
            let mut resources = self.resources.borrow_mut();
            resources.clear();
            resources.shrink_to_fit();
        }
        {
            let mut reads = self.reads.borrow_mut();
            reads.clear();
            reads.shrink_to_fit();
        }
        {
            let mut seen = self.seen.borrow_mut();
            seen.clear();
            seen.shrink_to_fit();
        }
        self.retain_store_defaults(None);
        self.sessions_read.set(None);
        {
            let mut failed = self.failed.borrow_mut();
            failed.clear();
            failed.shrink_to_fit();
        }
        {
            let mut empty = self.empty.borrow_mut();
            empty.clear();
            empty.shrink_to_fit();
        }
        crate::plugin_host::services::timeline::invalidate_reader_cache();
        crate::plugin_host::bump_signal_epoch();
    }
}

/// One plugin in this window.
pub struct Plugin {
    pub manifest: Manifest,
    pub origin: Origin,
    pub tier: Tier,
    pub life: Life,
    pub trust: Trust,
    pub hot: Hot,
    pub half: Rc<Half>,
    /// Optional precompiled module bundle prepared by batch cold boot (`boot::adopt`), consumed
    /// once on start and cleared on reload so disk reloads always recompile fresh.
    pub precompiled: Option<super::engine::ErasedCompiled>,
}

impl Plugin {
    pub fn running(&self) -> bool {
        self.life.running()
    }

    /// The window half's script, while it has one.
    pub fn script(&self) -> Option<&dyn LiveVm> {
        self.life.script()
    }

    /// Live VM heap usage in bytes split as `(window_half, app_half)`.
    pub fn memory_bytes_split(&self) -> (usize, usize) {
        let window = self.script().map_or(0, LiveVm::memory);
        let app: usize = super::app_half::each(|a| {
            (&*a.half.id == self.manifest.id.as_str()).then(|| a.script.memory())
        })
        .into_iter()
        .sum();
        (window, app)
    }

    /// Live VM heap usage in bytes across this plugin's window half and app half (`0` when neither
    /// half has a running script).
    pub fn memory_bytes(&self) -> usize {
        let (window, app) = self.memory_bytes_split();
        window + app
    }

    /// The window half's script when `half.contribs` belongs to its current VM, preventing
    /// cross-VM `JsFn` calls if a VM swap has not been adopted yet.
    pub fn adopted_script(&self) -> Option<&dyn LiveVm> {
        let script = self.script()?;
        (self.half.adopted_vm.get() == script.vm_id()).then_some(script)
    }

    /// Validates the candidate `plugin.toml` and ID for a folder snapshot, then atomically
    /// adopts `files`, `manifest`, and `half.capabilities` together (leaving the current
    /// snapshot untouched on error).
    pub fn adopt_dir_snapshot(
        &mut self,
        files: Arc<[(String, String)]>,
        manifest: Option<Manifest>,
    ) -> Result<(), String> {
        let dir = match &self.origin {
            Origin::Dir { dir, .. } => dir.clone(),
            Origin::Embedded { .. } => return Ok(()),
        };
        #[cfg(not(target_arch = "wasm32"))]
        let next_manifest = match manifest {
            Some(m) => {
                if m.id != self.manifest.id {
                    return Err(format!(
                        "plugin.toml: id changed from {:?} to {:?} (restart to load under a new id)",
                        self.manifest.id, m.id
                    ));
                }
                m
            }
            None => opencode_plugin_runtime::hot::parse_manifest_from_files(
                &files,
                Some(&self.manifest.id),
            )?,
        };
        #[cfg(target_arch = "wasm32")]
        let next_manifest = manifest.unwrap_or_else(|| self.manifest.clone());
        self.origin = Origin::Dir { dir, files };
        self.half.set_capabilities(&next_manifest);
        self.manifest = next_manifest;
        Ok(())
    }
}

/// Resolves the live plugin half that originated a `Server.Resource` fetch, matching both
/// plugin id and monotonic `instance_id` so completions never cross halves or stale reloads.
pub(in crate::plugin_host) fn resource_half(
    app: &crate::App,
    plugin: &str,
    origin: ResourceOrigin,
) -> Option<Rc<Half>> {
    let half = if origin.window {
        rune::Tracked::untracked(&app.plugins).half(plugin).cloned()
    } else {
        super::app_half::find(plugin).map(|a| a.half.clone())
    }?;
    (half.instance_id == origin.instance_id).then_some(half)
}

/// Drops a matching `Ticket::Loading` entry instead of recording `Ticket::Failed` when a connect,
/// reconnect, or cache teardown occurred while the fetch was in flight.
pub(in crate::plugin_host) fn drop_stale_failed_resource(
    app: &crate::App,
    half: &Half,
    map: &mut HashMap<String, Resource>,
    key: &str,
    attempt: u64,
    started_gen: u64,
) -> bool {
    let server = key.split_once('\n').map_or(key, |(s, _)| s);
    if started_gen == resource_recovery_gen(server) {
        return false;
    }
    let matches_attempt = map
        .get(key)
        .is_some_and(|r| matches!(r.ticket, Ticket::Loading { attempt: a, .. } if a == attempt));
    if !matches_attempt {
        return false;
    }
    map.remove(key);
    half.epoch.set(half.epoch.get().wrapping_add(1));
    crate::plugin_host::bump_all_scopes();
    super::poll_state::mark_dirty(app);
    true
}

/// Drops cached `Server.Resource` entries scoped to `server` (only `Ticket::Failed` entries when
/// `failed_only` is `true`), returning `true` if any entry was removed.
pub(crate) fn clear_server_resources(
    app: &crate::App,
    server: &opencode_kit::servers::ServerKey,
    failed_only: bool,
) -> bool {
    let srv = server.as_str();
    {
        let mut gens = SERVER_RECOVERY_GEN.lock().unwrap_or_else(PoisonError::into_inner);
        if failed_only {
            let next = NEXT_RECOVERY_GEN.fetch_add(1, Ordering::Relaxed);
            if let Some(slot) = gens.get_mut(srv) {
                *slot = next;
            } else {
                gens.insert(srv.to_owned(), next);
            }
        } else {
            gens.remove(srv);
        }
    }
    let prefix = format!("{server}\n");
    let drop_from = |half: &Half| -> bool {
        let Ok(mut resources) = half.resources.try_borrow_mut() else {
            return false;
        };
        let before = resources.len();
        resources.retain(|key, res| {
            !key.starts_with(&prefix) || (failed_only && !matches!(res.ticket, Ticket::Failed { .. }))
        });
        if resources.len() != before {
            half.epoch.set(half.epoch.get().wrapping_add(1));
            true
        } else {
            false
        }
    };
    let mut cleared = false;
    for p in &rune::Tracked::untracked(&app.plugins).list {
        cleared |= drop_from(&p.half);
    }
    let halves = super::app_half::each(|a| Some(a.half.clone()));
    for half in &halves {
        cleared |= drop_from(half);
    }
    if cleared {
        crate::plugin_host::bump_all_scopes();
        super::poll_state::mark_dirty(app);
    }
    cleared
}

/// Drops cached failed `Server.Resource` entries for `server` so the next render retries them.
pub(crate) fn retry_failed_resources(
    app: &crate::App,
    server: &opencode_kit::servers::ServerKey,
) -> bool {
    clear_server_resources(app, server, true)
}
