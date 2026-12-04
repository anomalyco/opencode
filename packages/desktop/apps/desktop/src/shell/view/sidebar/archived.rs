//! The side tabs' Archived row, as Mail keeps an Archive mailbox: one quiet row under the tabs
//! saying how many sessions are archived. It opens the archived list in the tabs' place, each
//! session with Unarchive, and its back row returns to the tabs. Search sessions' Show archived
//! sessions stays the palette's way there.

use opencode_i18n::t;
use opencode_kernel::{EscapeLayer, Feature, KernelBuilder, Slot};
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use rune::{El, TextStyle, Tx, col, el, row, text};
use rune_kit::shell::TabOrientation;
use rune_theme_opencode::icons as ic;

use crate::App;
use crate::palette::Pal;

/// Scroller key shared with `sidebar::region_inputs` so native scrollbar gutters trigger a rebuild.
pub(crate) const SCROLL_KEY: &str = "sidebar-archived-scroll";

/// Whether the archived list shows in the tabs' place.
pub static ARCHIVED_OPEN: Slot<bool> = Slot::new();

/// The count, and Unarchive: 12/16, tabular.
const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).features("\"tnum\"");
/// An archived session's title, as the sidebar's rows (13/16).
const ROW: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);

pub struct ArchivedRowFeature;

impl Feature<App> for ArchivedRowFeature {
    fn id(&self) -> &'static str {
        "feature.archived-row"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&ARCHIVED_OPEN);
        builder.schedule(crate::tick::stage::REACT_SHELL, "archived-row.poll", |s, _, _| reconcile(s));
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.archived_list",
                crate::overlays::escape_band::PAGE_POPOVER,
                |s| (s.fixture_run.stage.is_some() || (here(s) && (*s.sidebar_open || s.peek_state().shown()))) && open(s),
                |s, _, tx| {
                    set_open(s, false);
                    if tx.focused().is_some_and(|k| {
                        k == "sidebar-archived-back" || k == SCROLL_KEY || k.starts_with("archived-unarchive-")
                    }) {
                        tx.focus("sidebar-archived", tx.focus_visible());
                    }
                },
            )
            .after("escape.permission"),
        );
    }
}

/// Whether the sidebar shows the plain side tabs, the list this row sits under (so the archived
/// sessions load for it).
pub(crate) fn here(s: &App) -> bool {
    s.nav_surface() == crate::tabs::actions::NavSurface::PlainTabs && s.tab_layout() == crate::layout_state::TabLayout::Vertical
}

/// Archived root sessions on the active server, newest-archived first, excluding automations and
/// stale cached entries that are active again in `s.sessions` (matching Inbox and Search).
fn sessions(s: &App) -> Vec<&SessionInfo> {
    let mut list: Vec<&SessionInfo> = s
        .sessions
        .iter()
        .filter(|i| i.parent.is_none() && i.archived.is_some() && !crate::view::is_automation(&i.title))
        .collect();
    list.extend(
        s.inbox_archived()
            .iter()
            .filter(|a| a.parent.is_none() && !crate::view::is_automation(&a.title) && s.session(&a.id).is_none()),
    );
    list.sort_by_key(|a| std::cmp::Reverse(a.archived.unwrap_or(0)));
    list
}

/// Whether the archived list shows: opened, with something in it (the last one unarchived
/// brings the tabs back).
pub(crate) fn open(s: &App) -> bool {
    *s.kernel.slots.get(&ARCHIVED_OPEN) && !sessions(s).is_empty()
}

pub(crate) fn set_open(s: &mut App, open: bool) {
    *s.kernel.slots.get_mut(&ARCHIVED_OPEN) = open;
}

/// Closes the archived list if it was open, without dirtying the slot when already closed.
pub(crate) fn close(s: &mut App) {
    if *s.kernel.slots.untracked(&ARCHIVED_OPEN) {
        *s.kernel.slots.get_mut(&ARCHIVED_OPEN) = false;
    }
}

/// Clears `ARCHIVED_OPEN` when the list empties or the sidebar leaves PlainTabs, so archiving
/// another session later never pops the archived list open unprompted.
fn reconcile(s: &mut App) -> bool {
    if !*s.kernel.slots.untracked(&ARCHIVED_OPEN) {
        return false;
    }
    let keep = (s.fixture_run.stage.is_some() || here(s)) && !sessions(s).is_empty();
    if !keep {
        *s.kernel.slots.get_mut(&ARCHIVED_OPEN) = false;
        return true;
    }
    false
}

/// The plain side tabs with the Archived row under them, or the archived list in their place.
pub(crate) fn side_tabs(s: &App, p: &Pal) -> El {
    if open(s) {
        return list(s, p);
    }
    let tabs = crate::shell::view::tab_strip::tab_strip(s, p, "tabs", TabOrientation::Vertical, None, None);
    col().key("sidebar-side-tabs").w_full().grow(1.0).min_h(0.0).child(tabs).children(row_under_tabs(s, p))
}

/// Under the tabs: Archived and how many, while any are.
fn row_under_tabs(s: &App, p: &Pal) -> Option<El> {
    let n = sessions(s).len();
    (n > 0).then(|| {
        let count = if s.inbox_archived_has_more() { format!("{n}+") } else { n.to_string() };
        super::action_row(p, "sidebar-archived", &ic::ARCHIVE, t!("sidebar.inbox.section.archived"), vec![], false)
            .child(el().key("gap").grow(1.0))
            .child(text(count).font(SMALL).color(p.faint))
            .on_press_tx(|s: &mut App, tx: &mut Tx| {
                set_open(s, true);
                tx.focus("sidebar-archived-back", tx.focus_visible());
            })
    })
}

/// The archived sessions in the tabs' place, newest first, under a row back to the tabs.
fn list(s: &App, p: &Pal) -> El {
    let back = super::action_row(p, "sidebar-archived-back", &ic::CHEVRON_LEFT, t!("sidebar.inbox.section.archived"), vec![], false)
        .on_press_tx(|s: &mut App, tx: &mut Tx| {
            set_open(s, false);
            tx.focus("sidebar-archived", tx.focus_visible());
        });
    let here = crate::servers::runtime::active(s).clone();
    let rows = col().key("content").w_full().gap(2.0).children(sessions(s).into_iter().map(|a| archived(p, &here, a)));
    col()
        .key("sidebar-archived-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(2.0)
        .child(back)
        .child(session_view::scroller::scroller(SCROLL_KEY).build::<App>(p, col().w_full().grow(1.0).min_h(0.0), rows))
}

/// One archived session: its title, muted, and Unarchive, which lists it again (a refusal files
/// it back) without opening it.
fn archived(p: &Pal, server: &ServerKey, info: &SessionInfo) -> El {
    let (server, id) = (server.clone(), info.id.clone());
    let btn_key = format!("archived-unarchive-{}", info.id);
    let unarchive = row()
        .key(btn_key)
        .role("button")
        .label(t!("sidebar.inbox.unarchive"))
        .h(22.0)
        .px(6.0)
        .center_y()
        .radius(5.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(text(t!("sidebar.inbox.unarchive")).font(SMALL).color(p.muted))
        .on_press_tx(move |s: &mut App, tx: &mut Tx| {
            let next_focus = {
                let list = sessions(s);
                list.iter().position(|a| a.id == id).and_then(|at| {
                    list.get(at + 1)
                        .or_else(|| at.checked_sub(1).and_then(|p| list.get(p)))
                        .map(|a| a.id.clone())
                })
            };
            let sent = opencode_feature_switcher::unarchive(s, &server, &id);
            if sessions(s).is_empty() {
                set_open(s, false);
                tx.focus("new", tx.focus_visible());
            } else if !sent {
                tx.focus(format!("archived-unarchive-{id}"), tx.focus_visible());
            } else if let Some(next_id) = next_focus {
                tx.focus(format!("archived-unarchive-{next_id}"), tx.focus_visible());
            } else {
                tx.focus("sidebar-archived-back", tx.focus_visible());
            }
        });
    row()
        .key(format!("archived-{}", info.id))
        .h(28.0)
        .w_full()
        .pl(8.0)
        .pr(3.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .child(text(crate::tabs::tab_title(&info.title)).font(ROW).color(p.muted).truncate().grow(1.0).shrink().min_w(0.0))
        .child(unarchive)
}
