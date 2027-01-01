//! The storybook's activity list with long rows (Composer › Activity list, long rows): six
//! subagents across gateway and direct providers (`opencode/gemini-2.5-pro`,
//! `console-acme/deepseek-v3`, `claude-agent/opus`, `openai/gpt-5`,
//! `opencode-go/kimi-k2.5`, plus an unnamed model fallback), one waiting on a permission and one
//! whose step failed, a clickable background script, two video generations and an image generation
//! (one video reporting its progress), and two background shells, the list open over
//! the composer. Subagent rows resolve their downstream model-maker logo, scripts and shells drill
//! into their detail panel in place, a corner dot marks only subagents that need you or failed, and
//! cut titles fade into the run time (or Stop, under the pointer). The Media variant runs the media
//! jobs alone and Videos the two videos alone, so the capsule names them. Nested puts a script under
//! a nested subagent; Spawned puts a script at the root with the agents it spawned nested under it;
//! Everything combines nested subagents, scripts, media jobs and shells in one list; Children runs
//! one script with one subagent and one shell under it. Script-started media and shell rows nest
//! under their script. O opens and closes it, C drills into or leaves the script, R replays.

use opencode_kit::model::{Assistant, Message, ModelRef, Pending, Retry, SessionInfo, Transcript};
use rune::{Play, Tx};

use crate::App;
use crate::stories::{Trigger, replay, sid};

const VARIANTS: &[(&str, usize)] = &[
    ("List", 0),
    ("Script", 1),
    ("Media", 2),
    ("Videos", 3),
    ("Nested", 4),
    ("Spawned", 5),
    ("Everything", 6),
    ("Children", 7),
];

pub const KEYS: &[Trigger] = &[
    replay(open),
    Trigger {
        key: 'o',
        label: "Open or close the list",
        run: |s, _| {
            let next = !s.kernel.slots.get(&crate::subagents::SHELLS).activity.is_open();
            crate::subagents::shells::set_open(s, next);
        },
    },
    Trigger { key: 'c', label: "Open or leave the script", run: toggle_script },
];

/// Agent, provider, model id, variant, title, and how long ago it started.
const TASKS: &[(&str, &str, &str, &str, &str, i64)] = &[
    ("general", "opencode", "gemini-2.5-pro", "high", "Fix the parser's error recovery after an unclosed brace in nested match arms", 3_306_000),
    ("explore", "console-acme", "deepseek-v3", "", "Move the diff helpers into their own crate and delete the old walker module", 3_148_000),
    ("general", "claude-agent", "opus", "high", "Approved: also drop the legacy env override in this cleanup pass and update the docs", 3_061_000),
    ("general", "openai", "gpt-5", "high", "Vectorize the byte scanner with a 64-lane mask and keep a scalar fallback", 1_742_000),
    ("general", "opencode-go", "kimi-k2.5", "", "Replace the hand-rolled JSON concatenation with the streaming writer", 1_160_000),
    ("general", "", "", "", "Evict test-only fakes from production files in the terminal package", 762_000),
];

/// Nested rows for the Nested variant: id suffix, parent suffix, agent, provider, model, title,
/// and how long ago it started.
const NESTED: &[(&str, &str, &str, &str, &str, &str, i64)] = &[
    ("top_0", "", "orchestrator", "openai", "gpt-5", "YT Job A: lock Snap 1 = f267 (501.448s)", 3_206_000),
    ("top_1", "", "orchestrator", "openai", "gpt-5", "GPU priority: yield Studio GPU to YT Job", 3_000_000),
    ("top_2", "", "orchestrator", "openai", "gpt-5", "Portal 2: yield Studio GPU + expand into", 1_080_000),
    ("top_3", "", "general", "", "", "Monitor & rescue RunPod 8mm 300f sim", 600_000),
    ("child_0", "top_0", "general", "openai", "gpt-5", "Check the render log for dropped frames", 2_900_000),
    ("grand_0", "child_0", "explore", "", "", "Verify the frame checksum", 2_500_000),
    ("child_0b", "top_0", "general", "openai", "gpt-5", "Verify audio sync after the render", 2_600_000),
    ("child_1", "top_1", "general", "openai", "gpt-5", "Requeue Jumanji frames after the yield", 2_700_000),
];

/// The row that waits on a permission, and the one whose latest step failed.
const WAITING: usize = 3;
const FAILED: usize = 4;

const SPAWNER_ID: &str = "cm_story_rows_spawner";
const SPAWNER_CODE: &str = "\
// Fan out three review agents and collect their findings
const findings = await Promise.all([
  agent(\"Audit the parser's error recovery\", { agent: \"explore\" }),
  agent(\"Trace scroll anchoring gaps\"),
  agent(\"Profile the timeline's scroll path\"),
]);
return findings";

const SPAWNED: &[(&str, &str, &str, &str, &str, i64)] = &[
    ("0", "explore", "console-acme", "deepseek-v3", "Audit the parser's error recovery", 300_000),
    ("1", "general", "openai", "gpt-5", "Trace scroll anchoring gaps across virtual rows", 240_000),
    ("2", "general", "anthropic", "claude-opus-4-5", "Profile the timeline's scroll path", 180_000),
];

const SCRIPT_ID: &str = "cm_story_rows_script";
const SCRIPT_CODE: &str = "\
// Audit workspace crates and summarize compiler diagnostics
const check = await tools.shell({
  command: \"cargo check --workspace --message-format short\",
});
return await llm(`Summarize diagnostics:\\n${check.output}`);";

/// A running image or video generation: its job kind, output path, model (image jobs carry one),
/// the share done when it reports one, and how long ago it started.
struct Media {
    kind: &'static str,
    path: &'static str,
    model: &'static str,
    progress: Option<f64>,
    ago: i64,
}

const MEDIA: &[Media] = &[
    Media { kind: "video", path: "/work/renders/launch-teaser.mp4", model: "", progress: Some(0.4), ago: 184_000 },
    Media {
        kind: "video",
        path: "/work/renders/launch-teaser-b-roll-wide-angle-second-take-with-captions.mp4",
        model: "",
        progress: None,
        ago: 61_000,
    },
    Media { kind: "image", path: "/work/renders/poster", model: "opencode/gpt-image-2", progress: None, ago: 8_000 },
];

const SHELLS: &[(&str, i64)] = &[
    ("cargo build --release --workspace --all-features --locked --target aarch64-apple-darwin", 637_000),
    ("bun run typecheck && bun run lint --max-warnings 0 --cache", 65_000),
];

fn child(k: usize) -> String {
    format!("ses_story_rows_{k:02}")
}

fn toggle_script(s: &mut App, _: &mut Play<App>) {
    let mut tx = Tx::default();
    if s.kernel.slots.get(&crate::subagents::SHELLS).activity.shown_script().is_some() {
        crate::subagents::shells::dispatch(s, opencode_feature_subagents::activity::Event::Back);
        return;
    }
    let parent = sid(s);
    if let Some(sc) = crate::subagents::jobs::scripts(s, &parent).into_iter().find(|sc| sc.id == SCRIPT_ID) {
        crate::subagents::shells::set_open(s, true);
        opencode_feature_subagents::shells_view::open_script(s, sc, &mut tx);
    }
}

/// Six agents, a script and two shells run, and the list (or script detail) is open.
fn open(s: &mut App, play: &mut Play<App>) {
    s.finish_stream();
    let parent = sid(s);
    let now = *s.now_ms;
    let from = s.session(&parent).cloned().unwrap_or_default();
    let variant = *s.fixture_run.variant;
    let nested = variant == 4;
    s.sessions.retain(|i| !i.id.starts_with("ses_story_rows_"));
    if variant == 7 {
        // One script with one subagent and one shell it started, and nothing else running.
        let job = "cm_story_rows_children_script";
        let info = serde_json::json!({
            "id": job,
            "kind": "codemode",
            "status": "running",
            "sessionID": parent,
            "time": { "started": now - 600_000 },
        });
        crate::subagents::jobs::event(s, "experimental.job.updated", &serde_json::json!({ "info": info }));
        super::capsule::name_script(
            s,
            &parent,
            job,
            "// Check with an agent and a shell\nconst [review, check] = await Promise.all([\n  agent(\"Run the workspace checks\"),\n  tools.shell({ command: \"cargo check --workspace\" }),\n]);",
        );
        let agent = "ses_story_rows_children_agent";
        let mut child = SessionInfo {
            id: agent.into(),
            parent: opencode_kit::model::intern_parent(&parent),
            project: from.project.clone(),
            directory: from.directory.share(),
            title: "Run the workspace checks".into(),
            agent: opencode_kit::model::intern_agent_opt("general"),
            created: now - 480_000,
            updated: now,
            ..Default::default()
        };
        child.set_codemode_run(Some(job));
        s.sessions.push(child);
        s.running.insert(agent.to_owned());
        s.kernel.slots.get_mut(&crate::subagents::SHELLS).push_running(opencode_feature_subagents::Shell {
            id: "sh_story_rows_children".into(),
            session: parent.clone(),
            call: format!("call_{job}"),
            command: "cargo check --workspace".into(),
            started: now - 420_000,
            directory: from.directory.clone(),
        });
        crate::subagents::shells::set_open(s, false);
        crate::subagents::shells::set_open(s, true);
        return;
    }
    if nested {
        for (suffix, parent_suffix, agent, provider, model, title, ago) in NESTED {
            let id = format!("ses_story_rows_nested_{suffix}");
            let parent_id = if parent_suffix.is_empty() { parent.clone() } else { format!("ses_story_rows_nested_{parent_suffix}") };
            s.sessions.push(SessionInfo {
                id: id.as_str().into(),
                parent: opencode_kit::model::intern_parent(&parent_id),
                project: from.project.clone(),
                directory: from.directory.share(),
                title: (*title).into(),
                agent: opencode_kit::model::intern_agent_opt(agent),
                model: opencode_kit::model::intern_model_opt(ModelRef {
                    provider: (*provider).into(),
                    id: (*model).into(),
                    variant: String::new(),
                }),
                created: now - ago,
                updated: now,
                ..Default::default()
            });
            // `child_0` has gone idle while its child `grand_0` is still running: keep it as
            // a dimmed context row so the tree stays intact.
            if *suffix != "child_0" {
                s.running.insert(id);
            }
        }
        // A Code Mode script started by a nested subagent sits under that subagent in the list.
        let owner = "ses_story_rows_nested_child_0".to_owned();
        s.transcripts.entry(owner.clone()).or_insert_with(|| Transcript::new(owner.clone(), Vec::new()));
        let id = "cm_story_rows_nested_script";
        let info = serde_json::json!({
            "id": id,
            "kind": "codemode",
            "status": "running",
            "sessionID": owner,
            "time": { "started": now - 280_000 },
        });
        crate::subagents::jobs::event(s, "experimental.job.updated", &serde_json::json!({ "info": info }));
        super::capsule::name_script(s, &owner, id, "// Verify the frame checksum\nawait tools.shell({ command: \"bun run check\" })");
    }
    if variant == 5 || variant == 6 {
        let info = serde_json::json!({
            "id": SPAWNER_ID,
            "kind": "codemode",
            "status": "running",
            "sessionID": parent,
            "time": { "started": now - 560_000 },
        });
        crate::subagents::jobs::event(s, "experimental.job.updated", &serde_json::json!({ "info": info }));
        super::capsule::name_script(s, &parent, SPAWNER_ID, SPAWNER_CODE);
        for (suffix, agent, provider, model, title, ago) in SPAWNED.iter().take(if variant == 6 { 2 } else { 3 }) {
            let id = format!("ses_story_rows_spawned_{suffix}");
            let mut info = SessionInfo {
                id: id.as_str().into(),
                parent: opencode_kit::model::intern_parent(&parent),
                project: from.project.clone(),
                directory: from.directory.share(),
                title: (*title).into(),
                agent: opencode_kit::model::intern_agent_opt(agent),
                model: opencode_kit::model::intern_model_opt(ModelRef {
                    provider: (*provider).into(),
                    id: (*model).into(),
                    variant: String::new(),
                }),
                created: now - ago,
                updated: now,
                ..Default::default()
            };
            info.set_codemode_run(Some(SPAWNER_ID));
            s.sessions.push(info);
            s.running.insert(id);
        }
    }
    if variant == 6 {
        let owner = "ses_story_rows_spawned_0".to_owned();
        let nested_id = "ses_story_rows_every_nested".to_owned();
        s.sessions.push(SessionInfo {
            id: nested_id.as_str().into(),
            parent: opencode_kit::model::intern_parent(&owner),
            project: from.project.clone(),
            directory: from.directory.share(),
            title: "Verify the frame checksum across virtual rows".into(),
            agent: opencode_kit::model::intern_agent_opt("general"),
            model: opencode_kit::model::intern_model_opt(ModelRef {
                provider: "anthropic".into(),
                id: "claude-opus-4-5".into(),
                variant: String::new(),
            }),
            created: now - 170_000,
            updated: now,
            ..Default::default()
        });
        s.running.insert(nested_id);
        s.transcripts.entry(owner.clone()).or_insert_with(|| Transcript::new(owner.clone(), Vec::new()));
        let script = "cm_story_rows_every_script";
        let info = serde_json::json!({
            "id": script,
            "kind": "codemode",
            "status": "running",
            "sessionID": owner,
            "time": { "started": now - 120_000 },
        });
        crate::subagents::jobs::event(s, "experimental.job.updated", &serde_json::json!({ "info": info }));
        super::capsule::name_script(s, &owner, script, "// Verify the frame checksum\nawait tools.shell({ command: \"bun run check\" })");
    }
    // The Media and Videos variants run media jobs alone.
    if !nested && variant < 2 {
        for (k, (agent, provider, model, variant, title, ago)) in TASKS.iter().enumerate() {
            s.sessions.push(SessionInfo {
                id: child(k).into(),
                parent: opencode_kit::model::intern_parent(&parent),
                project: from.project.clone(),
                directory: from.directory.share(),
                title: (*title).into(),
                agent: opencode_kit::model::intern_agent_opt(agent),
                model: opencode_kit::model::intern_model_opt(ModelRef {
                    provider: (*provider).into(),
                    id: (*model).into(),
                    variant: (*variant).into(),
                }),
                created: now - ago,
                updated: now,
                ..Default::default()
            });
            s.running.insert(child(k));
        }
        s.pending.retain(|p| p.session() != child(WAITING));
        s.pending.push(Pending::Permission {
            id: "perm_story_rows".into(),
            session: child(WAITING),
            action: "bash".into(),
            resources: vec!["cargo bench -p scanner".into()],
            message: "Allow running cargo bench -p scanner?".into(),
            input: None,
            can_save: true,
            automation: None,
            required: true,
        });
        let mut failed = Assistant {
            id: "msg_story_rows_failed".into(),
            created: now - 20_000,
            ..Default::default()
        };
        failed.set_error(Some("Provider overloaded".into()));
        failed.set_retry(Some(Retry { attempt: 2, at: now + 8_000, message: "Provider overloaded".into() }));
        s.transcripts.insert(child(FAILED), Transcript::new(child(FAILED), vec![Message::Assistant(failed)]));
        let info = serde_json::json!({
            "id": SCRIPT_ID,
            "kind": "codemode",
            "status": "running",
            "sessionID": parent,
            "time": { "started": now - 655_000 },
        });
        crate::subagents::jobs::event(s, "experimental.job.updated", &serde_json::json!({ "info": info }));
        super::capsule::name_script(s, &parent, SCRIPT_ID, SCRIPT_CODE);
        for (k, (command, ago)) in SHELLS.iter().enumerate() {
            s.kernel.slots.get_mut(&crate::subagents::SHELLS).push_running(opencode_feature_subagents::Shell {
                id: format!("sh_story_rows_{k}"),
                session: parent.clone(),
                call: if k == 0 { format!("call_{SCRIPT_ID}") } else { String::new() },
                command: (*command).into(),
                started: now - ago,
                directory: from.directory.clone(),
            });
        }
    }
    if variant == 6 {
        for (k, (command, ago)) in SHELLS.iter().enumerate() {
            s.kernel.slots.get_mut(&crate::subagents::SHELLS).push_running(opencode_feature_subagents::Shell {
                id: format!("sh_story_rows_{k}"),
                session: parent.clone(),
                call: if k == 0 { format!("call_{SPAWNER_ID}") } else { String::new() },
                command: (*command).into(),
                started: now - ago,
                directory: from.directory.clone(),
            });
        }
    }
    // The Videos variant runs video generations alone, so the capsule names them.
    let media_script = match variant {
        0 | 1 => Some(SCRIPT_ID),
        6 => Some(SPAWNER_ID),
        _ => None,
    };
    for (k, m) in MEDIA
        .iter()
        .enumerate()
        .filter(|(k, m)| !nested && variant != 5 && (variant != 3 || m.kind == "video") && (variant != 6 || matches!(*k, 0 | 2)))
    {
        let mut info = serde_json::json!({
            "id": format!("{}_story_rows_{k}", m.kind),
            "kind": m.kind,
            "status": "running",
            "sessionID": parent,
            "time": { "started": now - m.ago },
            "path": m.path,
            "model": m.model,
        });
        if let Some(job) = media_script {
            info["callID"] = serde_json::json!(format!("call_{job}"));
        }
        if let Some(done) = m.progress {
            info["progress"] = serde_json::json!({ "progress": done });
        }
        crate::subagents::jobs::event(s, "experimental.job.updated", &serde_json::json!({ "info": info }));
    }
    crate::subagents::shells::set_open(s, false);
    crate::subagents::shells::set_open(s, true);
    if variant == 1 {
        toggle_script(s, play);
    }
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Composer/Activity list, long rows", KEYS).variants(VARIANTS),
]);
