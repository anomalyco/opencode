//! Allocation-free fast-path guard keys and stamps for `App::panel_tabs_stamp` and
//! `App::poll_plugins` (`plugin_host::services::watch`).

use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use opencode_kernel::Slot;
use rune::Tracked;

use super::structural_version;
use crate::App;

#[inline]
pub(super) fn tracked_stamp<T>(t: &Tracked<T>) -> (u64, u64) {
    (Tracked::id(t), Tracked::version(t))
}

#[inline]
fn mix_u64(acc: u64, v: u64) -> u64 {
    acc.rotate_left(13) ^ v.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

#[cfg(not(target_arch = "wasm32"))]
type BrowserDepStamp = Option<crate::surfaces::browser::poll_fast::BrowserVersionStamp>;
#[cfg(target_arch = "wasm32")]
type BrowserDepStamp = Option<()>;

/// Zero-borrow guard key covering every input hashed by `App::panel_tabs_stamp` when no
/// unguarded transient panel dependency requires per-frame re-evaluation, bypassing per-plugin
/// `contribs.borrow()` scans, `panel_listed` lookups, and `surfaces_version`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PanelsPollFastKey {
    checkout: (u64, u64),
    route: (u64, u64),
    tabs: (u64, u64),
    launch: (u64, u64),
    source: (u64, u64),
    side_struct: (u64, u64),
    sessions_struct: (u64, u64),
    plugins: (u64, u64),
    terminal: (u64, u64),
    files: (u64, u64),
    plugin_epoch: u64,
    contrib_epoch: u64,
    store_gen: u64,
    console_ver: u64,
    updater_rev: u64,
    half_fp: u64,
    locale: usize,
    pub(super) browser_dep: BrowserDepStamp,
    flags: u8,
}

#[derive(Clone, Copy)]
pub(super) struct CachedPanelTabsStamp {
    pub(super) fast_key: PanelsPollFastKey,
    pub(super) stamp: u64,
    pub(super) static_strip: bool,
}

#[derive(Default)]
pub(super) struct PanelTabsStamp(pub(super) Cell<Option<CachedPanelTabsStamp>>);

pub(super) static PANEL_TABS_STAMP: Slot<PanelTabsStamp> = Slot::new();

/// Last settled `(PanelsPollFastKey, resolved_gen)` for `App::poll_panels`, populated only
/// when side animations are idle and every active transient panel dependency is covered.
#[derive(Default)]
pub(super) struct PanelsPollClean {
    pub(super) current: Cell<Option<(PanelsPollFastKey, u64)>>,
    // The stamp includes server, routed and root session, SIDE structure, and panel providers.
    // Fixed-size certificates only; this cache never retains strings or plugin values.
    visits: Cell<[Option<u64>; 8]>,
}

impl PanelsPollClean {
    pub(super) fn has_visits(&self) -> bool {
        self.visits.get()[0].is_some()
    }

    pub(super) fn revisit(&self, stamp: u64) -> bool {
        let mut visits = self.visits.get();
        let Some(index) = visits.iter().position(|v| *v == Some(stamp)) else {
            return false;
        };
        visits[..=index].rotate_right(1);
        self.visits.set(visits);
        true
    }

    pub(super) fn remember(&self, stamp: u64) {
        if !self.revisit(stamp) {
            let mut visits = self.visits.get();
            visits.rotate_right(1);
            visits[0] = Some(stamp);
            self.visits.set(visits);
        }
    }
}

pub(super) static PANELS_POLL_CLEAN: Slot<PanelsPollClean> = Slot::new();

#[inline]
pub(super) fn fast_key_covers_dep(dep: &crate::plugin_host::cx::Dep, browser_cached: bool) -> bool {
    use crate::plugin_host::cx::Dep;
    matches!(
        dep,
        Dep::Terminals(_)
            | Dep::FilesMissing(_, _)
            | Dep::Store(_, _)
            | Dep::MemoryStore(_, _)
            | Dep::Console
            | Dep::Updater
            | Dep::Locale
            | Dep::Narrow
            | Dep::Routed
            | Dep::Server
            | Dep::StoredPanels(_)
            | Dep::Panel(_, _)
    ) || (browser_cached && matches!(dep, Dep::Browser))
}

/// A static strip has no stored transient keys to prune. Its rekey and shared-mount
/// checks depend on provider registration/lifecycle, stored tabs, and their owner, not
/// script execution or the generation of the last resolved (possibly different) region.
pub(super) fn static_strip_key(app: &App) -> u64 {
    use opencode_feature_panels::PanelsHost;
    let active = app.active_session_id();
    let mut hash = DefaultHasher::new();
    (
        crate::servers::runtime::active(app),
        active,
        active.map(|id| app.panel_root(id)),
        matches!(Tracked::untracked(&app.source), crate::Source::Live { .. })
            && active.is_some_and(|id| app.session_directory(id).is_none_or(str::is_empty)),
        structural_version(app),
        Tracked::untracked(&app.settings).shared_side_panel,
        tracked_stamp(&app.plugins),
        crate::plugin_host::contrib::epoch(),
    )
        .hash(&mut hash);
    hash.finish()
}

pub(super) fn capture_panels_poll_fast_key(app: &App) -> PanelsPollFastKey {
    let slots = &app.kernel.slots;
    let plugins = Tracked::untracked(&app.plugins);
    let mut half_fp = plugins.list.len() as u64;
    for p in &plugins.list {
        let state_bits = u64::from(p.life.listed()) | (u64::from(p.running()) << 1);
        half_fp = mix_u64(half_fp, state_bits);
        half_fp = mix_u64(half_fp, p.half.adopted_vm.get().unwrap_or(0));
        half_fp = mix_u64(half_fp, p.half.epoch.get());
        if let Some(s) = p.script() {
            half_fp = mix_u64(half_fp, s.vm_id().unwrap_or(0));
            if !p.half.owns_redraw {
                half_fp = mix_u64(half_fp, s.version());
            }
        }
    }
    let stage = Tracked::untracked(&app.fixture_run.stage).is_some();
    let narrow = Tracked::untracked(&app.layout).narrow.is_narrow() && !stage;
    let flags = u8::from(narrow)
        | (u8::from(Tracked::untracked(&app.settings).shared_side_panel) << 1)
        | (u8::from(stage) << 2);
    PanelsPollFastKey {
        checkout: (Tracked::id(app.checkout.tracked()), app.checkout.version()),
        route: tracked_stamp(&app.route),
        tabs: tracked_stamp(&app.tabs),
        launch: tracked_stamp(&app.launch),
        source: tracked_stamp(&app.source),
        side_struct: structural_version(app),
        sessions_struct: crate::session_cost::sessions_structural_version(app),
        plugins: tracked_stamp(&app.plugins),
        terminal: slots
            .try_tracked(&crate::terminal::TERMINAL)
            .map_or((0, 0), tracked_stamp),
        files: slots
            .try_tracked(&crate::files::FILES)
            .map_or((0, 0), tracked_stamp),
        plugin_epoch: crate::plugin_host::epoch(),
        contrib_epoch: crate::plugin_host::contrib::epoch(),
        store_gen: crate::plugin_host::services::store::generation(),
        console_ver: crate::plugin_host::console::version(),
        updater_rev: crate::updater::revision_untracked(app),
        half_fp,
        locale: opencode_i18n::I18N.locale_untracked(),
        browser_dep: crate::plugin_host::native::browser::dep_fast_stamp(app),
        flags,
    }
}

/// Allocation-free, zero-hash guard key covering every input hashed by
/// [`plugin_watched_stamp`] so steady frames bypass hashing and `RefCell` borrows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct WatchedFastKey {
    checkout: (u64, u64),
    base_cells: [(u64, u64); 14],
    sessions: (u64, u64),
    browser: (u64, u64),
    settings: (u64, u64),
    new_worktree: (u64, u64),
    catalog: (u64, u64),
    source: (u64, u64),
    composer: (u64, u64),
    line_comments: (u64, u64),
    servers: (u64, u64, u64, u64, u64),
    theme_active: usize,
    theme_gen: u64,
    locale: usize,
    updater_rev: u64,
    plugin_epoch: u64,
    store_gen: u64,
    signal_epoch: u64,
    sandboxes_ver: u64,
    timeline_anchor: u64,
    custom_diff: u64,
    flags: u8,
}

#[derive(Clone, Copy)]
pub(super) struct CachedWatchedStamp {
    pub(super) fast_key: WatchedFastKey,
    pub(super) signal_mask: u8,
    pub(super) base: u64,
    pub(super) transcript: (u64, u64),
}

/// Last observed `(base_stamp, transcript_stamp)` and fast-path guard read by
/// `plugin_host::services::watch::fire_watched`.
#[derive(Default)]
pub(super) struct PluginWatchedStamp(pub(super) Cell<Option<CachedWatchedStamp>>);

pub(super) static PLUGIN_WATCHED_STAMP: Slot<PluginWatchedStamp> = Slot::new();

fn watched_base_cells(app: &App) -> [(u64, u64); 14] {
    let slots = &app.kernel.slots;
    [
        tracked_stamp(&app.projects),
        tracked_stamp(&app.running),
        tracked_stamp(&app.inboxes),
        tracked_stamp(&app.context_windows),
        tracked_stamp(&app.route),
        tracked_stamp(&app.tabs),
        (
            slots.cell_id(&crate::review::REVIEW),
            slots.version(&crate::review::REVIEW),
        ),
        tracked_stamp(&app.services.server_links),
        tracked_stamp(&app.plugins),
        tracked_stamp(&app.appearance_state.reduced_motion),
        tracked_stamp(&app.requests),
        tracked_stamp(&app.pending),
        (
            slots.cell_id(&crate::permission::PERMISSION_SENT),
            slots.version(&crate::permission::PERMISSION_SENT),
        ),
        (
            slots.cell_id(&crate::plugin_host::services::app_meta::WINDOW_VISIBILITY),
            slots.version(&crate::plugin_host::services::app_meta::WINDOW_VISIBILITY),
        ),
    ]
}

#[inline]
fn sessions_watched_stamp(app: &App, signal_mask: u8) -> (u64, u64) {
    if signal_mask & crate::plugin_host::Half::SIG_SESSIONS_CHANGED != 0 {
        tracked_stamp(&app.sessions)
    } else {
        crate::session_cost::sessions_structural_version(app)
    }
}

pub(super) fn capture_watched_fast_key(app: &App, signal_mask: u8) -> WatchedFastKey {
    use crate::plugin_host::Half;
    let slots = &app.kernel.slots;
    let plugins = Tracked::untracked(&app.plugins);
    let watch_sessions = signal_mask & Half::SIG_SESSIONS_CHANGED != 0;
    let watch_focus = signal_mask & Half::SIG_COMPOSER_FOCUS != 0;
    let browser = if signal_mask & Half::SIG_BROWSER_CHANGED != 0 {
        tracked_stamp(&app.workspace_panes.browser)
    } else {
        (0, 0)
    };
    let settings = if watch_sessions {
        tracked_stamp(&app.settings)
    } else {
        (0, 0)
    };
    let new_worktree = if watch_sessions {
        (
            slots.cell_id(&crate::new_worktree::NEW_WORKTREE),
            slots.version(&crate::new_worktree::NEW_WORKTREE),
        )
    } else {
        (0, 0)
    };
    let sandboxes_ver = if watch_sessions {
        opencode_kit::model::project_sandboxes_version()
    } else {
        0
    };
    let composer = if signal_mask & (Half::SIG_COMPOSER_TEXT | Half::SIG_COMPOSER_FOCUS) != 0 {
        tracked_stamp(&app.composer)
    } else {
        (0, 0)
    };
    let line_comments = if signal_mask & Half::SIG_COMMENTS != 0 {
        (
            slots.cell_id(&crate::line_comments::LINE_COMMENTS),
            slots.version(&crate::line_comments::LINE_COMMENTS),
        )
    } else {
        (0, 0)
    };
    let timeline_anchor = if signal_mask & Half::SIG_TIMELINE_ACTIVE != 0 {
        crate::plugin_host::services::timeline::active_anchor_stamp(app)
    } else {
        0
    };
    let custom_diff = if signal_mask & Half::SIG_CUSTOM_DIFF != 0 {
        crate::plugin_host::native::custom_diff::watched_stamp(app)
    } else {
        0
    };
    let flags = u8::from(plugins.dark.get())
        | (u8::from(plugins.window_blurred.get()) << 1)
        | (u8::from(app.settings_open()) << 2)
        | (u8::from(watch_focus && app.has_composer()) << 3)
        | (u8::from(watch_focus && Tracked::untracked(&app.composer).focused) << 4);
    WatchedFastKey {
        checkout: (Tracked::id(app.checkout.tracked()), app.checkout.version()),
        base_cells: watched_base_cells(app),
        sessions: sessions_watched_stamp(app, signal_mask),
        browser,
        settings,
        new_worktree,
        catalog: tracked_stamp(&app.composer_ext.pickers.catalog),
        source: tracked_stamp(&app.source),
        composer,
        line_comments,
        servers: crate::plugin_host::services::servers_version_parts(app),
        theme_active: crate::themes::active(),
        theme_gen: crate::themes::generation(),
        locale: opencode_i18n::I18N.locale_untracked(),
        updater_rev: crate::updater::revision_untracked(app),
        plugin_epoch: crate::plugin_host::epoch(),
        store_gen: crate::plugin_host::services::store::generation(),
        signal_epoch: crate::plugin_host::signal_epoch(),
        sandboxes_ver,
        timeline_anchor,
        custom_diff,
        flags,
    }
}

/// Stamp of every host input watched by plugin signals (`plugin_host::services::watch`):
/// `Sessions.Changed`, `Sessions.RoutedChanged`, `Browser.Changed`, `Models.Changed`,
/// `Theme.Changed`, `I18n.Changed`, `App.LocaleChanged`, `Server.Connected`, `Servers.Changed`,
/// `ctx.FocusChanged`, `Updater.StateChanged`, `editor.*.{Changed,FocusChanged}`,
/// `Store.*.Changed`, `Diff.*.Changed`, and `Contracts.*.Changed`.
pub(super) fn plugin_watched_stamp(app: &App) -> (u64, u8) {
    use crate::plugin_host::Half;
    let slots = &app.kernel.slots;
    let mut h = DefaultHasher::new();
    (Tracked::id(app.checkout.tracked()), app.checkout.version()).hash(&mut h);
    watched_base_cells(app).hash(&mut h);
    let pickers = app.composer_ext.pickers.catalog_untracked();
    (
        pickers.models.len(),
        pickers.limits.len(),
        pickers.paid.len(),
    )
        .hash(&mut h);
    match Tracked::untracked(&app.source) {
        crate::Source::Live { server, .. } => (true, server.base.as_str()).hash(&mut h),
        crate::Source::Fixture => (false, "").hash(&mut h),
    }
    let plugins = Tracked::untracked(&app.plugins);
    (
        crate::themes::active(),
        crate::themes::generation(),
        plugins.dark.get(),
        opencode_i18n::I18N.locale_untracked(),
        crate::plugin_host::services::servers_version(app),
        plugins.window_blurred.get(),
        crate::updater::revision_untracked(app),
        crate::plugin_host::epoch(),
        crate::plugin_host::services::store::generation(),
        crate::plugin_host::signal_epoch(),
    )
        .hash(&mut h);
    // Editor focus can change through interior mutability (`editors::{focus,blur}`) before
    // `requests::carry_out` bumps the plugin epoch; XOR makes the hash order-independent.
    let editors = plugins.editors.borrow();
    if !editors.is_empty() {
        let mut editor_focus = 0u64;
        for (key, edit) in editors.iter() {
            let mut eh = DefaultHasher::new();
            (key, edit.focused).hash(&mut eh);
            editor_focus ^= eh.finish();
        }
        editor_focus.hash(&mut h);
    }
    drop(editors);
    // Lazily created or removed signals (`Store`, `Contracts`, `editor`, `Browser.Changed`)
    // bump `signal_epoch()` above without bumping `epoch()`, so `fire_watched` baselines new
    // signals without borrowing every plugin's `RefCell` map in a loop.
    let mut mask = 0u8;
    for p in &plugins.list {
        if p.script()
            .and_then(rune_psychoscript::Script::vm_id)
            .is_some()
        {
            mask |= p.half.signal_mask.get();
        }
    }
    mask.hash(&mut h);
    if mask & Half::SIG_BROWSER_CHANGED != 0 {
        tracked_stamp(&app.workspace_panes.browser).hash(&mut h);
    }
    sessions_watched_stamp(app, mask).hash(&mut h);
    if mask & Half::SIG_SESSIONS_CHANGED != 0 {
        (
            tracked_stamp(&app.settings),
            (
                slots.cell_id(&crate::new_worktree::NEW_WORKTREE),
                slots.version(&crate::new_worktree::NEW_WORKTREE),
            ),
            opencode_kit::model::project_sandboxes_version(),
        )
            .hash(&mut h);
    }
    if mask & (Half::SIG_COMPOSER_TEXT | Half::SIG_COMPOSER_FOCUS) != 0 {
        tracked_stamp(&app.composer).hash(&mut h);
    }
    if mask & Half::SIG_COMPOSER_FOCUS != 0 {
        (
            app.has_composer(),
            app.settings_open(),
            Tracked::untracked(&app.composer).focused,
        )
            .hash(&mut h);
    }
    if mask & Half::SIG_TIMELINE_ACTIVE != 0 {
        crate::plugin_host::services::timeline::active_anchor_stamp(app).hash(&mut h);
    }
    if mask & Half::SIG_COMMENTS != 0 {
        (
            slots.cell_id(&crate::line_comments::LINE_COMMENTS),
            slots.version(&crate::line_comments::LINE_COMMENTS),
        )
            .hash(&mut h);
    }
    if mask & Half::SIG_CUSTOM_DIFF != 0 {
        crate::plugin_host::native::custom_diff::watched_stamp(app).hash(&mut h);
    }
    (h.finish(), mask)
}
