//! The storybook's Sidebar › Session motion: the Sessions list as rows arrive, change status
//! section, cross between the pinned block and the list, and sections fold. Server news comes
//! through fixture playback, so it takes the same path (`list::animate_moves`) live news does;
//! pins and folds are the clicks they stand for. R replays.

use rune::{El, Play, col, row};
use serde_json::json;

use crate::App;
use crate::palette::Pal;
use crate::settings::new_navigation::{GroupBy, NavMode, NavSection, SectionSlot};
use crate::stories::fixture_ids::{SIXTH, THIRD};
use crate::stories::{Story, Trigger, replay};
use crate::tabs::pins::{self, PinRef};

const VARIANTS: &[(&str, usize)] = &[("New sessions arrive", 0), ("Status sections", 1), ("Pin and unpin", 2), ("Fold sections", 3)];

const KEYS: &[Trigger] = &[replay(start)];

const FOURTH: &str = "ses_fx0004aaaaaaaaaaaaaaaaaa";
const FIFTH: &str = "ses_fx0005aaaaaaaaaaaaaaaaaa";

fn start(s: &mut App, tx: &mut Play<App>) {
    tx.instant();
    crate::stories::scenes::open_settled(s);
    s.settings.new_navigation.mode = NavMode::Sessions;
    let variant = *s.fixture_run.variant;
    s.settings.new_navigation.group_by = GroupBy::None;
    let status = variant == 1 || variant == 3;
    s.settings.new_navigation.sections = [NavSection::Pinned, NavSection::NeedsYou, NavSection::Running, NavSection::Sessions, NavSection::Archived]
        .into_iter()
        .map(|id| SectionSlot { id, on: matches!(id, NavSection::Pinned | NavSection::Sessions) || (status && matches!(id, NavSection::NeedsYou | NavSection::Running)) })
        .collect();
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
