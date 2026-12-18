//! The storybook's Sidebar › Session motion: the Sessions list as rows arrive, change status
//! section, cross between the pinned block and the list, reorder as replies arrive, hide and come
//! back, and sections fold. Server news comes
//! through fixture playback, so it takes the same path (`list::animate_moves`) live news does;
//! pins and folds are the clicks they stand for. R replays.

use rune::{El, Play, col, row};
use serde_json::json;

use crate::App;
use crate::palette::Pal;
use crate::settings::new_navigation::{GroupBy, NavMode};
use crate::stories::fixture_ids::{SIXTH, THIRD};
use crate::stories::{Story, Trigger, replay};
use crate::tabs::pins::{self, PinRef};

const VARIANTS: &[(&str, usize)] = &[
    ("New sessions arrive", 0),
    ("Status sections", 1),
    ("Pin and unpin", 2),
    ("Fold sections", 3),
    ("Replies reorder", 4),
    ("Hide and come back", 5),
];

const KEYS: &[Trigger] = &[replay(start)];

const FOURTH: &str = "ses_fx0004aaaaaaaaaaaaaaaaaa";
const FIFTH: &str = "ses_fx0005aaaaaaaaaaaaaaaaaa";

fn start(s: &mut App, tx: &mut Play<App>) {
    tx.instant();
    crate::stories::scenes::open_settled(s);
    s.settings.new_navigation.mode = NavMode::Sessions;
    s.settings.new_navigation.running_at_bottom = false;
    let variant = *s.fixture_run.variant;
    s.settings.new_navigation.group_by = if matches!(variant, 0 | 2 | 4) { GroupBy::None } else { GroupBy::Status };
    let srv = crate::servers::runtime::active(s).clone();
    pins::update(s, |d| {
        for id in [THIRD, SIXTH, FOURTH] {
            d.unpin(&PinRef::new(srv.clone(), id));
        }
        if variant == 2 {
            d.pin(PinRef::new(srv.clone(), THIRD));
        }
        true
    });
    let at = *s.clock + 0.6;
    let now = *s.now_ms;
    // The list's rows top to bottom, with when each last moved, for replies that land between two.
    let rows: Vec<(String, i64)> = {
        let (_, view) = crate::shell::navigation::cached_view(s);
        view.sections
            .iter()
            .filter(|sec| sec.kind != crate::shell::navigation::view_model::SectionKind::Pinned)
            .flat_map(|sec| sec.rows.iter())
            .filter_map(|r| match r {
                crate::shell::navigation::view_model::Row::Session(sr) if sr.depth == 0 => Some((sr.session.id.to_string(), sr.session.activity)),
                _ => None,
            })
            .collect()
    };
    let mut news = |t: f64, ty: &str, id: &str, data: serde_json::Value| {
        let mut data = data;
        data["sessionID"] = id.into();
        s.schedule(at + t, ty, data);
    };
    match variant {
        0 => {
            news(0.0, "demo.session", "", json!({ "id": "ses_fxmotion1aaaaaaaaaaaaa", "title": "Trace the dropped heartbeat" }));
            news(1.4, "demo.session", "", json!({ "id": "ses_fxmotion2aaaaaaaaaaaaa", "title": "Tidy the release notes" }));
        }
        1 => {
            news(0.0, "session.execution.started", FOURTH, json!({}));
            news(1.4, "session.execution.started", FIFTH, json!({}));
            news(2.8, "session.execution.succeeded", FOURTH, json!({}));
            news(4.2, "session.execution.succeeded", FIFTH, json!({}));
        }
        4 if rows.len() > 9 => {
            // Rows 2 and 3 swap: the third replies just after the second.
            news(0.0, "demo.reply", &rows[2].0, json!({ "updated": rows[1].1 + 1 }));
            // A row far down the list replies and jumps to the top.
            news(1.6, "demo.reply", &rows[9].0, json!({ "updated": now + 1_000 }));
            // Two rows reply in the same frame.
            news(3.2, "demo.reply", &rows[5].0, json!({ "updated": now + 3_000 }));
            news(3.2, "demo.reply", &rows[7].0, json!({ "updated": now + 2_000 }));
        }
        5 => {
            // Hidden until it replies, then it replies.
            news(1.4, "demo.reply", FOURTH, json!({ "updated": now + 1_000 }));
        }
        _ => {}
    }
    s.wake_at_playback();
    match variant {
        2 => {
            tx.after(0.6, |s, tx| pin(s, tx, FOURTH, true));
            tx.after(2.0, |s, tx| pin(s, tx, THIRD, false));
            tx.after(3.4, |s, tx| pin(s, tx, FOURTH, false));
            tx.after(4.8, |s, tx| pin(s, tx, SIXTH, true));
        }
        5 => {
            tx.after(0.3, |s, tx| hide(s, tx, FOURTH, "hide:reply"));
            // Hidden until the next minute, which comes back when the minute turns.
            tx.after(0.6, |s, tx| {
                tx.animated();
                let srv = crate::servers::runtime::active(s).clone();
                let until = s.now_minute_ms() + 60_000;
                crate::session_menu::preferences::hide_until(s, &srv, FIFTH, until);
            });
        }
        3 => {
            tx.after(0.6, |s, tx| fold(s, tx, 0));
            tx.after(2.0, |s, tx| fold(s, tx, 0));
            tx.after(3.4, |s, tx| fold(s, tx, 1));
            tx.after(4.8, |s, tx| fold(s, tx, 1));
        }
        _ => {}
    }
}

/// Pins or unpins `id`, as its row's pin button does.
fn pin(s: &mut App, tx: &mut Play<App>, id: &str, on: bool) {
    tx.animated();
    let r = PinRef::new(crate::servers::runtime::active(s).clone(), id);
    pins::update(s, |d| if on { d.pin(r) } else { d.unpin(&r) });
}

/// Hides `id` as its row's Hide menu does.
fn hide(s: &mut App, tx: &mut Play<App>, id: &str, how: &str) {
    tx.animated();
    let srv = crate::servers::runtime::active(s).clone();
    let activity = s.session(id).map_or(0, opencode_kit::model::SessionInfo::activity_ms);
    crate::shell::navigation::apply_hide(s, &srv, id, activity, how, tx);
}

/// Folds or opens the `nth` collapsible section, as its header does.
fn fold(s: &mut App, tx: &mut Play<App>, nth: usize) {
    tx.animated();
    let (_, view) = crate::shell::navigation::cached_view(s);
    let Some(id) = view.sections.iter().filter(|sec| sec.heading.is_some() && sec.collapsible).nth(nth).map(|sec| sec.id.clone()) else { return };
    let c = &mut crate::shell::navigation::state_mut(s).collapsed;
    if !c.remove(&id) {
        c.insert(id);
    }
}

/// The Sessions list alone, at the sidebar's width.
fn view(s: &App, p: &Pal) -> El {
    let list = crate::shell::navigation::list::view(s, p);
    let sidebar = col().key("story-session-motion-sidebar").w(280.0).h_full().padding(8.0).fill(p.bg_deep).radius(10.0).child(list);
    row().key("story-session-motion").w_full().h(560.0).padding(16.0).child(sidebar)
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Sidebar/Session motion", scene: |s| crate::stories::stage(s, view), knobs: &[], keys: KEYS, variants: VARIANTS },
]);
