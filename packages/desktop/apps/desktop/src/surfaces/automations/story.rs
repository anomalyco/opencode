//! Deterministic scenes and Storybook story for the Automations screen (`--scene automations`).

use opencode_kit::model::{
    AutomationAction, AutomationInfo, AutomationOutcome, AutomationStatus, AutomationTarget,
    AutomationTime, AutomationTrigger,
};
use serde_json::{Map, Value};

use crate::stories::{Trigger, replay};
use crate::{App, Route};

use super::{RunTick, source};

pub(in crate::surfaces) const VARIANTS: &[(&str, usize)] = &[("Default", 0), ("Empty", 1), ("Delete confirm", 2), ("Long prompt", 3), ("Long prompt open", 4), ("Failed", 5), ("Workbench", 6), ("Edit", 7)];

pub(in crate::surfaces) const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: 'p', label: "Toggle Paused group", run: |s, _| s.kernel.slots.get_mut(&super::AUTOMATIONS).show_paused ^= true },
    Trigger { key: 'd', label: "Toggle Completed group", run: |s, _| s.kernel.slots.get_mut(&super::AUTOMATIONS).show_done ^= true },
];

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;

const BRIEF_PROMPT: &str = "Summarize release activity on dev since yesterday morning. List merged PRs grouped by area, call out any failing release checks or open blockers, and note whether the next patch tag is safe to cut.\n\nKeep the brief under six short lines. If nothing merged and all checks are green, reply with a single line saying there are no changes.";
const BRIEF_OUTPUT: &str = "Prompted target session.\nDelivered 6 minutes late after host wake.";
const FLAKY_ERROR: &str = "Exit code: 1\nFAIL test/reconnect.test.ts:84\nExpected 200, received 502 after 5000ms timeout\n2 passed, 1 failed (14.8s)";
const HEALTH_OUTPUT: &str = "Branch: dev\n12 checks passed, 0 failed\n\nDesktop build     passed\nCLI smoke test    passed\nWeb preview       passed";

#[allow(clippy::too_many_arguments)]
fn sample_automation(
    id: &str, name: &str, project: (&str, &str, Option<&str>), trigger: AutomationTrigger, action: AutomationAction, status: AutomationStatus,
    next_due_at: Option<i64>, run: (u64, Option<i64>, Option<AutomationOutcome>, Option<&str>), time: (i64, i64),
) -> AutomationInfo {
    AutomationInfo {
        id: id.into(),
        name: name.into(),
        project_id: project.0.into(),
        directory: project.1.into(),
        session_id: project.2.map(str::to_owned),
        trigger,
        tz: "UTC".into(),
        action,
        expires: None,
        status,
        next_due_at,
        run_count: run.0,
        last_run_at: run.1,
        last_outcome: run.2,
        last_output: run.3.map(str::to_owned),
        running: false,
        time: AutomationTime { created: time.0, updated: time.1 },
    }
}

/// Builds a deterministic run sequence from a compact code string (oldest to newest):
/// `o` fired, `q` quiet fired, `s` skipped, `l` late, `f` failed, `e` expired.
fn ticks(latest_ms: i64, step_ms: i64, pattern: &str, outputs: &[(usize, &str)]) -> Vec<RunTick> {
    let bytes = pattern.as_bytes();
    let last = bytes.len().saturating_sub(1);
    bytes
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            let from_end = last - i;
            let (outcome, quiet) = match b {
                b'q' => (AutomationOutcome::Fired, true),
                b's' => (AutomationOutcome::Skipped, false),
                b'l' => (AutomationOutcome::Late, false),
                b'f' => (AutomationOutcome::Failed, false),
                b'e' => (AutomationOutcome::Expired, false),
                _ => (AutomationOutcome::Fired, false),
            };
            let output = outputs
                .iter()
                .find(|&&(k, _)| k == from_end)
                .map(|&(_, text)| text.to_owned());
            RunTick {
                at_ms: latest_ms - (from_end as i64) * step_ms,
                outcome,
                quiet,
                output,
            }
        })
        .collect()
}

fn sample_runs(now_ms: i64) -> Vec<(&'static str, Vec<RunTick>)> {
    vec![
        (
            "aut_flaky",
            ticks(
                now_ms - 17 * MIN,
                15 * MIN,
                "oqooqooqqoqqoqooqoqoqqooqoqloqff",
                &[
                    (0, FLAKY_ERROR),
                    (1, "Exit code: 1\nFAIL test/reconnect.test.ts:84\nTimeout waiting for websocket reconnect"),
                    (2, "Exit code: 0\n3 passed, 0 failed"),
                    (4, "Exit code: 0\n3 passed, 0 failed (started 4 minutes late)"),
                ],
            ),
        ),
        (
            "aut_smoke",
            ticks(
                now_ms - HOUR,
                DAY,
                "oooooooooooooooooooooofooolooooo",
                &[
                    (0, "Exit code: 0\n42 pass, 0 fail"),
                    (5, "Exit code: 0\n42 pass, 0 fail\nStarted 14 minutes late after host wake"),
                    (9, "Exit code: 1\n41 pass, 1 fail\n  test/smoke/auth.test.ts: session refresh returned 503"),
                ],
            ),
        ),
        (
            "aut_triage",
            ticks(
                now_ms - 4 * HOUR,
                6 * HOUR,
                "oqooqoqsoqooqoqooqsoqooqoqsoqoos",
                &[
                    (0, "Skipped while the target session was busy."),
                    (1, "Labeled 3 new issues and routed 1 to desktop."),
                ],
            ),
        ),
        (
            "aut_brief",
            ticks(
                now_ms - 2 * HOUR,
                DAY,
                "oooooooooooooooooooooooooooooool",
                &[
                    (0, BRIEF_OUTPUT),
                    (1, "Posted daily release summary (6 merged PRs, all checks green)."),
                ],
            ),
        ),
        (
            "aut_deploy",
            ticks(
                now_ms - 10 * MIN,
                2 * HOUR,
                "qoqqooqoqoo",
                &[
                    (0, "Deployment status: succeeded"),
                    (1, "Deployment status: succeeded (no changes to alert)"),
                ],
            ),
        ),
        (
            "aut_docs",
            ticks(
                now_ms - 2 * DAY,
                DAY,
                "oqooosoqooqqoo",
                &[(0, "Reviewed 4 changed docs pages. No broken links found.")],
            ),
        ),
        (
            "aut_done",
            ticks(now_ms - 5 * DAY, DAY, "e", &[]),
        ),
    ]
}

fn sample_rows(now_ms: i64) -> Vec<AutomationInfo> {
    let lumen = ("proj_lumen", "/workspace/lumen/release", Some("ses_fx0001aaaaaaaaaaaaaaaaaa"));
    let harbor = ("proj_harbor", "/workspace/harbor", Some("ses_fx0006aaaaaaaaaaaaaaaaaa"));
    let event_args: Map<String, Value> = [("environment".to_owned(), Value::String("staging".into()))].into_iter().collect();
    vec![
        sample_automation(
            "aut_deploy", "Release health watch", lumen, AutomationTrigger::Event { server: "deployments".into(), event: "deployment.finished".into(), args: Some(event_args) },
            AutomationAction::Code {
                code: "console.log(`Deployment status: ${event.data.status}`)\nif (event.data.status === \"failed\")\n  return { send: { prompt: \"Review the failed deployment.\" } }".into(),
                args: None,
            },
            AutomationStatus::Active, None, (11, Some(now_ms - 10 * MIN), Some(AutomationOutcome::Fired), Some("Deployment status: succeeded")), (now_ms - DAY, now_ms - MIN),
        ),
        sample_automation(
            "aut_brief", "Morning release brief", lumen, AutomationTrigger::Cron { cron: "0 9 * * 1-5".into(), tz: None },
            AutomationAction::Prompt { prompt: BRIEF_PROMPT.into(), to: AutomationTarget::Session("ses_fx0003aaaaaaaaaaaaaaaaaa".into()) },
            AutomationStatus::Active, Some(now_ms + 22 * HOUR), (32, Some(now_ms - 2 * HOUR), Some(AutomationOutcome::Late), Some(BRIEF_OUTPUT)), (now_ms - 2 * DAY, now_ms - 2 * MIN),
        ),
        AutomationInfo {
            running: true,
            ..sample_automation(
                "aut_smoke", "Nightly smoke test", harbor, AutomationTrigger::Cron { cron: "0 2 * * *".into(), tz: None },
                AutomationAction::Shell { command: "bun run test:smoke --reporter=dot".into() },
                AutomationStatus::Active, Some(now_ms + 2 * DAY), (32, Some(now_ms - HOUR), Some(AutomationOutcome::Fired), Some("Exit code: 0\n42 pass, 0 fail")), (now_ms - 3 * DAY, now_ms - 3 * MIN),
            )
        },
        sample_automation(
            "aut_triage", "Issue triage sweep", lumen, AutomationTrigger::Cron { cron: "30 */6 * * *".into(), tz: None },
            AutomationAction::Prompt { prompt: "Label and route new issues.".into(), to: AutomationTarget::Session("ses_fx0009aaaaaaaaaaaaaaaaaa".into()) },
            AutomationStatus::Active, Some(now_ms + 2 * HOUR), (32, Some(now_ms - 4 * HOUR), Some(AutomationOutcome::Skipped), None), (now_ms - 2 * DAY, now_ms - 150_000),
        ),
        sample_automation(
            "aut_flaky", "Flaky test report", harbor, AutomationTrigger::Every { every: "15 minutes".into(), tz: None },
            AutomationAction::Shell { command: "bun scripts/flaky.ts".into() },
            AutomationStatus::Active, Some(now_ms + 15 * MIN), (32, Some(now_ms - 17 * MIN), Some(AutomationOutcome::Failed), Some(FLAKY_ERROR)), (now_ms - 3 * DAY, now_ms - 200_000),
        ),
        sample_automation(
            "aut_docs", "Documentation review", lumen, AutomationTrigger::Every { every: "1 day".into(), tz: None },
            AutomationAction::Prompt { prompt: "Review the documentation changes.".into(), to: AutomationTarget::Subagent { agent: "reviewer".into(), model: None } },
            AutomationStatus::Paused, None, (14, Some(now_ms - 2 * DAY), Some(AutomationOutcome::Fired), None), (now_ms - 4 * DAY, now_ms - 4 * MIN),
        ),
        sample_automation(
            "aut_done", "Pre-cut readiness check", (lumen.0, lumen.1, None), AutomationTrigger::At { at: "2026-11-26T09:00".into(), tz: None },
            AutomationAction::Shell { command: "bun scripts/check-release.ts".into() },
            AutomationStatus::Done, None, (1, Some(now_ms - 5 * DAY), Some(AutomationOutcome::Expired), None), (now_ms - 6 * DAY, now_ms - 5 * DAY),
        ),
    ]
}

fn setup_base(s: &mut App) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    crate::scenes::side_tabs(s);
    *s.route = Route::Automations;
}

pub(in crate::surfaces) fn setup_default(s: &mut App) {
    setup_base(s);
    let now = *s.now_ms;
    source::seed_fixture(s, sample_rows(now), &["/workspace/lumen/release", "/workspace/harbor"]);
    source::seed_fixture_runs(s, sample_runs(now));
    opencode_feature_automations::select_by_id(s, "aut_brief");
}

pub(in crate::surfaces) fn setup_workbench(s: &mut App) {
    setup_base(s);
    let now = *s.now_ms;
    let mut rows = sample_rows(now);
    rows.push(sample_automation(
        "aut_health", "Release health check", ("proj_lumen", "/workspace/lumen/release", Some("ses_fx0001aaaaaaaaaaaaaaaaaa")),
        AutomationTrigger::Cron { cron: "30 */6 * * *".into(), tz: None },
        AutomationAction::Code {
            code: "const { branch, limit } = input.args\nconst runs = await listRuns(branch, limit)\nconst failed = runs.filter(run => !run.ok)\n\nconsole.log(summary(runs))\nif (failed.length) {\n  return { send: { prompt: report(failed) } }\n}".into(),
            args: Some(serde_json::json!({ "branch": "dev", "limit": 12 })),
        },
        AutomationStatus::Active, Some(now + 15 * MIN),
        (32, Some(now - 345 * MIN), Some(AutomationOutcome::Fired), Some(HEALTH_OUTPUT)),
        (now - 3 * DAY, now),
    ));
    source::seed_fixture(s, rows, &["/workspace/lumen/release", "/workspace/harbor"]);
    let mut runs = sample_runs(now);
    runs.push((
        "aut_health",
        ticks(
            now - 345 * MIN,
            6 * HOUR,
            "qoqqoqoqqoqoqqoqoqsqoqqoqoqqoqoo",
            &[
                (0, HEALTH_OUTPUT),
                (1, "Branch: dev\n12 checks passed, 0 failed"),
                (13, "Skipped: previous check was still running."),
            ],
        ),
    ));
    source::seed_fixture_runs(s, runs);
    opencode_feature_automations::select_by_id(s, "aut_health");
}

/// The open session with its automations, for Session details' Automations row.
pub(in crate::surfaces) fn setup_session(s: &mut App) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    let now = *s.now_ms;
    source::seed_fixture(s, sample_rows(now), &["/workspace/lumen/release", "/workspace/harbor"]);
    source::seed_fixture_runs(s, sample_runs(now));
}

pub(in crate::surfaces) fn setup_empty(s: &mut App) {
    setup_base(s);
    source::seed_fixture(s, Vec::new(), &["/workspace/lumen/release"]);
}

/// A prompt of many paragraphs.
pub(in crate::surfaces) fn setup_long(s: &mut App) {
    setup_base(s);
    let rows = super::samples::long_rows(*s.now_ms);
    source::seed_fixture(s, rows, &super::samples::DIRS);
    opencode_feature_automations::select_by_id(s, super::samples::LONG_ID);
}

/// [`setup_long`] with the prompt read to its end.
pub(in crate::surfaces) fn setup_long_open(s: &mut App) {
    setup_long(s);
    let st = s.kernel.slots.get_mut(&super::AUTOMATIONS);
    if let Some(key) = st.selected.clone() {
        st.folds.step(&super::parts::fold_key(&key, super::detail::DO_BODY), super::fold::Event::Toggle);
    }
}

fn open(s: &mut App, _play: &mut rune::Play<'_, App>) {
    match *s.fixture_run.variant {
        1 => setup_empty(s),
        2 => {
            setup_default(s);
            if let Some(first) = source::entries(s).first() {
                super::ask_delete(s, first.key.clone(), first.server.clone(), first.row.id.clone(), first.row.name.clone());
            }
        }
        3 => setup_long(s),
        4 => setup_long_open(s),
        5 => setup_failed(s),
        6 => setup_workbench(s),
        7 => setup_edit(s),
        _ => setup_default(s),
    }
}

/// The edit dialog open on the morning brief, a cron prompt.
pub(in crate::surfaces) fn setup_edit(s: &mut App) {
    setup_default(s);
    let key = source::entry_key(crate::servers::runtime::active(s), "aut_brief");
    let entry = source::entries(s).iter().find(|e| e.key == key).map(std::rc::Rc::clone);
    if let Some(entry) = entry {
        super::edit::open(s, &entry);
    }
}

/// Selects the failing command automation to show its run output and Fix in session.
pub(in crate::surfaces) fn setup_failed(s: &mut App) {
    setup_default(s);
    opencode_feature_automations::select_by_id(s, "aut_flaky");
}
