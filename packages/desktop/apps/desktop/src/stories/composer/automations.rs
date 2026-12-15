//! The storybook's Automations pill story (Composer › Automations pill): the open session asked
//! to check on a merge in two minutes and to review dependencies every day, so the pill names the
//! merge check. One shows the merge check alone, T adds a running subagent and a plan beside it,
//! C finishes them all (the pill goes), O opens the list, R replays.

use opencode_kit::model::{AutomationAction, AutomationInfo, AutomationStatus, AutomationTarget, AutomationTime, AutomationTrigger};
use rune::Play;

use crate::App;
use crate::stories::{Trigger, replay, sid};

pub const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: '1', label: "Only the merge check", run: |s, _| seed(s, 1) },
    Trigger { key: 't', label: "Beside subagents and a plan", run: |s, _| beside(s) },
    Trigger { key: 'c', label: "Finish them all", run: |s, _| clear(s) },
    Trigger { key: 'o', label: "Open or close the list", run: |s, tx| crate::surfaces::automations::pill::toggle(s, tx) },
];

const DIR: &str = "/workspace/lumen/release";

fn row(session: &str, id: &str, name: &str, trigger: AutomationTrigger, prompt: &str, next_ms: i64, now_ms: i64) -> AutomationInfo {
    AutomationInfo {
        id: id.into(),
        name: name.into(),
        project_id: "proj_lumen".into(),
        session_id: Some(session.to_owned()),
        directory: DIR.into(),
        trigger,
        tz: "UTC".into(),
        action: AutomationAction::Prompt { prompt: prompt.into(), to: AutomationTarget::Session(session.to_owned()) },
        expires: None,
        status: AutomationStatus::Active,
        next_due_at: Some(next_ms),
        run_count: 0,
        last_run_at: None,
        last_outcome: None,
        last_output: None,
        running: false,
        time: AutomationTime { created: now_ms - 60_000, updated: now_ms - 60_000 },
    }
}

/// The session's first `n` automations, soonest first.
fn seed(s: &mut App, n: usize) {
    let session = sid(s);
    let now = *s.now_ms;
    let rows = [
        row(&session, "aut_merge", "Check on the merge", AutomationTrigger::At { at: "in 2 minutes".into(), tz: None }, "Check whether the merge landed and report back.", now + 2 * 60_000, now),
        row(&session, "aut_deps", "Review dependencies", AutomationTrigger::Every { every: "1 day".into(), tz: None }, "Review dependency updates.", now + 20 * 3_600_000, now),
    ];
    crate::surfaces::automations::source::seed_fixture(s, rows.into_iter().take(n).collect(), &[DIR]);
}

fn beside(s: &mut App) {
    seed(s, 2);
    // A todo plan shows while the session runs, so the thirty subagents need the parent running too.
    let session = sid(s);
    s.running.insert(session);
    crate::stories::composer::capsule::run_thirty(s);
    crate::stories::composer::todo::set_step(s, 2);
}

/// Finishes the automations, the subagents and the plan, leaving the composer's pill row empty.
fn clear(s: &mut App) {
    seed(s, 0);
    crate::stories::composer::capsule::stop_thirty(s);
    let session = sid(s);
    s.running.remove(&session);
    crate::stories::composer::todo::set_step(s, crate::stories::composer::todo::PLAN.len());
}

/// The merge check and the daily review.
fn open(s: &mut App, _: &mut Play<App>) {
    s.finish_stream();
    seed(s, 2);
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Composer/Automations pill", KEYS),
]);
