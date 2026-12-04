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

type NavCacheStamp = ([u64; 22], [u32; 4], i64, bool, &'static str);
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

/// Shared per-window cached `(ViewInput, ListView)` for `list::view` and `list::visible_uids`,
/// touching every `Tracked` and `Slot` dependency (including `NEW_WORKTREE`) up front so Rune's
/// region invalidation set stays identical on cache hits and multi-window instances never alias.
pub fn cached_view(s: &App) -> (std::rc::Rc<view_model::ViewInput>, std::rc::Rc<view_model::ListView>) {
    let _ = (&*s.sessions, &*s.projects, &*s.running, &*s.requests, &*s.pending, &*s.inboxes);
    let _ = (&*s.sidebar_inbox, &*s.recent_page, &*s.tabs, &*s.route, &*s.settings, &*s.checkout, &*s.plugins);
    let nav_state = state(s);
    let restore = s.kernel.slots.get(&crate::restore::RESTORE);
    let _ = (
        crate::tabs::pins::state(s),
        s.kernel.slots.get(&crate::permission::PERMISSION_SENT),
        s.kernel.slots.get(&crate::session_menu::MENUS),
        s.kernel.slots.get(&crate::new_worktree::NEW_WORKTREE),
    );
    let now_min = s.now_minute_ms();
    let settings_open = s.settings_open();
    let shown_draft = matches!(&*s.route, crate::Route::Draft(_))
        || restore.shown.as_deref().is_some_and(|sh| s.tabs.iter().any(|t| t.is_draft() && t.id == sh));
    let composer_ver = if shown_draft {
        let _ = &*s.composer;
        rune::Tracked::version(&s.composer)
    } else {
        0
    };
    let stamp: NavCacheStamp = (
        [
            rune::Tracked::version(&s.sessions),
            rune::Tracked::version(&s.projects),
            rune::Tracked::version(&s.running),
            rune::Tracked::version(&s.requests),
            rune::Tracked::version(&s.pending),
            rune::Tracked::version(&s.inboxes),
            rune::Tracked::version(&s.sidebar_inbox),
            rune::Tracked::version(&s.recent_page),
            rune::Tracked::version(&s.tabs),
            rune::Tracked::version(&s.route),
            rune::Tracked::version(&s.settings),
            rune::Tracked::version(&s.checkout),
            rune::Tracked::version(&s.plugins),
            s.kernel.slots.version(&NEW_NAV),
            s.kernel.slots.version(&crate::tabs::pins::PINS),
            s.kernel.slots.version(&crate::restore::RESTORE),
            composer_ver,
            s.kernel.slots.version(&crate::permission::PERMISSION_SENT),
            s.kernel.slots.version(&crate::session_menu::MENUS),
            s.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE),
            crate::servers::version(),
            crate::session_menu::preferences::current_generation(),
        ],
        [
            rune::Tracked::id(&s.sessions),
            rune::Tracked::id(&s.tabs),
            rune::Tracked::id(&s.route),
            s.kernel.slots.cell_id(&crate::new_worktree::NEW_WORKTREE),
        ],
        now_min,
        settings_open,
        opencode_i18n::locale().id(),
    );
    let mut slot = nav_state.view_cache.borrow_mut();
    if let Some((prev, input, list)) = slot.as_ref()
        && *prev == stamp
    {
        return (std::rc::Rc::clone(input), std::rc::Rc::clone(list));
    }
    let input = std::rc::Rc::new(view_model::collect_input(s));
    let list = std::rc::Rc::new(view_model::project(&input, &s.settings.new_navigation));
    *slot = Some((stamp, std::rc::Rc::clone(&input), std::rc::Rc::clone(&list)));
    (input, list)
}