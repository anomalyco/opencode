//! Deterministic scenes and Storybook story for the Automations screen (`--scene automations`).

use opencode_kit::model::{
    AutomationAction, AutomationInfo, AutomationOutcome, AutomationStatus, AutomationTarget,
    AutomationTime, AutomationTrigger,
};
use serde_json::{Map, Value};

use crate::stories::{Trigger, replay};
use crate::{App, Route};

use super::source;

pub(in crate::surfaces) const VARIANTS: &[(&str, usize)] = &[("Default", 0), ("Empty", 1), ("Delete confirm", 2), ("Long prompt", 3), ("Long prompt open", 4), ("Failed", 5), ("Workbench", 6), ("Edit", 7), ("Long input", 8), ("Long failure", 9), ("Search", 10)];

pub(in crate::surfaces) const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: 'd', label: "Toggle Completed group", run: |s, _| s.kernel.slots.get_mut(&super::AUTOMATIONS).show_done ^= true },
];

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
            AutomationStatus::Active, None, (3, Some(now_ms - 10 * 60_000), Some(AutomationOutcome::Fired), Some("Deployment status: succeeded")), (now_ms - 86_400_000, now_ms - 60_000),
        ),
        sample_automation(
            "aut_brief", "Morning release brief", lumen, AutomationTrigger::Cron { cron: "0 9 * * 1-5".into(), tz: None },
            AutomationAction::Prompt { prompt: "Summarize release activity since yesterday.".into(), to: AutomationTarget::Session("ses_fx0003aaaaaaaaaaaaaaaaaa".into()) },
            AutomationStatus::Active, Some(now_ms + 86_400_000), (1, Some(now_ms - 86_400_000), Some(AutomationOutcome::Fired), None), (now_ms - 172_800_000, now_ms - 120_000),
        ),
        sample_automation(
            "aut_smoke", "Nightly smoke test", harbor, AutomationTrigger::Cron { cron: "0 2 * * *".into(), tz: None },
            AutomationAction::Shell { command: "bun run test:smoke --reporter=dot".into() },
            AutomationStatus::Active, Some(now_ms + 2 * 86_400_000), (12, Some(now_ms - 3_600_000), Some(AutomationOutcome::Fired), Some("Exit code: 0\n42 pass, 0 fail")), (now_ms - 259_200_000, now_ms - 180_000),
        ),
        sample_automation(
            "aut_triage", "Issue triage sweep", lumen, AutomationTrigger::Cron { cron: "30 */6 * * *".into(), tz: None },
            AutomationAction::Prompt { prompt: "Label and route new issues.".into(), to: AutomationTarget::Session("ses_fx0009aaaaaaaaaaaaaaaaaa".into()) },
            AutomationStatus::Active, Some(now_ms + 2 * 3_600_000), (8, Some(now_ms - 4 * 3_600_000), Some(AutomationOutcome::Fired), None), (now_ms - 172_800_000, now_ms - 150_000),
        ),
        sample_automation(
            "aut_flaky", "Flaky test report", (harbor.0, harbor.1, None), AutomationTrigger::Every { every: "15 minutes".into(), tz: None },
            AutomationAction::Shell { command: "bun scripts/flaky.ts".into() },
            AutomationStatus::Paused, None, (4, Some(now_ms - 30 * 60_000), Some(AutomationOutcome::Failed), Some("Exit code: 1")), (now_ms - 259_200_000, now_ms - 200_000),
        ),
        sample_automation(
            "aut_docs", "Documentation review", lumen, AutomationTrigger::Every { every: "1 day".into(), tz: None },
            AutomationAction::Prompt { prompt: "Review the documentation changes.".into(), to: AutomationTarget::Subagent { agent: "reviewer".into(), model: None } },
            AutomationStatus::Paused, None, (0, None, None, None), (now_ms - 345_600_000, now_ms - 240_000),
        ),
        sample_automation(
            "aut_done", "Pre-cut readiness check", (lumen.0, lumen.1, None), AutomationTrigger::At { at: "2026-11-26T09:00".into(), tz: None },
            AutomationAction::Shell { command: "bun scripts/check-release.ts".into() },
            AutomationStatus::Done, None, (1, Some(now_ms - 432_000_000), Some(AutomationOutcome::Expired), None), (now_ms - 518_400_000, now_ms - 432_000_000),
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
    let rows = sample_rows(*s.now_ms);
    source::seed_fixture(s, rows, &["/workspace/lumen/release", "/workspace/harbor"]);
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
        AutomationStatus::Active, Some(now + 15 * 60_000),
        (12, Some(now - 345 * 60_000), Some(AutomationOutcome::Fired), Some("Branch: dev\n12 checks passed · 0 failed\n\nDesktop build     passed\nCLI smoke test    passed\nWeb preview       passed")),
        (now - 3 * 86_400_000, now),
    ));
    source::seed_fixture(s, rows, &["/workspace/lumen/release", "/workspace/harbor"]);
    let key = source::entry_key(crate::servers::runtime::active(s), "aut_health");
    s.kernel.slots.get_mut(&super::AUTOMATIONS).selected = Some(key);
}

/// The open session with its automations, for Session details' Automations row.
pub(in crate::surfaces) fn setup_session(s: &mut App) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    let rows = sample_rows(*s.now_ms);
    source::seed_fixture(s, rows, &["/workspace/lumen/release", "/workspace/harbor"]);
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
    let key = source::entry_key(crate::servers::runtime::active(s), super::samples::LONG_ID);
    s.kernel.slots.get_mut(&super::AUTOMATIONS).selected = Some(key);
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
        8 => setup_stress(s),
        9 => setup_stress_failed(s),
        10 => setup_stress_find(s),
        _ => setup_default(s),
    }
}

/// The edit dialog open on the morning brief, a cron prompt.
pub(in crate::surfaces) fn setup_edit(s: &mut App) {
    setup_default(s);
    let key = source::entry_key(crate::servers::runtime::active(s), "aut_brief");
    let entry = source::entries(s).iter().find(|e| e.key == key).map(std::rc::Rc::clone);
    s.kernel.slots.get_mut(&super::AUTOMATIONS).selected = Some(key);
    if let Some(entry) = entry {
        super::edit::open(s, &entry);
    }
}

/// Selects the paused-after-failure automation to show the failure alert card and Fix in session.
pub(in crate::surfaces) fn setup_failed(s: &mut App) {
    setup_default(s);
    if let Some(entry) = source::entries(s).iter().find(|e| e.row.last_outcome == Some(AutomationOutcome::Failed)) {
        let key = entry.key.clone();
        s.kernel.slots.get_mut(&super::AUTOMATIONS).selected = Some(key);
    }
}

/// Rows that stress the screen, opened on a script, arguments and output too long to show whole.
pub(in crate::surfaces) fn setup_stress(s: &mut App) {
    stress(s, Some(super::stress::CODE_ID));
}

/// [`setup_stress`] opened on a failure that printed hundreds of lines.
pub(in crate::surfaces) fn setup_stress_failed(s: &mut App) {
    stress(s, Some(super::stress::FAILED_ID));
}

/// [`setup_stress`] searched for a word that names, prompts, a command and a folder hold.
pub(in crate::surfaces) fn setup_stress_find(s: &mut App) {
    stress(s, None);
    s.kernel.slots.get_mut(&super::AUTOMATIONS).query.replace_text("release");
}

fn stress(s: &mut App, id: Option<&str>) {
    setup_base(s);
    let rows = super::stress::rows(*s.now_ms);
    source::seed_fixture(s, rows, &super::stress::DIRS);
    let key = id.map(|id| source::entry_key(crate::servers::runtime::active(s), id));
    s.kernel.slots.get_mut(&super::AUTOMATIONS).selected = key;
}
