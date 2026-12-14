//! New navigation experiment runtime, manual groups, migration, Row layout editor, Sessions
//! list, Customize menu, and Tabs integration (`packages/app/src/shell/navigation/*`,
//! `opencode#67793`, `opencode#67795`).

pub mod archive;
pub mod customize;
pub mod groups;
pub mod hide;
pub mod layout_editor;
pub mod list;
pub mod migrate;
pub mod model;
mod row;
mod row_actions;
pub mod source;
pub mod tabs;
pub mod view_model;

use std::collections::{HashMap, HashSet};

use opencode_feature_settings::row_layout::RowLayout;
use opencode_kernel::{EscapeLayer, Feature, KernelBuilder, OverlayRegistration, Slot};

use crate::App;

pub(crate) static NEW_NAV: Slot<NavState> = Slot::new();

type CellVer = (u64, u64);

#[derive(PartialEq, Eq)]
struct NavCacheStamp {
    source: CellVer,
    sessions: CellVer,
    projects: CellVer,
    running: CellVer,
    requests: CellVer,
    pending: CellVer,
    inboxes: CellVer,
    sidebar_inbox: CellVer,
    sidebar_inbox_branches: CellVer,
    recent_page: CellVer,
    tabs: CellVer,
    route: CellVer,
    settings: CellVer,
    checkout: CellVer,
    project_closed: CellVer,
    new_nav: CellVer,
    pins: CellVer,
    restore: CellVer,
    permission_sent: CellVer,
    menus: CellVer,
    new_worktree: CellVer,
    draft_composer: Option<[CellVer; 3]>,
    servers_ver: u64,
    servers_runtime_ver: u64,
    servers_health_ver: u64,
    sidecar_stamp: u64,
    parked_nav_stamp: u64,
    plugin_servers_ver: u64,
    home_store_ver: u64,
    project_sandboxes_ver: u64,
    prefs_gen: u64,
    unread_gen: u64,
    now_min: i64,
    settings_open: bool,
    locale: &'static str,
}

type NavCached = (
    NavCacheStamp,
    opencode_feature_settings::new_navigation::NavigationSettings,
    std::rc::Rc<view_model::ViewInput>,
    std::rc::Rc<view_model::ListView>,
);

/// Post-scroll focus target queued by `Home` / `End` on an unbuilt virtual row.
#[derive(Default)]
pub(crate) enum DeferredFocus {
    #[default]
    Idle,
    Row(String),
}

#[derive(Default)]
pub struct NavState {
    pub groups: groups::Store,
    pub collapsed: HashSet<String>,
    pub expanded: HashMap<String, usize>,
    pub subagents: HashMap<String, model::SubagentView>,
    pub layout_editor: Option<RowLayout>,
    pub last_auto_archive: f64,
    pub(crate) session_cache: std::cell::RefCell<source::SessionCache>,
    pub(crate) deferred_focus: std::cell::RefCell<DeferredFocus>,
    view_cache: std::cell::RefCell<Option<NavCached>>,
}

impl NavState {
    fn change_subagents(&mut self, key: &str, action: model::SubagentAction) {
        let next = self.subagents.get(key).copied().unwrap_or_default().step(action);
        if next == model::SubagentView::Preview {
            self.subagents.remove(key);
        } else {
            self.subagents.insert(key.to_owned(), next);
        }
    }
}

pub(crate) fn state(s: &App) -> &NavState {
    s.kernel.slots.get(&NEW_NAV)
}

pub(crate) fn state_mut(s: &mut App) -> &mut NavState {
    s.kernel.slots.get_mut(&NEW_NAV)
}

fn focus_in_panes(tx: &rune::Tx) -> bool {
    tx.focused().is_none_or(|f| {
        f == "nav-sessions-panes"
            || f.starts_with("nav-row-")
            || f.starts_with("nav-draft-")
            || f.starts_with("nav-sec-hdr-")
            || f.starts_with("nav-more-")
            || f.starts_with("nav-sub-more-")
            || f.starts_with("nav-sub-toggle-")
    })
}

/// Cancels any pending `DeferredFocus` in the root capture-phase preview before native list
/// typeahead or element key handlers can consume unrelated keys.
pub(crate) fn note_key_preview(s: &App, ev: &rune::KeyEvent, tx: &rune::Tx) {
    let nav_step = ev.mods == rune::Mods::default()
        && matches!(ev.key, rune::Key::Home | rune::Key::End | rune::Key::Up | rune::Key::Down)
        && focus_in_panes(tx);
    if !nav_step {
        *state(s).deferred_focus.borrow_mut() = DeferredFocus::Idle;
    }
}

pub struct NewNavigationFeature;

impl Feature<App> for NewNavigationFeature {
    fn id(&self) -> &'static str {
        "feature.new_navigation"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&NEW_NAV);
        builder.register_overlay(
            OverlayRegistration::<App>::new(layout_editor::OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    layout_editor::view(s, p, cx)
                })
                .with_dismiss(layout_editor::close),
        );
        builder.register_escape_layer(EscapeLayer::<App>::new(
            "escape.new_nav_group_rename",
            crate::overlays::escape_band::CHROME,
            groups::is_renaming,
            |s, _, tx| {
                groups::cancel_rename(s);
                tx.instant();
                tx.blur();
            },
        ));
        builder.schedule(crate::tick::stage::REACT_SHELL, "new_navigation.poll", |s, now, tx| {
            let mut changed = false;
            if !tx.input_waiting()
                && let DeferredFocus::Row(key) = std::mem::take(&mut *state(s).deferred_focus.borrow_mut())
            {
                if focus_in_panes(tx)
                    && !groups::is_renaming(s)
                    && !s.composer.focused
                    && !s.settings_open()
                    && !s.popup.is_open()
                {
                    tx.focus(key, true);
                    changed = true;
                }
            }
            changed |= groups::poll_rename(s, tx);
            changed | archive::poll(s, now, tx)
        });
    }
}

fn tracked<T>(t: &rune::Tracked<T>) -> (u64, u64) {
    let _ = &**t;
    (rune::Tracked::id(t), rune::Tracked::version(t))
}

fn slot<T: 'static>(s: &App, k: &'static Slot<T>) -> (u64, u64) {
    let _ = s.kernel.slots.get(k);
    (s.kernel.slots.cell_id(k), s.kernel.slots.version(k))
}

/// Shared per-window cached `(ViewInput, ListView)` for `list::view` and `list::visible_uids`,
/// touching every `Tracked` and `Slot` dependency (`collect_input` + `project`) up front through
/// [`tracked`] and [`slot`] so Rune's region invalidation set and the cache stamp can never drift.
///
/// `recent_page` and `RESTORE` stay untracked here (their visible effects enter `sidebar::region_inputs`
/// via `sidebar_sessions_stamp` and `inbox::restore_stamp`), and `s.plugins` is omitted because
/// navigation reads only `server_sources::version()` (never `PluginHost` itself).
pub fn cached_view(s: &App) -> (std::rc::Rc<view_model::ViewInput>, std::rc::Rc<view_model::ListView>) {
    let nav_state = state(s);
    let restore_ref = s.kernel.slots.untracked(&crate::restore::RESTORE);
    let now_min = s.now_minute_ms();
    let settings_open = s.settings_open();
    let shown_draft = matches!(&*s.route, crate::Route::Draft(_))
        || restore_ref.shown.as_deref().is_some_and(|sh| s.tabs.iter().any(|t| t.is_draft() && t.id == sh));
    let draft_composer = shown_draft.then(|| [
        tracked(&s.composer),
        tracked(s.composer_ext.attach.queue_tracked()),
        slot(s, &crate::quote::QUOTE),
    ]);
    let stamp = NavCacheStamp {
        source: tracked(&s.source),
        sessions: crate::session_cost::sessions_structural_version(s),
        projects: tracked(&s.projects),
        running: tracked(&s.running),
        requests: tracked(&s.requests),
        pending: tracked(&s.pending),
        inboxes: tracked(&s.inboxes),
        sidebar_inbox: tracked(s.sidebar_inbox.state_tracked()),
        sidebar_inbox_branches: tracked(&s.sidebar_inbox.branches),
        recent_page: (rune::Tracked::id(&s.recent_page), rune::Tracked::version(&s.recent_page)),
        tabs: tracked(&s.tabs),
        route: tracked(&s.route),
        settings: tracked(&s.settings),
        checkout: tracked(s.checkout.tracked()),
        project_closed: tracked(&s.project_state.closed),
        new_nav: slot(s, &NEW_NAV),
        pins: slot(s, &crate::tabs::pins::PINS),
        restore: (s.kernel.slots.cell_id(&crate::restore::RESTORE), s.kernel.slots.version(&crate::restore::RESTORE)),
        permission_sent: slot(s, &crate::permission::PERMISSION_SENT),
        menus: slot(s, &crate::session_menu::MENUS),
        new_worktree: slot(s, &crate::new_worktree::NEW_WORKTREE),
        draft_composer,
        servers_ver: crate::servers::version(),
        servers_runtime_ver: crate::servers::runtime::version(),
        servers_health_ver: crate::servers::health::version(),
        sidecar_stamp: crate::servers::runtime::sidecar_stamp(),
        parked_nav_stamp: s.checkout.parked_nav_stamp(s),
        plugin_servers_ver: crate::plugin_host::server_sources::version(),
        home_store_ver: crate::projects::home::store_version(),
        project_sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
        prefs_gen: crate::session_menu::preferences::current_generation(),
        unread_gen: crate::session_menu::unread::current_generation(),
        now_min,
        settings_open,
        locale: opencode_i18n::locale().id(),
    };
    {
        let cache = nav_state.view_cache.borrow();
        if let Some((prev, _, input, list)) = cache.as_ref()
            && *prev == stamp
        {
            return (std::rc::Rc::clone(input), std::rc::Rc::clone(list));
        }
    }
    // All tracked dependencies were touched above; pause tracking across `collect_input` so
    // cache-miss builds cannot subscribe `sidebar-list` to `s.recent_page` or `RESTORE`.
    let input = {
        let _paused = rune::tracked::Paused::new();
        std::rc::Rc::new(view_model::collect_input(s))
    };
    let nav_settings = &s.settings.new_navigation;
    {
        let mut cache = nav_state.view_cache.borrow_mut();
        if let Some((prev_stamp, prev_settings, prev_input, prev_list)) = cache.as_mut()
            && prev_settings == nav_settings
            && prev_input.same_as(&input)
        {
            *prev_stamp = stamp;
            return (std::rc::Rc::clone(prev_input), std::rc::Rc::clone(prev_list));
        }
    }
    let list = std::rc::Rc::new(view_model::project(&input, nav_settings));
    *nav_state.view_cache.borrow_mut() = Some((stamp, nav_settings.clone(), std::rc::Rc::clone(&input), std::rc::Rc::clone(&list)));
    (input, list)
}