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
pub mod tabs;
pub mod view_model;

use std::collections::{HashMap, HashSet};

use opencode_feature_settings::row_layout::RowLayout;
use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};

use crate::App;

pub(crate) static NEW_NAV: Slot<NavState> = Slot::new();

type CellVer = (u32, u64);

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
    recent_page: CellVer,
    tabs: CellVer,
    route: CellVer,
    settings: CellVer,
    checkout: CellVer,
    plugins: CellVer,
    new_nav: CellVer,
    pins: CellVer,
    restore: CellVer,
    permission_sent: CellVer,
    menus: CellVer,
    new_worktree: CellVer,
    draft_composer: Option<[CellVer; 3]>,
    servers_ver: u64,
    sidecar_stamp: u64,
    plugin_servers_ver: u64,
    home_store_ver: u64,
    prefs_gen: u64,
    unread_gen: u64,
    now_min: i64,
    settings_open: bool,
    locale: &'static str,
}

type NavCached = (NavCacheStamp, std::rc::Rc<view_model::ViewInput>, std::rc::Rc<view_model::ListView>);

#[derive(Default)]
pub struct NavState {
    pub groups: groups::Store,
    pub collapsed: HashSet<String>,
    pub expanded: HashMap<String, usize>,
    pub filters: view_model::Filters,
    pub layout_editor: Option<RowLayout>,
    pub last_auto_archive: f64,
    view_cache: std::cell::RefCell<Option<NavCached>>,
}

pub(crate) fn state(s: &App) -> &NavState {
    s.kernel.slots.get(&NEW_NAV)
}

pub(crate) fn state_mut(s: &mut App) -> &mut NavState {
    s.kernel.slots.get_mut(&NEW_NAV)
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
                    let p = crate::palette::pal(s.dark(cx));
                    layout_editor::view(s, p, cx)
                })
                .with_dismiss(layout_editor::close),
        );
        builder.schedule(crate::tick::stage::REACT_SHELL, "new_navigation.poll", |s, now, tx| {
            archive::poll(s, now, tx)
        });
    }
}

fn tracked<T>(t: &rune::Tracked<T>) -> (u32, u64) {
    let _ = &**t;
    (rune::Tracked::id(t), rune::Tracked::version(t))
}

fn slot<T: 'static>(s: &App, k: &'static Slot<T>) -> (u32, u64) {
    let _ = s.kernel.slots.get(k);
    (s.kernel.slots.cell_id(k), s.kernel.slots.version(k))
}

/// Shared per-window cached `(ViewInput, ListView)` for `list::view` and `list::visible_uids`,
/// touching every `Tracked` and `Slot` dependency (`collect_input` + `project`) up front through
/// [`tracked`] and [`slot`] so Rune's region invalidation set and the cache stamp can never drift.
pub fn cached_view(s: &App) -> (std::rc::Rc<view_model::ViewInput>, std::rc::Rc<view_model::ListView>) {
    let nav_state = state(s);
    let restore_ref = s.kernel.slots.get(&crate::restore::RESTORE);
    let now_min = s.now_minute_ms();
    let settings_open = s.settings_open();
    let shown_draft = matches!(&*s.route, crate::Route::Draft(_))
        || restore_ref.shown.as_deref().is_some_and(|sh| s.tabs.iter().any(|t| t.is_draft() && t.id == sh));
    let draft_composer = shown_draft.then(|| [
        tracked(&s.composer),
        tracked(&s.composer_ext.attach),
        slot(s, &crate::quote::QUOTE),
    ]);
    let stamp = NavCacheStamp {
        source: tracked(&s.source),
        sessions: tracked(&s.sessions),
        projects: tracked(&s.projects),
        running: tracked(&s.running),
        requests: tracked(&s.requests),
        pending: tracked(&s.pending),
        inboxes: tracked(&s.inboxes),
        sidebar_inbox: tracked(&s.sidebar_inbox),
        recent_page: tracked(&s.recent_page),
        tabs: tracked(&s.tabs),
        route: tracked(&s.route),
        settings: tracked(&s.settings),
        checkout: tracked(&s.checkout),
        plugins: tracked(&s.plugins),
        new_nav: slot(s, &NEW_NAV),
        pins: slot(s, &crate::tabs::pins::PINS),
        restore: slot(s, &crate::restore::RESTORE),
        permission_sent: slot(s, &crate::permission::PERMISSION_SENT),
        menus: slot(s, &crate::session_menu::MENUS),
        new_worktree: slot(s, &crate::new_worktree::NEW_WORKTREE),
        draft_composer,
        servers_ver: crate::servers::version(),
        sidecar_stamp: crate::servers::runtime::sidecar_stamp(),
        plugin_servers_ver: crate::plugin_host::server_sources::version(),
        home_store_ver: crate::projects::home::store_version(),
        prefs_gen: crate::session_menu::preferences::current_generation(),
        unread_gen: crate::session_menu::unread::current_generation(),
        now_min,
        settings_open,
        locale: opencode_i18n::locale().id(),
    };
    let mut cache = nav_state.view_cache.borrow_mut();
    if let Some((prev, input, list)) = cache.as_ref()
        && *prev == stamp
    {
        return (std::rc::Rc::clone(input), std::rc::Rc::clone(list));
    }
    let input = std::rc::Rc::new(view_model::collect_input(s));
    let list = std::rc::Rc::new(view_model::project(&input, &s.settings.new_navigation));
    *cache = Some((stamp, std::rc::Rc::clone(&input), std::rc::Rc::clone(&list)));
    (input, list)
}