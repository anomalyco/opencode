//! The storybook's Subagents capsule story (Composer › Subagents capsule, 30 running): thirty
//! background agents run below the open session, some for minutes and some woken again hours
//! after they started, a Code Mode script runs in the background (another still in the
//! foreground, which the capsule leaves out), and the capsule's list is open over the composer. O opens and closes it, R replays.

use opencode_kit::model::SessionInfo;
use rune::Play;

use crate::App;
use crate::stories::{Trigger, replay, sid};

pub const KEYS: &[Trigger] = &[replay(open), Trigger { key: 'o', label: "Open or close the list", run: |s, _| { let next = !s.kernel.slots.get(&crate::subagents::SHELLS).activity.is_open(); crate::subagents::shells::set_open(s, next); } }];

const TASKS: &[(&str, &str)] = &[
    ("general", "Slack messages prototype"),
    ("general", "List motion tuning"),
    ("explore", "Sidebar gap and corners"),
    ("general", "Sidebar fade sections"),
    ("general", "Item switch autoresearch"),
    ("explore", "Dock holds the whole ask"),
    ("general", "Audio attachments"),
    ("general", "Sidebar bar and the Done section"),
    ("explore", "Apply the shortcuts everywhere"),
    ("general", "Drawing on images"),
    ("general", "Context for the current ask"),
    ("general", "Selectable content area"),
    ("general", "Merge, release and set up the menu bar app"),
    ("explore", "Lightbox close lands on its thumbnail"),
    ("general", "Sounds and settings"),
    ("general", "Item page consistency"),
    ("explore", "Task link chips"),
    ("general", "Multiplayer plan"),
    ("general", "⌘K to message mode, with a preview of the reply and the session it goes to"),
    ("general", "Recording bar prototypes"),
    ("explore", "Focus the item page"),
    ("general", "Bento grid and naming"),
    ("general", "Stream voice to the dictation app"),
    ("general", "Picker page prototypes"),
    ("explore", "Settings placement round"),
    ("general", "Status glyphs"),
    ("general", "Audit stale working cards"),
    ("explore", "Find every caller of reconnect()"),
    ("general", "Write tests for jittered backoff with a fake clock and a dropped socket"),
    ("general", "Profile the timeline's scroll path"),
];

const CHILD_PREFIX: &str = "ses_story_capsule_";

fn child(k: usize) -> String {
    format!("{CHILD_PREFIX}{k:02}")
}

/// Thirty agents and two scripts run, one in the background, and the list is open.
fn open(s: &mut App, _: &mut Play<App>) {
    s.finish_stream();
    run_thirty(s);
    let parent = sid(s);
    for (k, ago) in [(1, 95_000), (2, 12_000)] {
        let info = serde_json::json!({
            "id": format!("cm_story_script_{k}"),
            "kind": "codemode",
            "status": "running",
            "sessionID": parent,
            "time": { "started": *s.now_ms - ago },
        });
        crate::subagents::jobs::event(s, "experimental.job.updated", &serde_json::json!({ "info": info }));
    }
    // A script counts once its `execute` call has ended with the job's id (opencode#65303): the
    // first moved to the background; the second still runs in the foreground, so it isn't listed.
    name_script(s, &parent, "cm_story_script_1", "await reindex(workspace)");
    crate::subagents::shells::set_open(s, true);
}

/// Ends an `execute` call on `session` that moved job `job` to the background, running `code`.
pub(crate) fn name_script(s: &mut App, session: &str, job: &str, code: &str) {
    use opencode_kit::model::{Assistant, Message, Part, ToolStatus};
    let Some(t) = s.transcripts.get_mut(session) else { return };
    let call = Part::tool(
        format!("call_{job}"),
        "execute",
        ToolStatus::Completed,
        Vec::new(),
        opencode_kit::model::ToolPayload::new("execute", serde_json::json!({ "code": code }), serde_json::json!({ "jobID": job })),
    );
    match t.messages.iter_mut().rev().find_map(|m| if let Message::Assistant(a) = m { Some(a) } else { None }) {
        Some(a) => {
            a.parts.retain(|p| !matches!(p, Part::Tool(t) if &*t.id == format!("call_{job}")));
            a.parts.push(call);
        }
        None => t.messages.push(Message::Assistant(Assistant { id: "msg_story_script".into(), parts: vec![call].into(), ..Default::default() })),
    }
}

/// Ends the thirty-agent run: removes the child sessions it made and their running entries.
pub fn stop_thirty(s: &mut App) {
    s.sessions.retain(|i| !i.id.starts_with(CHILD_PREFIX));
    s.running.retain(|id| !id.starts_with(CHILD_PREFIX));
}

/// Thirty agents run below the open session; every third was made hours ago and woke again a
/// few minutes back, so the list dates it from its last idle, not its creation.
pub fn run_thirty(s: &mut App) {
    let parent = sid(s);
    let from = s.session(&parent).cloned().unwrap_or_default();
    stop_thirty(s);
    for (k, (agent, title)) in TASKS.iter().enumerate() {
        let id = child(k);
        let ago = 20_000 + k as i64 * 47_000;
        let (created, idle) = if k % 3 == 2 { (*s.now_ms - ago * 40, Some(*s.now_ms - ago)) } else { (*s.now_ms - ago, None) };
        s.sessions.push(SessionInfo {
            id: id.as_str().into(),
            parent: opencode_kit::model::intern_parent(&parent),
            project: from.project.clone(),
            directory: from.directory.share(),
            title: (*title).into(),
            agent: opencode_kit::model::intern_agent_opt(agent),
            created,
            updated: *s.now_ms,
            idle: opencode_kit::model::OptTimestamp::from_option(idle),
            ..Default::default()
        });
        s.running.insert(id);
    }
}

/// The capsule jitter Kit hit: a running turn shells out every 400 ms, each 220 ms command
/// leaving a 180 ms zero-shell gap (first beside a background script, then alone) before the
/// turn finishes and the capsule settles out in 0.35 s; B runs the burst again cleanly.
const BURST_KEYS: &[Trigger] = &[replay(burst_open), Trigger { key: 'b', label: "Run the burst again", run: burst }];

fn burst_open(s: &mut App, tx: &mut Play<App>) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    burst(s, tx);
}

fn burst(s: &mut App, tx: &mut Play<App>) {
    tx.clear();
    for k in 0..8 {
        let stale = serde_json::json!({ "id": format!("sh_story_burst_{k}") });
        crate::subagents::shells::event(s, "shell.exited", &stale);
    }
    let parent = sid(s);
    s.running.insert(parent.clone());
    let job = "cm_story_burst";
    let started = *s.now_ms - 4_000;
    let info = serde_json::json!({
        "id": job,
        "kind": "codemode",
        "status": "running",
        "sessionID": &parent,
        "time": { "started": started },
    });
    crate::subagents::jobs::event(s, "experimental.job.updated", &serde_json::json!({ "info": info }));
    name_script(s, &parent, job, "await audit(workspace)");
    let mut at = 0.12;
    for k in 0..8 {
        let start = parent.clone();
        let id = format!("sh_story_burst_{k}");
        let created = serde_json::json!({
            "info": { "id": &id, "status": "running", "command": "curl -sS https://api.example.com/items",
                "metadata": { "sessionID": start }, "time": { "started": 1 } },
        });
        tx.after(at, move |s, tx| {
            tx.animated();
            crate::subagents::shells::event(s, "shell.created", &created);
        });
        let ended = serde_json::json!({ "id": &id });
        // 220 ms shell on a 400 ms cadence drops shells `1 -> 0 -> 1` for 180 ms each cycle.
        tx.after(at + 0.22, move |s, tx| {
            tx.animated();
            crate::subagents::shells::event(s, "shell.exited", &ended);
        });
        at += 0.40;
    }
    // Finish the script mid-run so the final shells exercise `1 -> 0 -> 1` total-count pill hold,
    // then mark the turn idle shortly after the last shell exits to exercise the 0.35 s idle clamp.
    let done_parent = parent.clone();
    tx.after(1.80, move |s, tx| {
        tx.animated();
        let done = serde_json::json!({
            "info": {
                "id": job,
                "kind": "codemode",
                "status": "completed",
                "sessionID": done_parent,
                "time": { "started": started, "completed": *s.now_ms },
            },
        });
        crate::subagents::jobs::event(s, "experimental.job.updated", &done);
    });
    let last_exit = (at - 0.40) + 0.22;
    tx.after(last_exit + 0.06, move |s, _| {
        s.running.remove(&parent);
    });
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Composer/Subagents capsule, 30 running", KEYS),
    crate::stories::Story::session("Composer/Activity capsule, rapid shells", BURST_KEYS),
]);
