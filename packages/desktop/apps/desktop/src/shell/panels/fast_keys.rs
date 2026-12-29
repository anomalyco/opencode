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
    mcp_apps_panel_ver: u64,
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
        terminal: {
            let (id, v) = slots.try_tracked(&crate::terminal::TERMINAL).map_or((0, 0), tracked_stamp);
            (id, v ^ slots.version(&crate::terminal::TERMINAL_SURFACE_SPLIT).rotate_left(17))
        },
        files: {
            let (id, v) = slots.try_tracked(&crate::files::FILES).map_or((0, 0), tracked_stamp);
            (id, v ^ slots.version(&crate::files::split::WORKSPACE_CODE_SPLIT).rotate_left(17))
        },
        plugin_epoch: crate::plugin_host::epoch(),
        contrib_epoch: crate::plugin_host::contrib::epoch(),
        store_gen: crate::plugin_host::services::store::generation(),
        console_ver: crate::plugin_host::console::version(),
        updater_rev: crate::updater::revision_untracked(app),
        mcp_apps_panel_ver: crate::surfaces::mcp_apps::panel_version(app),
        half_fp,
        locale: opencode_i18n::I18N.locale_untracked(),
        browser_dep: crate::plugin_host::native::browser::dep_fast_stamp(app),
        flags,
    }
}

const WATCH_SESSIONS: u32 = 1 << 0;
const WATCH_ROUTED: u32 = 1 << 1;
const WATCH_MODELS: u32 = 1 << 2;
const WATCH_PICKER: u32 = 1 << 3;
const WATCH_COMPOSER_TEXT: u32 = 1 << 4;
const WATCH_COMPOSER_FOCUS: u32 = 1 << 5;
const WATCH_TIMELINE: u32 = 1 << 6;
const WATCH_TIMELINE_ACTIVE: u32 = 1 << 7;
const WATCH_COMMENTS: u32 = 1 << 8;
const WATCH_TABS: u32 = 1 << 9;
const WATCH_DIFF: u32 = 1 << 10;
const WATCH_CUSTOM_DIFF: u32 = 1 << 11;
const WATCH_THEME: u32 = 1 << 12;
const WATCH_LOCALE: u32 = 1 << 13;
const WATCH_REDUCED_MOTION: u32 = 1 << 14;
const WATCH_VISIBILITY: u32 = 1 << 15;
const WATCH_SERVER_CONNECTED: u32 = 1 << 16;
const WATCH_SERVERS: u32 = 1 << 17;
const WATCH_WINDOW_FOCUS: u32 = 1 << 18;
const WATCH_UPDATER: u32 = 1 << 19;
const WATCH_BROWSER: u32 = 1 << 20;
const WATCH_EDITORS: u32 = 1 << 21;
const WATCH_STORES: u32 = 1 << 22;
const WATCH_EMBEDS: u32 = 1 << 23;
const WATCH_WINDOWS: u32 = 1 << 24;

const WATCH_CHECKOUT_MASK: u32 =
    WATCH_SESSIONS | WATCH_MODELS | WATCH_TABS | WATCH_SERVER_CONNECTED | WATCH_TIMELINE | WATCH_BROWSER;
const WATCH_ROUTE_MASK: u32 = WATCH_ROUTED
    | WATCH_COMPOSER_FOCUS
    | WATCH_TIMELINE
    | WATCH_TIMELINE_ACTIVE
    | WATCH_COMMENTS
    | WATCH_TABS
    | WATCH_DIFF
    | WATCH_BROWSER;
const WATCH_SESSIONS_STAMP_MASK: u32 =
    WATCH_SESSIONS | WATCH_TABS | WATCH_TIMELINE | WATCH_ROUTED | WATCH_DIFF | WATCH_BROWSER;

fn watch_signal_bit(name: &str) -> u32 {
    match name {
        "Sessions.Changed" => WATCH_SESSIONS,
        "Sessions.RoutedChanged" => WATCH_ROUTED,
        "Models.Changed" => WATCH_MODELS,
        "Composer.PickerChanged" => WATCH_PICKER,
        "Composer.TextChanged" => WATCH_COMPOSER_TEXT,
        "Composer.FocusChanged" => WATCH_COMPOSER_FOCUS,
        "Timeline.Changed" => WATCH_TIMELINE,
        "Timeline.ActiveMessageChanged" => WATCH_TIMELINE_ACTIVE,
        "Comments.Changed" => WATCH_COMMENTS,
        "Tabs.Changed" => WATCH_TABS,
        "Diff.Changed" => WATCH_DIFF,
        "Theme.Changed" => WATCH_THEME,
        "I18n.Changed" | "App.LocaleChanged" => WATCH_LOCALE,
        "App.ReducedMotionChanged" => WATCH_REDUCED_MOTION,
        "App.VisibilityChanged" => WATCH_VISIBILITY,
        "Server.Connected" => WATCH_SERVER_CONNECTED,
        "Servers.Changed" => WATCH_SERVERS,
        "ctx.FocusChanged" => WATCH_WINDOW_FOCUS,
        "Updater.StateChanged" => WATCH_UPDATER,
        "Browser.Changed" => WATCH_BROWSER,
        "Browser.AddressSelectionChanged" => WATCH_EDITORS,
        "Embeds.Changed" => WATCH_EMBEDS,
        "Windows.Changed" => WATCH_WINDOWS,
        n if n.starts_with("Diff.custom.") && n.ends_with(".Changed") => WATCH_CUSTOM_DIFF,
        n if n.starts_with("Diff.") && n.ends_with(".Changed") => WATCH_DIFF,
        n if n.starts_with("editor.")
            && (n.ends_with(".Changed") || n.ends_with(".FocusChanged")) =>
        {
            WATCH_EDITORS
        }
        n if (n.starts_with("Store.")
            || n.starts_with("SessionStore.")
            || n.starts_with("MemoryStore.")
            || n.starts_with("Contracts."))
            && n.ends_with(".Changed") =>
        {
            WATCH_STORES
        }
        _ => 0,
    }
}

#[inline]
fn slot_stamp<T: 'static>(app: &App, slot: &'static Slot<T>) -> (u64, u64) {
    app.kernel.slots.try_tracked(slot).map_or((0, 0), tracked_stamp)
}

#[inline]
fn embeds_stamp(app: &App) -> (u64, u64) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        app.kernel
            .slots
            .try_tracked(&crate::plugin_host::native::embeds::machine::EMBEDS)
            .map_or((0, 0), tracked_stamp)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        (0, 0)
    }
}

#[inline]
fn pdf_previews_stamp(app: &App) -> (u64, u64) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        app.kernel
            .slots
            .try_tracked(&crate::surfaces::files::pdf::PDF_PREVIEWS)
            .map_or((0, 0), tracked_stamp)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        (0, 0)
    }
}

#[inline]
fn aux_windows_stamp(app: &App) -> (u64, u64) {
    app.kernel
        .slots
        .try_tracked(&crate::plugin_host::aux_windows::AUX_MANAGER)
        .map_or((0, 0), tracked_stamp)
}

/// Allocation-free, zero-hash guard key covering only the host inputs watched by active plugin
/// signals (`signal_mask`) so streaming mutations to unsubscribed state leave the key clean.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct WatchedFastKey {
    plugins: (u64, u64),
    plugin_epoch: u64,
    contrib_epoch: u64,
    signal_epoch: u64,
    checkout: (u64, u64),
    route: (u64, u64),
    sessions: (u64, u64),
    projects: (u64, u64),
    running: (u64, u64),
    inboxes: (u64, u64),
    stops: (u64, u64),
    starts: (u64, u64),
    context_windows: (u64, u64),
    tabs: (u64, u64),
    review: (u64, u64),
    server_links: (u64, u64),
    reduced_motion: (u64, u64),
    requests: (u64, u64),
    pending: (u64, u64),
    permission_sent: (u64, u64),
    window_visibility: (u64, u64),
    browser: (u64, u64),
    settings: (u64, u64),
    new_worktree: (u64, u64),
    catalog: (u64, u64),
    catalogs_stamp: (u64, u64),
    picker_open: Option<&'static str>,
    source: (u64, u64),
    composer: (u64, u64),
    line_comments: (u64, u64),
    embeds: (u64, u64),
    pdf_previews: (u64, u64),
    side_struct: (u64, u64),
    aux_windows: (u64, u64),
    servers: (u64, u64, u64, u64, u64),
    theme_active: usize,
    theme_gen: u64,
    locale: usize,
    updater_rev: u64,
    store_gen: u64,
    sandboxes_ver: u64,
    timeline_anchor: u64,
    custom_diff: u64,
    flags: u8,
}

#[derive(Clone, Copy)]
pub(super) struct CachedWatchedStamp {
    pub(super) fast_key: WatchedFastKey,
    pub(super) signal_mask: u32,
    pub(super) base: u64,
    pub(super) transcript: (u64, u64),
}

/// Last observed `(base_stamp, transcript_stamp)` and fast-path guard read by
/// `plugin_host::services::watch::fire_watched`.
#[derive(Default)]
pub(super) struct PluginWatchedStamp(pub(super) Cell<Option<CachedWatchedStamp>>);

pub(super) static PLUGIN_WATCHED_STAMP: Slot<PluginWatchedStamp> = Slot::new();

#[inline]
fn sessions_watched_stamp(app: &App, signal_mask: u32) -> (u64, u64) {
    if signal_mask & WATCH_SESSIONS != 0 {
        tracked_stamp(&app.sessions)
    } else if signal_mask & (WATCH_TABS | WATCH_TIMELINE) != 0 {
        crate::session_cost::sessions_structural_version(app)
    } else if signal_mask & (WATCH_ROUTED | WATCH_DIFF | WATCH_BROWSER) != 0 {
        crate::session_cost::sessions_lineage_version(app)
    } else {
        (0, 0)
    }
}

pub(super) fn capture_watched_fast_key(app: &App, signal_mask: u32) -> WatchedFastKey {
    let plugins = Tracked::untracked(&app.plugins);
    let watch_sessions = signal_mask & WATCH_SESSIONS != 0;
    let watch_models = signal_mask & WATCH_MODELS != 0;
    let watch_focus = signal_mask & WATCH_COMPOSER_FOCUS != 0;
    let watch_theme = signal_mask & WATCH_THEME != 0;
    let watch_window_focus = signal_mask & WATCH_WINDOW_FOCUS != 0;
    let watch_editors = signal_mask & WATCH_EDITORS != 0;
    let flags = u8::from(watch_theme && plugins.dark.get())
        | (u8::from(watch_window_focus && plugins.window_blurred.get()) << 1)
        | (u8::from(watch_focus && app.settings_open()) << 2)
        | (u8::from(watch_focus && app.has_composer()) << 3)
        | (u8::from(watch_focus && Tracked::untracked(&app.composer).focused) << 4)
        | (u8::from(watch_editors && crate::popup::field_menu_open(app)) << 5);
    WatchedFastKey {
        plugins: tracked_stamp(&app.plugins),
        plugin_epoch: crate::plugin_host::epoch(),
        contrib_epoch: crate::plugin_host::contrib::epoch(),
        signal_epoch: crate::plugin_host::signal_epoch(),
        checkout: if signal_mask & WATCH_CHECKOUT_MASK != 0 {
            (Tracked::id(app.checkout.tracked()), app.checkout.version())
        } else {
            (0, 0)
        },
        route: if signal_mask & WATCH_ROUTE_MASK != 0 {
            tracked_stamp(&app.route)
        } else {
            (0, 0)
        },
        sessions: sessions_watched_stamp(app, signal_mask),
        projects: if watch_sessions { crate::session_cost::projects_structural_version(app) } else { (0, 0) },
        running: if signal_mask & (WATCH_SESSIONS | WATCH_TIMELINE) != 0 {
            tracked_stamp(&app.running)
        } else {
            (0, 0)
        },
        inboxes: if signal_mask & (WATCH_SESSIONS | WATCH_TIMELINE) != 0 {
            tracked_stamp(&app.inboxes)
        } else {
            (0, 0)
        },
        stops: if signal_mask & WATCH_TIMELINE != 0 {
            tracked_stamp(&app.stops)
        } else {
            (0, 0)
        },
        starts: if signal_mask & WATCH_TIMELINE != 0 {
            tracked_stamp(&app.queue.starts)
        } else {
            (0, 0)
        },
        context_windows: if watch_sessions { tracked_stamp(&app.context_windows) } else { (0, 0) },
        tabs: if signal_mask & (WATCH_TABS | WATCH_BROWSER) != 0 {
            tracked_stamp(&app.tabs)
        } else {
            (0, 0)
        },
        review: if signal_mask & WATCH_DIFF != 0 {
            let (id, v) = slot_stamp(app, &crate::review::REVIEW);
            (id, v ^ app.kernel.slots.version(&crate::files::split::WORKSPACE_CODE_SPLIT).rotate_left(17))
        } else {
            (0, 0)
        },
        server_links: if signal_mask & WATCH_SERVER_CONNECTED != 0 {
            tracked_stamp(&app.services.server_links)
        } else {
            (0, 0)
        },
        reduced_motion: if signal_mask & WATCH_REDUCED_MOTION != 0 {
            tracked_stamp(&app.appearance_state.reduced_motion)
        } else {
            (0, 0)
        },
        requests: if watch_sessions { tracked_stamp(&app.requests) } else { (0, 0) },
        pending: if watch_sessions { tracked_stamp(&app.pending) } else { (0, 0) },
        permission_sent: if watch_sessions {
            slot_stamp(app, &crate::permission::PERMISSION_SENT)
        } else {
            (0, 0)
        },
        window_visibility: if signal_mask & WATCH_VISIBILITY != 0 {
            slot_stamp(app, &crate::plugin_host::services::app_meta::WINDOW_VISIBILITY)
        } else {
            (0, 0)
        },
        browser: if signal_mask & WATCH_BROWSER != 0 {
            tracked_stamp(&app.workspace_panes.browser)
        } else {
            (0, 0)
        },
        settings: if watch_sessions { tracked_stamp(&app.settings) } else { (0, 0) },
        new_worktree: if watch_sessions {
            slot_stamp(app, &crate::new_worktree::NEW_WORKTREE)
        } else {
            (0, 0)
        },
        catalog: if watch_models { tracked_stamp(&app.composer_ext.pickers.catalog) } else { (0, 0) },
        catalogs_stamp: if watch_models { app.catalogs_stamp() } else { (0, 0) },
        picker_open: if signal_mask & WATCH_PICKER != 0 {
            app.composer_ext.pickers.open().map(crate::pickers::Kind::key)
        } else {
            None
        },
        source: if signal_mask & (WATCH_SERVER_CONNECTED | WATCH_DIFF | WATCH_TIMELINE) != 0 {
            tracked_stamp(&app.source)
        } else {
            (0, 0)
        },
        composer: if signal_mask & (WATCH_COMPOSER_TEXT | WATCH_COMPOSER_FOCUS) != 0 {
            tracked_stamp(&app.composer)
        } else {
            (0, 0)
        },
        line_comments: if signal_mask & WATCH_COMMENTS != 0 {
            slot_stamp(app, &crate::line_comments::LINE_COMMENTS)
        } else {
            (0, 0)
        },
        embeds: if signal_mask & (WATCH_EMBEDS | WATCH_BROWSER) != 0 {
            embeds_stamp(app)
        } else {
            (0, 0)
        },
        pdf_previews: if signal_mask & WATCH_BROWSER != 0 {
            pdf_previews_stamp(app)
        } else {
            (0, 0)
        },
        side_struct: if signal_mask & WATCH_BROWSER != 0 {
            structural_version(app)
        } else {
            (0, 0)
        },
        aux_windows: if signal_mask & WATCH_WINDOWS != 0 { aux_windows_stamp(app) } else { (0, 0) },
        servers: if signal_mask & WATCH_SERVERS != 0 {
            crate::plugin_host::services::servers_version_parts(app)
        } else {
            (0, 0, 0, 0, 0)
        },
        theme_active: if watch_theme { crate::themes::active() } else { 0 },
        theme_gen: if watch_theme { crate::themes::generation() } else { 0 },
        locale: if signal_mask & WATCH_LOCALE != 0 { opencode_i18n::I18N.locale_untracked() } else { 0 },
        updater_rev: if signal_mask & WATCH_UPDATER != 0 { crate::updater::revision_untracked(app) } else { 0 },
        store_gen: if signal_mask & WATCH_STORES != 0 {
            crate::plugin_host::services::store::generation()
        } else {
            0
        },
        sandboxes_ver: if watch_sessions { opencode_kit::model::project_sandboxes_version() } else { 0 },
        timeline_anchor: if signal_mask & WATCH_TIMELINE_ACTIVE != 0 {
            crate::plugin_host::services::timeline::active_anchor_stamp(app)
        } else {
            0
        },
        custom_diff: if signal_mask & WATCH_CUSTOM_DIFF != 0 {
            crate::plugin_host::native::custom_diff::watched_stamp(app)
        } else {
            0
        },
        flags,
    }
}

/// Stamp of the host inputs watched by currently subscribed plugin signals
/// (`plugin_host::services::watch`), scoped by the active VMs' exact `watch_signal_bit` mask so
/// unsubscribed streaming state never dirties plugin quiescence.
pub(super) fn plugin_watched_stamp(app: &App) -> (u64, u32) {
    let plugins = Tracked::untracked(&app.plugins);
    let mut h = DefaultHasher::new();
    (
        tracked_stamp(&app.plugins),
        crate::plugin_host::epoch(),
        crate::plugin_host::contrib::epoch(),
        crate::plugin_host::signal_epoch(),
    )
        .hash(&mut h);
    let mut mask = 0u32;
    for p in &plugins.list {
        if let Some(vm) = p.script().and_then(crate::plugin_host::LiveVm::vm_id) {
            let signals = p.half.signals.borrow();
            if let Some(vm_signals) = signals.get(&vm) {
                for name in vm_signals.keys() {
                    mask |= watch_signal_bit(name);
                }
            }
        }
    }
    mask.hash(&mut h);
    if mask & WATCH_CHECKOUT_MASK != 0 {
        (Tracked::id(app.checkout.tracked()), app.checkout.version()).hash(&mut h);
    }
    if mask & WATCH_ROUTE_MASK != 0 {
        tracked_stamp(&app.route).hash(&mut h);
    }
    if mask & WATCH_SESSIONS_STAMP_MASK != 0 {
        sessions_watched_stamp(app, mask).hash(&mut h);
    }
    if mask & (WATCH_SESSIONS | WATCH_TIMELINE) != 0 {
        (tracked_stamp(&app.running), tracked_stamp(&app.inboxes)).hash(&mut h);
    }
    if mask & WATCH_TIMELINE != 0 {
        (tracked_stamp(&app.stops), tracked_stamp(&app.queue.starts)).hash(&mut h);
    }
    if mask & WATCH_SESSIONS != 0 {
        (
            crate::session_cost::projects_structural_version(app),
            tracked_stamp(&app.context_windows),
            tracked_stamp(&app.requests),
            tracked_stamp(&app.pending),
            tracked_stamp(&app.settings),
            slot_stamp(app, &crate::permission::PERMISSION_SENT),
            slot_stamp(app, &crate::new_worktree::NEW_WORKTREE),
            opencode_kit::model::project_sandboxes_version(),
        )
            .hash(&mut h);
    }
    if mask & (WATCH_TABS | WATCH_BROWSER) != 0 {
        tracked_stamp(&app.tabs).hash(&mut h);
    }
    if mask & WATCH_DIFF != 0 {
        (slot_stamp(app, &crate::review::REVIEW), app.kernel.slots.version(&crate::files::split::WORKSPACE_CODE_SPLIT)).hash(&mut h);
    }
    if mask & (WATCH_SERVER_CONNECTED | WATCH_DIFF | WATCH_TIMELINE) != 0 {
        match Tracked::untracked(&app.source) {
            crate::Source::Live { server, requests, .. } => (true, requests.is_some(), server.base.as_str()).hash(&mut h),
            crate::Source::Fixture => (false, false, "").hash(&mut h),
        }
    }
    if mask & WATCH_SERVER_CONNECTED != 0 {
        tracked_stamp(&app.services.server_links).hash(&mut h);
    }
    if mask & WATCH_MODELS != 0 {
        (
            tracked_stamp(&app.composer_ext.pickers.catalog),
            app.catalogs_stamp(),
        )
            .hash(&mut h);
    }
    if mask & WATCH_PICKER != 0 {
        app.composer_ext.pickers.open().map(crate::pickers::Kind::key).hash(&mut h);
    }
    if mask & (WATCH_COMPOSER_TEXT | WATCH_COMPOSER_FOCUS) != 0 {
        tracked_stamp(&app.composer).hash(&mut h);
    }
    if mask & WATCH_COMPOSER_FOCUS != 0 {
        (
            app.has_composer(),
            app.settings_open(),
            Tracked::untracked(&app.composer).focused,
        )
            .hash(&mut h);
    }
    if mask & WATCH_TIMELINE_ACTIVE != 0 {
        crate::plugin_host::services::timeline::active_anchor_stamp(app).hash(&mut h);
    }
    if mask & WATCH_COMMENTS != 0 {
        slot_stamp(app, &crate::line_comments::LINE_COMMENTS).hash(&mut h);
    }
    if mask & WATCH_CUSTOM_DIFF != 0 {
        crate::plugin_host::native::custom_diff::watched_stamp(app).hash(&mut h);
    }
    if mask & WATCH_THEME != 0 {
        (crate::themes::active(), crate::themes::generation(), plugins.dark.get()).hash(&mut h);
    }
    if mask & WATCH_LOCALE != 0 {
        opencode_i18n::I18N.locale_untracked().hash(&mut h);
    }
    if mask & WATCH_REDUCED_MOTION != 0 {
        tracked_stamp(&app.appearance_state.reduced_motion).hash(&mut h);
    }
    if mask & WATCH_VISIBILITY != 0 {
        slot_stamp(app, &crate::plugin_host::services::app_meta::WINDOW_VISIBILITY).hash(&mut h);
    }
    if mask & WATCH_SERVERS != 0 {
        crate::plugin_host::services::servers_version(app).hash(&mut h);
    }
    if mask & WATCH_WINDOW_FOCUS != 0 {
        plugins.window_blurred.get().hash(&mut h);
    }
    if mask & WATCH_UPDATER != 0 {
        crate::updater::revision_untracked(app).hash(&mut h);
    }
    if mask & WATCH_BROWSER != 0 {
        (
            tracked_stamp(&app.workspace_panes.browser),
            pdf_previews_stamp(app),
            structural_version(app),
        )
            .hash(&mut h);
    }
    if mask & WATCH_STORES != 0 {
        crate::plugin_host::services::store::generation().hash(&mut h);
    }
    if mask & (WATCH_EMBEDS | WATCH_BROWSER) != 0 {
        embeds_stamp(app).hash(&mut h);
    }
    if mask & WATCH_WINDOWS != 0 {
        aux_windows_stamp(app).hash(&mut h);
    }
    if mask & WATCH_EDITORS != 0 {
        crate::popup::field_menu_open(app).hash(&mut h);
        // Editor focus can change through interior mutability (`editors::{focus,blur}`) before
        // `requests::carry_out` bumps the plugin epoch; XOR makes the hash order-independent.
        let editors = plugins.editors.borrow();
        if !editors.is_empty() {
            let mut editor_focus = 0u64;
            for (plugin, index, edit) in editors.iter() {
                let mut eh = DefaultHasher::new();
                ((plugin, index), edit.focused).hash(&mut eh);
                editor_focus ^= eh.finish();
            }
            editor_focus.hash(&mut h);
        }
    }
    (h.finish(), mask)
}
