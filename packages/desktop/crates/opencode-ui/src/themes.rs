//! Desktop's colour themes (Settings › Appearance › Theme). `assets/themes.json` holds each
//! of Desktop's theme files resolved as Desktop resolves them (`tools/themes.ts`), so a theme
//! here paints what it paints there. The default, OpenCode, keeps `assets/theme.json` and
//! takes only its code colours from there.
//!
//! The chosen theme is per thread, like Rune's blend mode: the view reads it through
//! `palette::pal`, and tests on other threads keep the default.

#[cfg(bundle_themes)]
mod bundle;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub use web::split_bridge;

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use serde_json::{Map, Value};

#[cfg(all(not(target_arch = "wasm32"), not(bundle_themes)))]
static THEMES: &str = include_str!(concat!(env!("OUT_DIR"), "/themes.min.json"));

/// Desktop's id for its default theme.
pub const DEFAULT: &str = "oc-2";

macro_rules! split_fn {
    ($(#[$meta:meta])* $vis:vis fn $name:ident ($($arg:ident : $ty:ty),*) $(-> $ret:ty)? => $imp:ident) => {
        $(#[$meta])*
        $vis fn $name($($arg: $ty),*) $(-> $ret)? {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            { web::split_bridge::$name($($arg),*) }
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            { $imp($($arg),*) }
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThemeSource { Bundled, Host, Custom, Plugin }

impl ThemeSource {
    const fn rank(self) -> u8 {
        match self { Self::Bundled => 0, Self::Host => 1, Self::Custom => 2, Self::Plugin => 3 }
    }
}

pub struct Info {
    pub id: String,
    pub name: String,
    source: ThemeSource,
    tokens: Tokens,
}

type TokenMaps = [Map<String, Value>; 2];

#[cfg(all(not(target_arch = "wasm32"), not(bundle_themes)))]
type AssetJson = &'static str;
#[cfg(bundle_themes)]
enum AssetJson { Static(&'static str), Bundled { offset: u32, len: u32 } }
#[cfg(target_arch = "wasm32")]
enum AssetJson { Static(&'static str), Fetched { raw: Arc<str>, range: std::ops::Range<usize> } }

fn asset_json_str(json: &AssetJson) -> Option<&str> {
    #[cfg(all(not(target_arch = "wasm32"), not(bundle_themes)))]
    { Some(*json) }
    #[cfg(bundle_themes)]
    match json { AssetJson::Static(s) => Some(*s), AssetJson::Bundled { offset, len } => bundle::slice(*offset, *len) }
    #[cfg(target_arch = "wasm32")]
    match json { AssetJson::Static(s) => Some(*s), AssetJson::Fetched { raw, range } => raw.get(range.clone()) }
}

/// A theme's tokens for light and dark, laid over `assets/theme.json`'s.
enum Tokens {
    /// One of Desktop's: its object in `themes.json`, parsed lazily when painted or compared and
    /// releasable via [`prune_except`] so previewing themes never pins ~48 KiB maps permanently.
    Asset { json: AssetJson, read: RwLock<Option<Arc<TokenMaps>>> },
    /// Bundled non-default theme on `wasm32` before `themes.json` finishes loading.
    #[cfg(target_arch = "wasm32")]
    Pending,
    /// A registered theme's own.
    Given(TokenMaps),
}

fn scan_plain_json_str(s: &str) -> Option<(&str, &str)> {
    let after_open = s.strip_prefix('"')?;
    for (i, &b) in after_open.as_bytes().iter().enumerate() {
        if b == b'\\' { return None; }
        if b == b'"' { return Some((&after_open[..i], &after_open[i + 1..])); }
    }
    None
}

fn asset_token_str<'a>(json: &'a str, dark: bool, key: &str) -> Option<&'a str> {
    let mode = if dark { "\"dark\"" } else { "\"light\"" };
    let mut search = json;
    let mut rest = loop {
        let (_, after) = search.split_once(mode)?;
        if let Some(after_colon) = after.trim_start().strip_prefix(':')
            && let Some(after_brace) = after_colon.trim_start().strip_prefix('{')
        {
            break after_brace;
        }
        search = after;
    };
    loop {
        rest = rest.trim_start();
        if rest.starts_with('}') { return None; }
        let (k, after_k) = scan_plain_json_str(rest)?;
        let after_colon = after_k.trim_start().strip_prefix(':')?.trim_start();
        // Bail cleanly on nested `{`/`[`, non-string values, or `\` escapes instead of misparsing.
        let (v, after_v) = scan_plain_json_str(after_colon)?;
        if k == key { return Some(v); }
        let Some(next) = after_v.trim_start().strip_prefix(',') else { return None };
        rest = next;
    }
}

impl Info {
    #[cfg(target_arch = "wasm32")]
    fn is_pending(&self) -> bool { matches!(self.tokens, Tokens::Pending) }

    /// Looks up raw hex token `key` for `dark` mode (used for plugin theme swatches).
    pub fn token(&self, dark: bool, key: &str) -> Option<&str> {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { web::split_bridge::info_token(self, dark, key) }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.token_impl(dark, key) }
    }

    fn token_impl(&self, dark: bool, key: &str) -> Option<&str> {
        match &self.tokens {
            Tokens::Given(tokens) => tokens[usize::from(dark)].get(key).and_then(Value::as_str),
            Tokens::Asset { json, .. } => asset_json_str(json).and_then(|raw| asset_token_str(raw, dark, key)),
            #[cfg(target_arch = "wasm32")]
            Tokens::Pending => { web::ensure_loaded(); None }
        }
    }

    fn with_tokens_opt<R>(&self, f: impl FnOnce(&TokenMaps) -> R) -> Option<R> {
        match &self.tokens {
            Tokens::Given(tokens) => Some(f(tokens)),
            #[cfg(target_arch = "wasm32")]
            Tokens::Pending => None,
            Tokens::Asset { json, read } => {
                ensure_rest_hook();
                let cached = read.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(Arc::clone);
                if let Some(tokens) = cached { return Some(f(&tokens)); }
                let raw = asset_json_str(json)?;
                #[cfg(all(not(target_arch = "wasm32"), not(bundle_themes)))]
                let t: Value = serde_json::from_str(raw).unwrap_or_else(|e| panic!("themes.json: {}: {e}", self.id));
                #[cfg(any(target_arch = "wasm32", bundle_themes))]
                let t: Value = serde_json::from_str(raw).ok()?;
                let parsed = Arc::new(["light", "dark"].map(|m| t[m].as_object().cloned().unwrap_or_default()));
                let (tokens, loser) = {
                    let mut guard = read.write().unwrap_or_else(|e| e.into_inner());
                    match guard.as_ref() {
                        Some(existing) => (Arc::clone(existing), Some(parsed)),
                        None => { let out = Arc::clone(&parsed); *guard = Some(parsed); (out, None) }
                    }
                };
                drop(loser);
                Some(f(&tokens))
            }
        }
    }
}

/// A theme's id and name in `themes.json`; its modes are skipped, not built.
#[cfg(not(bundle_themes))]
#[derive(serde::Deserialize)]
struct Head { id: String, name: String }

static DESKTOP: OnceLock<Vec<Arc<Info>>> = OnceLock::new();

#[cfg(all(not(target_arch = "wasm32"), not(bundle_themes)))]
fn desktop() -> &'static [Arc<Info>] {
    DESKTOP.get_or_init(|| {
        // Each element's own text, so one theme can be read alone later.
        let mut rest = THEMES.trim_start().strip_prefix('[').unwrap_or_else(|| panic!("themes.json: not a list"));
        let mut list: Vec<(Head, &'static str)> = Vec::new();
        loop {
            rest = rest.trim_start().trim_start_matches(',').trim_start();
            if rest.is_empty() || rest.starts_with(']') { break; }
            let mut one = serde_json::Deserializer::from_str(rest).into_iter::<Head>();
            let head = match one.next() {
                Some(Ok(head)) => head,
                Some(Err(e)) => panic!("themes.json: {e}"),
                None => break,
            };
            let (json, after) = rest.split_at(one.byte_offset());
            list.push((head, json));
            rest = after;
        }
        let asset = |json| Tokens::Asset { json, read: RwLock::new(None) };
        let default = list.iter().find(|(h, _)| h.id == DEFAULT).map_or_else(|| Tokens::Given(Default::default()), |(_, json)| asset(*json));
        std::iter::once(Arc::new(Info { id: DEFAULT.into(), name: "OpenCode".into(), source: ThemeSource::Bundled, tokens: default }))
            .chain(list.into_iter().filter(|(h, _)| h.id != DEFAULT).map(|(h, json)| Arc::new(Info { id: h.id, name: h.name, source: ThemeSource::Bundled, tokens: asset(json) })))
            .collect()
    })
}

#[cfg(bundle_themes)]
fn desktop() -> &'static [Arc<Info>] { DESKTOP.get_or_init(bundle::initial_desktop) }

#[cfg(target_arch = "wasm32")]
fn desktop() -> &'static [Arc<Info>] { DESKTOP.get_or_init(web::initial_desktop) }

split_fn!(
    /// Whether `id` names one of Desktop's bundled themes (case-sensitive, matching [`index`] and
    /// [`sync_custom_themes`]). Reads only bundled headers without parsing token maps or populating
    /// [`all`], and short-circuits [`DEFAULT`] without scanning `themes.json`.
    pub fn is_bundled(id: &str) -> bool => is_bundled_impl
);

fn is_bundled_impl(id: &str) -> bool {
    if id == DEFAULT { return true; }
    !id.is_empty() && desktop().iter().any(|t| t.id == id)
}

/// The list, Desktop's themes then the ones the host registered (reference-counted so replacing
/// or removing plugin themes never leaks memory).
static LIST: RwLock<Option<Arc<[Arc<Info>]>>> = RwLock::new(None);

split_fn!(
    /// Every theme in Desktop's picker order (OpenCode, then the rest by id), then the host's own
    /// (system contrast and plugins, registered at run time).
    pub fn all() -> Arc<[Arc<Info>]> => all_impl
);

fn all_impl() -> Arc<[Arc<Info>]> {
    let cached = LIST.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(Arc::clone);
    if let Some(list) = cached { return list; }
    let mut guard = LIST.write().unwrap_or_else(|e| e.into_inner());
    Arc::clone(guard.get_or_insert_with(|| Arc::from(desktop().to_vec().into_boxed_slice())))
}

fn overlay_tokens(tokens: [Map<String, Value>; 2]) -> [Map<String, Value>; 2] {
    let [light, dark] = tokens;
    let over = |m: usize, own: Map<String, Value>| {
        let mut full = desktop()[0].with_tokens_opt(|base| base[m].clone()).unwrap_or_default();
        full.extend(own.into_iter().filter(|(_, v)| v.as_str().filter(|s| s.is_ascii()).and_then(rune::color::hex).is_some()));
        full
    };
    [over(0, light), over(1, dark)]
}

split_fn!(
    /// Adds theme `id` (or replaces the one with that id, keeping its place, so its index stays
    /// put) with `light` and `dark` tokens laid over OpenCode's own, so a theme may set only the
    /// tokens it changes. A change moves [`generation`], so the colours built for the old tokens
    /// go and a hot-reloaded theme repaints at once.
    pub fn register(id: &str, name: &str, tokens: [Map<String, Value>; 2]) => register_impl
);

fn register_impl(id: &str, name: &str, tokens: [Map<String, Value>; 2]) {
    let tokens = overlay_tokens(tokens);
    let mut guard = LIST.write().unwrap_or_else(|e| e.into_inner());
    let mut list: Vec<Arc<Info>> = guard.as_ref().map_or_else(|| desktop().to_vec(), |s| s.to_vec());
    let at = list.iter().position(|t| t.id == id);
    if at.is_some_and(|i| list[i].name == name && list[i].with_tokens_opt(|t| *t == tokens) == Some(true)) {
        return;
    }
    let info = Arc::new(Info { id: id.to_owned(), name: name.to_owned(), source: ThemeSource::Host, tokens: Tokens::Given(tokens) });
    match at { Some(i) => list[i] = info, None => list.push(info) }
    *guard = Some(Arc::from(list.into_boxed_slice()));
    GENERATION.fetch_add(1, Ordering::Release);
    drop(guard);
    crate::palette::prune_stale();
}

/// One dynamically registered theme entry: `(id, display_name, [light_tokens, dark_tokens])`.
pub type ThemeEntry = (String, String, [Map<String, Value>; 2]);
/// One plugin-contributed theme registration: `(id, display_name, [light_tokens, dark_tokens])`.
pub type PluginThemeEntry = ThemeEntry;

fn sync_sourced_themes(source: ThemeSource, raw_entries: Vec<ThemeEntry>) -> bool {
    let mut entries: Vec<ThemeEntry> = Vec::with_capacity(raw_entries.len());
    for (id, name, tokens) in raw_entries {
        if id.is_empty() || id == CONTRAST { continue; }
        if let Some(slot) = entries.iter_mut().find(|(existing, _, _)| *existing == id) {
            *slot = (id, name, tokens);
        } else {
            entries.push((id, name, tokens));
        }
    }
    if entries.is_empty() {
        let guard = LIST.read().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_none_or(|list| !list.iter().any(|t| t.source == source)) { return false; }
    }
    for (_, _, tokens) in &mut entries { *tokens = overlay_tokens(std::mem::take(tokens)); }
    let mut guard = LIST.write().unwrap_or_else(|e| e.into_inner());
    let slice: &[Arc<Info>] = match guard.as_deref() { Some(s) => s, None => desktop() };
    entries.retain(|(id, _, _)| !slice.iter().any(|t| t.source != source && t.id == *id));
    let mut existing = slice.iter().filter(|t| t.source == source);
    let unchanged = entries.iter().all(|(id, name, toks)| {
        existing.next().is_some_and(|old| old.id == *id && old.name == *name && old.with_tokens_opt(|t| *t == *toks) == Some(true))
    }) && existing.next().is_none();
    if unchanged { return false; }
    let rank = source.rank();
    let other = slice.iter().filter(|t| t.source != source).count();
    let mut next: Vec<Arc<Info>> = Vec::with_capacity(other + entries.len());
    next.extend(slice.iter().filter(|t| t.source.rank() < rank).cloned());
    next.extend(entries.into_iter().map(|(id, name, toks)| Arc::new(Info { id, name, source, tokens: Tokens::Given(toks) })));
    next.extend(slice.iter().filter(|t| t.source.rank() > rank).cloned());
    *guard = Some(Arc::from(next.into_boxed_slice()));
    GENERATION.fetch_add(1, Ordering::Release);
    drop(guard);
    crate::palette::prune_stale();
    true
}

split_fn!(
    /// Reconciles all plugin-owned themes against `entries`, adding/updating present themes and
    /// removing any whose plugin was disabled, unloaded, or withdrew its contribution. Moves
    /// [`generation`] only when the resolved set changes.
    pub fn sync_plugin_themes(entries: Vec<PluginThemeEntry>) => sync_plugin_themes_impl
);

fn sync_plugin_themes_impl(entries: Vec<PluginThemeEntry>) { sync_sourced_themes(ThemeSource::Plugin, entries); }

split_fn!(
    /// Reconciles all disk-loaded custom themes against `entries`, adding/updating present themes and
    /// removing any whose file was removed or left the active project without colliding with bundled,
    /// host, or plugin themes. Moves [`generation`] and returns `true` only when the resolved set
    /// changes.
    pub fn sync_custom_themes(entries: Vec<ThemeEntry>) -> bool => sync_custom_themes_impl
);

fn sync_custom_themes_impl(entries: Vec<ThemeEntry>) -> bool { sync_sourced_themes(ThemeSource::Custom, entries) }

split_fn!(
    /// Removes all plugin-owned themes contributed by `plugin_id` (keyed `"<plugin_id>:*"`).
    pub fn unregister_plugin(plugin_id: &str) => unregister_plugin_impl
);

fn unregister_plugin_impl(plugin_id: &str) {
    let matches_plugin = |t: &Arc<Info>| {
        t.source == ThemeSource::Plugin && t.id.strip_prefix(plugin_id).is_some_and(|rest| rest.starts_with(':'))
    };
    let mut guard = LIST.write().unwrap_or_else(|e| e.into_inner());
    let Some(current) = guard.as_ref() else { return };
    let remove_count = current.iter().filter(|t| matches_plugin(t)).count();
    if remove_count == 0 { return; }
    let mut next: Vec<Arc<Info>> = Vec::with_capacity(current.len() - remove_count);
    next.extend(current.iter().filter(|t| !matches_plugin(t)).cloned());
    *guard = Some(Arc::from(next.into_boxed_slice()));
    GENERATION.fetch_add(1, Ordering::Release);
    drop(guard);
    crate::palette::prune_stale();
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Which registration of the themes is current: it moves each time [`register`] adds or
/// changes one. Caches of a theme's colours key on it with the theme's index.
pub fn generation() -> u64 { GENERATION.load(Ordering::Acquire) }

/// Ensures Desktop's bundled theme catalog (`themes.json`) is loaded (no-op natively; kicks off
/// one async fetch on `wasm32` and wakes the UI once parsed).
pub fn load() {
    #[cfg(target_arch = "wasm32")]
    web::ensure_loaded();
}

/// Requests the lazy `theme_catalog` WebAssembly chunk without queuing a `themes.json` fetch
/// (no-op once its hooks are installed), e.g. when plugin themes need the deferred resolver.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub fn request_chunk() { web::split_bridge::request_chunk(); }

/// Ensures Desktop's bundled theme catalog (`themes.json`) is loaded, retrying once if a prior
/// `wasm32` fetch failed (called on explicit user navigation or non-default theme selection).
pub fn retry_load() {
    #[cfg(target_arch = "wasm32")]
    web::retry_load();
}

/// Registers the window waker fired on `wasm32` when the lazy `themes.json` fetch completes.
#[cfg(target_arch = "wasm32")]
pub fn register_waker(waker: rune::Waker) { web::register_waker(waker); }

split_fn!(
    /// The index of `id` in [`all`], or the default's (0) for an unknown id.
    pub fn index(id: &str) -> usize => index_impl
);

fn index_impl(id: &str) -> usize {
    if id.is_empty() || id == DEFAULT { return 0; }
    let list = all_impl();
    let found = list.iter().position(|t| t.id == id);
    #[cfg(target_arch = "wasm32")]
    match found {
        Some(i) if list[i].is_pending() => web::ensure_loaded(),
        None if !id.contains(':') => web::ensure_loaded(),
        _ => {}
    }
    found.unwrap_or(0)
}

thread_local! {
    static ACTIVE: Cell<usize> = const { Cell::new(0) };
    static REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn ensure_rest_hook() {
    REST_HOOK.with(|flag| {
        if !flag.get() {
            flag.set(true);
            rune::register_thread_rest_hook(prune_inactive_on_rest);
        }
    });
}

split_fn!(
    /// Releases cached parsed JSON token maps and non-active [`crate::palette::Pal`], `Kit`, and
    /// current-thread `Theme` tables for all themes except this thread's active theme.
    pub fn prune_inactive_on_rest() => prune_inactive_on_rest_impl
);

fn prune_inactive_on_rest_impl() {
    prune_except_active_impl();
    crate::palette::prune_inactive_on_rest();
}

split_fn!(
    /// Releases cached parsed JSON token maps for every bundled theme except `active_theme_id`
    /// (re-parsed lazily if that theme is previewed or selected again).
    pub fn prune_except(active_theme_id: &str) => prune_except_impl
);

fn prune_except_impl(active_theme_id: &str) {
    let mut dropped: Vec<Arc<TokenMaps>> = Vec::new();
    let mut release = |info: &Arc<Info>| {
        if info.id == active_theme_id { return; }
        if let Tokens::Asset { read, .. } = &info.tokens {
            let has_cached = read.read().unwrap_or_else(|e| e.into_inner()).is_some();
            let taken = if has_cached { read.write().unwrap_or_else(|e| e.into_inner()).take() } else { None };
            if let Some(maps) = taken { dropped.push(maps); }
        }
    };
    if let Some(all) = DESKTOP.get() {
        for info in all { release(info); }
    }
    let list = LIST.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(Arc::clone);
    if let Some(list) = list {
        for info in list.iter() { release(info); }
    }
    drop(dropped);
}

split_fn!(
    /// Releases cached parsed JSON token maps for all bundled themes except this thread's active theme.
    pub(crate) fn prune_except_active() => prune_except_active_impl
);

fn prune_except_active_impl() {
    let idx = ACTIVE.with(Cell::get);
    let list = LIST.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(Arc::clone);
    let active_id = match list.as_deref() {
        Some(s) => s.get(idx).map_or(DEFAULT, |t| t.id.as_str()),
        None => match DESKTOP.get() {
            Some(desktop_list) => desktop_list.get(idx).map_or(DEFAULT, |t| t.id.as_str()),
            None => return,
        },
    };
    prune_except_impl(active_id);
}

/// The theme `palette::pal` paints with on this thread, as an index into [`all`].
/// Falls back to the default theme (0) if the previously active plugin theme was removed.
pub fn active() -> usize {
    let idx = ACTIVE.with(Cell::get);
    if idx == 0 { return 0; }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let len = web::split_bridge::loaded_len();
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let len = all_impl().len();
    if idx < len { idx } else { 0 }
}

split_fn!(pub fn set_active(id: &str) => set_active_impl);

fn set_active_impl(id: &str) {
    let next = index_impl(id);
    #[cfg(not(target_arch = "wasm32"))]
    ACTIVE.with(|a| a.set(next));
    #[cfg(target_arch = "wasm32")]
    {
        let prev = ACTIVE.with(|a| a.replace(next));
        if next != prev && next != 0 && all_impl().get(next).is_some_and(|info| info.is_pending()) {
            web::retry_load();
        }
    }
}

thread_local! {
    static RAISED: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread's palette draws the contrast highlights over its theme's colours:
/// the system asks for more contrast (macOS's Increase Contrast, `Cx::system_increased_contrast`).
pub fn raised_contrast() -> bool { RAISED.with(Cell::get) }
pub fn set_raised_contrast(on: bool) { RAISED.with(|r| r.set(on)); }

static BASE_THEME: OnceLock<Option<Value>> = OnceLock::new();

split_fn!(
    /// Cached `assets/theme.json` value reconstructed lazily from `palette::default_oc2` so resolving
    /// non-default themes never embeds or re-parses a separate JSON copy.
    pub(crate) fn base_theme_value() -> Option<&'static Value> => base_theme_value_impl
);

fn base_theme_value_impl() -> Option<&'static Value> {
    BASE_THEME.get_or_init(|| Some(crate::palette::default_oc2::base_value())).as_ref()
}

fn overlay_base(i: usize, base: &Map<String, Value>, mode: Option<bool>) -> Option<Value> {
    let list = all_impl();
    let t = list.get(i)?;
    #[cfg(target_arch = "wasm32")]
    if t.is_pending() { web::ensure_loaded(); return None; }
    let skip = mode.map(|dark| if dark { "light" } else { "dark" });
    let mut out = Map::with_capacity(base.len());
    for (k, val) in base {
        if k == "name" || skip == Some(k.as_str()) { continue; }
        out.insert(k.clone(), val.clone());
    }
    out.insert("name".into(), Value::String(t.name.clone()));
    t.with_tokens_opt(|toks| {
        match mode {
            Some(dark) => {
                let m = if dark { "dark" } else { "light" };
                out.get_mut(m)?.as_object_mut()?.extend(toks[usize::from(dark)].iter().map(|(k, val)| (k.clone(), val.clone())));
            }
            None => {
                for (m, tokens) in ["light", "dark"].into_iter().zip(toks) {
                    out.get_mut(m)?.as_object_mut()?.extend(tokens.iter().map(|(k, val)| (k.clone(), val.clone())));
                }
            }
        }
        Some(())
    })??;
    Some(Value::Object(out))
}

split_fn!(
    /// Cached `assets/theme.json` with theme `i`'s tokens for `dark` laid over it, without cloning
    /// or overlaying the opposite polarity or round-tripping through JSON text.
    pub(crate) fn value_for_mode(i: usize, dark: bool) -> Option<Value> => value_for_mode_impl
);

fn value_for_mode_impl(i: usize, dark: bool) -> Option<Value> {
    overlay_base(i, base_theme_value_impl()?.as_object()?, Some(dark))
}

split_fn!(
    /// `base` (the default theme's JSON) with theme `i`'s tokens laid over both modes (the default's
    /// are its code colours alone), or None when `base` has no modes to lay them over.
    pub fn json(i: usize, base: &str) -> Option<String> => json_impl
);

fn json_impl(i: usize, base: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(base).ok()?;
    Some(overlay_base(i, parsed.as_object()?, None)?.to_string())
}

/// The id [`contrast`] registers.
pub const CONTRAST: &str = "rune-system-contrast";

split_fn!(
    /// A theme painted only in the system contrast theme's colours (Windows' Contrast themes, CSS
    /// `forced-colors: active`), registered or brought up to date for `c`; its id. Every colour
    /// OpenCode's theme names becomes one of them, by what it paints: grounds, layers and their
    /// washes the window colour; text, icons, borders and code the text colour (borders solid);
    /// accents, selections and state colours the highlight; what sits on an accent the highlight's
    /// text. The same colours set on a theme again register nothing.
    pub fn contrast(c: &rune::SystemContrast) -> &'static str => contrast_impl
);

fn contrast_impl(c: &rune::SystemContrast) -> &'static str {
    static LAST: std::sync::Mutex<Option<rune::SystemContrast>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_ref() == Some(c) { return CONTRAST; }
    // OpenCode's theme as it paints: `theme.json` with Desktop's own tokens over it (its code
    // colours among them).
    let base = base_theme_value_impl()
        .and_then(Value::as_object)
        .and_then(|obj| overlay_base(0, obj, None))
        .or_else(|| base_theme_value_impl().cloned())
        .unwrap_or_default();
    let mut names: Vec<String> = ["light", "dark", "palette"].iter().filter_map(|k| base[*k].as_object()).flat_map(|m| m.keys().cloned()).collect();
    names.sort_unstable();
    names.dedup();
    let mode = |dark: bool| -> Map<String, Value> {
        let Ok(t) = crate::palette::parse_theme_value(&base, dark) else { return Map::new() };
        let (bg, fg) = (t.try_color("background-bg-base").unwrap_or(c.window), t.try_color("text-text-base").unwrap_or(c.text));
        names.iter().filter_map(|n| t.try_color(n).map(|col| (n.clone(), Value::String(forced(n, col, bg, fg, c).hex())))).collect()
    };
    register_impl(CONTRAST, "Contrast", [mode(false), mode(true)]);
    *last = Some(*c);
    CONTRAST
}

/// What `col`, token `name` of OpenCode's theme over ground `bg` with text `fg`, paints as in
/// contrast theme `c`.
fn forced(name: &str, col: rune::Color, bg: rune::Color, fg: rune::Color, c: &rune::SystemContrast) -> rune::Color {
    let ink = name.starts_with("text") || name.starts_with("icon") || name.starts_with("syntax") || name.starts_with("border");
    let (r, g, b) = (rune::color::srgb_encode(col.r), rune::color::srgb_encode(col.g), rune::color::srgb_encode(col.b));
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let saturated = max > 0.2 && (max - min) / max > 0.35;
    let pick = match () {
        _ if ink && name.contains("contrast") => c.highlight_text,
        _ if ink => c.text,
        _ if name.contains("contrast") || saturated => c.highlight,
        _ if (col.luminance() - bg.luminance()).abs() <= (col.luminance() - fg.luminance()).abs() => c.window,
        _ => c.text,
    };
    // Borders draw solid: a contrast theme's lines are what separates its surfaces.
    rune::Color { a: if name.starts_with("border") { 1.0 } else { col.a }, ..pick }
}

fn token_map_bytes(map: &Map<String, Value>) -> usize {
    let mut total = map.len().saturating_mul(size_of::<(String, Value)>());
    for (k, v) in map {
        total = total.saturating_add(k.capacity()).saturating_add(opencode_kit::json::value_heap_bytes(v));
    }
    total
}

fn info_bytes(info: &Arc<Info>, seen: &mut std::collections::HashSet<usize>) -> usize {
    if !seen.insert(Arc::as_ptr(info).addr()) { return 0; }
    let tokens = match &info.tokens {
        Tokens::Asset { read, .. } => read.try_read().ok().and_then(|g| {
            g.as_ref().map(|maps| token_map_bytes(&maps[0]).saturating_add(token_map_bytes(&maps[1])))
        }).unwrap_or(0),
        #[cfg(target_arch = "wasm32")]
        Tokens::Pending => 0,
        Tokens::Given(maps) => token_map_bytes(&maps[0]).saturating_add(token_map_bytes(&maps[1])),
    };
    size_of::<Info>().saturating_add(info.id.capacity()).saturating_add(info.name.capacity()).saturating_add(tokens)
}

split_fn!(
    /// Approximate heap bytes retained by parsed theme tables and cached palettes/kits.
    /// Read-only and lock-safe: never parses uninitialized theme entries.
    pub fn estimated_bytes() -> usize => estimated_bytes_impl
);

fn estimated_bytes_impl() -> usize {
    let mut seen = std::collections::HashSet::new();
    let mut total = BASE_THEME.get().and_then(Option::as_ref).map_or(0, opencode_kit::json::value_heap_bytes);
    #[cfg(bundle_themes)]
    { total = total.saturating_add(bundle::raw_bytes()); }
    #[cfg(target_arch = "wasm32")]
    { total = total.saturating_add(web::raw_bytes()); }
    if let Some(all) = DESKTOP.get() {
        total = total.saturating_add(all.capacity().saturating_mul(size_of::<Arc<Info>>()));
        for info in all { total = total.saturating_add(info_bytes(info, &mut seen)); }
    }
    if let Some(list) = LIST.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        total = total.saturating_add(list.len().saturating_mul(size_of::<Arc<Info>>()));
        for info in list.iter() { total = total.saturating_add(info_bytes(info, &mut seen)); }
    }
    total.saturating_add(palette_cache_bytes(&mut seen))
}

fn layered_cache_bytes<K: 'static, V: 'static>(
    shared: &OnceLock<std::sync::Mutex<std::collections::HashMap<K, Arc<V>>>>,
    local: &'static std::thread::LocalKey<crate::palette::GenMap<K, Arc<V>>>,
    seen: &mut std::collections::HashSet<usize>,
) -> usize {
    let slot_bytes = size_of::<K>() + size_of::<Arc<V>>() + 1;
    let mut total = 0usize;
    if let Some(lock) = shared.get() {
        let m = lock.lock().unwrap_or_else(|e| e.into_inner());
        total = total.saturating_add(m.capacity().saturating_mul(slot_bytes));
        for v in m.values() {
            if seen.insert(Arc::as_ptr(v).addr()) { total = total.saturating_add(size_of::<V>()); }
        }
    }
    let local_bytes = local.try_with(|c| {
        c.try_borrow().map_or(0, |g| {
            let mut bytes = g.1.capacity().saturating_mul(slot_bytes);
            for v in g.1.values() {
                if seen.insert(Arc::as_ptr(v).addr()) { bytes = bytes.saturating_add(size_of::<V>()); }
            }
            bytes
        })
    }).unwrap_or(0);
    total.saturating_add(local_bytes)
}

fn default_palette_bytes() -> usize {
    use crate::palette::{DEFAULT_KITS, PALS, Pal};
    use rune_kit::Kit;
    PALS.iter().flatten().flatten().flatten().filter(|s| s.is_populated()).count().saturating_mul(size_of::<Pal>())
        .saturating_add(DEFAULT_KITS.iter().flatten().flatten().filter(|s| s.get().is_some()).count().saturating_mul(size_of::<Kit>()))
}

fn palette_cache_bytes(seen: &mut std::collections::HashSet<usize>) -> usize {
    use crate::palette::{KITS, LOCAL_KITS, LOCAL_THEMED, THEMED, THEMES, ThemeKey};
    use rune::Theme;

    let mut total = default_palette_bytes();
    seen.clear();
    total = total.saturating_add(layered_cache_bytes(&THEMED, &LOCAL_THEMED, seen));
    seen.clear();
    total = total.saturating_add(layered_cache_bytes(&KITS, &LOCAL_KITS, seen));
    // `rune::Theme` keeps its `colors` / `numbers` maps private; ~16 KiB approximates the ~230
    // parsed tokens in `assets/theme.json` per cached thread-local `Theme`.
    const THEME_MAPS_ESTIMATE: usize = 16 * 1024;
    THEMES.with(|c| {
        c.try_borrow().map_or(0, |g| {
            g.1.capacity().saturating_mul(size_of::<ThemeKey>() + size_of::<Theme>() + 1)
                .saturating_add(g.1.values().fold(0usize, |a, t| a.saturating_add(t.name.capacity()).saturating_add(THEME_MAPS_ESTIMATE)))
        })
    }).saturating_add(total)
}
