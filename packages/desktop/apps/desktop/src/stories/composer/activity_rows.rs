//! The storybook's activity list with long rows (Composer › Activity list, long rows): six
//! subagents with titles too long for the list, one waiting on a permission and one whose step
//! failed, a background script, and two background shells, the list open over the composer.
//! Subagent rows show their model's provider logo (falling back to the subagent glyph when none is
//! known), scripts and shells show their kind glyphs, a corner dot marks only subagents that need
//! you or failed, and cut titles fade into the run time (or Stop, under the pointer). O opens and
//! closes it, R replays.

use opencode_kit::model::{Assistant, Message, ModelRef, Pending, Retry, SessionInfo, Transcript};
use rune::Play;

use crate::App;
use crate::stories::{Trigger, replay, sid};

pub const KEYS: &[Trigger] = &[replay(open), Trigger { key: 'o', label: "Open or close the list", run: |s, _| { let next = !s.kernel.slots.get(&crate::subagents::SHELLS).activity.is_open(); crate::subagents::shells::set_open(s, next); } }];

/// Agent, provider, model id, variant, title, and how long ago it started.
const TASKS: &[(&str, &str, &str, &str, &str, i64)] = &[
    ("general", "anthropic", "claude-opus-5-5", "high", "Fix the parser's error recovery after an unclosed brace in nested match arms", 3_306_000),
    ("general", "google", "gemini-3-pro", "", "Approved: also drop the legacy env override in this cleanup pass and update the docs", 3_148_000),
    ("explore", "deepseek", "deepseek-v3", "", "Move the diff helpers into their own crate and delete the old walker module", 3_061_000),
    ("general", "openai", "gpt-5.4", "high", "Vectorize the byte scanner with a 64-lane mask and keep a scalar fallback", 1_742_000),
    ("general", "anthropic", "claude-sonnet-4-6", "", "Replace the hand-rolled JSON concatenation with the streaming writer", 1_160_000),
    ("general", "", "", "", "Evict test-only fakes from production files in the terminal package", 762_000),
];

/// The row that waits on a permission, and the one whose latest step failed.
const WAITING: usize = 3;
const FAILED: usize = 4;

const SHELLS: &[(&str, i64)] = &[
    ("cargo build --release --workspace --all-features --locked --target aarch64-apple-darwin", 637_000),
    ("bun run typecheck && bun run lint --max-warnings 0 --cache", 65_000),
];

fn child(k: usize) -> String {
    format!("ses_story_rows_{k:02}")
}

/// Six agents, a script and two shells run, and the list is open.
fn open(s: &mut App, _: &mut Play<App>) {
    s.finish_stream();
    let parent = sid(s);
    let now = *s.now_ms;
    let from = s.session(&parent).cloned().unwrap_or_default();
    s.sessions.retain(|i| !i.id.starts_with("ses_story_rows_"));
    for (k, (agent, provider, model, variant, title, ago)) in TASKS.iter().enumerate() {
        s.sessions.push(SessionInfo {
            id: child(k).into(),
            parent: Some(Box::from(parent.as_str())),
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
        input: Vec::new(),
        can_save: true,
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
        "id": "cm_story_rows_script",
        "kind": "codemode",
        "status": "running",
        "sessionID": parent,
        "time": { "started": now - 655_000 },
    });
    crate::subagents::jobs::event(s, "experimental.job.updated", &serde_json::json!({ "info": info }));
    super::capsule::name_script(s, &parent, "cm_story_rows_script", "const report = await tools.shell({ command: \"cargo check --workspace --message-format short\" })");
    for (k, (command, ago)) in SHELLS.iter().enumerate() {
        s.kernel.slots.get_mut(&crate::subagents::SHELLS).push_running(opencode_feature_subagents::Shell {
            id: format!("sh_story_rows_{k}"),
            session: parent.clone(),
            call: String::new(),
            command: (*command).into(),
            started: now - ago,
            directory: from.directory.clone(),
        });
    }
    crate::subagents::shells::set_open(s, true);
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Composer/Activity list, long rows", KEYS),
]);
