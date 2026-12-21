//! Lazy `wasm32` loader for `themes.json` (~332 KiB).
//!
//! Frame 1 paints the default `oc-2` theme immediately from `palette::default_oc2`'s pre-parsed
//! RGBA tables without fetching `themes.json`, while bundled non-default theme `(id, name)`
//! headers keep saved theme preferences and Settings › Appearance swatches intact. The full
//! `themes.json` catalog is fetched asynchronously on demand via an explicit state machine and
//! wakes the window once parsed. Under `cfg(rune_wasm_split)`, [`split_bridge`] also defers
//! `BUNDLED_HEADERS`, the fetch/parse pipeline, and token overlaying into `theme_catalog.wasm`.

use std::ops::Range;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use super::{AssetJson, DEFAULT, GENERATION, Head, Info, LIST, ThemeSource, Tokens};

const THEMES_URL: &str = "themes.json";
/// Upper bound on fetched `themes.json` bytes (~332 KiB in practice).
const MAX_THEMES_JSON_BYTES: u64 = 4 * 1024 * 1024;

/// Bundled non-default theme `(id, name)` headers in `themes.json` picker order so saved theme
/// preferences and the Appearance picker render immediately while tokens stay unloaded.
static BUNDLED_HEADERS: &[(&str, &str)] = &[
    ("alabaster", "Alabaster"), ("amoled", "AMOLED"), ("aura", "Aura"), ("ayu", "Ayu"),
    ("carbonfox", "Carbonfox"), ("catppuccin", "Catppuccin"), ("catppuccin-frappe", "Catppuccin Frappe"), ("catppuccin-macchiato", "Catppuccin Macchiato"),
    ("cobalt2", "Cobalt2"), ("cursor", "Cursor"), ("cyberdream", "Cyberdream"), ("dracula", "Dracula"),
    ("dune", "Dune"), ("eink", "E-Ink"), ("espresso", "Espresso"), ("everforest", "Everforest"),
    ("flexoki", "Flexoki"), ("github", "GitHub"), ("gruvbox", "Gruvbox"), ("kanagawa", "Kanagawa"),
    ("lucent-orng", "Lucent Orng"), ("material", "Material"), ("matrix", "Matrix"), ("mercury", "Mercury"),
    ("modus", "Modus"), ("monokai", "Monokai"), ("nightowl", "Night Owl"), ("nord", "Nord"),
    ("one-dark", "One Dark"), ("onedarkpro", "One Dark Pro"), ("orng", "Orng"), ("osaka-jade", "Osaka Jade"),
    ("oxocarbon", "Oxocarbon"), ("palenight", "Palenight"), ("poimandres", "Poimandres"), ("rosepine", "Rose Pine"),
    ("sakura", "Sakura"), ("shadesofpurple", "Shades of Purple"), ("solarized", "Solarized"), ("synthwave84", "Synthwave '84"),
    ("tokyonight", "Tokyonight"), ("vercel", "Vercel"), ("vesper", "Vesper"), ("vscode", "VS Code"),
    ("witchhazel", "Witch Hazel"), ("zenburn", "Zenburn"),
];

enum CatalogState { Unloaded, Loading, Ready(Arc<str>), Failed }

enum CatalogEvent {
    /// Passive lookup while rendering/resolving a theme id (never retries `Failed`).
    Request,
    /// Explicit user action (opening Appearance or switching to a non-default theme): retries once
    /// from `Failed` after a transient network error.
    Retry,
    Loaded { raw: Arc<str>, entries: Vec<Arc<Info>> },
    Failed,
}

enum CatalogEffect { None, Fetch, Publish(Vec<Arc<Info>>) }

fn step(state: &mut CatalogState, event: CatalogEvent) -> CatalogEffect {
    match (state, event) {
        (s @ CatalogState::Unloaded, CatalogEvent::Request | CatalogEvent::Retry)
        | (s @ CatalogState::Failed, CatalogEvent::Retry) => { *s = CatalogState::Loading; CatalogEffect::Fetch }
        (s @ CatalogState::Loading, CatalogEvent::Loaded { raw, entries }) => { *s = CatalogState::Ready(raw); CatalogEffect::Publish(entries) }
        (s @ CatalogState::Loading, CatalogEvent::Failed) => { *s = CatalogState::Failed; CatalogEffect::None }
        _ => CatalogEffect::None,
    }
}

enum WakeState { Unregistered, PendingBeforeRegister, Registered(rune::Waker) }
enum WakeEvent { Register(rune::Waker), Notify }

fn step_wake(state: &mut WakeState, event: WakeEvent) -> Option<rune::Waker> {
    match (std::mem::replace(state, WakeState::Unregistered), event) {
        (WakeState::Unregistered | WakeState::Registered(_), WakeEvent::Register(w)) => { *state = WakeState::Registered(w); None }
        (WakeState::PendingBeforeRegister, WakeEvent::Register(w)) => { let fire = w.clone(); *state = WakeState::Registered(w); Some(fire) }
        (WakeState::Unregistered | WakeState::PendingBeforeRegister, WakeEvent::Notify) => { *state = WakeState::PendingBeforeRegister; None }
        (WakeState::Registered(w), WakeEvent::Notify) => { let fire = w.clone(); *state = WakeState::Registered(w); Some(fire) }
    }
}

static CATALOG: Mutex<CatalogState> = Mutex::new(CatalogState::Unloaded);
static WAKE: Mutex<WakeState> = Mutex::new(WakeState::Unregistered);

fn default_oc2_tokens() -> Tokens {
    Tokens::Asset { json: AssetJson::Static(crate::palette::default_oc2::oc2_json()), read: RwLock::new(None) }
}

pub(super) fn initial_desktop() -> Vec<Arc<Info>> {
    std::iter::once(Arc::new(Info { id: DEFAULT.into(), name: "OpenCode".into(), source: ThemeSource::Bundled, tokens: default_oc2_tokens() }))
        .chain(BUNDLED_HEADERS.iter().map(|&(id, name)| Arc::new(Info { id: id.into(), name: name.into(), source: ThemeSource::Bundled, tokens: Tokens::Pending })))
        .collect()
}

pub(super) fn raw_bytes() -> usize {
    CATALOG.try_lock().ok().map_or(0, |s| match &*s {
        CatalogState::Ready(raw) => raw.len(),
        CatalogState::Unloaded | CatalogState::Loading | CatalogState::Failed => 0,
    })
}

fn dispatch_wake(event: WakeEvent) {
    let fire = step_wake(&mut WAKE.lock().unwrap_or_else(PoisonError::into_inner), event);
    if let Some(w) = fire { w(); }
}
pub(super) fn register_waker(waker: rune::Waker) { dispatch_wake(WakeEvent::Register(waker)); }
fn wake_ui() { dispatch_wake(WakeEvent::Notify); }

pub(super) fn ensure_loaded() {
    #[cfg(rune_wasm_split)]
    { split_bridge::ensure_loaded(); }
    #[cfg(not(rune_wasm_split))]
    { ensure_loaded_impl(); }
}

pub(super) fn retry_load() {
    #[cfg(rune_wasm_split)]
    { split_bridge::retry_load(); }
    #[cfg(not(rune_wasm_split))]
    { retry_load_impl(); }
}

fn trigger_fetch(event: CatalogEvent) {
    let effect = step(&mut CATALOG.lock().unwrap_or_else(PoisonError::into_inner), event);
    if matches!(effect, CatalogEffect::Fetch) { spawn_fetch(); }
}
fn ensure_loaded_impl() { trigger_fetch(CatalogEvent::Request); }
fn retry_load_impl() { trigger_fetch(CatalogEvent::Retry); }

fn spawn_fetch() {
    let started = opencode_kit::async_task::spawn_async_background("web-themes", async move {
        let fetched = opencode_kit::client::Server::anonymous("")
            .get_bytes_with_limit(THEMES_URL, MAX_THEMES_JSON_BYTES)
            .await
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|text| {
                let raw: Arc<str> = Arc::from(text);
                Some((Arc::clone(&raw), parse_fetched(raw)?))
            });
        let event = fetched.map_or(CatalogEvent::Failed, |(raw, entries)| CatalogEvent::Loaded { raw, entries });
        let effect = step(&mut CATALOG.lock().unwrap_or_else(PoisonError::into_inner), event);
        if let CatalogEffect::Publish(entries) = effect {
            apply_loaded_catalog(entries);
            GENERATION.fetch_add(1, Ordering::Release);
            crate::palette::prune_stale();
            wake_ui();
        }
    });
    if started.is_err() {
        drop(step(&mut CATALOG.lock().unwrap_or_else(PoisonError::into_inner), CatalogEvent::Failed));
    }
}

fn skip_ws(s: &str, pos: usize) -> Option<usize> {
    let tail = s.get(pos..)?;
    Some(pos + (tail.len() - tail.trim_start().len()))
}

fn parse_fetched(raw: Arc<str>) -> Option<Vec<Arc<Info>>> {
    let s: &str = raw.as_ref();
    let mut pos = s.len() - s.trim_start().strip_prefix('[')?.len();
    let mut list: Vec<(Head, Range<usize>)> = Vec::new();
    loop {
        pos = skip_ws(s, pos)?;
        let rest = s.get(pos..)?;
        if let Some(after_close) = rest.strip_prefix(']') {
            if !after_close.trim().is_empty() { return None; }
            break;
        }
        if rest.is_empty() { return None; }
        if !list.is_empty() {
            pos = skip_ws(s, s.len() - rest.strip_prefix(',')?.len())?;
        }
        let mut one = serde_json::Deserializer::from_str(s.get(pos..)?).into_iter::<Head>();
        let Some(Ok(head)) = one.next() else { return None };
        let len = one.byte_offset();
        let end = pos.checked_add(len)?;
        if len == 0 || s.get(pos..end).is_none() { return None; }
        list.push((head, pos..end));
        pos = end;
    }
    if list.is_empty() { return None; }
    let asset = |range| Tokens::Asset { json: AssetJson::Fetched { raw: Arc::clone(&raw), range }, read: RwLock::new(None) };
    let default = list.iter().find(|(h, _)| h.id == DEFAULT).map_or_else(default_oc2_tokens, |(_, range)| asset(range.clone()));
    Some(
        std::iter::once(Arc::new(Info { id: DEFAULT.into(), name: "OpenCode".into(), source: ThemeSource::Bundled, tokens: default }))
            .chain(list.into_iter().filter(|(h, _)| h.id != DEFAULT).map(|(h, range)| Arc::new(Info { id: h.id, name: h.name, source: ThemeSource::Bundled, tokens: asset(range) })))
            .collect(),
    )
}

fn apply_loaded_catalog(loaded: Vec<Arc<Info>>) {
    let prev = {
        let mut guard = LIST.write().unwrap_or_else(PoisonError::into_inner);
        let existing = guard.as_deref();
        let mut merged: Vec<Arc<Info>> = Vec::with_capacity(loaded.len() + existing.map_or(0, <[Arc<Info>]>::len));
        for info in loaded {
            let pick = existing
                .and_then(|cur| cur.iter().find(|t| t.id == info.id && matches!(t.tokens, Tokens::Given(_))))
                .map_or(info, Arc::clone);
            merged.push(pick);
        }
        if let Some(cur) = existing {
            for info in cur {
                if !merged.iter().any(|m| m.id == info.id) { merged.push(Arc::clone(info)); }
            }
        }
        guard.replace(Arc::from(merged.into_boxed_slice()))
    };
    drop(prev);
}

/// Safe hook table, load handshake, and pre-load replay buffer for `#[rune::split("theme_catalog")]`.
#[cfg(rune_wasm_split)]
pub mod split_bridge {
    use std::cell::Cell;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
    use serde_json::Value;
    use super::super::{
        ACTIVE, CONTRAST, DEFAULT, GENERATION, Info, PluginThemeEntry, ThemeEntry, ThemeSource,
        TokenMaps, Tokens, all_impl, base_theme_value_impl, contrast_impl, default_palette_bytes,
        estimated_bytes_impl, index_impl, is_bundled_impl, json_impl, prune_except_active_impl,
        prune_except_impl, prune_inactive_on_rest_impl, register_impl, set_active_impl,
        sync_custom_themes_impl, sync_plugin_themes_impl, token_map_bytes, unregister_plugin_impl,
        value_for_mode_impl,
    };

    #[derive(Clone, Copy)]
    struct ThemeCatalogHooks {
        is_bundled: fn(&str) -> bool, all: fn() -> Arc<[Arc<Info>]>,
        info_token: for<'a> fn(&'a Info, bool, &str) -> Option<&'a str>,
        register: fn(&str, &str, TokenMaps), unregister_plugin: fn(&str),
        sync_plugin_themes: fn(Vec<PluginThemeEntry>), sync_custom_themes: fn(Vec<ThemeEntry>) -> bool,
        ensure_loaded: fn(), retry_load: fn(), index: fn(&str) -> usize, set_active: fn(&str),
        prune_inactive_on_rest: fn(), prune_except: fn(&str), prune_except_active: fn(),
        base_theme_value: fn() -> Option<&'static Value>, value_for_mode: fn(usize, bool) -> Option<Value>,
        json: fn(usize, &str) -> Option<String>, contrast: fn(&rune::SystemContrast) -> &'static str,
        estimated_bytes: fn() -> usize,
    }

    /// Explicit handshake mirrored with `opencode-desktop`'s `HookSplitDriver`.
    /// Invariant: `Requested { retry: true }` is entered strictly from `Failed { stale: false }`.
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum Handshake { #[default] Idle, Requested { retry: bool }, Claimed, Failed { stale: bool }, Ready }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PendingSync { Plugin, Custom }

    enum PendingOp {
        Register { id: String, name: String, tokens: TokenMaps },
        Sync(PendingSync, Vec<ThemeEntry>),
        UnregisterPlugin(String),
    }

    struct Pending {
        active: Option<String>, contrast: Option<rune::SystemContrast>, ops: Vec<PendingOp>,
        fetch: bool, retry_fetch: bool, deferred_read: bool,
    }

    impl Pending {
        const fn new() -> Self {
            Self { active: None, contrast: None, ops: Vec::new(), fetch: false, retry_fetch: false, deferred_read: false }
        }
        fn is_empty(&self) -> bool {
            self.active.is_none() && self.contrast.is_none() && self.ops.is_empty()
                && !self.fetch && !self.retry_fetch && !self.deferred_read
        }
        fn take(&mut self) -> Self { std::mem::replace(self, Self::new()) }
    }

    static HOOKS: OnceLock<ThemeCatalogHooks> = OnceLock::new();
    static HOST_WAKE: OnceLock<fn()> = OnceLock::new();
    static PENDING: Mutex<Pending> = Mutex::new(Pending::new());
    static DEFAULT_ONLY: OnceLock<Arc<[Arc<Info>]>> = OnceLock::new();
    thread_local! {
        static HANDSHAKE: Cell<Handshake> = const { Cell::new(Handshake::Idle) };
        static HAS_PENDING_ACTIVE: Cell<bool> = const { Cell::new(false) };
    }

    fn lock_pending() -> MutexGuard<'static, Pending> { PENDING.lock().unwrap_or_else(PoisonError::into_inner) }
    fn is_stale() -> bool { HANDSHAKE.get() == Handshake::Failed { stale: true } }
    fn is_plugin_sync(op: &PendingOp) -> bool { matches!(op, PendingOp::Sync(PendingSync::Plugin, _)) }
    fn has_register(ops: &[PendingOp]) -> bool { ops.iter().any(|op| matches!(op, PendingOp::Register { .. })) }

    fn request(retry: bool) {
        if HOOKS.get().is_some() { return; }
        let wake = match (HANDSHAKE.get(), retry) {
            (Handshake::Idle, _) => { HANDSHAKE.set(Handshake::Requested { retry: false }); true }
            (Handshake::Failed { stale: false }, true) => { HANDSHAKE.set(Handshake::Requested { retry: true }); true }
            _ => false,
        };
        if wake && let Some(&trigger) = HOST_WAKE.get() { trigger(); }
    }

    fn release_if_empty(empty: bool) {
        if !empty { return; }
        match HANDSHAKE.get() {
            Handshake::Requested { retry: false } => HANDSHAKE.set(Handshake::Idle),
            Handshake::Requested { retry: true } => HANDSHAKE.set(Handshake::Failed { stale: false }),
            _ => {}
        }
    }

    /// Registers the host loader wake trigger once before Frame 0.
    pub fn register_host(wake: fn()) { let _set = HOST_WAKE.set(wake); }
    /// Returns `true` when an initial load or retry is awaiting `HookSplitDriver`.
    pub fn has_request() -> bool { matches!(HANDSHAKE.get(), Handshake::Requested { .. }) }

    /// Drains and returns `(load_requested, retry_requested)` for `HookSplitDriver`.
    pub fn take_requests() -> (bool, bool) {
        match HANDSHAKE.get() {
            Handshake::Requested { retry } => { HANDSHAKE.set(Handshake::Claimed); (true, retry) }
            _ => (false, false),
        }
    }

    /// Records that `HookSplitDriver` has started loading or retrying `theme_catalog`.
    pub fn set_loading() {
        if matches!(HANDSHAKE.get(), Handshake::Idle | Handshake::Requested { .. } | Handshake::Failed { stale: false }) {
            HANDSHAKE.set(Handshake::Claimed);
        }
    }

    /// Records a terminal (`stale = true`) or retryable (`stale = false`) chunk load failure.
    pub fn set_failed(stale: bool) {
        if HOOKS.get().is_some() { return; }
        HANDSHAKE.set(Handshake::Failed { stale });
        if stale {
            HAS_PENDING_ACTIVE.set(false);
            let dropped = lock_pending().take();
            drop(dropped);
        }
    }

    /// Installs the deferred hook table and replays queued mutations in order.
    /// Returns `true` when any replayed state or deferred read requires an instant repaint.
    pub fn install_hooks() -> bool {
        if HOOKS.get().is_some() { return false; }
        let _installed = HOOKS.get_or_init(|| ThemeCatalogHooks {
            is_bundled: is_bundled_impl, all: all_impl, info_token: Info::token_impl,
            register: register_impl, sync_plugin_themes: sync_plugin_themes_impl,
            sync_custom_themes: sync_custom_themes_impl, unregister_plugin: unregister_plugin_impl,
            ensure_loaded: super::ensure_loaded_impl, retry_load: super::retry_load_impl,
            index: index_impl, set_active: set_active_impl,
            prune_inactive_on_rest: prune_inactive_on_rest_impl, prune_except: prune_except_impl,
            prune_except_active: prune_except_active_impl, base_theme_value: base_theme_value_impl,
            value_for_mode: value_for_mode_impl, json: json_impl, contrast: contrast_impl,
            estimated_bytes: estimated_bytes_impl,
        });
        HANDSHAKE.set(Handshake::Ready);
        HAS_PENDING_ACTIVE.set(false);
        let pending = lock_pending().take();
        if pending.is_empty() { return false; }
        let gen_before = GENERATION.load(Ordering::Acquire);
        let active_before = ACTIVE.with(Cell::get);
        for op in pending.ops {
            match op {
                PendingOp::Register { id, name, tokens } => register_impl(&id, &name, tokens),
                PendingOp::Sync(PendingSync::Plugin, entries) => sync_plugin_themes_impl(entries),
                PendingOp::Sync(PendingSync::Custom, entries) => { let _changed = sync_custom_themes_impl(entries); }
                PendingOp::UnregisterPlugin(plugin_id) => unregister_plugin_impl(&plugin_id),
            }
        }
        if let Some(c) = pending.contrast { let _id = contrast_impl(&c); }
        if pending.retry_fetch { super::retry_load_impl(); } else if pending.fetch { super::ensure_loaded_impl(); }
        if let Some(id) = pending.active { set_active_impl(&id); }
        let gen_changed = GENERATION.load(Ordering::Acquire) != gen_before;
        let needs_repaint = pending.deferred_read || ACTIVE.with(Cell::get) != active_before || gen_changed;
        if needs_repaint && !gen_changed {
            GENERATION.fetch_add(1, Ordering::Release);
            crate::palette::prune_stale();
        }
        needs_repaint
    }

    fn defer_read() {
        if !is_stale() { lock_pending().deferred_read = true; request(false); }
    }

    fn defer_load(retry: bool) {
        if is_stale() { return; }
        { let mut p = lock_pending(); if retry { p.retry_fetch = true; } else { p.fetch = true; } }
        request(retry);
    }

    fn defer_sync(kind: PendingSync, entries: Vec<ThemeEntry>) {
        if is_stale() { return; }
        let (should_request, empty) = {
            let mut p = lock_pending();
            let same = |op: &PendingOp| matches!(op, PendingOp::Sync(k, _) if *k == kind);
            if entries.is_empty() && !p.ops.iter().any(same) { return; }
            if has_register(&p.ops) {
                p.ops.push(PendingOp::Sync(kind, entries));
            } else {
                while p.ops.last().is_some_and(|op| same(op) || (kind == PendingSync::Plugin && matches!(op, PendingOp::UnregisterPlugin(_)))) {
                    p.ops.pop();
                }
                if !entries.is_empty() || p.ops.iter().any(same) { p.ops.push(PendingOp::Sync(kind, entries)); }
            }
            (!p.ops.is_empty(), p.is_empty())
        };
        if should_request { request(false); } else { release_if_empty(empty); }
    }

    fn default_only_list() -> Arc<[Arc<Info>]> {
        Arc::clone(DEFAULT_ONLY.get_or_init(|| Arc::<[Arc<Info>]>::from([Arc::new(Info {
            id: DEFAULT.into(), name: "OpenCode".into(), source: ThemeSource::Bundled, tokens: Tokens::Pending,
        })])))
    }

    pub(in crate::themes) fn is_bundled(id: &str) -> bool {
        if id == DEFAULT { return true; }
        if id.is_empty() { return false; }
        // Sole `wasm32` caller (`appearance::may_need_custom_themes`) only guards a no-op disk scan
        // (`custom_themes::ensure_initial_loaded`); saved ids are validated syntactically first.
        HOOKS.get().is_some_and(|h| (h.is_bundled)(id))
    }

    pub(in crate::themes) fn all() -> Arc<[Arc<Info>]> { if let Some(h) = HOOKS.get() { return (h.all)(); } defer_read(); default_only_list() }
    pub(in crate::themes) fn info_token<'a>(info: &'a Info, dark: bool, key: &str) -> Option<&'a str> { if let Some(h) = HOOKS.get() { return (h.info_token)(info, dark, key); } defer_read(); None }

    pub(in crate::themes) fn register(id: &str, name: &str, tokens: TokenMaps) {
        if let Some(h) = HOOKS.get() { (h.register)(id, name, tokens); return; }
        if is_stale() { return; }
        // Never coalesce `register`: `register_impl` skips matching `(name, tokens)` without
        // promoting `ThemeSource::Plugin` to `Host`, so `B -> A` must replay both writes in order.
        lock_pending().ops.push(PendingOp::Register { id: id.to_owned(), name: name.to_owned(), tokens });
        request(false);
    }

    pub(in crate::themes) fn sync_plugin_themes(entries: Vec<PluginThemeEntry>) { if let Some(h) = HOOKS.get() { (h.sync_plugin_themes)(entries); return; } defer_sync(PendingSync::Plugin, entries); }
    pub(in crate::themes) fn sync_custom_themes(entries: Vec<ThemeEntry>) -> bool { if let Some(h) = HOOKS.get() { return (h.sync_custom_themes)(entries); } defer_sync(PendingSync::Custom, entries); false }

    pub(in crate::themes) fn unregister_plugin(plugin_id: &str) {
        if let Some(h) = HOOKS.get() { (h.unregister_plugin)(plugin_id); return; }
        if is_stale() { return; }
        let empty = {
            let mut p = lock_pending();
            if !p.ops.iter().any(is_plugin_sync) { return; }
            let can_coalesce = !has_register(&p.ops);
            let empty_tail = if can_coalesce && let Some(PendingOp::Sync(PendingSync::Plugin, entries)) = p.ops.last_mut() {
                let list: &mut Vec<PluginThemeEntry> = entries;
                list.retain(|(id, _, _)| !id.strip_prefix(plugin_id).is_some_and(|r| r.starts_with(':')));
                list.is_empty()
            } else {
                p.ops.push(PendingOp::UnregisterPlugin(plugin_id.to_owned()));
                false
            };
            if empty_tail && !p.ops[..p.ops.len().saturating_sub(1)].iter().any(is_plugin_sync) {
                p.ops.pop();
            }
            p.is_empty()
        };
        release_if_empty(empty);
    }

    pub(in crate::themes) fn index(id: &str) -> usize {
        if id.is_empty() || id == DEFAULT { return 0; }
        if let Some(h) = HOOKS.get() { return (h.index)(id); }
        if !is_stale() {
            { let mut p = lock_pending(); p.deferred_read = true; if !id.contains(':') { p.fetch = true; } }
            request(false);
        }
        0
    }

    pub(in crate::themes) fn set_active(id: &str) {
        if let Some(h) = HOOKS.get() { (h.set_active)(id); return; }
        if id.is_empty() || id == DEFAULT {
            if HAS_PENDING_ACTIVE.replace(false) {
                let empty = { let mut p = lock_pending(); p.active = None; p.is_empty() };
                release_if_empty(empty);
            }
            return;
        }
        if is_stale() { return; }
        let changed = {
            let mut p = lock_pending();
            let diff = p.active.as_deref() != Some(id);
            if diff { p.active = Some(id.to_owned()); }
            diff
        };
        HAS_PENDING_ACTIVE.set(true);
        request(changed);
    }

    pub(in crate::themes) fn contrast(c: &rune::SystemContrast) -> &'static str {
        if let Some(h) = HOOKS.get() { return (h.contrast)(c); }
        if !is_stale() {
            let changed = {
                let mut p = lock_pending();
                let diff = p.contrast.as_ref() != Some(c);
                if diff { p.contrast = Some(*c); }
                diff
            };
            request(changed);
        }
        CONTRAST
    }

    pub(in crate::themes) fn ensure_loaded() { if let Some(h) = HOOKS.get() { (h.ensure_loaded)(); } else { defer_load(false); } }
    pub(in crate::themes) fn retry_load() { if let Some(h) = HOOKS.get() { (h.retry_load)(); } else { defer_load(true); } }
    pub(in crate::themes) fn loaded_len() -> usize { HOOKS.get().map_or(0, |h| (h.all)().len()) }
    pub(in crate::themes) fn prune_inactive_on_rest() { if let Some(h) = HOOKS.get() { (h.prune_inactive_on_rest)(); } }
    pub(in crate::themes) fn prune_except(id: &str) { if let Some(h) = HOOKS.get() { (h.prune_except)(id); } }
    pub(in crate::themes) fn prune_except_active() { if let Some(h) = HOOKS.get() { (h.prune_except_active)(); } }
    pub(in crate::themes) fn base_theme_value() -> Option<&'static Value> { if let Some(h) = HOOKS.get() { return (h.base_theme_value)(); } defer_read(); None }
    pub(in crate::themes) fn value_for_mode(i: usize, dark: bool) -> Option<Value> { if let Some(h) = HOOKS.get() { return (h.value_for_mode)(i, dark); } defer_read(); None }
    pub(in crate::themes) fn json(i: usize, base: &str) -> Option<String> { if let Some(h) = HOOKS.get() { return (h.json)(i, base); } defer_read(); None }
    fn maps_bytes(tokens: &TokenMaps) -> usize {
        token_map_bytes(&tokens[0]).saturating_add(token_map_bytes(&tokens[1]))
    }

    fn default_only_bytes() -> usize {
        let Some(list) = DEFAULT_ONLY.get() else { return 0 };
        list.iter().fold(list.len().saturating_mul(size_of::<Arc<Info>>()), |acc, info| {
            acc.saturating_add(size_of::<Info>()).saturating_add(info.id.capacity()).saturating_add(info.name.capacity())
        })
    }

    fn pending_bytes() -> usize {
        let Ok(p) = PENDING.try_lock() else { return 0 };
        let base = p.active.as_ref().map_or(0, String::capacity)
            .saturating_add(p.ops.capacity().saturating_mul(size_of::<PendingOp>()));
        p.ops.iter().fold(base, |acc, op| acc.saturating_add(match op {
            PendingOp::Register { id, name, tokens } => id.capacity().saturating_add(name.capacity()).saturating_add(maps_bytes(tokens)),
            PendingOp::Sync(_, entries) => entries.iter().fold(
                entries.capacity().saturating_mul(size_of::<ThemeEntry>()),
                |sum, (id, name, tokens)| sum.saturating_add(id.capacity()).saturating_add(name.capacity()).saturating_add(maps_bytes(tokens)),
            ),
            PendingOp::UnregisterPlugin(plugin_id) => plugin_id.capacity(),
        }))
    }

    fn unloaded_bytes() -> usize { default_palette_bytes().saturating_add(pending_bytes()) }

    pub(in crate::themes) fn estimated_bytes() -> usize {
        HOOKS.get().map_or_else(unloaded_bytes, |h| (h.estimated_bytes)()).saturating_add(default_only_bytes())
    }
}
