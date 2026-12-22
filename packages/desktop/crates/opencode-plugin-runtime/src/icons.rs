#![forbid(unsafe_code)]
//! `IconPool`: permanent host-key string interning and bounded dynamic SVG icons.
//!
//! Dynamic icons are partitioned across three strictly bounded `rune::DynamicIconCache` pools,
//! all tracked additively by Rune's `rune.text.dynamic_icons` `procwatch` gauge (zero `unsafe`,
//! zero tombstones, zero SVG body leaks):
//! - `plugin_icons` (512 entries / 4 MiB, with per-plugin caps of 64 entries / 512 KiB) for
//!   plugin-declared `icons/<name>.svg`.
//! - `host_icons` (32 entries / 512 KiB) for host-named icons such as pairing QR codes so
//!   animated progress-ring churn cannot evict an on-screen QR code.
//! - `ephemeral_icons` (256 entries / 512 KiB) for unnamed host-generated icons such as
//!   `ui.progressCircle` rings.
//!
//! Static catalog icons stay `IconSource::Static(&'static Icon)` with zero allocation and zero
//! atomic refcount overhead. Removing or replacing a dynamic icon drops the cache entry
//! immediately; already-mounted views holding a cloned `OwnedIcon` (`Arc`) keep rendering safely
//! until frame teardown and free deterministically on drop.

#[cfg(not(target_arch = "wasm32"))] mod prewarm;
mod theme;

use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use rune::{
    DynamicIconCache, DynamicIconError, DynamicIconId, DynamicIconLimits, IconSource, OwnedIcon,
};

#[cfg(target_arch = "wasm32")]
pub use theme::register_theme_icon_lookup;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub use theme::{
    ThemeIconLoadState, has_theme_icon_lookup, has_theme_icon_request, register_theme_icon_waker,
    set_theme_icon_load_state, take_theme_icon_request,
};
#[cfg(not(target_arch = "wasm32"))] pub use prewarm::rest_generation;
#[cfg(not(target_arch = "wasm32"))] pub(crate) use prewarm::prewarm_static_files_at;
pub use theme::{CLOCK_ICON, TERMINAL_ICON, lookup_all_theme_icons, panel_icon};

/// Hard cap on distinct icon files one plugin may register.
pub const MAX_ICONS_PER_PLUGIN: usize = 64;

/// Hard cap on total [`OwnedIcon::approx_bytes`] one plugin may hold in `plugin_icons` (at most
/// 1/8th of the 4 MiB pool), limiting cross-plugin eviction from a single heavy plugin.
pub const MAX_ICON_BYTES_PER_PLUGIN: usize = 512 * 1024;

/// Dedicated bounded LRU limits for host-named icons (`plugin == ""`, e.g. pairing QR codes),
/// isolated from progress-ring churn and plugin icons.
const HOST_ICON_LIMITS: DynamicIconLimits = DynamicIconLimits {
    max_entries: 32,
    max_bytes: 512 * 1024,
    shrink_min_capacity: 8,
};

/// Dedicated bounded LRU limits for unnamed ephemeral host-generated icons (such as
/// `ui.progressCircle` rings), isolated from both plugin icons and pairing QR codes.
const EPHEMERAL_ICON_LIMITS: DynamicIconLimits = DynamicIconLimits {
    max_entries: 256,
    max_bytes: 512 * 1024,
    shrink_min_capacity: 16,
};

/// Per-thread `resolve` lookup cache capacity.
const MAX_TLS_RESOLVED: usize = 128;

#[derive(Eq, PartialEq, Hash)]
struct ResolvedKey(Box<str>, Box<str>);

trait ResolvedKeyRef {
    fn parts(&self) -> (&str, &str);
}

impl PartialEq for dyn ResolvedKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn ResolvedKeyRef + '_ {}

impl Hash for dyn ResolvedKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let (plugin, name) = self.parts();
        plugin.hash(state);
        name.hash(state);
    }
}

impl ResolvedKeyRef for ResolvedKey {
    fn parts(&self) -> (&str, &str) {
        (&self.0, &self.1)
    }
}

impl ResolvedKeyRef for (&str, &str) {
    fn parts(&self) -> (&str, &str) {
        *self
    }
}

impl<'a> Borrow<dyn ResolvedKeyRef + 'a> for ResolvedKey {
    fn borrow(&self) -> &(dyn ResolvedKeyRef + 'a) {
        self
    }
}

type ResolvedCache = (u64, HashMap<ResolvedKey, IconSource>);

thread_local! {
    static RESOLVED: RefCell<ResolvedCache> = RefCell::default();
}

struct Pool {
    /// Permanent small host/contribution key strings handed out via [`intern`] (never SVG bodies).
    strings: BTreeSet<&'static str>,
    /// Bounded LRU cache for plugin-declared SVG icons (`icons/<name>.svg`).
    plugin_icons: DynamicIconCache,
    /// `plugin -> name -> DynamicIconId` for active plugin-declared icons (non-empty `plugin` only).
    named: HashMap<String, HashMap<String, DynamicIconId>>,
    /// Last clean `(count, SipHash)` input per plugin for the `replace_plugin` unchanged fast path.
    plugin_hashes: HashMap<String, (usize, u64)>,
    /// Dedicated bounded LRU cache for host-named icons (`plugin == ""`, e.g. pairing QR codes).
    host_icons: DynamicIconCache,
    /// `name -> DynamicIconId` for host-named icons (`plugin == ""`).
    host_named: HashMap<String, DynamicIconId>,
    /// Dedicated bounded LRU cache for unnamed ephemeral icons (`ui.progressCircle` rings).
    ephemeral_icons: DynamicIconCache,
}

impl Default for Pool {
    fn default() -> Self {
        Self {
            strings: BTreeSet::new(),
            plugin_icons: DynamicIconCache::new(DynamicIconLimits::DEFAULT),
            named: HashMap::new(),
            plugin_hashes: HashMap::new(),
            host_icons: DynamicIconCache::new(HOST_ICON_LIMITS),
            host_named: HashMap::new(),
            ephemeral_icons: DynamicIconCache::new(EPHEMERAL_ICON_LIMITS),
        }
    }
}

impl Pool {
    fn plugin_live_bytes(&self, plugin: &str, excluding: Option<&str>) -> usize {
        let Some(entries) = self.named.get(plugin) else {
            return 0;
        };
        entries
            .iter()
            .filter(|(k, _)| excluding != Some(k.as_str()))
            .map(|(_, id)| {
                self.plugin_icons
                    .peek(*id)
                    .map_or(0, OwnedIcon::approx_bytes)
            })
            .fold(0usize, usize::saturating_add)
    }

    fn insert_plugin_owned(
        &mut self,
        owned: OwnedIcon,
    ) -> Result<(DynamicIconId, bool), DynamicIconError> {
        let before = self.plugin_icons.evictions();
        let id = self.plugin_icons.register_owned(owned)?;
        let evicted = self.plugin_icons.evictions() != before;
        if evicted {
            self.prune_evicted_plugin_names();
        }
        Ok((id, evicted))
    }

    fn register_plugin_single(
        &mut self,
        plugin: &str,
        name: &str,
        view: f32,
        body: &str,
    ) -> Result<(DynamicIconId, bool), String> {
        let view = normalize_view(view);
        let prev = self.named.get(plugin).and_then(|m| m.get(name).copied());
        if let Some(old_id) = prev
            && self
                .plugin_icons
                .peek(old_id)
                .is_some_and(|ic| ic.view().to_bits() == view.to_bits() && ic.body() == body)
        {
            let _ = self.plugin_icons.get(old_id);
            return Ok((old_id, false));
        }
        let at_cap = prev.is_none()
            && self
                .named
                .get(plugin)
                .is_some_and(|m| m.len() >= MAX_ICONS_PER_PLUGIN);
        if at_cap {
            return Err(format!("plugin exceeds {MAX_ICONS_PER_PLUGIN} icon limit"));
        }
        let owned = make_plugin_icon(plugin, name, view, body);
        let used_bytes = self.plugin_live_bytes(plugin, Some(name));
        if used_bytes.saturating_add(owned.approx_bytes()) > MAX_ICON_BYTES_PER_PLUGIN {
            return Err(format!(
                "plugin exceeds {MAX_ICON_BYTES_PER_PLUGIN} byte icon budget"
            ));
        }
        if owned.approx_bytes() > self.plugin_icons.limits().max_bytes {
            return Err(format!(
                "dynamic icon size {} bytes exceeds cache budget {} bytes",
                owned.approx_bytes(),
                self.plugin_icons.limits().max_bytes
            ));
        }
        if let Some(old_id) = prev {
            self.plugin_icons.remove(old_id);
        }
        self.plugin_hashes.remove(plugin);
        let (id, evicted) = self
            .insert_plugin_owned(owned)
            .map_err(|err| err.to_string())?;
        self.named
            .entry(plugin.to_owned())
            .or_default()
            .insert(name.to_owned(), id);
        if prev.is_some() || evicted {
            self.plugin_icons.trim();
            self.maybe_shrink();
        }
        Ok((id, true))
    }

    fn register_host_icon(
        &mut self,
        name: &str,
        view: f32,
        body: &str,
    ) -> Option<(DynamicIconId, bool)> {
        let view = normalize_view(view);
        let prev = self.host_named.get(name).copied();
        if let Some(old_id) = prev
            && self
                .host_icons
                .peek(old_id)
                .is_some_and(|ic| ic.view().to_bits() == view.to_bits() && ic.body() == body)
        {
            let _ = self.host_icons.get(old_id);
            return Some((old_id, false));
        }
        let content = content_hash("", name, body, view);
        let owned = OwnedIcon::from_parts(format!("host:{name}-{content:016x}"), view, body);
        if owned.approx_bytes() > self.host_icons.limits().max_bytes {
            return None;
        }
        if let Some(old_id) = prev {
            self.host_icons.remove(old_id);
        }
        let before = self.host_icons.evictions();
        let id = self.host_icons.register_owned(owned).ok()?;
        let evicted = self.host_icons.evictions() != before;
        self.host_named.insert(name.to_owned(), id);
        if evicted {
            self.prune_evicted_host_names();
            self.maybe_shrink();
        }
        Some((id, true))
    }

    fn prune_evicted_plugin_names(&mut self) {
        let cache = &self.plugin_icons;
        let hashes = &mut self.plugin_hashes;
        self.named.retain(|plugin, entries| {
            let before = entries.len();
            entries.retain(|_, id| cache.contains(*id));
            if entries.len() != before { hashes.remove(plugin); }
            !entries.is_empty()
        });
    }

    fn prune_evicted_host_names(&mut self) {
        let cache = &self.host_icons;
        self.host_named.retain(|_, id| cache.contains(*id));
    }

    fn maybe_shrink(&mut self) {
        shrink_map(&mut self.named);
        shrink_map(&mut self.plugin_hashes);
        shrink_map(&mut self.host_named);
    }

    fn resolve_plugin(&mut self, plugin: &str, name: &str) -> Option<OwnedIcon> {
        let id = self.named.get(plugin)?.get(name).copied()?;
        if let Some(icon) = self.plugin_icons.get(id) {
            return Some(icon);
        }
        if let Some(entries) = self.named.get_mut(plugin) {
            self.plugin_hashes.remove(plugin);
            entries.remove(name);
            if entries.is_empty() {
                self.named.remove(plugin);
            }
        }
        None
    }

    fn resolve_host(&mut self, name: &str) -> Option<OwnedIcon> {
        let id = self.host_named.get(name).copied()?;
        if let Some(icon) = self.host_icons.get(id) {
            return Some(icon);
        }
        self.host_named.remove(name);
        None
    }

    fn lookup_id(&self, plugin: &str, name: &str) -> Option<DynamicIconId> {
        if plugin.is_empty() {
            let id = self.host_named.get(name).copied()?;
            self.host_icons.contains(id).then_some(id)
        } else {
            let id = self.named.get(plugin)?.get(name).copied()?;
            self.plugin_icons.contains(id).then_some(id)
        }
    }
}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);

/// Moves whenever a plugin or host names, withdraws, or evicts a named dynamic icon so per-thread
/// [`resolve`] caches drop stale [`OwnedIcon`] references.
static NAMED: AtomicU64 = AtomicU64::new(0);

fn shrink_map<K: Eq + Hash, V>(map: &mut HashMap<K, V>) {
    let cap = map.len().saturating_mul(2).max(8);
    if map.capacity() > cap { map.shrink_to(cap); }
}

fn pool() -> MutexGuard<'static, Option<Pool>> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Approximate heap bytes retained by the host icon pool's interned strings, lookup maps, and
/// thread-local `RESOLVED` cache. Excludes the three `DynamicIconCache` pools (which report
/// their own `OwnedIcon` and slot-table bytes to Rune's `rune.text.dynamic_icons` gauge).
pub fn estimated_bytes() -> usize {
    let mut total = 0usize;
    if let Ok(guard) = POOL.try_lock()
        && let Some(p) = guard.as_ref()
    {
        total = total.saturating_add(
            p.strings
                .len()
                .saturating_mul(std::mem::size_of::<&'static str>().saturating_mul(2)),
        );
        for s in &p.strings {
            total = total.saturating_add(s.len());
        }
        total = total.saturating_add(
            p.named
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, HashMap<String, DynamicIconId>)>() + 1),
        );
        for (plugin, inner) in &p.named {
            total = total
                .saturating_add(plugin.capacity())
                .saturating_add(
                    inner
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(String, DynamicIconId)>() + 1),
                );
            for name in inner.keys() {
                total = total.saturating_add(name.capacity());
            }
        }
        total = total.saturating_add(
            p.host_named
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, DynamicIconId)>() + 1),
        );
        for name in p.host_named.keys() {
            total = total.saturating_add(name.capacity());
        }
        total = total.saturating_add(p.plugin_hashes.capacity().saturating_mul(std::mem::size_of::<(String, (usize, u64))>() + 1));
        for k in p.plugin_hashes.keys() { total = total.saturating_add(k.capacity()); }
    }
    #[cfg(not(target_arch = "wasm32"))] { total = total.saturating_add(prewarm::estimated_bytes()); }
    RESOLVED.with(|cell| {
        if let Ok(resolved) = cell.try_borrow() {
            total = total.saturating_add(
                resolved
                    .1
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(ResolvedKey, IconSource)>() + 1),
            );
            for key in resolved.1.keys() {
                total = total
                    .saturating_add(key.0.len())
                    .saturating_add(key.1.len());
            }
        }
    });
    total
}

fn clear_tls_resolved() {
    let named = NAMED.load(Ordering::Acquire);
    RESOLVED.with_borrow_mut(|(at, seen)| {
        *at = named;
        seen.clear();
        if seen.capacity() > 32 {
            seen.shrink_to(32);
        }
    });
}

fn bump_named() {
    NAMED.fetch_add(1, Ordering::Relaxed);
    clear_tls_resolved();
}

fn normalize_view(view: f32) -> f32 {
    if view > 0.0 && view.is_finite() {
        view
    } else {
        16.0
    }
}

fn content_hash(plugin: &str, name: &str, body: &str, view: f32) -> u64 {
    let mut h = DefaultHasher::new();
    (plugin, name, body, view.to_bits()).hash(&mut h);
    h.finish()
}

fn make_plugin_icon(plugin: &str, name: &str, view: f32, body: &str) -> OwnedIcon {
    let content = content_hash(plugin, name, body, view);
    OwnedIcon::from_parts(format!("plugin-{plugin}:{name}-{content:016x}"), view, body)
}

fn log_rejected(plugin: &str, name: &str, why: &str) {
    let _ = (plugin, name, why);
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    {
        use std::io::Write as _;
        writeln!(std::io::stderr(), "plugin {plugin}: icons/{name}.svg rejected: {why}").ok();
    }
}

fn lookup_id(plugin: &str, name: &str) -> Option<DynamicIconId> {
    pool().as_ref().and_then(|p| p.lookup_id(plugin, name))
}

/// `s` as a `&'static str`, copied once per distinct small host/contribution key string.
/// Never used for dynamic SVG icon bodies or names.
pub fn intern(s: &str) -> &'static str {
    let mut guard = pool();
    let pool = guard.get_or_insert_with(Pool::default);
    if let Some(&s) = pool.strings.get(s) {
        return s;
    }
    let leaked: &'static str = Box::leak(s.to_owned().into_boxed_str());
    pool.strings.insert(leaked);
    leaked
}

/// Registers an unnamed ephemeral host-generated icon (such as a `ui.progressCircle` ring) in the
/// dedicated bounded `ephemeral_icons` [`DynamicIconCache`], isolated from both plugin icons and
/// host-named QR codes. Returns both its generation-fenced id and cloned handle.
pub fn register_ephemeral(name: &str, view: f32, body: &str) -> Option<(DynamicIconId, OwnedIcon)> {
    if body.is_empty() {
        return None;
    }
    let mut guard = pool();
    let pool = guard.get_or_insert_with(Pool::default);
    let id = pool
        .ephemeral_icons
        .register_parts(name, normalize_view(view), body)
        .ok()?;
    let owned = pool.ephemeral_icons.peek(id)?.clone();
    Some((id, owned))
}

/// Registers plugin `plugin`'s icon `name` in its bounded [`DynamicIconCache`] and returns its
/// generation-fenced id. An empty `body` performs lookup only (`None` when absent or evicted).
/// Passing `plugin == ""` targets the dedicated bounded host icon cache (used by pairing QR codes).
pub fn intern_icon(plugin: &str, name: &str, body: &str, view: f32) -> Option<DynamicIconId> {
    if body.is_empty() {
        return lookup_id(plugin, name);
    }
    let (id, changed) = {
        let mut guard = pool();
        let pool = guard.get_or_insert_with(Pool::default);
        if plugin.is_empty() {
            pool.register_host_icon(name, view, body)?
        } else {
            pool.register_plugin_single(plugin, name, view, body).ok()?
        }
    };
    if changed {
        bump_named();
    }
    Some(id)
}

/// Replaces all icons registered for `plugin` with sanitized entries from `(name, svg)` pairs.
/// Withdraws icons no longer present, drops superseded entries from [`DynamicIconCache`]
/// immediately (mounted [`OwnedIcon`] clones stay alive until frame teardown), enforces
/// [`MAX_ICONS_PER_PLUGIN`] and [`MAX_ICON_BYTES_PER_PLUGIN`], logs every refusal in debug builds,
/// and returns rejected `(name, reason)` entries for the plugin console.
pub fn replace_plugin(plugin: &str, entries: &[(&str, &str)]) -> Vec<(String, String)> {
    let fingerprint = (!entries.is_empty()).then(|| {
        let mut h = DefaultHasher::new();
        entries.hash(&mut h);
        (entries.len(), h.finish())
    });
    let cached = fingerprint.is_some_and(|fp| {
        let mut guard = pool();
        let Some(pool) = guard.as_mut() else { return false };
        if pool.plugin_hashes.get(plugin) != Some(&fp) { return false; }
        let Some(prev) = pool.named.get(plugin).filter(|m| m.len() == entries.len()) else { return false };
        let icons = &mut pool.plugin_icons;
        entries.iter().all(|&(name, _)| prev.get(name).is_some_and(|&id| icons.get(id).is_some()))
    });
    if cached {
        #[cfg(not(target_arch = "wasm32"))] prewarm::discard(entries);
        return Vec::new();
    }
    let mut rejected = Vec::new();
    let mut sanitized: Vec<(&str, crate::svg::SanitizedIcon)> = Vec::new();
    let mut by_name: Option<HashMap<&str, usize>> = (entries.len() > 16)
        .then(|| HashMap::with_capacity(entries.len().min(MAX_ICONS_PER_PLUGIN)));
    for &(name, svg) in entries {
        let existing = by_name.as_ref().map_or_else(
            || sanitized.iter().position(|(n, _)| *n == name),
            |map| map.get(name).copied(),
        );
        if existing.is_none() && sanitized.len() >= MAX_ICONS_PER_PLUGIN {
            let why = format!("plugin exceeds {MAX_ICONS_PER_PLUGIN} icon limit");
            log_rejected(plugin, name, &why);
            rejected.push((name.to_owned(), why));
            continue;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let outcome = prewarm::take(svg).unwrap_or_else(|| crate::svg::sanitize(svg));
        #[cfg(target_arch = "wasm32")]
        let outcome = crate::svg::sanitize(svg);
        match outcome {
            Ok(clean) => {
                #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
                if clean.animated && clean.is_color {
                    use std::io::Write as _;
                    writeln!(
                        std::io::stderr(),
                        "plugin {plugin}: icons/{name}.svg is multi-colour; SVG animation elements are ignored and the icon renders static"
                    ).ok();
                }
                if !clean.body.is_empty() {
                    if let Some(idx) = existing {
                        sanitized[idx].1 = clean;
                    } else {
                        if let Some(map) = by_name.as_mut() {
                            map.insert(name, sanitized.len());
                        }
                        sanitized.push((name, clean));
                    }
                }
            }
            Err(why) => {
                log_rejected(plugin, name, &why);
                rejected.push((name.to_owned(), why));
            }
        }
    }
    let changed = {
        let mut guard = pool();
        let pool = guard.get_or_insert_with(Pool::default);
        let mut prev_map = pool.named.remove(plugin).unwrap_or_default();
        pool.plugin_hashes.remove(plugin);
        let mut next_map: HashMap<String, DynamicIconId> = HashMap::with_capacity(sanitized.len());
        let mut to_insert: Vec<(&str, OwnedIcon)> = Vec::new();
        let mut used_bytes = 0usize;
        let mut unchanged = prev_map.len() == sanitized.len();

        // Reuse identical live entries first so reloading unchanged icons keeps their monotonic
        // `OwnedIcon::id()`, and enforce the per-plugin byte cap before touching `plugin_icons` so
        // one heavy plugin cannot evict sibling plugins' icons.
        for (name, clean) in sanitized {
            let view = normalize_view(clean.view);
            let reused = prev_map.get(name).copied().and_then(|old_id| {
                let icon = pool.plugin_icons.peek(old_id)?;
                (icon.view().to_bits() == view.to_bits() && icon.body() == clean.body)
                    .then_some((old_id, icon.approx_bytes()))
            });
            if let Some((old_id, bytes)) = reused {
                if used_bytes.saturating_add(bytes) > MAX_ICON_BYTES_PER_PLUGIN {
                    unchanged = false;
                    let why =
                        format!("plugin exceeds {MAX_ICON_BYTES_PER_PLUGIN} byte icon budget");
                    log_rejected(plugin, name, &why);
                    rejected.push((name.to_owned(), why));
                    continue;
                }
                used_bytes = used_bytes.saturating_add(bytes);
                let _ = pool.plugin_icons.get(old_id);
                prev_map.remove(name);
                next_map.insert(name.to_owned(), old_id);
            } else {
                unchanged = false;
                let owned = make_plugin_icon(plugin, name, view, &clean.body);
                let bytes = owned.approx_bytes();
                if used_bytes.saturating_add(bytes) > MAX_ICON_BYTES_PER_PLUGIN {
                    let why =
                        format!("plugin exceeds {MAX_ICON_BYTES_PER_PLUGIN} byte icon budget");
                    log_rejected(plugin, name, &why);
                    rejected.push((name.to_owned(), why));
                    continue;
                }
                used_bytes = used_bytes.saturating_add(bytes);
                to_insert.push((name, owned));
            }
        }

        // Remove stale entries before inserting replacements to avoid transient double residency.
        let removed_any = !prev_map.is_empty();
        for old_id in prev_map.into_values() {
            pool.plugin_icons.remove(old_id);
        }

        let mut evicted_any = false;
        for (name, owned) in to_insert {
            match pool.insert_plugin_owned(owned) {
                Ok((id, evicted)) => {
                    evicted_any |= evicted;
                    next_map.insert(name.to_owned(), id);
                }
                Err(err) => {
                    let why = err.to_string();
                    log_rejected(plugin, name, &why);
                    rejected.push((name.to_owned(), why));
                }
            }
        }

        if evicted_any {
            next_map.retain(|_, id| pool.plugin_icons.contains(*id));
        }
        if !next_map.is_empty() {
            if let Some(fp) = fingerprint && rejected.is_empty() && !evicted_any && next_map.len() == entries.len() {
                pool.plugin_hashes.insert(plugin.to_owned(), fp);
            }
            pool.named.insert(plugin.to_owned(), next_map);
        }
        if removed_any || evicted_any {
            pool.plugin_icons.trim();
            pool.maybe_shrink();
        }
        !unchanged || removed_any || evicted_any
    };
    if changed {
        bump_named();
    }
    rejected
}

/// Withdraws all icons registered for `plugin` (on unload, disable, or trust revocation),
/// immediately removing their entries from [`DynamicIconCache`] and trimming excess capacity.
/// Mounted views holding cloned [`OwnedIcon`] handles keep rendering until frame teardown.
pub fn clear_plugin(plugin: &str) {
    {
        let mut guard = pool();
        let Some(pool) = guard.as_mut() else { return };
        pool.plugin_hashes.remove(plugin);
        let Some(prev) = pool.named.remove(plugin) else { return };
        for id in prev.into_values() {
            pool.plugin_icons.remove(id);
        }
        pool.plugin_icons.trim();
        pool.maybe_shrink();
    }
    bump_named();
}

/// Trims backing table capacity in all dynamic icon caches with `shrink_to` hysteresis and
/// releases per-thread resolved [`OwnedIcon`] clones on idle rest.
pub fn trim() {
    let drained_hashes = {
        let mut guard = pool();
        guard.as_mut().map(|pool| {
            pool.prune_evicted_plugin_names();
            pool.prune_evicted_host_names();
            pool.plugin_icons.trim();
            pool.host_icons.trim();
            pool.ephemeral_icons.trim();
            let hashes = std::mem::take(&mut pool.plugin_hashes);
            pool.maybe_shrink();
            hashes
        })
    };
    drop(drained_hashes);
    #[cfg(not(target_arch = "wasm32"))] prewarm::clear_on_trim();
    clear_tls_resolved();
}

/// Whether `plugin` currently has a live registered icon named `name`.
pub fn has_icon(plugin: &str, name: &str) -> bool {
    !plugin.is_empty() && lookup_id(plugin, name).is_some()
}

/// The active dynamic icon with generation-fenced `id` (`None` if removed or evicted).
pub fn icon(id: DynamicIconId) -> Option<OwnedIcon> {
    let mut guard = pool();
    let pool = guard.as_mut()?;
    pool.ephemeral_icons
        .get(id)
        .or_else(|| pool.host_icons.get(id))
        .or_else(|| pool.plugin_icons.get(id))
}

/// Plugin `plugin`'s icon `name`, else Desktop's icon by that name (`window-analytics`,
/// `chevron-right` …), else the host's panel icon by that name. `file:<file name>` is the file
/// icon Desktop's `FileIcon` draws for that file.
///
/// Static catalog icons return [`IconSource::Static`] with zero allocation and zero atomic
/// refcount overhead.
pub fn resolve(plugin: &str, name: &str) -> IconSource {
    // `file:<name>`: the file type icon Desktop's `FileIcon` draws for that name.
    if let Some(file) = name.strip_prefix("file:") {
        return IconSource::Static(rune_theme_opencode::file_icons::file(file));
    }
    // A render resolves the same few names many times: each thread remembers them until a
    // plugin or host names, withdraws, or evicts a named dynamic icon.
    let named = NAMED.load(Ordering::Acquire);
    let hit = RESOLVED.with_borrow_mut(|(at, seen)| {
        if *at != named {
            *at = named;
            seen.clear();
        }
        seen.get(&(plugin, name) as &dyn ResolvedKeyRef).cloned()
    });
    if let Some(icon) = hit {
        return icon;
    }
    let found = resolve_fresh(plugin, name);
    if NAMED.load(Ordering::Acquire) == named {
        RESOLVED.with_borrow_mut(|(_, seen)| {
            if seen.len() < MAX_TLS_RESOLVED {
                seen.insert(ResolvedKey(plugin.into(), name.into()), found.clone());
            }
        });
    }
    found
}

fn resolve_fresh(plugin: &str, name: &str) -> IconSource {
    // `<owner>:<icon>`: explicit plugin-qualified icon name for cross-surface persistence
    // (such as closed tabs or menus). Never falls through to another plugin's icon when unloaded.
    if let Some((owner, icon_name)) = name.split_once(':')
        && !owner.is_empty()
        && !icon_name.is_empty()
    {
        let found = pool()
            .as_mut()
            .and_then(|p| p.resolve_plugin(owner, icon_name));
        return found.map_or_else(
            || IconSource::Static(panel_icon(icon_name)),
            IconSource::Dynamic,
        );
    }
    let dynamic = pool().as_mut().and_then(|p| {
        let own = if plugin.is_empty() {
            None
        } else {
            p.resolve_plugin(plugin, name)
        };
        // Host-generated named icons (such as pairing QR codes) live in `host_icons`.
        own.or_else(|| p.resolve_host(name))
    });
    if let Some(owned) = dynamic {
        return IconSource::Dynamic(owned);
    }
    IconSource::Static(
        crate::native_icons::named(name)
            .or_else(|| theme::theme_icon(name))
            .unwrap_or_else(|| panel_icon(name)),
    )
}
