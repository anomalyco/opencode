//! Storybook: Tabs › Snooze. The shown tab's Snooze submenu opens with "1 hour" lit, the tab is
//! snoozed for an hour and closes as Close tab closes it, and its toast says until when. Then the
//! story's clock jumps an hour and the tab comes back at the end of the strip on its own, the page
//! left where it is. S snoozes the shown tab for 3 s, U wakes the next snoozed tab now.

use std::cell::Cell;

use rune::{El, Play, Tx, col, row};
use rune_kit::shell::TabOrientation;

use super::{For, How, SNOOZE};
use crate::App;
use crate::palette::Pal;
use crate::stories::{Story, Trigger, replay, stage};
use crate::tabs::Tab;

const VARIANTS: &[(&str, usize)] = &[("Top tabs", 0), ("Side tabs", 1)];

const KEYS: &[Trigger] = &[
    replay(play),
    Trigger { key: 's', label: "Snooze the shown tab for 3 s", run: |s, tx| nap(s, tx) },
    Trigger { key: 'u', label: "Wake the next snoozed tab", run: |s, tx| wake_next(s, tx) },
];

/// How long the story's tab sleeps.
const NAP_MS: i64 = 3_000;

/// What the stage draws over the strip.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The Snooze submenu, as a right-click on the shown tab opens it.
    Menu,
    Strip,
}

thread_local! {
    static PHASE: Cell<Phase> = const { Cell::new(Phase::Strip) };
}

fn roots(s: &App) -> Vec<Tab> {
    s.sessions.iter().filter(|x| x.parent.is_none()).map(|x| Tab::session(x.id.clone(), x.title.clone(), x.directory.clone())).collect()
}

fn scene(s: &mut App) {
    s.settings.snooze_tabs = Some(true);
    *s.kernel.slots.get_mut(&SNOOZE) = Default::default();
    *s.tabs = roots(s).into_iter().take(4).collect();
    if let Some(second) = s.tabs.get(1) {
        *s.route = crate::Route::here(second.id.clone());
    }
    PHASE.set(Phase::Strip);
    stage(s, view);
}

fn play(s: &mut App, tx: &mut Play<App>) {
    scene(s);
    tx.after(0.5, |_, _| PHASE.set(Phase::Menu));
    tx.after(1.6, |s, tx| {
        PHASE.set(Phase::Strip);
        let Some(uid) = s.current_tab() else { return };
        let until = For::Hour.until(*s.now_ms);
        super::snooze(s, &uid, until, tx);
    });
    // An hour passes: the window's next poll finds the tab due and puts it back.
    tx.after(4.2, |s, _| *s.fixture_run.base_ms += 3_600_000);
}

fn nap(s: &mut App, tx: &mut Tx) {
    let Some(uid) = s.current_tab() else { return };
    let until = *s.now_ms + NAP_MS;
    super::snooze(s, &uid, until, tx);
}

fn wake_next(s: &mut App, tx: &mut Tx) {
    let next = s.kernel.slots.get(&SNOOZE).list().first().map(|a| a.tab.uid());
    if let Some(uid) = next {
        super::wake(s, &uid, How::Picked, tx);
    }
}

fn view(s: &App, p: &Pal) -> El {
    let side = *s.fixture_run.variant == 1;
    let orientation = if side { TabOrientation::Vertical } else { TabOrientation::Horizontal };
    let strip = crate::view::tab_strip(s, p, "story-tabs", orientation, (!side).then_some(640.0), None);
    let frame = col().key("story-strip").fill(p.bg_deep).radius(10.0).padding(8.0);
    let frame = if side { frame.w(*s.sidebar_w).h(240.0).child(strip) } else { frame.w(660.0).child(strip) };
    // The submenu under the shown tab (beside it for side tabs), with "1 hour" lit.
    let menu = (PHASE.get() == Phase::Menu).then(|| crate::popup::surface(p, &super::submenu(s), Some(1)));
    let slot = col().key("story-snooze-menu").items_start().children(menu);
    if side {
        row().key("story-stage").w(720.0).h(320.0).gap(6.0).items_start().child(frame).child(slot.mt(36.0))
    } else {
        col().key("story-stage").w(720.0).h(320.0).gap(6.0).items_start().child(frame).child(slot.pl(170.0))
    }
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Tabs/Snooze", scene, knobs: &[], keys: KEYS, variants: VARIANTS },
]);