//! The pill over the composer counting what will still wake the open session, soonest first.
//! Clicking it opens a list anchored over the composer; a row opens the Automations page on that
//! automation. It sits between the subagent capsule and the todo pill.

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{AutomationAction, AutomationInfo, AutomationStatus, AutomationTarget};
use opencode_kit::servers::ServerKey;
use rune::{El, Spring, Transition, Tx, col, icon, row, text};
use session_view::focus::FocusExt;
use session_view::palette::Pal;
use session_view::style::{INSTANT, UI, UI_SMALL};

use super::format::{compare_automations, relative_time};
use super::{AUTOMATIONS, CLOCK, source};
use crate::pill_menu::PillMenu;
use crate::{App, Route};

pub const OVERLAY_ID: &str = "automations.pill";

const PANEL_MIN_W: f32 = 240.0;
const PANEL_MAX_W: f32 = 420.0;
const PANEL_MAX_H: f32 = 270.0;

/// Whether `row` will still run and wake `session`: it is active, and the session made it or
/// its prompt goes there.
fn wakes(row: &AutomationInfo, session: &str) -> bool {
    row.status == AutomationStatus::Active
        && (row.session_id.as_deref() == Some(session)
            || matches!(&row.action, AutomationAction::Prompt { to: AutomationTarget::Session(to), .. } if to == session))
}

/// The open session's automations still to run, soonest first, each with its server.
fn pending<'a>(s: &'a App, session: &str) -> Vec<(&'a ServerKey, &'a AutomationInfo)> {
    let mut out: Vec<_> = s
        .kernel
        .slots
        .get(&AUTOMATIONS)
        .servers
        .iter()
        .flat_map(|(key, srv)| srv.rows.iter().filter(|r| wakes(r, session)).map(move |r| (key, r)))
        .collect();
    out.sort_by(|a, b| compare_automations(a.1, b.1));
    out
}

fn is_open(s: &App) -> bool {
    crate::pill_menu::is_open(s, PillMenu::Automations)
}

/// Whether the session on screen has automations still to run, which the list needs to show.
fn on_screen(s: &App) -> bool {
    matches!(&*s.route, Route::Session { id, .. } if !pending(s, id).is_empty())
}

/// Whether the list is open and showing; Escape closes it only then.
pub fn shown(s: &App) -> bool {
    is_open(s) && on_screen(s)
}

/// Closes the automation list without touching its trigger.
pub fn close(s: &mut App) {
    crate::pill_menu::close(s, PillMenu::Automations);
}

/// Closes the list once the session on screen has nothing left to run, so it doesn't stay open
/// unseen and come back by itself when the session schedules something again.
pub fn sync(s: &mut App) -> bool {
    let stale = crate::pill_menu::current_untracked(s) == PillMenu::Automations && !on_screen(s);
    if stale {
        close(s);
    }
    stale
}

/// Opens or closes the automation list; opening it closes the other lists over the composer.
pub fn toggle(s: &mut App, tx: &mut Tx) {
    let open = !is_open(s);
    crate::pill_menu::set(s, PillMenu::Automations, open);
    session_view::popover::motion::toggled(&s.diag.knobs, tx, open);
}

/// What the pill shows for `session`, hashed for the pills region: the session's pending rows,
/// whether its list is open, and, while there are rows, the minute their "next run" words count from.
pub fn stamp(s: &App, session: &str) -> u64 {
    let rows = pending(s, session);
    let mut h = DefaultHasher::new();
    for (key, r) in &rows {
        (key.as_str(), &r.id, &r.name, r.next_due_at).hash(&mut h);
    }
    is_open(s).hash(&mut h);
    if !rows.is_empty() {
        s.now_minute_ms().hash(&mut h);
    }
    h.finish()
}

/// The pill, or nothing while no automation will wake `session`.
pub fn pill(s: &App, p: &Pal, session: &str) -> Option<El> {
    let count = pending(s, session).len();
    if count == 0 {
        return None;
    }
    let label = opencode_i18n::plural!("rune.automations.pill", count);
    let pill_key = format!("automation-pill-{session}");
    let chip = crate::subagents::chip(s, p, &pill_key, label.clone(), is_open(s))
        .pl(8.0)
        .gap(6.0)
        .shrink()
        .min_w(0.0)
        .child(icon(&CLOCK, 16.0).color(p.icon))
        .child(text(label).key(format!("automation-pill-count-{session}")).font(UI).color(p.text));
    Some(chip.on_press(|s: &mut App, tx: &mut Tx| toggle(s, tx)))
}

/// The list of the open session's automations, above the pill. A row opens the Automations page
/// with that automation selected.
pub fn panel(s: &App, p: &Pal, session: &str) -> Option<El> {
    if !is_open(s) {
        return None;
    }
    let rows = pending(s, session);
    if rows.is_empty() {
        return None;
    }
    let look = session_view::popover::LIST;
    let label = opencode_i18n::plural!("rune.automations.pill", rows.len());
    let when = |row: &AutomationInfo| {
        row.next_due_at
            .map(|at| opencode_i18n::t!("automations.nextRun", time = relative_time(at, *s.now_ms)))
    };
    let width = rows
        .iter()
        .map(|(_, r)| {
            let name = rune::text::measure(&r.name, &[], UI, None).0;
            let when = when(r).map_or(0.0, |w| rune::text::measure(&w, &[], UI_SMALL, None).0 + 6.0);
            name + when
        })
        .fold(0.0, f32::max)
        .max(PANEL_MIN_W - 2.0 * (look.inset + 4.0) - 16.0 - 6.0 - 6.0)
        .min(PANEL_MAX_W - 2.0 * (look.inset + 4.0) - 16.0 - 6.0 - 6.0);
    let width = width + 2.0 * (look.inset + 4.0) + 16.0 + 6.0 + 6.0;
    let mut list = col().key(format!("automation-pill-list-{session}")).w_full().padding(look.inset);
    for (server, item) in rows {
        let key = source::entry_key(server, &item.id);
        let when = when(item);
        let row_label = when.as_ref().map_or_else(|| item.name.clone(), |w| format!("{}, {w}", item.name));
        let row = row()
            .key(format!("automation-pill-row-{session}-{}", item.id))
            .role("menuitem")
            .label(row_label)
            .w_full()
            .h(look.row_h_for_pointer())
            .px(4.0)
            .gap(6.0)
            .center_y()
            .radius(look.row_radius)
            .focus_default(p)
            .hover(p.row_active)
            .hover_motion(INSTANT, INSTANT)
            .child(icon(&CLOCK, 16.0).color(p.icon_muted))
            .child(text(item.name.clone()).font(UI).color(p.text).grow(1.0).shrink().min_w(0.0).truncate_fade())
            .children(when.map(|w| text(w).font(UI_SMALL).color(p.faint)))
            .on_press(move |s: &mut App, tx: &mut Tx| {
                s.kernel.slots.get_mut(&AUTOMATIONS).selected = Some(key.clone());
                close(s);
                super::open(s, tx);
            });
        list = list.child(row);
    }
    let viewport = col()
        .transition(Transition::none())
        .w_full()
        .max_h(PANEL_MAX_H)
        .scroll_edge_fade(12.0)
        .scroll_margin(look.inset)
        .motion(Spring::NONE);
    let rows = session_view::scroller::scroller(format!("automation-pill-scroll-{session}"))
        .bar(session_view::scroller::Bar::MenuScroll)
        .build::<App>(p, viewport, list);
    Some(
        session_view::popover::surface::<App>(p, look, format!("automation-pill-panel-{session}"), label)
            .above(format!("automation-pill-{session}"), 8.0)
            .w(width)
            .child(rows),
    )
}
