//! `IconPool`: host-interned strings and lifetime-managed dynamic plugin SVG icons.
//!
//! `rune::El::role` and command/panel keys take `&'static str` via [`intern`]. Dynamic SVG icons
//! (`rune::Icon`) keep their own owned allocations outside the permanent string interner, keyed
//! by exact `(plugin, name, view, body)` identity:
//! - Reloading identical content reuses the same slot id and `&'static Icon` pointer.
//! - Icons that were never resolved into a `&'static Icon` drop immediately on replace or unload.
//! - Exposed icons move into a bounded retired quarantine (capped by generation age, count, and
//!   total string bytes) so existing rendered handles stay valid across active frames; evicted
//!   entries drop their SVG bodies and generated names and park empty `Icon` shells in a bounded
//!   tombstone ring so `rune-text`'s address-keyed caches do not immediately alias fresh icons.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use rune::Icon;

/// Desktop's `terminal` icon (`additional-icons.ts`): a prompt in a box.
pub static TERMINAL_ICON: Icon = Icon {
    name: "terminal-tab",
    view: 20.0,
    body: r#"<path d="M6.5 8L8.64286 10L6.5 12M10.9286 12H13.5M2 18H18V2H2V18Z" stroke="currentColor" stroke-linecap="square" fill="none"/>"#,
};

/// Hard cap on distinct icon files one plugin may register.
pub const MAX_ICONS_PER_PLUGIN: usize = 64;

/// Maximum number of stale reload/unload generations whose exposed SVG bodies stay resident.
const MAX_RETIRED_GENERATIONS: u64 = 4;

/// Maximum count of retired exposed icons kept resident with their SVG bodies.
const MAX_RETIRED_ICONS: usize = 64;

/// Maximum total string bytes (`name` + `body`) held by retired exposed icons before older
/// generations are evicted.
const MAX_RETIRED_BYTES: usize = 512 * 1024;

/// Maximum count of empty `Icon` shells kept after SVG bodies drop so `rune-text`'s address-keyed
/// caches (`color_icons.kinds`, `atlas.icons`, `animated_icons.plans`) avoid immediate ABA reuse
/// across rapid hot-reloads (~20 KiB ceiling).
const MAX_ICON_TOMBSTONES: usize = 512;

type ResolvedCache = (u64, Vec<(Box<str>, Box<str>, &'static Icon)>);

/// Heap-allocated `Icon` and its backing `name` / `body` strings stored as raw pointers so moving
/// this owner between collections never retags outstanding shared `&'static` references.
struct ExposedIcon {
    icon: *mut Icon,
    name: *mut str,
    body: *mut str,
}

#[allow(unsafe_code)]
// SAFETY: `ExposedIcon` exclusively owns its heap allocations and is only mutated/dropped while
// holding the global `POOL` mutex; shared `&'static Icon` readers only perform immutable reads.
unsafe impl Send for ExposedIcon {}

impl ExposedIcon {
    fn new(plugin: &str, name: &str, content: u64, view: f32, body: Box<str>) -> Self {
        // Unique generated name for cache/memo keys (e.g. dock tab stamps).
        let icon_name = format!("plugin-{plugin}-{name}-{content:016x}").into_boxed_str();
        let name_ptr = Box::into_raw(icon_name);
        let body_ptr = Box::into_raw(body);
        #[allow(unsafe_code)]
        let (name_ref, body_ref): (&'static str, &'static str) = {
            // SAFETY: `name_ptr` and `body_ptr` point to valid immutable UTF-8 heap slices derived
            // directly from `Box::into_raw`; they stay alive and unmutated until `ExposedIcon` is
            // evicted from the retired quarantine (or dropped).
            unsafe { (&*name_ptr, &*body_ptr) }
        };
        let icon_ptr = Box::into_raw(Box::new(Icon { name: name_ref, view, body: body_ref }));
        Self { icon: icon_ptr, name: name_ptr, body: body_ptr }
    }

    fn as_static(&self) -> &'static Icon {
        #[allow(unsafe_code)]
        // SAFETY: `self.icon` points to a valid initialized `Icon` kept alive through active use
        // and the bounded retired quarantine window.
        unsafe { &*self.icon }
    }

    fn body(&self) -> &str {
        #[allow(unsafe_code)]
        // SAFETY: `self.body` remains valid and immutable for the lifetime of `self`.
        unsafe { &*self.body }
    }

    fn byte_len(&self) -> usize {
        #[allow(unsafe_code)]
        // SAFETY: `self.name` and `self.body` remain valid and immutable for the lifetime of `self`.
        unsafe { (&*self.name).len() + (&*self.body).len() }
    }

    fn into_tombstone(self) -> IconShell {
        let (icon, name, body) = (self.icon, self.name, self.body);
        std::mem::forget(self);
        #[allow(unsafe_code)]
        // SAFETY: `self` exclusively owns `icon`, `name`, and `body` from `Box::into_raw` in
        // `ExposedIcon::new`. Eviction runs only after the icon ages past the retired quarantine
        // (or on `reclaim_retired` at idle rest). Overwriting `*icon` with empty `'static` slices
        // precedes freeing `name` and `body` so the quarantined shell never retains dangling slices.
        unsafe {
            icon.write(Icon { name: "", view: 16.0, body: "" });
            drop(Box::from_raw(name));
            drop(Box::from_raw(body));
        }
        IconShell(icon)
    }
}

impl Drop for ExposedIcon {
    fn drop(&mut self) {
        #[allow(unsafe_code)]
        // SAFETY: `self.icon`, `self.name`, and `self.body` were created via `Box::into_raw` in
        // `ExposedIcon::new` and are released once (`into_tombstone` calls `mem::forget(self)`).
        unsafe {
            drop(Box::from_raw(self.icon));
            drop(Box::from_raw(self.name));
            drop(Box::from_raw(self.body));
        }
    }
}

/// Empty quarantined `Icon` allocation whose SVG body and name have already been freed.
struct IconShell(*mut Icon);

#[allow(unsafe_code)]
// SAFETY: `IconShell` exclusively owns its heap allocation behind the `POOL` mutex.
unsafe impl Send for IconShell {}

impl Drop for IconShell {
    fn drop(&mut self) {
        #[allow(unsafe_code)]
        // SAFETY: `self.0` was created via `Box::into_raw` in `ExposedIcon::new` and transferred
        // uniquely via `ExposedIcon::into_tombstone`.
        unsafe {
            drop(Box::from_raw(self.0));
        }
    }
}

enum IconStorage {
    Unexposed { body: Box<str> },
    Exposed(ExposedIcon),
}

struct Slot {
    plugin: Box<str>,
    name: Box<str>,
    view: f32,
    content: u64,
    refs: u32,
    retired_gen: Option<u64>,
    storage: IconStorage,
}

impl Slot {
    fn body(&self) -> &str {
        match &self.storage {
            IconStorage::Unexposed { body } => body,
            IconStorage::Exposed(exposed) => exposed.body(),
        }
    }

    fn matches(&self, plugin: &str, name: &str, body: &str, view: f32) -> bool {
        self.view.to_bits() == view.to_bits()
            && self.plugin.as_ref() == plugin
            && self.name.as_ref() == name
            && self.body() == body
    }

    fn byte_len(&self) -> usize {
        match &self.storage {
            IconStorage::Unexposed { body } => body.len(),
            IconStorage::Exposed(exposed) => exposed.byte_len(),
        }
    }

    fn expose(&mut self) -> &'static Icon {
        let body = match &mut self.storage {
            IconStorage::Exposed(exposed) => return exposed.as_static(),
            IconStorage::Unexposed { body } => std::mem::take(body),
        };
        let exposed = ExposedIcon::new(&self.plugin, &self.name, self.content, self.view, body);
        let ptr = exposed.as_static();
        self.storage = IconStorage::Exposed(exposed);
        ptr
    }
}

enum Bucket {
    One(u32),
    Many(Vec<u32>),
}

impl Bucket {
    fn as_slice(&self) -> &[u32] {
        match self {
            Self::One(id) => std::slice::from_ref(id),
            Self::Many(ids) => ids,
        }
    }

    fn push(&mut self, id: u32) {
        match self {
            Self::One(first) => *self = Self::Many(vec![*first, id]),
            Self::Many(ids) => ids.push(id),
        }
    }

    /// Removes `id`, returning `true` when the bucket is now empty.
    fn remove(&mut self, id: u32) -> bool {
        match self {
            Self::One(first) => *first == id,
            Self::Many(ids) => {
                if let Some(pos) = ids.iter().position(|&v| v == id) {
                    ids.swap_remove(pos);
                }
                match ids.as_slice() {
                    [] => true,
                    [only] => {
                        *self = Self::One(*only);
                        false
                    }
                    _ => false,
                }
            }
        }
    }
}

struct Pool {
    /// Permanent small host strings handed out via [`intern`] (never dynamic SVG bodies).
    strings: BTreeSet<&'static str>,
    /// Next candidate non-zero slot id (`0` means no icon).
    next_id: u32,
    /// Active and retired (quarantined) icon slots keyed by non-zero id.
    slots: HashMap<u32, Slot>,
    /// Plugin → name → active icon id.
    named: HashMap<String, HashMap<String, u32>>,
    /// Content hash → active/retired slot id(s), verified by full equality on lookup.
    by_content: HashMap<u64, Bucket>,
    /// FIFO queue of retired exposed slot ids kept resident for in-flight rendered handles.
    retired: VecDeque<u32>,
    /// Sum of `name.len() + body.len()` across all slots currently in `retired`.
    retired_bytes: usize,
    /// Monotonic counter incremented on each reload/unload that retires at least one exposed icon.
    retire_gen: u64,
    /// Bounded ring of empty `Icon` shells preventing immediate address reuse in `rune-text`.
    tombstones: VecDeque<IconShell>,
}

impl Default for Pool {
    fn default() -> Self {
        Self {
            strings: BTreeSet::new(),
            next_id: 1,
            slots: HashMap::new(),
            named: HashMap::new(),
            by_content: HashMap::new(),
            retired: VecDeque::new(),
            retired_bytes: 0,
            retire_gen: 0,
            tombstones: VecDeque::new(),
        }
    }
}

impl Pool {
    fn alloc_id(&mut self) -> u32 {
        loop {
            let id = self.next_id;
            self.next_id = if id == u32::MAX { 1 } else { id + 1 };
            if id != 0 && !self.slots.contains_key(&id) {
                return id;
            }
        }
    }

    fn insert_content(&mut self, content: u64, id: u32) {
        self.by_content
            .entry(content)
            .and_modify(|bucket| bucket.push(id))
            .or_insert(Bucket::One(id));
    }

    fn remove_content(&mut self, content: u64, id: u32) {
        let empty = self
            .by_content
            .get_mut(&content)
            .is_some_and(|bucket| bucket.remove(id));
        if empty {
            self.by_content.remove(&content);
        }
    }

    fn find_content(&self, content: u64, plugin: &str, name: &str, body: &str, view: f32) -> Option<u32> {
        let bucket = self.by_content.get(&content)?;
        bucket
            .as_slice()
            .iter()
            .copied()
            .find(|id| self.slots.get(id).is_some_and(|s| s.matches(plugin, name, body, view)))
    }

    /// Acquires a slot for `(plugin, name, body, view)` and increments its active refcount.
    /// Reuses an active slot or resurrects a matching slot still inside the retired quarantine.
    fn acquire_slot(&mut self, plugin: &str, name: &str, body: &str, view: f32) -> u32 {
        let view = normalize_view(view);
        let content = content_hash(plugin, name, body, view);
        if let Some(id) = self.find_content(content, plugin, name, body, view) {
            let was_retired = self.slots.get(&id).is_some_and(|s| s.refs == 0);
            if was_retired {
                if let Some(pos) = self.retired.iter().position(|&rid| rid == id) {
                    self.retired.remove(pos);
                }
                if let Some(slot) = self.slots.get_mut(&id) {
                    self.retired_bytes = self.retired_bytes.saturating_sub(slot.byte_len());
                    slot.retired_gen = None;
                }
            }
            if let Some(slot) = self.slots.get_mut(&id) {
                slot.refs = slot.refs.saturating_add(1);
            }
            return id;
        }
        let id = self.alloc_id();
        self.slots.insert(
            id,
            Slot {
                plugin: plugin.into(),
                name: name.into(),
                view,
                content,
                refs: 1,
                retired_gen: None,
                storage: IconStorage::Unexposed { body: body.into() },
            },
        );
        self.insert_content(content, id);
        id
    }

    fn release_batch(&mut self, ids: impl IntoIterator<Item = u32>) {
        let mut batch_gen: Option<u64> = None;
        let mut dropped_any = false;
        for id in ids {
            let is_exposed = {
                let Some(slot) = self.slots.get_mut(&id) else { continue };
                slot.refs = slot.refs.saturating_sub(1);
                if slot.refs > 0 {
                    continue;
                }
                matches!(slot.storage, IconStorage::Exposed(_))
            };
            if is_exposed {
                let gen_id = *batch_gen.get_or_insert_with(|| {
                    self.retire_gen = self.retire_gen.saturating_add(1);
                    self.retire_gen
                });
                if let Some(slot) = self.slots.get_mut(&id) {
                    slot.retired_gen = Some(gen_id);
                    self.retired_bytes = self.retired_bytes.saturating_add(slot.byte_len());
                    self.retired.push_back(id);
                }
            } else {
                self.drop_slot(id);
                dropped_any = true;
            }
        }
        if batch_gen.is_some() {
            self.evict_retired();
        }
        if dropped_any || batch_gen.is_some() {
            self.maybe_shrink();
        }
    }

    fn drop_slot(&mut self, id: u32) {
        if let Some(slot) = self.slots.remove(&id) {
            self.remove_content(slot.content, id);
        }
    }

    fn evict_retired_slot(&mut self, id: u32) {
        let Some(slot) = self.slots.remove(&id) else { return };
        self.remove_content(slot.content, id);
        self.retired_bytes = self.retired_bytes.saturating_sub(slot.byte_len());
        if let IconStorage::Exposed(exposed) = slot.storage {
            if self.tombstones.len() >= MAX_ICON_TOMBSTONES {
                self.tombstones.pop_front();
            }
            self.tombstones.push_back(exposed.into_tombstone());
        }
    }

    fn evict_retired(&mut self) {
        while let Some(&front_id) = self.retired.front() {
            let Some(slot) = self.slots.get(&front_id) else {
                self.retired.pop_front();
                continue;
            };
            let retired_gen = slot.retired_gen.unwrap_or(self.retire_gen);
            // Keep icons retired by the current mutation intact so in-flight frames finish safely.
            if retired_gen == self.retire_gen {
                break;
            }
            let too_old = self.retire_gen.saturating_sub(retired_gen) >= MAX_RETIRED_GENERATIONS;
            let over_count = self.retired.len() > MAX_RETIRED_ICONS;
            let over_bytes = self.retired_bytes > MAX_RETIRED_BYTES;
            if !too_old && !over_count && !over_bytes {
                break;
            }
            self.retired.pop_front();
            self.evict_retired_slot(front_id);
        }
    }

    fn maybe_shrink(&mut self) {
        let slot_cap = self.slots.len().saturating_mul(2).max(16);
        if self.slots.capacity() > slot_cap {
            self.slots.shrink_to(slot_cap);
        }
        let content_cap = self.by_content.len().saturating_mul(2).max(16);
        if self.by_content.capacity() > content_cap {
            self.by_content.shrink_to(content_cap);
        }
        let retired_cap = self.retired.len().saturating_mul(2).max(16);
        if self.retired.capacity() > retired_cap {
            self.retired.shrink_to(retired_cap);
        }
        let named_cap = self.named.len().saturating_mul(2).max(8);
        if self.named.capacity() > named_cap {
            self.named.shrink_to(named_cap);
        }
    }

    fn resolve_active(&mut self, plugin: &str, name: &str) -> Option<&'static Icon> {
        let id = self.named.get(plugin)?.get(name).copied()?;
        let slot = self.slots.get_mut(&id)?;
        (slot.refs > 0).then(|| slot.expose())
    }
}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);

fn pool() -> MutexGuard<'static, Option<Pool>> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

fn normalize_view(view: f32) -> f32 {
    if view > 0.0 && view.is_finite() { view } else { 16.0 }
}

fn content_hash(plugin: &str, name: &str, body: &str, view: f32) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    (plugin, name, body, view.to_bits()).hash(&mut h);
    h.finish()
}

fn lookup_id(plugin: &str, name: &str) -> u32 {
    pool()
        .as_ref()
        .and_then(|p| p.named.get(plugin)?.get(name).copied())
        .unwrap_or(0)
}

/// `s` as a `&'static str`, copied once per distinct string.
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

/// Copies plugin `plugin`'s icon `name` into the pool and returns its id. An empty `body` only
/// looks the name up (0 when the plugin has none by that name). Replacing an existing icon
/// retires or drops the previous version cleanly.
pub fn intern_icon(plugin: &str, name: &str, body: &str, view: f32) -> u32 {
    if body.is_empty() {
        return lookup_id(plugin, name);
    }
    let mut guard = pool();
    let pool = guard.get_or_insert_with(Pool::default);
    let id = pool.acquire_slot(plugin, name, body, view);
    let prev = pool
        .named
        .entry(plugin.to_owned())
        .or_default()
        .insert(name.to_owned(), id);
    if prev == Some(id) {
        if let Some(slot) = pool.slots.get_mut(&id) {
            slot.refs = slot.refs.saturating_sub(1);
        }
        return id;
    }
    if let Some(prev_id) = prev {
        pool.release_batch(std::iter::once(prev_id));
    }
    NAMED.fetch_add(1, Ordering::Relaxed);
    id
}

/// Moves whenever a plugin names or withdraws an icon, so a name [`resolve`] remembered resolves again.
static NAMED: AtomicU64 = AtomicU64::new(0);

/// Sanitizes and interns plugin `plugin`'s SVG file as its icon `name`, returning an error reason
/// without interning anything when the SVG fails hostile-input checks.
pub fn intern_svg(plugin: &str, name: &str, svg: &str) -> Result<(), String> {
    let clean = match crate::svg::sanitize(svg) {
        Ok(clean) => clean,
        Err(why) => {
            #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
            eprintln!("plugin {plugin}: icons/{name}.svg rejected: {why}");
            return Err(why);
        }
    };
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    if clean.animated && clean.is_color {
        eprintln!("plugin {plugin}: icons/{name}.svg is multi-colour; SVG animation elements are ignored and the icon renders static");
    }
    if intern_icon(plugin, name, &clean.body, clean.view) == 0 {
        return Err("failed to intern sanitized icon".into());
    }
    Ok(())
}

/// Replaces all icons registered for `plugin` with sanitized entries from `(name, svg)` pairs.
/// Withdraws icons no longer present, retires or drops superseded SVG bodies, enforces
/// [`MAX_ICONS_PER_PLUGIN`], logs every refusal in debug builds, and returns rejected
/// `(name, reason)` entries so the host can log them to the plugin console.
pub fn replace_plugin(plugin: &str, entries: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut rejected = Vec::new();
    let mut sanitized: Vec<(&str, crate::svg::SanitizedIcon)> = Vec::new();
    for &(name, svg) in entries {
        let existing = sanitized.iter().position(|(n, _)| *n == name);
        if existing.is_none() && sanitized.len() >= MAX_ICONS_PER_PLUGIN {
            let why = format!("plugin exceeds {MAX_ICONS_PER_PLUGIN} icon limit");
            #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
            eprintln!("plugin {plugin}: icons/{name}.svg rejected: {why}");
            rejected.push((name.to_owned(), why));
            continue;
        }
        match crate::svg::sanitize(svg) {
            Ok(clean) => {
                #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
                if clean.animated && clean.is_color {
                    eprintln!("plugin {plugin}: icons/{name}.svg is multi-colour; SVG animation elements are ignored and the icon renders static");
                }
                if !clean.body.is_empty() {
                    if let Some(idx) = existing {
                        sanitized[idx].1 = clean;
                    } else {
                        sanitized.push((name, clean));
                    }
                }
            }
            Err(why) => {
                #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
                eprintln!("plugin {plugin}: icons/{name}.svg rejected: {why}");
                rejected.push((name.to_owned(), why));
            }
        }
    }
    let mut guard = pool();
    let pool = guard.get_or_insert_with(Pool::default);
    let mut next_map: HashMap<String, u32> = HashMap::with_capacity(sanitized.len());
    for (name, clean) in sanitized {
        let id = pool.acquire_slot(plugin, name, &clean.body, clean.view);
        next_map.insert(name.to_owned(), id);
    }
    let prev_map = pool.named.remove(plugin);
    let changed = match &prev_map {
        Some(prev) => *prev != next_map,
        None => !next_map.is_empty(),
    };
    if !next_map.is_empty() {
        pool.named.insert(plugin.to_owned(), next_map);
    }
    if let Some(prev) = prev_map {
        pool.release_batch(prev.into_values());
    }
    if changed {
        NAMED.fetch_add(1, Ordering::Relaxed);
    }
    rejected
}

/// Withdraws all icons registered for `plugin` (on unload, disable, or trust revocation),
/// dropping unexposed SVG bodies immediately and retiring exposed handles into the bounded queue.
pub fn clear_plugin(plugin: &str) {
    let mut guard = pool();
    if let Some(pool) = guard.as_mut()
        && let Some(prev) = pool.named.remove(plugin)
    {
        pool.release_batch(prev.into_values());
        NAMED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Drops SVG bodies and generated names for all retired dynamic icons queued by earlier reloads
/// or unloads, parking empty `Icon` shells in the bounded tombstone ring. Safe to invoke on idle
/// rest once active views have rebuilt past prior icon generations.
pub fn reclaim_retired() {
    let mut guard = pool();
    let Some(pool) = guard.as_mut() else { return };
    if pool.retired.is_empty() {
        return;
    }
    while let Some(id) = pool.retired.pop_front() {
        pool.evict_retired_slot(id);
    }
    pool.retired_bytes = 0;
    pool.maybe_shrink();
}

/// Whether `plugin` currently has a registered icon named `name`.
pub fn has_icon(plugin: &str, name: &str) -> bool {
    !plugin.is_empty() && lookup_id(plugin, name) != 0
}

/// The active icon with id `id` (`None` for `0`, unknown, or retired ids).
pub fn icon(id: u32) -> Option<&'static Icon> {
    if id == 0 {
        return None;
    }
    let mut guard = pool();
    let slot = guard.as_mut()?.slots.get_mut(&id)?;
    (slot.refs > 0).then(|| slot.expose())
}

/// Plugin `plugin`'s icon `name`, else Desktop's icon by that name (`window-analytics`,
/// `chevron-right` …), else the host's panel icon by that name. `file:<file name>` is the file
/// icon Desktop's `FileIcon` draws for that file.
pub fn resolve(plugin: &str, name: &str) -> &'static Icon {
    // `file:<name>`: the file type icon Desktop's `FileIcon` draws for that name.
    if let Some(file) = name.strip_prefix("file:") {
        return rune_theme_opencode::file_icons::file(file);
    }
    // A render resolves the same few names many times: each thread remembers them until a
    // plugin names an icon of its own.
    thread_local! {
        static RESOLVED: std::cell::RefCell<ResolvedCache> = std::cell::RefCell::default();
    }
    let named = NAMED.load(Ordering::Relaxed);
    let hit = RESOLVED.with_borrow_mut(|(at, seen)| {
        if *at != named {
            *at = named;
            seen.clear();
        }
        seen.iter().find(|(p, n, _)| **n == *name && **p == *plugin).map(|(_, _, icon)| *icon)
    });
    if let Some(icon) = hit {
        return icon;
    }
    let found = resolve_fresh(plugin, name);
    RESOLVED.with_borrow_mut(|(_, seen)| {
        if seen.len() < 128 {
            seen.push((plugin.into(), name.into(), found));
        }
    });
    found
}

/// Fallback icon lookup for standard panel icon names (matching `opencode-feature-panels`'s
/// `icon_by_name`).
pub fn panel_icon(name: &str) -> &'static Icon {
    use rune_theme_opencode::icons as ic;
    match name {
        "globe" => &ic::GLOBE,
        // Desktop's `terminal` icon: the prompt in its box, as the terminal tabs draw it.
        "terminal" => &TERMINAL_ICON,
        "console" => &ic::CONSOLE,
        "review" => &ic::REVIEW,
        "code" => &ic::CODE_LINES,
        "file-tree" => &ic::FILE_TREE,
        _ => &ic::FOLDER,
    }
}

fn resolve_fresh(plugin: &str, name: &str) -> &'static Icon {
    // `<owner>:<icon>`: explicit plugin-qualified icon name for cross-surface persistence
    // (such as closed tabs or menus). Never falls through to another plugin's icon when unloaded.
    if let Some((owner, icon_name)) = name.split_once(':')
        && !owner.is_empty()
        && !icon_name.is_empty()
    {
        let found = pool().as_mut().and_then(|p| p.resolve_active(owner, icon_name));
        return found.unwrap_or_else(|| panel_icon(icon_name));
    }
    let dynamic = pool().as_mut().and_then(|p| {
        p.resolve_active(plugin, name)
            // Icons the host made itself (a QR code) go by the empty plugin.
            .or_else(|| if plugin.is_empty() { None } else { p.resolve_active("", name) })
    });
    dynamic
        .or_else(|| crate::native_icons::named(name))
        .or_else(|| theme_icon(name))
        .unwrap_or_else(|| panel_icon(name))
}

/// Desktop's icon named `name`, from a map built on first use.
fn theme_icon(name: &str) -> Option<&'static Icon> {
    static BY_NAME: std::sync::OnceLock<HashMap<&'static str, &'static Icon>> = std::sync::OnceLock::new();
    BY_NAME
        .get_or_init(|| rune_theme_opencode::icons::ALL.iter().rev().map(|i| (i.name, *i)).collect())
        .get(name)
        .copied()
}
