//! The storybook's Event marks story (Timeline › Event marks, t1582): every state a subagent,
//! background shell or session notice can show, at rest, as bare marks. Subagents: started,
//! updated, failed, stopped and one with no session to open, then their reports. Shells: started,
//! ran, failed, a group with one failure and one where all failed, then their reports, one a
//! command over three lines. Notices:
//! instructions, a restart, a job, an image and a video generation report and a plain notice
//! beside the dividers they share a timeline with. Rows that open something take a rounded fill
//! under the pointer; the rest take none.
//!
//! The tiled variants and `Notices grouped` show the same notices standing alone and folded
//! into an open tool group: each must lead with the same glyph either way.

use opencode_kit::model::{
    Assistant, Finished, Message, ModelRef, Notice, NoticeKind, Outcome, Part, Pending,
    SessionInfo, ToolStatus, tool_error_metadata,
};
use rune::{El, Play, col, row, text as label};
use rune_knobs::Group;
use serde_json::{Value, json};
use session_view::activity::tiles::{self, TileFrame, TileKind, TileOpts, TileRunning, TileState};

use crate::App;
use crate::palette::Pal;
use crate::stories::{Trigger, replay, sid};

pub const VARIANTS: &[(&str, usize)] = &[
    ("Subagents", 0),
    ("Shells", 1),
    ("Notices", 2),
    ("Scripts", 3),
    ("Scripts grouped", 4),
    ("Icon tiles", 5),
    ("Running stack", 6),
    ("Lifecycle & rhythm", 7),
    ("Script expand", 8),
    ("Script completes", 9),
    ("Corner runners", 10),
    ("Notices grouped", 11),
];

/// Every running indicator variation, with `Calm` listed last.
const RUNNERS: &[(&str, TileRunning)] = &[
    ("Corner spinner", TileRunning::CornerSpinner),
    ("Sheen sweep", TileRunning::SheenSweep),
    ("Border breath", TileRunning::BorderBreath),
    ("Soft dot", TileRunning::SoftDot),
    ("Micro grid", TileRunning::MicroGrid),
    ("Corner ping", TileRunning::CornerPing),
    ("Corner orbit", TileRunning::CornerOrbit),
    ("Corner cross", TileRunning::CornerCross),
    ("Four corners", TileRunning::FourCorners),
    ("Calm", TileRunning::Calm),
];

/// `Corner runners`: every running indicator on its own `22 pt` tile at once, beside hovered-row
/// and raised-card surfaces proving the true corner cutout across `Whisper` and `Border` frames.
/// Each left-column row is keyed `runner-<slug>` for a cropped capture.
fn runners_view(s: &App, p: &Pal) -> El {
    let base = TileOpts::from_knobs(&s.diag.knobs, 0, *s.appearance_state.reduced_motion);
    let mut list = col().key("runners").gap(13.0);
    for (name, running) in RUNNERS {
        let opts = TileOpts { running: *running, ..base };
        let slug = name.to_lowercase().replace(' ', "-");
        list = list.child(
            row()
                .key(format!("runner-{slug}"))
                .gap(15.0)
                .h(28.0)
                .center_y()
                .child(tiles::slot(p, opts, TileKind::Subagent, TileState::Running))
                .child(label(*name).font(crate::view::UI).color(p.text)),
        );
    }
    let sample = |frame: TileFrame, tag: &str| {
        let mk = |running, state| tiles::slot(p, TileOpts { frame, running, ..base }, TileKind::Subagent, state);
        row()
            .gap(10.0)
            .center_y()
            .child(mk(TileRunning::MicroGrid, TileState::Running))
            .child(mk(TileRunning::CornerSpinner, TileState::Running))
            .child(mk(TileRunning::Calm, TileState::Waiting))
            .child(label(tag).font(crate::view::UI).color(p.muted))
    };
    let surfaces = col()
        .key("cutout-surfaces")
        .gap(12.0)
        .child(
            col()
                .key("surface-hover")
                .gap(8.0)
                .px(12.0)
                .py(10.0)
                .radius(6.0)
                .fill(p.hover)
                .child(sample(TileFrame::Whisper, "Hovered · Whisper"))
                .child(sample(TileFrame::Border, "Hovered · Border")),
        )
        .child(
            col()
                .key("surface-raised")
                .gap(8.0)
                .px(12.0)
                .py(10.0)
                .radius(10.0)
                .fill(p.layer2)
                .border(1.0, p.border_muted)
                .child(sample(TileFrame::Whisper, "Raised card · Whisper"))
                .child(sample(TileFrame::Border, "Raised card · Border")),
        );
    row().gap(36.0).px(30.0).py(24.0).child(list).child(surfaces)
}
pub const KEYS: &[Trigger] = &[
    replay(open),
    Trigger {
        key: 't',
        label: "Toggle icon tiles",
        run: |s, tx| {
            tx.instant();
            let next = !s.settings.timeline_tiles();
            s.settings.timeline_tiles = Some(next);
        },
    },
    Trigger {
        key: 'e',
        label: "Toggle script expand",
        run: |s, tx| {
            tx.instant();
            session_view::disclosure::toggle_expanded(s, "ev-msg_story_mark_notice_00");
        },
    },
];
const KNOBS: &[Group] = &[Group::new(
    "Tiles",
    "stage",
    &[
        session_view::knobs::TILE_STYLE,
        session_view::knobs::TILE_RUNNING,
        session_view::knobs::SUBAGENT_TIMER,
        session_view::knobs::TILE_STATUS,
    ],
)];

fn child(k: usize) -> String {
    format!("ses_story_mark_{k:02}")
}

fn text(t: &str) -> Part {
    Part::Text { text: t.into() }
}

fn tool(k: usize, name: &str, status: ToolStatus, input: Value, metadata: Value) -> Part {
    let payload = opencode_kit::model::ToolPayload::new(name, input, metadata);
    Part::tool(format!("call_story_mark_{k:02}"), name, status, Vec::new(), payload)
}

fn failed(message: &str, mut extra: Value) -> Value {
    let mut m = tool_error_metadata(message);
    if let (Some(m), Some(extra)) = (m.as_object_mut(), extra.as_object_mut()) {
        m.append(extra);
    }
    m
}

fn finished(agent: Option<&str>, outcome: Outcome, data: &str, shell: Option<&str>, child: Option<String>) -> NoticeKind {
    NoticeKind::Finished(Finished { agent: agent.map(Into::into), subagent: agent.is_some(), outcome, data: Some(data.into()), required: outcome == Outcome::Error, shell: shell.map(Into::into), child })
}

fn subagents(s: &mut App, parent: &str) -> (Vec<Part>, Vec<NoticeKind>) {
    let from = s.session(parent).cloned().unwrap_or_default();
    let tasks = ["Audit print invariants", "Trace field order", "Build the sample project", "Repeat the full audit"];
    for (k, title) in tasks.iter().enumerate() {
        s.sessions.push(SessionInfo { id: child(k).into(), parent: opencode_kit::model::intern_parent(parent), project: from.project.clone(), directory: from.directory.share(), title: (*title).into(), agent: opencode_kit::model::intern_agent_opt("general"), ..Default::default() });
    }
    let call = |k: usize, agent: &str, title: &str, status, metadata: Value| tool(k, "subagent", status, json!({ "agent": agent, "description": title, "background": true }), metadata);
    let parts = vec![
        text("The parser and printer agree on the order. One question remains: does the generated code preserve it?"),
        call(0, "general", tasks[0], ToolStatus::Completed, json!({ "sessionID": child(0), "status": "running" })),
        tool(1, "subagent", ToolStatus::Completed, json!({ "agent": "general", "description": "Check the remaining decoders", "sessionID": child(0) }), json!({ "sessionID": child(0), "status": "running" })),
        text("The audit found one case worth a closer look."),
        call(2, "explore", tasks[1], ToolStatus::Completed, json!({ "sessionID": child(1), "status": "running" })),
        call(3, "general", tasks[2], ToolStatus::Error, failed("The provider is rate limiting this key", json!({ "sessionID": child(2) }))),
        call(4, "general", tasks[3], ToolStatus::Error, failed("Command cancelled", json!({ "sessionID": child(3) }))),
        call(5, "explore", "Summarize the decoder notes", ToolStatus::Completed, json!({ "status": "running" })),
    ];
    let notices = vec![
        finished(Some("explore"), Outcome::Completed, tasks[1], None, Some(child(1))),
        finished(Some("general"), Outcome::Error, tasks[2], None, Some(child(2))),
        finished(Some("general"), Outcome::Cancelled, tasks[3], None, Some(child(3))),
    ];
    (parts, notices)
}

fn shells() -> (Vec<Part>, Vec<NoticeKind>) {
    let bg = |k: usize, command: &str| tool(k, "shell", ToolStatus::Completed, json!({ "command": command, "background": true }), json!({ "status": "running", "shellID": format!("sh_mark_{k}") }));
    let ran = |k: usize, command: &str| tool(k, "shell", ToolStatus::Completed, json!({ "command": command }), json!({ "exit": 0 }));
    let fail = |k: usize, command: &str| tool(k, "shell", ToolStatus::Error, json!({ "command": command }), failed("exit 1", json!({ "exit": 1 })));
    let parts = vec![
        text("Two commands run in the background while the agent checks the output."),
        bg(0, "make build"),
        bg(1, "make format"),
        text("One check ran in the foreground."),
        ran(2, "make check-types"),
        text("Then the example failed to compile."),
        fail(3, "make example"),
        text("Grouped: two of three succeeded."),
        ran(4, "make format"),
        ran(5, "make manual"),
        fail(6, "make example"),
        text("Grouped: both failed."),
        fail(7, "make test-a"),
        fail(8, "make test-b"),
    ];
    let notices = vec![
        // A command over three lines, as an agent's scripted shell sends it: its row shows one.
        finished(None, Outcome::Completed, "O=~/tools/ops; M=\"Commits to src/ and seed/ are open again\"\nfor s in ses_a ses_b ses_c; do ops send \"$s\" \"$M\"; done\nskulk in 2h --name clean-swarm --do \"Run the cleanliness sweep\"", Some("sh_mark_0"), None),
        finished(None, Outcome::Error, "make format", Some("sh_mark_1"), None),
        finished(None, Outcome::Cancelled, "make watch", Some("sh_mark_9"), None),
    ];
    (parts, notices)
}

fn notices() -> (Vec<Part>, Vec<NoticeKind>) {
    let model = |id: &str, variant: &str| opencode_kit::model::intern_model(ModelRef { provider: "anthropic".into(), id: id.into(), variant: variant.into() });
    let parts = vec![text("These are session notices, not links: the pointer adds nothing over them.")];
    let notices = vec![
        NoticeKind::Agent { agent: "plan".into(), previous: Some("build".into()) },
        NoticeKind::Model { model: model("claude-opus-5-5", "high"), previous: Some(model("claude-sonnet-5-5", "")) },
        NoticeKind::Moved { directory: "examples/parser".into(), previous: None },
        NoticeKind::Instructions { sources: vec!["AGENTS.md".into()] },
        NoticeKind::Restart,
        job("cm_story_done", Outcome::Completed),
        job("cm_story_fail", Outcome::Error),
        job("cm_story_stop", Outcome::Cancelled),
        job_notice("job_story", "Background job reported progress", false),
        job_notice("image_story", "Image generation", false),
        job_notice("image_story_err", "Image generation", true),
        job_notice("video_story", "Video generation", false),
        NoticeKind::Text("Session notice".into()),
    ];
    (parts, notices)
}

fn job_notice(id: &str, description: &str, required: bool) -> NoticeKind {
    NoticeKind::Job { id: id.into(), description: description.into(), script: None, required, body: None }
}

/// The same notice glyphs inside an open group, as Compact folds them in after the calls that
/// started them: an image (and failed image) and video report, instructions, and a plain notice
/// must lead with the very glyph and failure state each shows standing alone (Hex annotation `1796927034837`).
fn notices_grouped(s: &mut App) -> (Vec<Part>, Vec<NoticeKind>) {
    s.timeline_fx.expanded.insert("c-call_story_mark_00".into());
    s.timeline_fx.expanded.insert("c-msg_story_mark_notice_00".into());
    let parts = vec![
        tool(0, "experimental_image_generate", ToolStatus::Completed, json!({ "prompt": "A seer at a desk of glowing cards", "background": true }), json!({ "jobID": "image_story_grouped" })),
        tool(1, "read", ToolStatus::Completed, json!({ "path": "src/timeline/row.rs" }), json!({ "lines": 120 })),
    ];
    let notices = vec![
        job_notice("image_story_grouped", "Image generation", false),
        job_notice("image_story_grouped_err", "Image generation", true),
        job_notice("video_story_grouped", "Video generation", false),
        NoticeKind::Instructions { sources: vec!["AGENTS.md".into()] },
        NoticeKind::Text("The release build finished on another machine".into()),
    ];
    (parts, notices)
}

/// A Code Mode script that went to the background: its `execute` call, done with the job's id.
fn script(k: usize, job: &str, code: &str) -> Part {
    let calls = json!([{ "tool": "shell", "status": "completed", "input": { "command": "bun run typecheck" } }]);
    tool(k, "execute", ToolStatus::Completed, json!({ "code": code }), json!({ "jobID": job, "toolCalls": calls }))
}

fn job(id: &str, outcome: Outcome) -> NoticeKind {
    NoticeKind::Job { id: id.into(), description: "Script".into(), script: Some(outcome), required: outcome == Outcome::Error, body: None }
}

fn job_with(id: &str, outcome: Outcome, body: &str) -> NoticeKind {
    NoticeKind::Job { id: id.into(), description: "Script".into(), script: Some(outcome), required: outcome == Outcome::Error, body: Some(body.into()) }
}

/// Scripts reporting back, each named by its code's first line: one line, one over several
/// lines with indents and runs of spaces, one that failed, one cancelled, and one whose call
/// isn't in the transcript, which says only that it finished.
fn scripts() -> (Vec<Part>, Vec<NoticeKind>) {
    let parts = vec![
        text("Five scripts went to the background while the agent kept reading."),
        script(0, "cm_story_one", "return (await tools.shell({ command: \"bun run typecheck\" })).output"),
        script(1, "cm_story_many", "\n\n    const   files = await tools.read({ path: \"src/parser\" })\n    for (const f of files.entries) {\n      await tools.shell({ command: `wc -l ${f}` })\n    }"),
        script(2, "cm_story_fails", "await tools.shell({ command: \"cargo test -p parser --no-fail-fast\" })"),
        script(3, "cm_story_stops", "await tools.shell({ command: \"bun run watch\" })"),
    ];
    let notices = vec![
        job_with("cm_story_one", Outcome::Completed, "0 errors in 1.4s"),
        job_with("cm_story_many", Outcome::Completed, "{\"files\":6,\"totalLines\":1420}"),
        job_with("cm_story_fails", Outcome::Error, "Error: test parser::roundtrip failed (exit 101)"),
        job_with("cm_story_stops", Outcome::Cancelled, "Cancelled by user."),
        job("cm_story_gone", Outcome::Completed),
    ];
    (parts, notices)
}

/// A script whose report folds into the group that launched it, as Compact places notices:
/// "Ran 1 command", opened to show the call and its report.
fn scripts_grouped(s: &mut App) -> (Vec<Part>, Vec<NoticeKind>) {
    s.timeline_fx.expanded.insert("c-call_story_mark_00".into());
    let parts = vec![script(0, "cm_story_grouped", "const r = await tools.shell({ command: \"bun run typecheck\" })\nreturn r.output")];
    (parts, vec![job_with("cm_story_grouped", Outcome::Completed, "typecheck passed (0 errors)")])
}

fn icon_tiles(s: &mut App, parent: &str) -> (Vec<Part>, Vec<NoticeKind>) {
    let now = (*s.now_ms).max(120_000);
    *s.now_ms = now;
    let from = s.session(parent).cloned().unwrap_or_default();
    let push_child = |s: &mut App, k: usize, agent: &str, (provider, id): (&str, &str), title: &str, created: i64, ended: Option<i64>| {
        s.sessions.push(SessionInfo {
            id: child(k).into(),
            parent: opencode_kit::model::intern_parent(parent),
            project: from.project.clone(),
            directory: from.directory.share(),
            title: title.into(),
            agent: opencode_kit::model::intern_agent_opt(agent),
            model: opencode_kit::model::intern_model_opt(ModelRef { provider: provider.into(), id: id.into(), variant: String::new() }),
            created,
            updated: ended.unwrap_or(now),
            idle: opencode_kit::model::OptTimestamp::from_option(ended),
            ..Default::default()
        });
    };
    push_child(s, 10, "explore", ("openai", "gpt-5"), "Trace auth token refresh", now - 12_000, None);
    push_child(s, 11, "general", ("claude-agent", "opus"), "Draft the session-store migration", now - 6_000, Some(now - 1_800));
    push_child(s, 12, "review", ("opencode", "gemini-2.5-pro"), "Review the session lock change", now - 31_000, None);
    push_child(s, 13, "explore", ("opencode-go", "kimi-k2.5"), "Build the sample project", now - 5_000, Some(now - 2_000));
    s.running.insert(child(10));
    s.running.insert(child(12));
    s.pending.push(Pending::Permission {
        id: "perm_story_tiles".into(),
        session: child(12),
        action: "bash".into(),
        resources: vec!["cargo check --workspace".into()],
        message: "Allow running cargo check --workspace?".into(),
        input: Vec::new(),
        files: opencode_kit::model::PermissionFiles::default(),
        can_save: true,
        required: true,
    });
    s.kernel.slots.get_mut(&crate::subagents::SHELLS).push_running(opencode_feature_subagents::Shell {
        id: "sh_tiles_run".into(),
        session: parent.into(),
        call: "call_story_mark_15".into(),
        command: "cargo check --workspace".into(),
        started: now - 8_000,
        directory: from.directory.clone(),
    });
    let sub = |k: usize, agent: &str, title: &str, status, metadata: Value| {
        tool(k, "subagent", status, json!({ "agent": agent, "description": title, "background": true }), metadata)
    };
    let bg_script = |k: usize, job: &str, code: &str| {
        let calls = json!([{ "tool": "read", "status": "completed", "input": { "path": "tsconfig.json" } }]);
        tool(k, "execute", ToolStatus::Completed, json!({ "code": code }), json!({ "jobID": job, "toolCalls": calls }))
    };
    let parts = vec![
        sub(10, "explore", "Trace auth token refresh", ToolStatus::Completed, json!({ "sessionID": child(10), "status": "running" })),
        sub(11, "general", "Draft the session-store migration", ToolStatus::Completed, json!({ "sessionID": child(11), "status": "running" })),
        sub(12, "review", "Review the session lock change", ToolStatus::Completed, json!({ "sessionID": child(12), "status": "running" })),
        sub(13, "general", "Queue schema parity check", ToolStatus::Completed, json!({ "status": "running" })),
        sub(14, "explore", "Build the sample project", ToolStatus::Error, failed("exit 101", json!({ "sessionID": child(13) }))),
        tool(15, "shell", ToolStatus::Completed, json!({ "command": "cargo check --workspace", "background": true }), json!({ "status": "running", "shellID": "sh_tiles_run" })),
        tool(16, "shell", ToolStatus::Error, json!({ "command": "git status --short", "background": true }), failed("exit 1", json!({ "exit": 1 }))),
        bg_script(17, "cm_tiles_ok", r#"return (await tools.shell({ command: "bun run typecheck" })).output"#),
        bg_script(18, "cm_tiles_err", r#"await tools.shell({ command: "cargo check -p parser" })"#),
    ];
    let notices = vec![
        job_with("cm_tiles_ok", Outcome::Completed, "typecheck passed (0 errors)"),
        job_with("cm_tiles_err", Outcome::Error, "Error: error[E0425]: cannot find value `tok` in this scope"),
        NoticeKind::Instructions { sources: vec!["AGENTS.md".into()] },
        job_notice("image_story", "Image generation", false),
        job_notice("image_story_err", "Image generation", true),
        job_notice("video_story", "Video generation", false),
        NoticeKind::Text("Session notice".into()),
    ];
    (parts, notices)
}

fn anchor_now(s: &mut App) -> i64 {
    let min_ms = 240_150;
    let cur = *s.now_ms;
    let target = if cur < min_ms { min_ms } else { cur.div_euclid(1000) * 1000 + 150 };
    let shift = target - cur;
    *s.fixture_run.base_ms += shift;
    *s.now_ms = target;
    target.div_euclid(1000) * 1000
}

#[allow(clippy::too_many_arguments)]
fn push_story_child(
    s: &mut App,
    parent: &str,
    from: &SessionInfo,
    k: usize,
    agent: &str,
    title: &str,
    created: i64,
    ended: Option<i64>,
    now: i64,
) {
    s.sessions.push(SessionInfo {
        id: child(k).into(),
        parent: opencode_kit::model::intern_parent(parent),
        project: from.project.clone(),
        directory: from.directory.share(),
        title: title.into(),
        agent: opencode_kit::model::intern_agent_opt(agent),
        created,
        updated: ended.unwrap_or(now),
        idle: opencode_kit::model::OptTimestamp::from_option(ended),
        ..Default::default()
    });
}

/// Four stacked running subagent rows ticking live (`33s`, `29s`, `24s`, `23s` -> includes
/// `29s -> 30s` two-digit carry roll), followed by settled `Done`, amber `Needs you`, and red
/// `Failed` rows for monochrome-vs-semantic contrast.
fn running_stack(s: &mut App, parent: &str) -> (Vec<Part>, Vec<NoticeKind>) {
    let base = anchor_now(s);
    let from = s.session(parent).cloned().unwrap_or_default();
    let specs = [
        (20, "general", "Parse manifest schemas + lockfile validation", 33_000, None),
        (21, "general", "Audio chunk buffer + 5s pause threshold", 29_000, None),
        (22, "explore", "Streaming frame pool + parallel WebP handoff", 24_000, None),
        (23, "general", "Background index load + idle wakeup audit", 23_000, None),
        (24, "general", "Draft the session-store migration", 14_200, Some(10_000)),
        (25, "review", "Review the session lock change", 31_000, None),
        (26, "explore", "Build the sample project", 8_000, Some(5_000)),
    ];
    for (k, agent, title, ago, ended_ago) in specs {
        let ended = ended_ago.map(|e| base - e);
        push_story_child(s, parent, &from, k, agent, title, base - ago, ended, base);
    }
    for k in [20, 21, 22, 23, 25] {
        s.running.insert(child(k));
    }
    s.pending.push(Pending::Permission {
        id: "perm_story_stack".into(),
        session: child(25),
        action: "bash".into(),
        resources: vec!["cargo check --workspace".into()],
        message: "Allow running cargo check --workspace?".into(),
        input: Vec::new(),
        files: opencode_kit::model::PermissionFiles::default(),
        can_save: true,
        required: true,
    });
    let sub = |k: usize, agent: &str, title: &str, status, metadata: Value| {
        tool(k, "subagent", status, json!({ "agent": agent, "description": title, "background": true }), metadata)
    };
    let parts = vec![
        sub(20, "general", "Parse manifest schemas + lockfile validation", ToolStatus::Completed, json!({ "sessionID": child(20), "status": "running" })),
        sub(21, "general", "Audio chunk buffer + 5s pause threshold", ToolStatus::Completed, json!({ "sessionID": child(21), "status": "running" })),
        sub(22, "explore", "Streaming frame pool + parallel WebP handoff", ToolStatus::Completed, json!({ "sessionID": child(22), "status": "running" })),
        sub(23, "general", "Background index load + idle wakeup audit", ToolStatus::Completed, json!({ "sessionID": child(23), "status": "running" })),
        sub(24, "general", "Draft the session-store migration", ToolStatus::Completed, json!({ "sessionID": child(24), "status": "completed" })),
        sub(25, "review", "Review the session lock change", ToolStatus::Completed, json!({ "sessionID": child(25), "status": "running" })),
        sub(26, "explore", "Build the sample project", ToolStatus::Error, failed("exit 101", json!({ "sessionID": child(26) }))),
    ];
    (parts, Vec::new())
}

/// Prose-bullet -> subagent report -> Thought -> prose sandwich for optical rhythm inspection,
/// plus every subagent lifecycle state (`Running`, `Updated` running, `Updated` settled,
/// `Started`, `Completed`, `Stopped`, `Waiting`, `Failed`).
fn lifecycle_and_rhythm(s: &mut App, parent: &str) -> (Vec<Part>, Vec<NoticeKind>) {
    let base = anchor_now(s);
    let from = s.session(parent).cloned().unwrap_or_default();
    push_story_child(s, parent, &from, 30, "general", "Orchestrate simplify-review -> fix -> merge of PRs", base - 95_000, None, base);
    push_story_child(s, parent, &from, 31, "general", "Trace reconnect backoff timers", base - 24_000, None, base);
    push_story_child(s, parent, &from, 32, "explore", "Verify parser edge cases across fixtures", base - 41_000, None, base);
    push_story_child(s, parent, &from, 33, "general", "Share interim benchmark numbers", base - 64_000, Some(base - 48_000), base);
    push_story_child(s, parent, &from, 34, "general", "Migrate storage schema to v4", base - 82_000, Some(base - 10_000), base);
    push_story_child(s, parent, &from, 35, "general", "Run full workspace lint pass", base - 28_000, Some(base - 10_000), base);
    push_story_child(s, parent, &from, 36, "review", "Approve release notes draft", base - 31_000, None, base);
    push_story_child(s, parent, &from, 37, "explore", "Build the sample project", base - 12_000, Some(base - 9_000), base);
    for k in [30, 31, 32, 36] {
        s.running.insert(child(k));
    }
    s.pending.push(Pending::Permission {
        id: "perm_story_lifecycle".into(),
        session: child(36),
        action: "bash".into(),
        resources: vec!["cargo check --workspace".into()],
        message: "Allow running cargo check --workspace?".into(),
        input: Vec::new(),
        files: opencode_kit::model::PermissionFiles::default(),
        can_save: true,
        required: true,
    });
    let sub = |k: usize, agent: &str, title: &str, status, metadata: Value| {
        tool(k, "subagent", status, json!({ "agent": agent, "description": title, "background": true }), metadata)
    };
    let follow = |k: usize, agent: &str, title: &str, cid: String, status_str: &str| {
        tool(
            k,
            "subagent",
            ToolStatus::Completed,
            json!({ "agent": agent, "description": title, "sessionID": cid }),
            json!({ "sessionID": cid, "status": status_str }),
        )
    };
    let parts = vec![
        text(
            "Quick wins that just landed on this build:\n\n\
             - **#1215** (knobs panel search + one-row dropdowns) is merged.\n\
             - **#1219** (tab drag overlay + rubber band) pushed its last 2 fixes (`4fd03ba`) and is in final review.",
        ),
        Part::Reasoning {
            text: "**Reaching milestone on sidebar preview**\n\nChecking the remaining queue before starting the release cut.".into(),
            started: base - 18_000,
            completed: Some(base - 15_000).into(),
        },
        text("**#1219** passed its third review with nothing left to change (`4fd03ba`), 4 builds left."),
        sub(31, "general", "Trace reconnect backoff timers", ToolStatus::Completed, json!({ "sessionID": child(31), "status": "running" })),
        follow(32, "explore", "Verify parser edge cases across fixtures", child(32), "running"),
        follow(33, "general", "Share interim benchmark numbers", child(33), "completed"),
        sub(38, "general", "Queue schema parity check", ToolStatus::Completed, json!({ "status": "running" })),
        sub(34, "general", "Migrate storage schema to v4", ToolStatus::Completed, json!({ "sessionID": child(34), "status": "completed" })),
        sub(35, "general", "Run full workspace lint pass", ToolStatus::Error, failed("Command cancelled", json!({ "sessionID": child(35) }))),
        sub(36, "review", "Approve release notes draft", ToolStatus::Completed, json!({ "sessionID": child(36), "status": "running" })),
        sub(37, "explore", "Build the sample project", ToolStatus::Error, failed("exit 101", json!({ "sessionID": child(37) }))),
    ];
    (parts, Vec::new())
}

/// Interactive hover + expandable finished background Code Mode script showcase alongside
/// running/completed subagent tiles, a grouped expandable shell row, and failed/stopped/orphan
/// script notices. Press `e` to expand/collapse the primary script row, `t` to toggle icon tiles.
fn script_expand(s: &mut App, parent: &str) -> (Vec<Part>, Vec<NoticeKind>) {
    let base = anchor_now(s);
    let from = s.session(parent).cloned().unwrap_or_default();
    push_story_child(s, parent, &from, 40, "explore", "Trace auth token refresh", base - 12_000, None, base);
    push_story_child(s, parent, &from, 41, "general", "Draft the session-store migration", base - 6_200, Some(base - 2_000), base);
    s.running.insert(child(40));
    let sub = |k: usize, agent: &str, title: &str, status, metadata: Value| {
        tool(k, "subagent", status, json!({ "agent": agent, "description": title, "background": true }), metadata)
    };
    let bg_script = |k: usize, job_id: &str, code: &str| {
        let placeholder = format!("Script {job_id} is still running; its result will arrive in this session.");
        let calls = json!([{ "tool": "read", "status": "completed", "input": { "path": "package.json" } }]);
        tool(k, "execute", ToolStatus::Completed, json!({ "code": code, "background": true }), json!({ "jobID": job_id, "output": placeholder, "toolCalls": calls }))
    };
    let multi_code = concat!(
        "const [manifest, diff] = await Promise.allSettled([\n",
        "  tools.read({ path: \"Cargo.toml\" }),\n",
        "  tools.shell({ command: \"git diff --stat origin/dev\" }),\n",
        "]);\n",
        "return {\n",
        "  manifestOk: manifest.status === \"fulfilled\",\n",
        "  changedFiles: diff.status === \"fulfilled\" ? 4 : 0,\n",
        "};",
    );
    let parts = vec![
        sub(40, "explore", "Trace auth token refresh", ToolStatus::Completed, json!({ "sessionID": child(40), "status": "running" })),
        sub(41, "general", "Draft the session-store migration", ToolStatus::Completed, json!({ "sessionID": child(41), "status": "completed" })),
        tool(42, "shell", ToolStatus::Completed, json!({ "command": "cargo check -p session-view" }), json!({ "exit": 0 })),
        tool(43, "shell", ToolStatus::Completed, json!({ "command": "bun run lint" }), json!({ "exit": 0 })),
        bg_script(44, "cm_expand_ok", multi_code),
        bg_script(45, "cm_expand_err", "const res = await tools.shell({ command: \"cargo check -p parser\" });\nif (res.exitCode !== 0) throw new Error(res.output);"),
        bg_script(46, "cm_expand_stop", "await tools.shell({ command: \"bun run watch --filter ui\" });"),
    ];
    let notices = vec![
        job_with("cm_expand_ok", Outcome::Completed, "{\"manifestOk\":true,\"changedFiles\":4,\"durationMs\":1840}"),
        job_with("cm_expand_err", Outcome::Error, "Error: error[E0308]: mismatched types\n  --> crates/parser/src/expr.rs:142:9\n   | expected `Token`, found `Option<Token>`"),
        job_with("cm_expand_stop", Outcome::Cancelled, "Cancelled by user after 14.2s."),
        job("cm_expand_gone", Outcome::Completed),
    ];
    (parts, notices)
}

fn script_completes() -> (Vec<Part>, Vec<NoticeKind>) {
    let placeholder = "Script cm_complete_01 is still running; its result will arrive in this session.";
    let parts = vec![
        tool(
            50,
            "execute",
            ToolStatus::Completed,
            json!({ "description": "Verify workspace bundle sizes and tree-shake report", "background": true }),
            json!({ "jobID": "cm_complete_01", "output": placeholder }),
        ),
    ];
    let notices = vec![job("cm_complete_01", Outcome::Completed)];
    (parts, notices)
}

fn open(s: &mut App, tx: &mut Play<App>) {
    setup_open(s);
    if *s.fixture_run.variant == 9 {
        tx.after(1.2, |s, tx| {
            tx.animated();
            let parent = sid(s);
            if let Some(t) = s.transcripts.get_mut(&parent) {
                for m in &mut t.messages {
                    if let Message::Notice(Notice { id, kind }) = m
                        && id == "msg_story_mark_notice_00"
                    {
                        *kind = job_with(
                            "cm_complete_01",
                            Outcome::Completed,
                            "{\"bundleKb\":412,\"treeShaken\":true,\"warnings\":0}",
                        );
                    }
                }
            }
        });
        tx.after(1.75, |s, tx| {
            session_view::disclosure::set_in_row::<App>(
                "ev-msg_story_mark_notice_00".into(),
                false,
                "ev-msg_story_mark_notice_00".into(),
                "ev-msg_story_mark_notice_00/trigger".into(),
                0.0,
            )(s, tx);
        });
    }
}

fn setup_open(s: &mut App) {
    s.finish_stream();
    let parent = sid(s);
    let variant = *s.fixture_run.variant;
    if variant == 10 {
        // Every running indicator at once, on its own tile, instead of a timeline.
        crate::stories::stage(s, runners_view);
        return;
    }
    let tiled = matches!(variant, 5..=9);
    s.settings.timeline_tiles = tiled.then_some(true);
    s.pending.clear();
    s.running.clear();
    s.kernel.slots.get_mut(&crate::subagents::SHELLS).set_running(Vec::new());
    // The Scripts and tiled variants give each report its own row; the others keep Compact's places.
    let mut detail = session_view::detail::Detail::default();
    if matches!(variant, 3 | 5 | 6 | 7 | 8 | 9) {
        detail.set(session_view::detail::Category::Notices, session_view::detail::Activity { placement: session_view::detail::Placement::Separate, expanded: false });
    }
    if tiled {
        detail.set(session_view::detail::Category::Shell, session_view::detail::Activity { placement: session_view::detail::Placement::Separate, expanded: false });
    }
    s.settings.timeline_detail = detail;
    if variant == 7 {
        let (mut parts, _) = lifecycle_and_rhythm(s, &parent);
        let first_text = parts.remove(0);
        let done_notice = finished(
            Some("general"),
            Outcome::Completed,
            "Orchestrate simplify-review -> fix -> merge of PRs",
            None,
            Some(child(30)),
        );
        let now = *s.now_ms;
        let Some(t) = s.transcripts.get_mut(&parent) else { return };
        t.messages = vec![
            Message::Assistant(Assistant { id: "msg_story_life_a".into(), completed: Some(now).into(), parts: vec![first_text].into(), ..Default::default() }),
            Message::Notice(Notice { id: "msg_story_life_n".into(), kind: done_notice }),
            Message::Assistant(Assistant { id: "msg_story_life_b".into(), completed: Some(now).into(), parts: parts.into(), ..Default::default() }),
        ];
        return;
    }
    let (parts, kinds) = match variant {
        0 => subagents(s, &parent),
        1 => shells(),
        3 => scripts(),
        4 => scripts_grouped(s),
        5 => icon_tiles(s, &parent),
        6 => running_stack(s, &parent),
        8 => script_expand(s, &parent),
        9 => script_completes(),
        11 => notices_grouped(s),
        _ => notices(),
    };
    let answer = Assistant { id: "msg_story_marks".into(), completed: Some(*s.now_ms).into(), parts: parts.into(), ..Default::default() };
    let Some(t) = s.transcripts.get_mut(&parent) else { return };
    if matches!(variant, 8 | 9) {
        t.messages = vec![
            Message::User { id: "msg_story_expand_u".into(), text: "Run checks and collect the manifest and diff in the background.".into() },
            Message::Assistant(answer),
        ];
        for (k, kind) in kinds.into_iter().enumerate() {
            t.messages.push(Message::Notice(Notice { id: format!("msg_story_mark_notice_{k:02}"), kind }));
        }
        return;
    }
    if variant == 6 {
        t.messages = vec![
            Message::User { id: "msg_story_stack_u".into(), text: "Run the four wave-2 workers in parallel.".into() },
            Message::Assistant(answer),
        ];
        return;
    }
    t.messages.push(Message::Assistant(answer));
    for (k, kind) in kinds.into_iter().enumerate() {
        t.messages.push(Message::Notice(Notice { id: format!("msg_story_mark_notice_{k:02}"), kind }));
    }
}

/// Headless verification scene for `opencode#67519`: paired agent+model switch -> one separator,
/// round-trip cancelled switch -> zero separators, multi-model switch -> variant-only using `from`,
/// and failed compaction -> ending divider + error card only (no "Compacting" start divider).
fn switch_compaction_separators_scene(s: &mut App) {
    use opencode_kit::model::{Compaction, CompactionStatus, ModelRef};
    crate::scenes::open_scene(s);
    s.finish_stream();
    let sid = sid(s);
    let Some(t) = s.transcripts.get_mut(&sid) else { return };
    let sonnet = opencode_kit::model::intern_model(ModelRef { id: "claude-sonnet-4-5".into(), provider: "anthropic".into(), variant: String::new() });
    let sonnet_high = opencode_kit::model::intern_model(ModelRef { id: "claude-sonnet-4-5".into(), provider: "anthropic".into(), variant: "high".into() });
    let opus = opencode_kit::model::intern_model(ModelRef { id: "claude-opus-4-5".into(), provider: "anthropic".into(), variant: String::new() });
    t.messages = vec![
        Message::User { id: "msg_sc_u1".into(), text: "Check paired switches and failed compaction.".into() },
        Message::Assistant(Assistant {
            id: "msg_sc_a1".into(),
            completed: Some(1).into(),
            parts: vec![Part::Text { text: "First turn done.".into() }].into(),
            ..Default::default()
        }),
        // 1. Agent + Model switched together before next prompt -> ONE separator ("Switched to Plan · claude-sonnet-4-5 · High")
        Message::Notice(Notice {
            id: "msg_sc_n1".into(),
            kind: NoticeKind::Agent { agent: "plan".into(), previous: Some("build".into()) },
        }),
        Message::Notice(Notice {
            id: "msg_sc_n2".into(),
            kind: NoticeKind::Model { model: sonnet_high.clone(), previous: Some(sonnet.clone()) },
        }),
        Message::User { id: "msg_sc_u2".into(), text: "After paired agent+model switch.".into() },
        Message::Assistant(Assistant {
            id: "msg_sc_a2".into(),
            completed: Some(2).into(),
            parts: vec![Part::Text { text: "Second turn done.".into() }].into(),
            ..Default::default()
        }),
        // 2. Round-trip cancelled agent switch (plan -> build -> plan) -> ZERO separators
        Message::Notice(Notice {
            id: "msg_sc_n3".into(),
            kind: NoticeKind::Agent { agent: "build".into(), previous: Some("plan".into()) },
        }),
        Message::Notice(Notice {
            id: "msg_sc_n4".into(),
            kind: NoticeKind::Agent { agent: "plan".into(), previous: Some("build".into()) },
        }),
        Message::User { id: "msg_sc_u3".into(), text: "After cancelled round-trip switch.".into() },
        Message::Assistant(Assistant {
            id: "msg_sc_a3".into(),
            completed: Some(3).into(),
            parts: vec![Part::Text { text: "Third turn done.".into() }].into(),
            ..Default::default()
        }),
        // 3. Multi-model switch (sonnet -> opus -> sonnet high) -> ONE "Switched to high" separator
        Message::Notice(Notice {
            id: "msg_sc_n5".into(),
            kind: NoticeKind::Model { model: opus.clone(), previous: Some(sonnet.clone()) },
        }),
        Message::Notice(Notice {
            id: "msg_sc_n6".into(),
            kind: NoticeKind::Model { model: sonnet_high, previous: Some(opus) },
        }),
        // 4. Failed compaction -> ONE ending divider + error card (NO "Compacting" start divider)
        Message::Compaction(Compaction {
            id: "msg_sc_cmp1".into(),
            created: 4,
            status: CompactionStatus::Failed,
            manual: true,
            native: false,
            summary: String::new(),
            error: Some(("provider.error".into(), "Context limit exceeded".into())),
            tokens: None,
        }),
    ];
}

fn timeline_tiles_scene(s: &mut App) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    let parent = sid(s);
    if let Some(t) = s.transcripts.get_mut(&parent) {
        t.messages = vec![Message::User {
            id: "msg_tiles_u1".into(),
            text: "Audit auth token refresh, migrate the session store, and run checks.".into(),
        }];
    }
    *s.fixture_run.variant = 5;
    setup_open(s);
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Timeline/Event marks", KEYS).variants(VARIANTS).knobs(KNOBS),
]);

rune_register::register!(crate::stories::scenes::SCENE_LIST: crate::stories::scenes::Scene = [
    ("switch-compaction-separators", switch_compaction_separators_scene),
    ("timeline-tiles", timeline_tiles_scene),
]);
