//! The Automations page: the list beside the automation it selects, the two centred as Settings
//! centres its rail and page. In a window with room for both, nothing is below the fold.

use std::rc::Rc;

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{Align, El, TextStyle, Tx, col, icon, row, text};
use rune_kit::{ButtonVariant, ControlSize, Loader, TextInput};
use rune_theme_opencode::icons as ic;

use crate::App;

use super::AUTOMATIONS;
use super::source::Entry;
use super::{detail, find, fit, list, parts, source};

const EMPTY_TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
const EMPTY_DESC: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

/// The page runs the panel's whole width: the list against its start, `EDGE` in, and the
/// automation over the rest, `GUTTER` from its end.
const EDGE: f32 = 12.0;
pub(super) const GUTTER: f32 = 24.0;
/// The list at its widest: it holds names, and the automation takes all the width past it.
const LIST_W: f32 = 340.0;
const GAP: f32 = 32.0;
/// The row over the page, for the collapsed sidebar's toggle.
const TOP: f32 = 48.0;

pub fn page(s: &App, p: &Pal, panel_sz: [f32; 2]) -> El {
    let proj = source::projection(s);
    let filtered = source::filtered_entries(s, &proj.entries);
    let selected = source::selected_entry(s, &filtered);
    let target = source::draft_target(s, selected.map(Rc::as_ref));

    if proj.entries.is_empty() {
        return col()
            .key("automations-panel")
            .w_full()
            .h_full()
            .min_h(0.0)
            .child(empty_header(s, p))
            .child(empty_state(s, p, target.is_some()));
    }

    let [w, h] = panel_sz;
    // With room for both columns nothing is below the fold: each group and each of the
    // automation's bodies scrolls in a box of its own.
    let fits = w >= 760.0 && h >= 560.0;
    let top = row()
        .key("automations-header")
        .w_full()
        .h(TOP)
        .pl(14.0)
        .center_y()
        .window_drag()
        .child(crate::view::sidebar::collapsed_slot(s));
    let panel = col().key("automations-panel").w_full().h_full().min_h(0.0).child(top);
    let sidebar = col()
        .key("automations-sidebar")
        .min_h(0.0)
        // Opened on an automation, by a link or from where it was left: its row is in view.
        .on_mount(|s: &mut App, tx: &mut Tx| {
            tx.instant();
            find::reveal(s, tx);
        })
        .child(list::head(s, p, target.is_some()))
        .child(list::groups(s, p, &filtered, selected, fits.then_some(h - TOP - list::HEAD)));
    if w < 760.0 {
        // Too narrow for two columns: the list over the automation.
        return panel
            .child(sidebar.w_full().h_frac(0.42).min_h(166.0).px(GUTTER - 8.0))
            .child(parts::rule(p))
            .children(selected.map(|entry| scrolled(s, p, entry, proj.multi_project, w - 2.0 * GUTTER, GUTTER, 16.0)));
    }
    let list_w = (w * 0.22).clamp(250.0, LIST_W);
    let width = w - EDGE - list_w - GAP - GUTTER;
    let body = row()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .pl(EDGE)
        .child(sidebar.w(list_w).h_full())
        .children(selected.map(|entry| match fits {
            true => fit::article(s, p, entry, proj.multi_project, width, h - TOP, GAP),
            false => scrolled(s, p, entry, proj.multi_project, width, GAP, 4.0),
        }));
    panel.child(body)
}

/// The selected automation in a scroll view of its own, for a window too small to show it whole:
/// `inset` from what is before it, with the view's bar at the panel's edge.
fn scrolled(s: &App, p: &Pal, entry: &Rc<Entry>, multi_project: bool, width: f32, inset: f32, top: f32) -> El {
    let column = detail::column(s, p, entry, multi_project, width).w_full().max_w(width);
    let content = row().w_full().pl(inset).pr(GUTTER).pt(top).pb(48.0).child(column);
    let viewport = col().min_w(0.0).min_h(0.0).grow(1.0).shrink().scroll_fade(rune::ScrollFade::strength(16.0));
    col()
        .key("auto-detail-article")
        .role("article")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(session_view::scroller::scroller("automations-detail-scroll").bar(session_view::scroller::Bar::ScrollView).build::<App>(p, viewport, content))
}

fn empty_header(s: &App, p: &Pal) -> El {
    row()
        .key("automations-header")
        .w_full()
        .h(48.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .window_drag()
        .child(crate::view::sidebar::collapsed_slot(s))
        .child(text(t!("automations.title")).key("automations-title").role("heading").level(1).font(list::HEADING).color(p.text).truncate())
}

/// The search field over the automations. Down and Up step through the rows it left, and Escape
/// clears it.
pub(super) fn search_field(s: &App, p: &Pal) -> El {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    // Only show the clear glyph when a query is present (packages/app/src/automations/route.tsx).
    let mut search = TextInput::new(&st.query)
        .placeholder(t!("automations.search"))
        .label(t!("automations.search"))
        .leading_icon(&ic::MAGNIFYING_GLASS)
        .spellcheck(false)
        .width(None)
        .height(32.0)
        .plain()
        .selection_style(p.field_selection);
    if !st.query.text.is_empty() {
        search = search.clear_button().on_action(|s: &mut App, tx: &mut Tx| {
            let query = &mut s.kernel.slots.get_mut(&AUTOMATIONS).query;
            query.replace_text("");
            query.focused = true;
            tx.instant();
        });
    }
    search
        .on_key_preview(|s: &mut App, ev: &rune::KeyEvent, tx: &mut Tx| find::key(s, ev, tx))
        .on_edit(|s: &mut App| &mut s.kernel.slots.get_mut(&AUTOMATIONS).query)
        .build(&kit(p))
        .key("automations-search")
}
fn empty_state(s: &App, p: &Pal, has_draft: bool) -> El {
    let loading = source::is_loading(s);
    let failed = source::is_failed(s);
    let heading = if failed {
        t!("automations.failed")
    } else if loading {
        t!("automations.loading")
    } else {
        t!("automations.empty.title")
    };
    let glyph = if loading {
        Loader::new().size(16.0).build(&kit(p))
    } else {
        icon(&super::CLOCK, 16.0).color(p.icon_muted)
    };
    let mut copy = col()
        .w_full()
        .gap(4.0)
        .items_center()
        .child(text(heading).role("heading").level(2).font(EMPTY_TITLE).color(p.text).align(Align::Center).wrap());
    if has_draft && !loading && !failed {
        copy = copy.child(text(t!("automations.empty.description")).font(EMPTY_DESC).color(p.muted).align(Align::Center).wrap());
    }

    let mut inner = col()
        .key("automations-empty")
        .w_full()
        .max_w(440.0)
        .px(24.0)
        .gap(16.0)
        .items_center()
        .child(col().w_full().gap(8.0).items_center().child(glyph).child(copy));

    if has_draft && !loading && !failed {
        let cta = button(t!("automations.empty.cta"), ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .icon(&ic::PLUS)
            .on_press(|s: &mut App, tx: &mut Tx| super::open_new_automation(s, None, tx))
            .build(&kit(p))
            .key("automations-empty-cta");
        inner = inner.child(cta);
    }

    col().w_full().grow(1.0).shrink().min_h(0.0).center().child(inner)
}
