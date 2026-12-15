//! The pill over the composer naming what will wake the open session: its automations still to
//! run, soonest first, with when the next one runs and "+2" when there are more. It sits beside
//! the subagent capsule and the todo pill, and opens the Automations page on the next one.

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{AutomationAction, AutomationInfo, AutomationStatus, AutomationTarget};
use opencode_kit::servers::ServerKey;
use rune::{El, TextStyle, Tx, icon, row, text};
use session_view::palette::Pal;
use session_view::style::UI;

use super::format::{compare_automations, relative_time};
use super::{AUTOMATIONS, CLOCK, source};
use crate::App;

/// Where the next run's words fade out, as the todo pill's do.
const NAME_MAX: f32 = 220.0;
/// Desktop's compact `Badge` (the todo pill's "+2").
const BADGE: TextStyle = TextStyle::new(11.0, 530.0).lh(11.0).tracking(0.05).features("\"tnum\"");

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

/// What the pill shows for `session`, hashed for the pills region: the session's pending rows
/// and, while there are any, the minute its "next run" words count from.
pub fn stamp(s: &App, session: &str) -> u64 {
    let rows = pending(s, session);
    let mut h = DefaultHasher::new();
    for (key, r) in &rows {
        (key.as_str(), &r.id, &r.name, r.next_due_at).hash(&mut h);
    }
    if !rows.is_empty() {
        s.now_minute_ms().hash(&mut h);
    }
    h.finish()
}

/// The pill, or nothing while no automation will wake `session`.
pub fn pill(s: &App, p: &Pal, session: &str) -> Option<El> {
    let rows = pending(s, session);
    let (server, next) = *rows.first()?;
    let key = source::entry_key(server, &next.id);
    let pill_key = format!("automation-pill-{session}");
    let mut chip = crate::subagents::chip(s, p, &pill_key, opencode_i18n::t!("automations.title").to_owned(), false)
        .pl(8.0)
        .gap(6.0)
        .shrink()
        .min_w(0.0)
        .child(icon(&CLOCK, 16.0).color(p.icon))
        .child(
            text(next.name.clone())
                .key(format!("automation-pill-name-{session}"))
                .dir(rune::Direction::Auto)
                .font(UI)
                .color(p.text)
                .truncate_fade()
                .max_w(NAME_MAX)
                .shrink()
                .min_w(0.0),
        );
    if let Some(at) = next.next_due_at {
        // The row's words stay until the minute stamp rebuilds the pills; read the live clock so
        // they are right on that first frame instead of rounding up from the start of the minute.
        let when = opencode_i18n::t!("automations.nextRun", time = relative_time(at, *s.now_ms));
        chip = chip.child(text(when).key(format!("automation-pill-when-{session}")).font(UI).color(p.muted));
    }
    let more = rows.len() - 1;
    if more > 0 {
        let hairline = rune::Shadow { spread: 0.5, color: p.border, inset: true, ..rune::Shadow::default() };
        chip = chip.child(
            row()
                .key(format!("automation-pill-more-{session}"))
                .h(16.0)
                .px(4.0)
                .center()
                .radius(2.0)
                .fill(p.layer2)
                .box_shadow(hairline)
                .child(text(opencode_i18n::t!("session.todo.moreInProgress", count = more)).dir(rune::Direction::Ltr).font(BADGE).color(p.muted)),
        );
    }
    Some(chip.on_press(move |s: &mut App, tx: &mut Tx| {
        s.kernel.slots.get_mut(&AUTOMATIONS).selected = Some(key.clone());
        super::open(s, tx);
    }))
}
