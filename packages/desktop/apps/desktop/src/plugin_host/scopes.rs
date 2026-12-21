//! Per-[`SurfaceScope`] plugin surface invalidation epochs and scoped version hashing.
//!
//! Global `plugin_host::EPOCH` still advances on every host/lifecycle wakeup so `lifecycle::poll`,
//! `PluginPollState` quiescence, and `tick_cadence` wake immediately. Shell UI regions instead hash
//! only their own [`SurfaceScope`] epoch plus the `(id, listed, running, adopted_vm, surface_version)`
//! and recorded `cx::Dep`s of plugins actually contributing to that scope, so waking or updating an
//! isolated plugin (for example `goal` in `Composer`) never busts unrelated Titlebar, Sidebar,
//! Session, Header, or Panels `region_with` caches.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_spec::{ContributionKind, MenuName, SlotName};

use super::{Overlay, feature, panels, plugin, ui};
use crate::App;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum SurfaceScope {
    Panels = 0,
    Titlebar = 1,
    Sidebar = 2,
    Session = 3,
    Header = 4,
    Composer = 5,
}

const SCOPE_COUNT: usize = 6;
const MASK_PANELS: u8 = 1 << (SurfaceScope::Panels as u8);
const MASK_TITLEBAR: u8 = 1 << (SurfaceScope::Titlebar as u8);
const MASK_SIDEBAR: u8 = 1 << (SurfaceScope::Sidebar as u8);
const MASK_SESSION: u8 = 1 << (SurfaceScope::Session as u8);
const MASK_HEADER: u8 = 1 << (SurfaceScope::Header as u8);
const MASK_COMPOSER: u8 = 1 << (SurfaceScope::Composer as u8);
const MASK_PAGE_SLOTS: u8 = 1 << 6;
const MASK_WINDOW_SLOTS: u8 = 1 << 7;
const MASK_ALL: u8 = 0xFF;

const VERSION_CACHE_SLOTS: usize = 8;

struct ScopeIndexEntry {
    plugins_id: u64,
    plugins_ver: u64,
    contrib_epoch: u64,
    by_scope: [Option<Rc<[usize]>>; SCOPE_COUNT],
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SurfaceVersionKey {
    plugins_id: u64,
    plugins_ver: u64,
    view_runs: u64,
    mutation_epoch: (u64, u64),
    plugin_epoch: u64,
    contrib_epoch: u64,
    vm_entry_gen: u64,
    renders: u64,
    locale: usize,
    laid_w_bits: u32,
    drag_side_w_bits: Option<u32>,
    tree_width_gen: u64,
    panel_scale_bits: u32,
    panel_width_bits: u32,
    last_sidebar_panel_w_bits: u32,
    narrow: bool,
    files_ready: bool,
    include_titlebar_hover: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ComposerSurfacesKey {
    plugins_id: u64,
    plugins_ver: u64,
    scope_epoch: u64,
    contrib_epoch: u64,
    vm_entry_gen: u64,
    locale: usize,
    reduced_motion: bool,
}

struct SurfaceVersionEntry {
    key: SurfaceVersionKey,
    version: u64,
    reads: rune::Reads,
}

thread_local! {
    static SCOPE_EPOCHS: [Cell<u64>; SCOPE_COUNT] = const {
        [
            Cell::new(0),
            Cell::new(0),
            Cell::new(0),
            Cell::new(0),
            Cell::new(0),
            Cell::new(0),
        ]
    };
    static PAGE_SLOTS_EPOCH: Cell<u64> = const { Cell::new(0) };
    static WINDOW_SLOTS_EPOCH: Cell<u64> = const { Cell::new(0) };
    static COMPOSER_PILL_CONTRIB_EPOCH: Cell<u64> = const { Cell::new(0) };
    static VM_ENTRY_GEN: Cell<u64> = const { Cell::new(0) };
    static VERSION_CACHE_DEPTH: Cell<u32> = const { Cell::new(0) };
    static VERSION_CACHE: RefCell<[Option<SurfaceVersionEntry>; VERSION_CACHE_SLOTS]> = const {
        RefCell::new([const { None }; VERSION_CACHE_SLOTS])
    };
    static COMPOSER_VERSION_CACHE: Cell<Option<(ComposerSurfacesKey, u64)>> = const { Cell::new(None) };
    static SCOPE_INDEX: RefCell<VecDeque<ScopeIndexEntry>> = const { RefCell::new(VecDeque::new()) };
}

/// Invalidates the per-pass [`surfaces_version_for`] cache after any plugin VM entry.
#[inline]
pub(crate) fn note_vm_entry() {
    VM_ENTRY_GEN.set(VM_ENTRY_GEN.get().wrapping_add(1));
}

/// Runs `f` with the per-pass [`surfaces_version_for`] cache enabled on this thread.
///
/// Clears all slots when the outermost guard drops so no `rune::Reads` buffers stay retained across
/// frames or past window close, and calls outside a guarded pass always hash fresh.
pub(crate) fn with_surface_version_cache<R>(f: impl FnOnce() -> R) -> R {
    struct Guard(u32);
    impl Drop for Guard {
        fn drop(&mut self) {
            VERSION_CACHE_DEPTH.set(self.0);
            if self.0 == 0 {
                VERSION_CACHE.with(|cache| {
                    if let Ok(mut slots) = cache.try_borrow_mut() {
                        slots.fill_with(|| None);
                    }
                });
            }
        }
    }
    let prev = VERSION_CACHE_DEPTH.get();
    VERSION_CACHE_DEPTH.set(prev.saturating_add(1));
    let _guard = Guard(prev);
    f()
}

#[inline]
fn version_cache_slot(scope: SurfaceScope, include_titlebar_hover: bool) -> usize {
    match scope {
        SurfaceScope::Panels => 0,
        SurfaceScope::Titlebar => 1 + usize::from(include_titlebar_hover),
        SurfaceScope::Sidebar => 3 + usize::from(include_titlebar_hover),
        SurfaceScope::Session => 5,
        SurfaceScope::Header => 6,
        SurfaceScope::Composer => 7,
    }
}

fn surface_version_key(app: &App, scope: SurfaceScope, include_titlebar_hover: bool) -> SurfaceVersionKey {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let panels_scope = scope == SurfaceScope::Panels;
    let ready = panels_scope.then(|| crate::files::split::ready_module(app)).flatten();
    SurfaceVersionKey {
        plugins_id: rune::Tracked::id(&app.plugins),
        plugins_ver: rune::Tracked::version(&app.plugins),
        view_runs: app.view_runs(),
        mutation_epoch: rune::tracked::current_mutation_epoch(),
        plugin_epoch: super::epoch(),
        contrib_epoch: super::contrib::epoch(),
        vm_entry_gen: VM_ENTRY_GEN.get(),
        renders: plugins.renders.get(),
        locale: opencode_i18n::I18N.locale_untracked(),
        laid_w_bits: app
            .kernel
            .slots
            .try_untracked(&crate::panels::SIDE)
            .map_or(0, |s| s.laid_w.get().to_bits()),
        drag_side_w_bits: plugins.drag_side_width.get().map(f32::to_bits),
        tree_width_gen: ready.as_ref().map_or(0, |m| (m.tree_width_generation)()),
        panel_scale_bits: if panels_scope { plugins.panel_scale.get().to_bits() } else { 0 },
        panel_width_bits: if panels_scope { plugins.panel_width.get().to_bits() } else { 0 },
        last_sidebar_panel_w_bits: if panels_scope { plugins.last_sidebar_panel_w.get().to_bits() } else { 0 },
        narrow: rune::Tracked::untracked(&app.layout).narrow.is_narrow(),
        files_ready: ready.is_some(),
        include_titlebar_hover,
    }
}

fn scope_indices(app: &App, scope: SurfaceScope) -> Option<Rc<[usize]>> {
    const CAP: usize = 4;
    let plugins_id = rune::Tracked::id(&app.plugins);
    let plugins_ver = rune::Tracked::version(&app.plugins);
    let contrib_epoch = super::contrib::epoch();
    SCOPE_INDEX.with_borrow_mut(|entries| {
        if let Some(pos) = entries.iter().position(|e| {
            e.plugins_id == plugins_id && e.plugins_ver == plugins_ver && e.contrib_epoch == contrib_epoch
        }) {
            return entries[pos].by_scope[scope as usize].clone();
        }
        let plugins = rune::Tracked::untracked(&app.plugins);
        let mut lists: [Vec<usize>; SCOPE_COUNT] = [const { Vec::new() }; SCOPE_COUNT];
        for (idx, p) in plugins.list.iter().enumerate() {
            let mask = contribs_mask(&p.half.contribs.borrow());
            for (s, list) in lists.iter_mut().enumerate() {
                if (mask & (1u8 << s)) != 0 {
                    list.push(idx);
                }
            }
        }
        let next = ScopeIndexEntry {
            plugins_id,
            plugins_ver,
            contrib_epoch,
            by_scope: lists.map(|list| (!list.is_empty()).then(|| Rc::from(list))),
        };
        let pos = if let Some(pos) = entries.iter().position(|e| e.plugins_id == plugins_id) {
            entries[pos] = next;
            pos
        } else {
            if entries.len() >= CAP {
                entries.pop_front();
            }
            entries.push_back(next);
            entries.len() - 1
        };
        entries[pos].by_scope[scope as usize].clone()
    })
}

fn bump_mask(mask: u8) {
    super::bump();
    if (mask & 0x3F) != 0 {
        SCOPE_EPOCHS.with(|epochs| {
            for (idx, cell) in epochs.iter().enumerate() {
                if (mask & (1u8 << idx)) != 0 {
                    cell.set(cell.get().wrapping_add(1));
                }
            }
        });
    }
    if (mask & MASK_PAGE_SLOTS) != 0 {
        PAGE_SLOTS_EPOCH.set(PAGE_SLOTS_EPOCH.get().wrapping_add(1));
    }
    if (mask & MASK_WINDOW_SLOTS) != 0 {
        WINDOW_SLOTS_EPOCH.set(WINDOW_SLOTS_EPOCH.get().wrapping_add(1));
    }
}

/// Bumps only `scope`'s UI surface epoch alongside global `plugin_host::EPOCH`.
pub(crate) fn bump_scope(scope: SurfaceScope) {
    bump_mask(1u8 << (scope as u8));
}

/// Bumps every scoped surface epoch alongside global `plugin_host::EPOCH` (for locale/theme/app-half changes).
pub(crate) fn bump_all_scopes() {
    COMPOSER_PILL_CONTRIB_EPOCH.set(COMPOSER_PILL_CONTRIB_EPOCH.get().wrapping_add(1));
    bump_mask(MASK_ALL);
}

/// Bumps window-edge slot (`window.bottom` / `window.right` / `window.overlay`) invalidation epoch.
pub(crate) fn bump_window_slots() {
    bump_mask(MASK_WINDOW_SLOTS);
}

/// Bumps only the surface scopes that `plugin_id` contributes to (always advancing global `EPOCH`).
pub(crate) fn bump_for_plugin(app: &App, plugin_id: &str) {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let mask = plugins
        .list
        .iter()
        .find(|p| p.half.id.as_ref() == plugin_id)
        .map_or(0, |p| contribs_mask(&p.half.contribs.borrow()));
    bump_mask(mask);
}

/// Bumps only the surface scopes affected by adding or withdrawing contribution `kind` (and optional `slot`).
pub(crate) fn bump_contribution(kind: ContributionKind, slot: Option<SlotName>) {
    if kind == ContributionKind::ComposerPill {
        COMPOSER_PILL_CONTRIB_EPOCH.set(COMPOSER_PILL_CONTRIB_EPOCH.get().wrapping_add(1));
    }
    let mask = match kind {
        ContributionKind::Panel | ContributionKind::FileViewer | ContributionKind::MenuItem => MASK_PANELS,
        ContributionKind::TitlebarItem => MASK_TITLEBAR | MASK_SIDEBAR,
        ContributionKind::ComposerPill => MASK_COMPOSER,
        ContributionKind::Command => MASK_COMPOSER | MASK_HEADER,
        ContributionKind::CodeBlock | ContributionKind::CodeBlockAction => MASK_SESSION,
        ContributionKind::Slot => slot.map_or(MASK_ALL, slot_mask),
        ContributionKind::Theme => MASK_ALL,
        ContributionKind::Setting
        | ContributionKind::SettingsPage
        | ContributionKind::MenubarItem
        | ContributionKind::LinkHandler
        | ContributionKind::ServerSource
        | ContributionKind::Dialog
        | ContributionKind::Popover
        | ContributionKind::McpTool
        | ContributionKind::Window => 0,
        ContributionKind::MentionProvider => MASK_COMPOSER,
    };
    bump_mask(mask);
}

fn slot_mask(at: SlotName) -> u8 {
    match at {
        SlotName::SessionPanelEnd | SlotName::SessionPanelNew | SlotName::SessionPanelNewList => MASK_PANELS,
        SlotName::SidebarHeader | SlotName::SidebarFooter | SlotName::SidebarSection => MASK_SIDEBAR,
        SlotName::SessionMessageFooter => MASK_SESSION,
        SlotName::SessionHeader => MASK_HEADER,
        SlotName::HomeMain | SlotName::NewSessionComposerAfter => MASK_PAGE_SLOTS,
        SlotName::WindowTop | SlotName::WindowBottom | SlotName::WindowRight | SlotName::WindowOverlay => MASK_WINDOW_SLOTS,
        SlotName::ComposerBefore | SlotName::ComposerToolbar => MASK_COMPOSER,
        SlotName::TitlebarEnd => MASK_TITLEBAR,
        SlotName::SessionLocationMenu | SlotName::SessionMessageMenu => 0,
    }
}

fn contribs_mask(c: &plugin::Contribs) -> u8 {
    let mut mask = 0u8;
    if plugin_in_scope(c, SurfaceScope::Panels) {
        mask |= MASK_PANELS;
    }
    if plugin_in_scope(c, SurfaceScope::Titlebar) {
        mask |= MASK_TITLEBAR;
    }
    if plugin_in_scope(c, SurfaceScope::Sidebar) {
        mask |= MASK_SIDEBAR;
    }
    if plugin_in_scope(c, SurfaceScope::Session) {
        mask |= MASK_SESSION;
    }
    if plugin_in_scope(c, SurfaceScope::Header) {
        mask |= MASK_HEADER;
    }
    if plugin_in_scope(c, SurfaceScope::Composer) {
        mask |= MASK_COMPOSER;
    }
    for s in &c.slots {
        mask |= slot_mask(s.spec.at);
    }
    mask
}

/// Current UI invalidation epoch for `scope`.
pub(crate) fn scope_epoch(scope: SurfaceScope) -> u64 {
    SCOPE_EPOCHS.with(|epochs| epochs[scope as usize].get())
}

/// Current UI invalidation epoch for page-level slots (`home.main`, `new-session.composer.after`).
fn page_slots_epoch() -> u64 {
    PAGE_SLOTS_EPOCH.get()
}

/// Current UI invalidation epoch for window-edge slots (`window.bottom`, `window.right`, `window.overlay`).
pub(crate) fn window_slots_epoch() -> u64 {
    WINDOW_SLOTS_EPOCH.get()
}

/// Scoped UI invalidation epoch for a specific [`SlotName`].
pub(crate) fn slot_scope_epoch(at: SlotName) -> u64 {
    match at {
        SlotName::SessionPanelEnd | SlotName::SessionPanelNew | SlotName::SessionPanelNewList => {
            scope_epoch(SurfaceScope::Panels)
        }
        SlotName::SidebarHeader | SlotName::SidebarFooter | SlotName::SidebarSection => scope_epoch(SurfaceScope::Sidebar),
        SlotName::SessionMessageFooter => scope_epoch(SurfaceScope::Session),
        SlotName::SessionHeader => scope_epoch(SurfaceScope::Header),
        SlotName::HomeMain | SlotName::NewSessionComposerAfter => page_slots_epoch(),
        SlotName::WindowTop | SlotName::WindowBottom | SlotName::WindowRight | SlotName::WindowOverlay => window_slots_epoch(),
        SlotName::ComposerBefore | SlotName::ComposerToolbar => scope_epoch(SurfaceScope::Composer),
        SlotName::TitlebarEnd => scope_epoch(SurfaceScope::Titlebar),
        SlotName::SessionLocationMenu | SlotName::SessionMessageMenu => super::epoch(),
    }
}

/// Scoped UI invalidation epoch for a rendered plugin `surface` key in `surfaces::render_opt_lazy`.
pub(crate) fn surface_epoch_for_key(surface: &str) -> u64 {
    if surface.starts_with("panel:")
        || surface.starts_with("label:")
        || surface.starts_with("file:")
        || surface.starts_with("slot:session.panel.")
    {
        scope_epoch(SurfaceScope::Panels)
    } else if surface.starts_with("slot:sidebar.") {
        scope_epoch(SurfaceScope::Sidebar)
    } else if surface.starts_with("slot:session.message.footer:") || surface.starts_with("code:") {
        scope_epoch(SurfaceScope::Session)
    } else if surface.starts_with("slot:session.header:") {
        scope_epoch(SurfaceScope::Header)
    } else if surface.starts_with("pill:") || surface.starts_with("slot:composer.") {
        scope_epoch(SurfaceScope::Composer)
    } else if surface.starts_with("slot:titlebar.") {
        scope_epoch(SurfaceScope::Titlebar)
    } else if surface.starts_with("slot:home.main:") || surface.starts_with("slot:new-session.composer.after:") {
        page_slots_epoch()
    } else if surface.starts_with("slot:window.") {
        window_slots_epoch()
    } else {
        super::epoch()
    }
}

fn plugin_in_scope(c: &plugin::Contribs, scope: SurfaceScope) -> bool {
    match scope {
        SurfaceScope::Panels => {
            !c.panels.is_empty()
                || !c.file_viewers.is_empty()
                || c.menu_items.iter().any(|m| m.spec.menu == MenuName::SessionPanel)
                || c.slots.iter().any(|s| {
                    matches!(s.spec.at, SlotName::SessionPanelEnd | SlotName::SessionPanelNew | SlotName::SessionPanelNewList)
                })
        }
        SurfaceScope::Titlebar => !c.titlebar_items.is_empty() || c.slots.iter().any(|s| s.spec.at == SlotName::TitlebarEnd),
        SurfaceScope::Sidebar => {
            !c.titlebar_items.is_empty()
                || c.slots.iter().any(|s| matches!(s.spec.at, SlotName::SidebarHeader | SlotName::SidebarFooter | SlotName::SidebarSection))
        }
        // `session-header` is hoisted out of `timeline-fade` into a sibling overlay using
        // `SurfaceScope::Header`, so `timeline-fade` only tracks message-footer and code-block slots.
        SurfaceScope::Session => {
            !c.code_blocks.is_empty()
                || !c.code_block_actions.is_empty()
                || c.slots.iter().any(|s| s.spec.at == SlotName::SessionMessageFooter)
        }
        SurfaceScope::Header => c.slots.iter().any(|s| s.spec.at == SlotName::SessionHeader),
        SurfaceScope::Composer => !c.composer_pills.is_empty() || !c.mention_providers.is_empty() || c.commands.iter().any(|cmd| cmd.spec.slash.is_some()) || c.slots.iter().any(|s| matches!(s.spec.at, SlotName::ComposerBefore | SlotName::ComposerToolbar)),
    }
}

fn surface_key_in_scope(key: &str, scope: SurfaceScope) -> bool {
    match scope {
        SurfaceScope::Panels => {
            key.starts_with("panel:") || key.starts_with("label:") || key.starts_with("file:") || key.starts_with("slot:session.panel.")
        }
        SurfaceScope::Titlebar => key.starts_with("slot:titlebar."),
        SurfaceScope::Sidebar => key.starts_with("slot:sidebar."),
        SurfaceScope::Session => {
            key.starts_with("slot:session.message.footer:") || key.starts_with("code:")
        }
        SurfaceScope::Header => key.starts_with("slot:session.header:"),
        SurfaceScope::Composer => key.starts_with("pill:") || key.starts_with("slot:composer."),
    }
}

fn surfaces_version_for(app: &App, scope: SurfaceScope, include_titlebar_hover: bool) -> u64 {
    if VERSION_CACHE_DEPTH.get() == 0 {
        return surfaces_version_for_uncached(app, scope, include_titlebar_hover);
    }
    let slot = version_cache_slot(scope, include_titlebar_hover);
    let key = surface_version_key(app, scope, include_titlebar_hover);
    let hit = VERSION_CACHE.with_borrow(|slots| {
        slots[slot].as_ref().filter(|e| e.key == key).map(|e| {
            e.reads.read();
            e.version
        })
    });
    if let Some(version) = hit {
        return version;
    }
    let (version, reads) =
        rune::tracked_reads(|| surfaces_version_for_uncached(app, scope, include_titlebar_hover));
    let post = surface_version_key(app, scope, include_titlebar_hover);
    // Cache only when hashing itself did not trigger a VM entry or mutate any tracked/Cell input
    // (such as `Dep::SideWidth` -> `panels::wide` -> `panels::answer` inserting a new dep).
    // Allow `drag_side_w_bits` to settle to its idempotent post-read value so the next call hits.
    let mut expected = key;
    expected.drag_side_w_bits = post.drag_side_w_bits;
    if post == expected {
        VERSION_CACHE.with_borrow_mut(|slots| {
            slots[slot] = Some(SurfaceVersionEntry { key: post, version, reads });
        });
    }
    version
}

fn surfaces_version_for_uncached(app: &App, scope: SurfaceScope, include_titlebar_hover: bool) -> u64 {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let mut h = std::hash::DefaultHasher::new();
    (scope_epoch(scope), opencode_i18n::locale().id(), *app.appearance_state.reduced_motion).hash(&mut h);
    if scope == SurfaceScope::Panels {
        (
            crate::files::split::ready_module(app).map_or(0, |m| (m.tree_width_generation)()),
            plugins.panel_scale.get().to_bits(),
            plugins.panel_width.get().to_bits(),
            plugins.last_sidebar_panel_w.get().to_bits(),
            plugins.dialog_open(),
            plugins.plugin_available(crate::surfaces::browser::PLUGIN),
            plugins.is_builtin_plugin("file"),
        )
            .hash(&mut h);
    }
    if include_titlebar_hover {
        (&plugins.titlebar_hover, &plugins.titlebar_focus, &plugins.titlebar_popovers, ui::titlebar_pill::overlay_owner(plugins), ui::titlebar_pill::attention_version(app)).hash(&mut h);
    }
    if matches!(scope, SurfaceScope::Titlebar | SurfaceScope::Sidebar) {
        // Always hash the updater's native progress pill and browser/PWA update pill even when
        // zero plugins match this scope so updater pills remain reactive.
        crate::updater::progress_pill(app).hash(&mut h);
        crate::updater::web_update_pill(app).hash(&mut h);
    }
    let indices = scope_indices(app, scope);
    if scope != SurfaceScope::Panels && indices.is_none() {
        return h.finish();
    }
    let active_sid = app.active_session_id();
    let shown_sid = active_sid.and_then(|id| app.displayed_session(id));
    let panel_sid = (scope == SurfaceScope::Panels).then(|| active_sid.map(|id| app.panel_root(id))).flatten();
    let shown_panel_sid = (scope == SurfaceScope::Panels)
        .then(|| shown_sid.filter(|&id| Some(id) != active_sid).map(|id| app.panel_root(id)))
        .flatten();
    let mut has_titlebar = false;
    // Deduplicate repeated unit/session deps and defer `SideWidth` / `Sidebar` past all borrow guards
    // (`contribs`, `reads`, `panel_answers`, `panel_listed`, `titlebar_answers`): both can call
    // `app.side_width` -> `panels::wide` -> `panels::answer` (`borrow_mut()`s `panel_answers`).
    let mut dedup = panels::DepDeduper::new([active_sid, shown_sid, panel_sid, shown_panel_sid]);
    if let Some(indices) = indices {
        for &idx in indices.iter() {
            let Some(p) = plugins.list.get(idx) else { continue };
            let c = p.half.contribs.borrow();
            has_titlebar |= !c.titlebar_items.is_empty();
            let has_titlebar_here = matches!(scope, SurfaceScope::Titlebar | SurfaceScope::Sidebar)
                && !c.titlebar_items.is_empty();
            let has_dynamic_panel_meta = scope == SurfaceScope::Panels
                && (c.panels.iter().any(|panel| {
                    panel.f("list").is_some()
                        || panel.f("tabTitle").is_some()
                        || panel.f("enabled").is_some()
                        || panel.f("closedTab").is_some()
                        || panel.f("label").is_some()
                        || panel.f("isWide").is_some()
                }) || c.menu_items.iter().any(|m| m.spec.menu == MenuName::SessionPanel));
            let reads = p.half.reads.borrow();
            let mut matched_scoped_read = false;
            for (key, deps) in reads.iter() {
                if !surface_key_in_scope(key, scope) {
                    continue;
                }
                if let Some(active) = active_sid
                    && let Some(sid) = feature::surface_key_session(key, &c)
                    && sid != active
                    && Some(sid) != shown_sid
                    && Some(sid) != panel_sid
                    && Some(sid) != shown_panel_sid
                {
                    continue;
                }
                matched_scoped_read = true;
                for dep in deps {
                    dedup.hash_dep(app, plugins, dep, &mut h);
                }
            }
            let hash_surface_ver =
                has_titlebar_here || has_dynamic_panel_meta || reads.is_empty() || matched_scoped_read;
            (
                p.half.id.as_ref(),
                p.life.listed(),
                p.running(),
                p.half.adopted_vm.get(),
                hash_surface_ver.then(|| p.half.surface_version(p.script())),
            )
                .hash(&mut h);
        }
    }
    if scope == SurfaceScope::Panels {
        panels::hash_cached_deps(app, plugins, &mut dedup, &mut h);
    }

    if matches!(scope, SurfaceScope::Titlebar | SurfaceScope::Sidebar) && has_titlebar {
        let answers = plugins.titlebar_answers.borrow();
        if answers.is_empty() {
            crate::updater::revision_untracked(app).hash(&mut h);
        } else {
            for (_, entry) in answers.iter() {
                for dep in &entry.deps {
                    dedup.hash_dep(app, plugins, dep, &mut h);
                }
            }
        }
    }
    dedup.flush_deferred(app, plugins, &mut h);
    h.finish()
}

/// Scoped plugin surface version for side/bottom panels (`PanelsHost::plugin_surfaces_version`):
/// includes `tree_width_generation()` and panel/viewer plugins, excludes titlebar hover/focus.
pub fn surfaces_version(app: &App) -> u64 {
    surfaces_version_for(app, SurfaceScope::Panels, false)
}

/// Scoped plugin surface version for the horizontal window titlebar region.
pub fn titlebar_surfaces_version(app: &App, include_hover: bool) -> u64 {
    surfaces_version_for(app, SurfaceScope::Titlebar, include_hover)
}

/// Scoped plugin surface version for the left navigation sidebar regions.
pub fn sidebar_surfaces_version(app: &App, include_hover: bool) -> u64 {
    surfaces_version_for(app, SurfaceScope::Sidebar, include_hover)
}

/// Scoped plugin surface version for the session timeline region (`timeline-fade`).
pub fn session_surfaces_version(app: &App) -> u64 {
    surfaces_version_for(app, SurfaceScope::Session, false)
}

/// Scoped plugin surface version for the session identity header region (`session-header`).
pub fn header_surfaces_version(app: &App) -> u64 {
    surfaces_version_for(app, SurfaceScope::Header, false)
}

/// Scoped plugin surface version for the composer dock region (`composer-dock` and
/// `draft-composer`): tracks `SurfaceScope::Composer` epoch, contribution epoch, locale,
/// reduced motion, and slash-command contributions without monotonic `composer_pills`
/// `surface_version` churn (per-session pills use `session_composer_pills_semantic_hash`).
pub fn composer_surfaces_version(app: &App) -> u64 {
    let scope = scope_epoch(SurfaceScope::Composer);
    let contrib = super::contrib::epoch();
    let locale = opencode_i18n::locale().id();
    let reduced_motion = *app.appearance_state.reduced_motion;
    let key = ComposerSurfacesKey {
        plugins_id: rune::Tracked::id(&app.plugins),
        plugins_ver: rune::Tracked::version(&app.plugins),
        scope_epoch: scope,
        contrib_epoch: contrib,
        vm_entry_gen: VM_ENTRY_GEN.get(),
        locale: opencode_i18n::I18N.locale_untracked(),
        reduced_motion,
    };
    if let Some((cached, ver)) = COMPOSER_VERSION_CACHE.get()
        && cached == key
    {
        return ver;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let mut h = std::hash::DefaultHasher::new();
    (scope, contrib, locale, reduced_motion).hash(&mut h);
    for p in plugins.list.iter() {
        let c = p.half.contribs.borrow();
        let mut has_slash = false;
        for cmd in &c.commands {
            if let Some(slash) = cmd.spec.slash.as_ref() {
                if !has_slash {
                    has_slash = true;
                    (p.half.id.as_ref(), p.life.listed(), p.running(), p.half.adopted_vm.get()).hash(&mut h);
                }
                (
                    cmd.key,
                    slash.name.as_str(),
                    slash.arguments,
                    slash.after.as_deref(),
                    cmd.spec.title.as_str(),
                    cmd.spec.description.as_deref(),
                )
                    .hash(&mut h);
            }
        }
    }
    let ver = h.finish();
    COMPOSER_VERSION_CACHE.set(Some((key, ver)));
    ver
}

/// Deterministic per-session semantic hash of visible plugin composer pills for `session`,
/// refreshing stale `pill_answers` on demand so `plugin:goal` route churn leaves unaffected
/// sessions' `session-body-{id}` and `session-pills-{id}` caches 100% warm while any real pill
/// text, icon, tone, rows, menu, visibility, VM, or `pill:` tooltip change updates immediately.
pub(in crate::plugin_host) fn session_composer_pills_semantic_hash(
    app: &App,
    session: &str,
    pill_tip_ver: u64,
) -> u64 {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let has_any = plugins
        .listed()
        .any(|(_, pl)| !pl.half.contribs.borrow().composer_pills.is_empty());
    if !has_any {
        return 0;
    }
    let directory = app.composer_pill_directory(session);
    let mut h = std::hash::DefaultHasher::new();
    let mut any_shown = false;
    for (i, pl) in plugins.listed() {
        let count = pl.half.contribs.borrow().composer_pills.len();
        if count == 0 {
            continue;
        }
        if !pl.running() {
            if pl.tier != super::Tier::Bundled
                || super::dormant::composer_pill_needs_wake(app, &pl.manifest.id, session, true)
            {
                super::dormant::want_now(app, &pl.manifest.id);
            }
            continue;
        }
        let Some(script) = pl.adopted_script() else { continue };
        let vm = script.vm_id();
        for idx in 0..count {
            let meta = {
                let c = pl.half.contribs.borrow();
                c.composer_pills.get(idx).map(|cp| {
                    (cp.key, cp.spec.id.clone(), cp.f("renderMenu").is_some(), cp.f("run").is_some())
                })
            };
            let Some((key, cp_id, has_menu, has_run)) = meta else { continue };
            let get_show = || pl.half.contribs.borrow().composer_pills.get(idx).and_then(|cp| cp.f("show").cloned());
            ui::surfaces::with_composer_pill_view(app, pl, script, key, session, directory, !has_menu, get_show, |view| {
                any_shown = true;
                let open = matches!(
                    &plugins.overlay,
                    Overlay::PillMenu { plugin: pl_id, id: pill_id, anchor: a, .. }
                        if *pl_id == pl.half.id
                            && *pill_id == cp_id
                            && a.strip_prefix("plugin-pill-")
                                .and_then(|rest| rest.strip_prefix(session))
                                .and_then(|rest| rest.strip_prefix('-'))
                                == Some(key)
                );
                (
                    (i, pl.half.id.as_ref(), key, cp_id.as_str(), vm, has_menu, has_run, open),
                    (view.label.as_str(), view.title.as_deref(), view.icon.as_deref(), view.tone.map(|t| t.as_str())),
                )
                    .hash(&mut h);
                if let Some(rows) = view.rows.as_ref() {
                    rows.len().hash(&mut h);
                    for row in rows {
                        (
                            row.id.as_str(),
                            row.label.as_str(),
                            row.icon.as_deref(),
                            row.tone.map(|t| t.as_str()),
                            row.detail.as_deref(),
                        )
                            .hash(&mut h);
                    }
                }
            });
        }
    }
    if !any_shown {
        return 0;
    }
    (COMPOSER_PILL_CONTRIB_EPOCH.get(), pill_tip_ver).hash(&mut h);
    h.finish().max(1)
}
