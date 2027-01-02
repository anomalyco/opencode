//! The storybook's Permission story (Requests › Permission): on the session stage, a request
//! arrives in the composer's place. A allows it once (the composer comes back), R asks again.
//! Light and dark follow the app's theme.

use rune::Play;
use serde_json::json;

use crate::App;
use crate::stories::{Trigger, replay};

const ID: &str = "per_story_permission";
const VARIANTS: &[(&str, usize)] = &[
    ("Bash", 0), ("Long list", 1), ("No description", 2), ("Long command", 3),
    ("Queued", 4), ("Automation", 5), ("Long script", 6), ("Once only", 7), ("No target", 8),
    ("File read", 9), ("Tool arguments", 10), ("Shell automation", 11),
];
const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: 'a', label: "Allow once", run: |s, tx| {
        tx.clear();
        if let Some(p) = s.permission_asked() {
            session_view::dock::permission::decide(s, p.id(), "once", tx);
        }
    } },
];

/// Variant `v`'s action and patterns.
pub(crate) fn asked(v: usize) -> (&'static str, Vec<String>) {
    match v {
        1 => ("edit", [
            "src/net/backoff.ts",
            "src/net/backoff.test.ts",
            "src/net/reconnect.ts",
            "src/net/socket.ts",
            "src/events/stream.ts",
            "src/events/stream.test.ts",
            "packages/session-ui/src/components/dock-prompt/permission-patterns-that-run-long.tsx",
            "docs/reconnect.md",
        ].map(String::from).into()),
        2 => ("github_create_issue", vec!["acme/lumen".into()]),
        3 => ("bash", vec!["git commit -am 'Backoff: cap at 30 s, reset after a success, keep jitter in range' && bun run typecheck && bun test test/net/backoff.test.ts --timeout 20000".into()]),
        _ => ("bash", vec!["bun test test/net/backoff.test.ts".into()]),
    }
}

/// The composer first; the request arrives a beat in, as `permission.asked` brings it.
fn open(s: &mut App, _: &mut Play<App>) {
    s.finish_stream();
    s.settings.auto_accept = false;
    s.pending.clear();
    s.kernel.slots.get_mut(&super::PERMISSION_SENT).clear();
    ask_soon(s);
}

fn ask_soon(s: &mut App) {
    let sid = crate::stories::sid(s);
    if *s.fixture_run.variant == 4 {
        let ask1 = json!({ "id": ID, "sessionID": sid, "action": "bash", "resources": ["echo FIRST_REQUEST"], "save": ["echo FIRST_REQUEST"] });
        let ask2 = json!({ "id": "per_story_permission_2", "sessionID": sid, "action": "bash", "resources": ["echo SECOND_REQUEST"], "save": ["echo SECOND_REQUEST"] });
        *s.fixture_run.playback = [
            (*s.clock + 0.4, "permission.asked".into(), ask1),
            (*s.clock + 0.8, "permission.asked".into(), ask2),
        ]
        .into();
        s.wake_at_playback();
        return;
    }
    let (action, resources) = asked(*s.fixture_run.variant);
    let ask = match *s.fixture_run.variant {
        0 => json!({ "id": ID, "sessionID": sid, "action": action, "resources": resources, "save": ["bun test *"] }),
        5 => json!({
            "id": ID, "sessionID": sid, "action": "read", "resources": ["*", "*.env", "*.env.*"],
            "metadata": {
                "automation": "Daily report", "unattended": true,
                "trigger": { "type": "cron", "cron": "0 9 * * *" },
                "code": "return await Bun.file('reports/latest.json').json()"
            }
        }),
        6 => {
            let script = (1..=20).map(|n| format!("bun test test/net/case-{n}.test.ts")).collect::<Vec<_>>().join("\n");
            json!({ "id": ID, "sessionID": sid, "action": "shell", "resources": [script], "save": ["bun test *"] })
        }
        7 => json!({ "id": ID, "sessionID": sid, "action": "webfetch", "resources": ["https://example.org/"] }),
        8 => json!({ "id": ID, "sessionID": sid, "action": "question", "resources": ["*"] }),
        9 => json!({ "id": ID, "sessionID": sid, "action": "read", "resources": ["config/.env.local"], "save": ["*"] }),
        10 => json!({
            "id": ID, "sessionID": sid, "action": "github_create_issue", "resources": ["*"], "save": ["*"],
            "metadata": { "input": { "repository": "acme/lumen", "title": "Fix reconnect backoff" } }
        }),
        11 => json!({
            "id": ID, "sessionID": sid, "action": "shell",
            "resources": ["find /var/tmp/opencode -type f -mtime +7 -delete && df -h /var/tmp"],
            "metadata": {
                "automation": "Nightly artifact cleanup", "unattended": true,
                "trigger": { "type": "cron", "cron": "0 2 * * *" },
                "command": "find /var/tmp/opencode -type f -mtime +7 -delete && df -h /var/tmp"
            }
        }),
        _ => json!({ "id": ID, "sessionID": sid, "action": action, "resources": resources, "save": resources }),
    };
    *s.fixture_run.playback = [(*s.clock + 0.4, "permission.asked".into(), ask)].into();
    s.wake_at_playback();
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Requests/Permission", KEYS).variants(VARIANTS),
]);
