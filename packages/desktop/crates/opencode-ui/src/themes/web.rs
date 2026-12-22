//! Lazy `wasm32` loader for `themes.json` (~332 KiB).
//!
//! Frame 1 paints the default `oc-2` theme immediately from `palette::default_oc2`'s pre-parsed
//! RGBA tables without fetching `themes.json`, while bundled non-default theme `(id, name)`
//! headers keep saved theme preferences and Settings › Appearance swatches intact. The full
//! `themes.json` catalog is fetched asynchronously on demand via an explicit state machine and
//! wakes the window once parsed. Under `cfg(rune_wasm_split)`, [`split_bridge`] keeps
//! `BUNDLED_HEADERS` eager for header/index lookups and defers the fetch/parse pipeline,
//! `default_oc2` JSON, contrast generation, and token overlaying into `theme_catalog.wasm`.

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

fn bundled_info_list(default_tokens: Tokens) -> Vec<Arc<Info>> {
    std::iter::once(Arc::new(Info { id: DEFAULT.into(), name: "OpenCode".into(), source: ThemeSource::Bundled, tokens: default_tokens }))
        .chain(BUNDLED_HEADERS.iter().map(|&(id, name)| Arc::new(Info { id: id.into(), name: name.into(), source: ThemeSource::Bundled, tokens: Tokens::Pending })))
        .collect()
}

pub(super) fn initial_desktop() -> Vec<Arc<Info>> { bundled_info_list(default_oc2_tokens()) }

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

const MAX_JSON_DEPTH: usize = 128;

#[derive(Clone, Copy)]
enum JsonContainer { Array, Object }

#[derive(Clone, Copy)]
enum SkipExpect { Value, AfterValue }

#[derive(Clone, Copy)]
enum ThemeField { Id, Name, Other }

fn skip_ws(bytes: &[u8], mut pos: usize) -> usize {
    while bytes.get(pos).is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n')) {
        pos += 1;
    }
    pos
}

/// Scans a double-quoted RFC 8259 string starting at `start`, returning
/// `(offset_after_closing_quote, contains_backslash_escape)`.
fn scan_string(bytes: &[u8], start: usize) -> Option<(usize, bool)> {
    if bytes.get(start) != Some(&b'"') { return None; }
    let mut i = start + 1;
    let mut escaped = false;
    while let Some(&b) = bytes.get(i) {
        if b == b'"' { return Some((i + 1, escaped)); }
        if b == b'\\' {
            escaped = true;
            let esc = *bytes.get(i + 1)?;
            if matches!(esc, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') {
                i += 2;
                continue;
            }
            if esc != b'u' || !bytes.get(i + 2..i + 6)?.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            i += 6;
            continue;
        }
        if b < 0x20 { return None; }
        i += 1;
    }
    None
}

fn decode_string(s: &str, start: usize, end: usize, escaped: bool) -> Option<String> {
    if escaped {
        serde_json::from_str(s.get(start..end)?).ok()
    } else {
        s.get(start + 1..end - 1).map(str::to_owned)
    }
}

fn skip_digits(bytes: &[u8], mut pos: usize) -> Option<usize> {
    if !bytes.get(pos).is_some_and(u8::is_ascii_digit) { return None; }
    while bytes.get(pos).is_some_and(u8::is_ascii_digit) { pos += 1; }
    Some(pos)
}

fn skip_number(bytes: &[u8], mut pos: usize) -> Option<usize> {
    if bytes.get(pos) == Some(&b'-') { pos += 1; }
    match bytes.get(pos).copied() {
        Some(b'0') => pos += 1,
        Some(b'1'..=b'9') => pos = skip_digits(bytes, pos)?,
        _ => return None,
    }
    if bytes.get(pos) == Some(&b'.') { pos = skip_digits(bytes, pos + 1)?; }
    if matches!(bytes.get(pos), Some(b'e' | b'E')) {
        pos += 1;
        if matches!(bytes.get(pos), Some(b'+' | b'-')) { pos += 1; }
        pos = skip_digits(bytes, pos)?;
    }
    Some(pos)
}

fn skip_object_key(bytes: &[u8], pos: usize) -> Option<usize> {
    let (after_key, _) = scan_string(bytes, pos)?;
    let colon = skip_ws(bytes, after_key);
    if bytes.get(colon) != Some(&b':') { return None; }
    Some(colon + 1)
}

/// Iteratively skips one RFC 8259 value inside a top-level theme object (depth starts at `1`),
/// enforcing `serde_json`'s 128-level container limit without recursion or heap allocation.
fn skip_value(bytes: &[u8], mut pos: usize) -> Option<usize> {
    const BASE_DEPTH: usize = 1;
    let mut stack = [JsonContainer::Array; MAX_JSON_DEPTH];
    let mut depth = BASE_DEPTH;
    let mut expect = SkipExpect::Value;
    loop {
        match expect {
            SkipExpect::Value => {
                pos = skip_ws(bytes, pos);
                match bytes.get(pos).copied()? {
                    b'"' => {
                        let (next, _) = scan_string(bytes, pos)?;
                        pos = next;
                        expect = SkipExpect::AfterValue;
                    }
                    b'{' => {
                        if depth >= MAX_JSON_DEPTH { return None; }
                        pos = skip_ws(bytes, pos + 1);
                        if bytes.get(pos) == Some(&b'}') {
                            pos += 1;
                            expect = SkipExpect::AfterValue;
                        } else {
                            stack[depth] = JsonContainer::Object;
                            depth += 1;
                            pos = skip_object_key(bytes, pos)?;
                        }
                    }
                    b'[' => {
                        if depth >= MAX_JSON_DEPTH { return None; }
                        pos = skip_ws(bytes, pos + 1);
                        if bytes.get(pos) == Some(&b']') {
                            pos += 1;
                            expect = SkipExpect::AfterValue;
                        } else {
                            stack[depth] = JsonContainer::Array;
                            depth += 1;
                        }
                    }
                    b't' => {
                        if bytes.get(pos..pos + 4) != Some(b"true".as_slice()) { return None; }
                        pos += 4;
                        expect = SkipExpect::AfterValue;
                    }
                    b'f' => {
                        if bytes.get(pos..pos + 5) != Some(b"false".as_slice()) { return None; }
                        pos += 5;
                        expect = SkipExpect::AfterValue;
                    }
                    b'n' => {
                        if bytes.get(pos..pos + 4) != Some(b"null".as_slice()) { return None; }
                        pos += 4;
                        expect = SkipExpect::AfterValue;
                    }
                    b'-' | b'0'..=b'9' => {
                        pos = skip_number(bytes, pos)?;
                        expect = SkipExpect::AfterValue;
                    }
                    _ => return None,
                }
            }
            SkipExpect::AfterValue => {
                if depth == BASE_DEPTH { return Some(pos); }
                pos = skip_ws(bytes, pos);
                match (stack[depth - 1], bytes.get(pos).copied()?) {
                    (JsonContainer::Array, b',') => { pos += 1; expect = SkipExpect::Value; }
                    (JsonContainer::Array, b']') | (JsonContainer::Object, b'}') => { depth -= 1; pos += 1; }
                    (JsonContainer::Object, b',') => {
                        pos = skip_object_key(bytes, skip_ws(bytes, pos + 1))?;
                        expect = SkipExpect::Value;
                    }
                    _ => return None,
                }
            }
        }
    }
}

/// Scans one theme object in `themes.json`, extracting `Head` (`id`, `name`) and rejecting missing
/// or duplicate `id`/`name` fields while skipping `light`/`dark` and other values in the same pass.
fn scan_theme_object(s: &str, bytes: &[u8], start: usize) -> Option<(Head, usize)> {
    if bytes.get(start) != Some(&b'{') { return None; }
    let mut pos = skip_ws(bytes, start + 1);
    if bytes.get(pos) == Some(&b'}') { return None; }
    let mut id: Option<String> = None;
    let mut name: Option<String> = None;
    loop {
        let (key_end, key_escaped) = scan_string(bytes, pos)?;
        let field = if key_escaped {
            match serde_json::from_str::<String>(s.get(pos..key_end)?).ok()?.as_str() {
                "id" => ThemeField::Id,
                "name" => ThemeField::Name,
                _ => ThemeField::Other,
            }
        } else {
            match bytes.get(pos + 1..key_end - 1)? {
                b"id" => ThemeField::Id,
                b"name" => ThemeField::Name,
                _ => ThemeField::Other,
            }
        };
        let colon = skip_ws(bytes, key_end);
        if bytes.get(colon) != Some(&b':') { return None; }
        pos = skip_ws(bytes, colon + 1);
        match field {
            ThemeField::Id => {
                if id.is_some() { return None; }
                let (val_end, val_escaped) = scan_string(bytes, pos)?;
                id = Some(decode_string(s, pos, val_end, val_escaped)?);
                pos = val_end;
            }
            ThemeField::Name => {
                if name.is_some() { return None; }
                let (val_end, val_escaped) = scan_string(bytes, pos)?;
                name = Some(decode_string(s, pos, val_end, val_escaped)?);
                pos = val_end;
            }
            ThemeField::Other => pos = skip_value(bytes, pos)?,
        }
        pos = skip_ws(bytes, pos);
        match bytes.get(pos).copied()? {
            b',' => pos = skip_ws(bytes, pos + 1),
            b'}' => return Some((Head { id: id?, name: name? }, pos + 1)),
            _ => return None,
        }
    }
}

fn parse_fetched(raw: Arc<str>) -> Option<Vec<Arc<Info>>> {
    let s: &str = raw.as_ref();
    let bytes = s.as_bytes();
    let mut pos = skip_ws(bytes, 0);
    if bytes.get(pos) != Some(&b'[') { return None; }
    pos = skip_ws(bytes, pos + 1);
    if bytes.get(pos) == Some(&b']') { return None; }
    let mut list: Vec<(Head, Range<usize>)> = Vec::with_capacity(BUNDLED_HEADERS.len() + 1);
    loop {
        let start = pos;
        let (head, end) = scan_theme_object(s, bytes, start)?;
        list.push((head, start..end));
        pos = skip_ws(bytes, end);
        match bytes.get(pos).copied()? {
            b',' => pos = skip_ws(bytes, pos + 1),
            b']' => {
                if skip_ws(bytes, pos + 1) != bytes.len() { return None; }
                break;
            }
            _ => return None,
        }
    }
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
        ACTIVE, CONTRAST, DEFAULT, GENERATION, Info, PluginThemeEntry, ThemeEntry, TokenMaps,
        Tokens, all_impl, base_theme_value_impl, contrast_impl, default_palette_bytes,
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

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LoadKind { Initial, Retry }
    /// `Chunk` loads `theme_catalog.wasm` without fetching `themes.json`.
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum FetchIntent { #[default] None, Chunk, Load, Retry }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum DeferredRead { #[default] None, Pending }
    #[derive(Default)]
    enum ActiveSelection { #[default] Unset, Named(String) }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PendingSync { Plugin, Custom }

    impl FetchIntent {
        fn merge(self, next: Self) -> Self {
            match (self, next) {
                (Self::Retry, _) | (_, Self::Retry) => Self::Retry,
                (Self::Load, _) | (_, Self::Load) => Self::Load,
                (Self::Chunk, _) | (_, Self::Chunk) => Self::Chunk,
                _ => Self::None,
            }
        }
    }

    enum PendingOp {
        Register { id: String, name: String, tokens: TokenMaps },
        Sync(PendingSync, Vec<ThemeEntry>),
        UnregisterPlugin(String),
    }

    #[derive(Default)]
    struct Pending {
        active: ActiveSelection, contrast: Option<rune::SystemContrast>, ops: Vec<PendingOp>,
        fetch: FetchIntent, deferred_read: DeferredRead,
    }

    impl Pending {
        fn is_empty(&self) -> bool {
            matches!(self.active, ActiveSelection::Unset) && self.contrast.is_none()
                && self.ops.is_empty() && self.fetch == FetchIntent::None && self.deferred_read == DeferredRead::None
        }

        fn apply_sync(&mut self, kind: PendingSync, entries: Vec<ThemeEntry>) {
            let same = |op: &PendingOp| matches!(op, PendingOp::Sync(k, _) if *k == kind);
            if entries.is_empty() && !self.ops.iter().any(same) { return; }
            if has_register(&self.ops) { self.ops.push(PendingOp::Sync(kind, entries)); return; }
            while self.ops.last().is_some_and(|op| same(op) || (kind == PendingSync::Plugin && matches!(op, PendingOp::UnregisterPlugin(_)))) {
                self.ops.pop();
            }
            if !entries.is_empty() || self.ops.iter().any(same) { self.ops.push(PendingOp::Sync(kind, entries)); }
        }

        fn apply_unregister(&mut self, plugin_id: &str) {
            if !self.ops.iter().any(is_plugin_sync) { return; }
            let can_coalesce = !has_register(&self.ops);
            let empty_tail = if can_coalesce && let Some(PendingOp::Sync(PendingSync::Plugin, entries)) = self.ops.last_mut() {
                entries.retain(|(id, _, _)| !id.strip_prefix(plugin_id).is_some_and(|r| r.starts_with(':')));
                entries.is_empty()
            } else {
                self.ops.push(PendingOp::UnregisterPlugin(plugin_id.to_owned()));
                false
            };
            if empty_tail && !self.ops[..self.ops.len().saturating_sub(1)].iter().any(is_plugin_sync) { self.ops.pop(); }
        }

        /// Applies `op` and returns `true` when it should retry a `FailedRetryable` load.
        fn apply(&mut self, op: QueueOp<'_>) -> bool {
            match op {
                QueueOp::DeferRead => { self.deferred_read = DeferredRead::Pending; false }
                QueueOp::Fetch(intent) => { self.fetch = self.fetch.merge(intent); intent == FetchIntent::Retry }
                QueueOp::Register { id, name, tokens } => {
                    // Never coalesce `register`: `register_impl` skips matching `(name, tokens)` without
                    // promoting `ThemeSource::Plugin` to `Host`, so `B -> A` must replay both writes in order.
                    self.ops.push(PendingOp::Register { id: id.to_owned(), name: name.to_owned(), tokens });
                    false
                }
                QueueOp::Sync(kind, entries) => { self.apply_sync(kind, entries); false }
                QueueOp::UnregisterPlugin(plugin_id) => { self.apply_unregister(plugin_id); false }
                QueueOp::ClearActive => { self.active = ActiveSelection::Unset; false }
                QueueOp::SetActive(id) => {
                    let diff = !matches!(&self.active, ActiveSelection::Named(cur) if cur.as_str() == id);
                    if diff { self.active = ActiveSelection::Named(id.to_owned()); }
                    diff
                }
                QueueOp::Contrast(c) => {
                    let diff = self.contrast.as_ref() != Some(&c);
                    if diff { self.contrast = Some(c); }
                    diff
                }
            }
        }
    }

    /// Explicit request phase and pre-load replay buffer mirrored with `HookSplitDriver`.
    /// Invariants: `Requested { kind: Retry, .. }` is entered strictly from `FailedRetryable`;
    /// `Requested` always carries a non-empty `Pending`; `Idle`, `FailedStale`, and `Ready` carry none.
    #[derive(Default)]
    enum BridgeState { #[default] Idle, Requested { kind: LoadKind, pending: Pending }, Claimed(Pending), FailedRetryable(Pending), FailedStale, Ready }

    enum QueueOp<'a> {
        DeferRead, Fetch(FetchIntent), Register { id: &'a str, name: &'a str, tokens: TokenMaps },
        Sync(PendingSync, Vec<ThemeEntry>), UnregisterPlugin(&'a str), ClearActive, SetActive(&'a str), Contrast(rune::SystemContrast),
    }

    enum BridgeEvent<'a> { Queue(QueueOp<'a>), TakeRequests, SetLoading, SetFailed { stale: bool }, Install }
    enum BridgeEffect { None, Wake, Discard(Option<Pending>), Replay(Option<Pending>), Claimed(LoadKind) }

    static HOOKS: OnceLock<ThemeCatalogHooks> = OnceLock::new();
    static HOST_WAKE: OnceLock<fn()> = OnceLock::new();
    static BRIDGE: Mutex<BridgeState> = Mutex::new(BridgeState::Idle);
    static BUNDLED_ONLY: OnceLock<Arc<[Arc<Info>]>> = OnceLock::new();

    fn lock_bridge() -> MutexGuard<'static, BridgeState> { BRIDGE.lock().unwrap_or_else(PoisonError::into_inner) }
    fn is_plugin_sync(op: &PendingOp) -> bool { matches!(op, PendingOp::Sync(PendingSync::Plugin, _)) }
    fn has_register(ops: &[PendingOp]) -> bool { ops.iter().any(|op| matches!(op, PendingOp::Register { .. })) }

    fn take_pending(state: BridgeState) -> Option<Pending> {
        match state {
            BridgeState::Requested { pending, .. } | BridgeState::Claimed(pending) | BridgeState::FailedRetryable(pending) => Some(pending),
            BridgeState::Idle | BridgeState::FailedStale | BridgeState::Ready => None,
        }
    }

    fn step_bridge(state: &mut BridgeState, event: BridgeEvent<'_>) -> BridgeEffect {
        match event {
            BridgeEvent::Queue(op) => match state {
                BridgeState::Idle => {
                    let mut pending = Pending::default();
                    let _retry = pending.apply(op);
                    if pending.is_empty() { return BridgeEffect::None; }
                    *state = BridgeState::Requested { kind: LoadKind::Initial, pending };
                    BridgeEffect::Wake
                }
                BridgeState::Requested { kind, pending } => {
                    let _retry = pending.apply(op);
                    if !pending.is_empty() { return BridgeEffect::None; }
                    let next = match *kind { LoadKind::Initial => BridgeState::Idle, LoadKind::Retry => BridgeState::FailedRetryable(Pending::default()) };
                    *state = next;
                    BridgeEffect::None
                }
                BridgeState::Claimed(pending) => { let _retry = pending.apply(op); BridgeEffect::None }
                BridgeState::FailedRetryable(pending) => {
                    if !pending.apply(op) { return BridgeEffect::None; }
                    let moved = std::mem::take(pending);
                    *state = BridgeState::Requested { kind: LoadKind::Retry, pending: moved };
                    BridgeEffect::Wake
                }
                BridgeState::FailedStale | BridgeState::Ready => BridgeEffect::None,
            },
            BridgeEvent::TakeRequests => {
                if !matches!(state, BridgeState::Requested { .. }) { return BridgeEffect::None; }
                match std::mem::take(state) {
                    BridgeState::Requested { kind, pending } => { *state = BridgeState::Claimed(pending); BridgeEffect::Claimed(kind) }
                    other => { *state = other; BridgeEffect::None }
                }
            }
            BridgeEvent::SetLoading => {
                if matches!(state, BridgeState::Idle | BridgeState::Requested { .. } | BridgeState::FailedRetryable(_)) {
                    *state = BridgeState::Claimed(take_pending(std::mem::take(state)).unwrap_or_default());
                }
                BridgeEffect::None
            }
            BridgeEvent::SetFailed { stale } => {
                if matches!(state, BridgeState::Ready) { return BridgeEffect::None; }
                let pending = take_pending(std::mem::take(state));
                if stale { *state = BridgeState::FailedStale; return BridgeEffect::Discard(pending); }
                *state = BridgeState::FailedRetryable(pending.unwrap_or_default());
                BridgeEffect::None
            }
            BridgeEvent::Install => BridgeEffect::Replay(take_pending(std::mem::replace(state, BridgeState::Ready))),
        }
    }

    fn step_locked(event: BridgeEvent<'_>) -> BridgeEffect { step_bridge(&mut lock_bridge(), event) }
    fn dispatch(event: BridgeEvent<'_>) {
        match step_locked(event) {
            BridgeEffect::Wake => { if let Some(&trigger) = HOST_WAKE.get() { trigger(); } }
            BridgeEffect::Discard(pending) => drop(pending),
            BridgeEffect::None | BridgeEffect::Replay(_) | BridgeEffect::Claimed(_) => {}
        }
    }

    /// Registers the host loader wake trigger once before Frame 0.
    pub fn register_host(wake: fn()) { let _set = HOST_WAKE.set(wake); }
    /// Returns `true` when an initial load or retry is awaiting `HookSplitDriver`.
    pub fn has_request() -> bool { matches!(*lock_bridge(), BridgeState::Requested { .. }) }
    /// Drains and returns `(load_requested, retry_requested)` for `HookSplitDriver`.
    pub fn take_requests() -> (bool, bool) {
        if let BridgeEffect::Claimed(kind) = step_locked(BridgeEvent::TakeRequests) { (true, kind == LoadKind::Retry) } else { (false, false) }
    }
    /// Records that `HookSplitDriver` has started loading or retrying `theme_catalog`.
    pub fn set_loading() { dispatch(BridgeEvent::SetLoading); }
    /// Records a terminal (`stale = true`) or retryable (`stale = false`) chunk load failure.
    pub fn set_failed(stale: bool) { if HOOKS.get().is_none() { dispatch(BridgeEvent::SetFailed { stale }); } }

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
        let BridgeEffect::Replay(Some(pending)) = step_locked(BridgeEvent::Install) else { return false };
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
        match pending.fetch {
            FetchIntent::Retry => super::retry_load_impl(),
            FetchIntent::Load => super::ensure_loaded_impl(),
            FetchIntent::None | FetchIntent::Chunk => {}
        }
        if let ActiveSelection::Named(id) = pending.active { set_active_impl(&id); }
        let gen_changed = GENERATION.load(Ordering::Acquire) != gen_before;
        let needs_repaint = pending.deferred_read == DeferredRead::Pending || ACTIVE.with(Cell::get) != active_before || gen_changed;
        if needs_repaint && !gen_changed {
            GENERATION.fetch_add(1, Ordering::Release);
            crate::palette::prune_stale();
        }
        needs_repaint
    }

    fn queue(op: QueueOp<'_>) { dispatch(BridgeEvent::Queue(op)); }
    fn bundled_only_list() -> Arc<[Arc<Info>]> {
        Arc::clone(BUNDLED_ONLY.get_or_init(|| Arc::from(super::bundled_info_list(Tokens::Pending).into_boxed_slice())))
    }

    pub(in crate::themes) fn is_bundled(id: &str) -> bool {
        if id == DEFAULT { return true; }
        if id.is_empty() { return false; }
        HOOKS.get().map_or_else(|| super::BUNDLED_HEADERS.iter().any(|&(b, _)| b == id), |h| (h.is_bundled)(id))
    }

    pub(in crate::themes) fn all() -> Arc<[Arc<Info>]> { HOOKS.get().map_or_else(bundled_only_list, |h| (h.all)()) }
    pub(in crate::themes) fn info_token<'a>(info: &'a Info, dark: bool, key: &str) -> Option<&'a str> { if let Some(h) = HOOKS.get() { return (h.info_token)(info, dark, key); } queue(QueueOp::DeferRead); None }
    pub(in crate::themes) fn register(id: &str, name: &str, tokens: TokenMaps) { if let Some(h) = HOOKS.get() { (h.register)(id, name, tokens); } else { queue(QueueOp::Register { id, name, tokens }); } }
    pub(in crate::themes) fn sync_plugin_themes(entries: Vec<PluginThemeEntry>) { if let Some(h) = HOOKS.get() { (h.sync_plugin_themes)(entries); } else { queue(QueueOp::Sync(PendingSync::Plugin, entries)); } }
    pub(in crate::themes) fn sync_custom_themes(entries: Vec<ThemeEntry>) -> bool { if let Some(h) = HOOKS.get() { return (h.sync_custom_themes)(entries); } queue(QueueOp::Sync(PendingSync::Custom, entries)); false }
    pub(in crate::themes) fn unregister_plugin(plugin_id: &str) { if let Some(h) = HOOKS.get() { (h.unregister_plugin)(plugin_id); } else { queue(QueueOp::UnregisterPlugin(plugin_id)); } }

    pub(in crate::themes) fn index(id: &str) -> usize {
        if id.is_empty() || id == DEFAULT { return 0; }
        HOOKS.get().map_or_else(|| super::BUNDLED_HEADERS.iter().position(|&(b, _)| b == id).map_or(0, |i| i + 1), |h| (h.index)(id))
    }

    pub(in crate::themes) fn set_active(id: &str) {
        if let Some(h) = HOOKS.get() { (h.set_active)(id); return; }
        queue(if id.is_empty() || id == DEFAULT { QueueOp::ClearActive } else { QueueOp::SetActive(id) });
    }

    pub(in crate::themes) fn contrast(c: &rune::SystemContrast) -> &'static str {
        if let Some(h) = HOOKS.get() { return (h.contrast)(c); }
        queue(QueueOp::Contrast(*c));
        CONTRAST
    }

    pub(in crate::themes) fn request_chunk() { if HOOKS.get().is_none() { queue(QueueOp::Fetch(FetchIntent::Chunk)); } }
    pub(in crate::themes) fn ensure_loaded() { if let Some(h) = HOOKS.get() { (h.ensure_loaded)(); } else { queue(QueueOp::Fetch(FetchIntent::Load)); } }
    pub(in crate::themes) fn retry_load() { if let Some(h) = HOOKS.get() { (h.retry_load)(); } else { queue(QueueOp::Fetch(FetchIntent::Retry)); } }
    pub(in crate::themes) fn loaded_len() -> usize { HOOKS.get().map_or(0, |h| (h.all)().len()) }
    pub(in crate::themes) fn prune_inactive_on_rest() { if let Some(h) = HOOKS.get() { (h.prune_inactive_on_rest)(); } }
    pub(in crate::themes) fn prune_except(id: &str) { if let Some(h) = HOOKS.get() { (h.prune_except)(id); } }
    pub(in crate::themes) fn prune_except_active() { if let Some(h) = HOOKS.get() { (h.prune_except_active)(); } }
    pub(in crate::themes) fn base_theme_value() -> Option<&'static Value> { if let Some(h) = HOOKS.get() { return (h.base_theme_value)(); } queue(QueueOp::DeferRead); None }
    pub(in crate::themes) fn value_for_mode(i: usize, dark: bool) -> Option<Value> { if let Some(h) = HOOKS.get() { return (h.value_for_mode)(i, dark); } queue(QueueOp::DeferRead); None }
    pub(in crate::themes) fn json(i: usize, base: &str) -> Option<String> { if let Some(h) = HOOKS.get() { return (h.json)(i, base); } queue(QueueOp::DeferRead); None }
    fn maps_bytes(tokens: &TokenMaps) -> usize {
        token_map_bytes(&tokens[0]).saturating_add(token_map_bytes(&tokens[1]))
    }

    fn bundled_only_bytes() -> usize {
        let Some(list) = BUNDLED_ONLY.get() else { return 0 };
        list.iter().fold(list.len().saturating_mul(size_of::<Arc<Info>>()), |acc, info| {
            acc.saturating_add(size_of::<Info>()).saturating_add(info.id.capacity()).saturating_add(info.name.capacity())
        })
    }

    fn pending_bytes() -> usize {
        let Ok(state) = BRIDGE.try_lock() else { return 0 };
        let p = match &*state {
            BridgeState::Requested { pending, .. } | BridgeState::Claimed(pending) | BridgeState::FailedRetryable(pending) => pending,
            BridgeState::Idle | BridgeState::FailedStale | BridgeState::Ready => return 0,
        };
        let active_cap = match &p.active { ActiveSelection::Unset => 0, ActiveSelection::Named(id) => id.capacity() };
        let base = active_cap.saturating_add(p.ops.capacity().saturating_mul(size_of::<PendingOp>()));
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
        HOOKS.get().map_or_else(unloaded_bytes, |h| (h.estimated_bytes)()).saturating_add(bundled_only_bytes())
    }
}
