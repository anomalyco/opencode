//! The storybook's Mentions story (Composer › Mentions): a sent prompt whose bubble shows a badge
//! for each kind of mention (agent, skill, file, folder, reference, session, project, model), and a draft in the
//! composer with the same badges. P lands the prompt again, R replays. Also Timeline › Session
//! mention.

use crate::stories::fixture_ids::SIXTH as OTHER;
use opencode_kit::mention::CatalogRef;
use rune::{Play, TextEdit, Tx};
use serde_json::json;

use crate::App;
use crate::stories::{Trigger, emit, replay, sid};

pub const KEYS: &[Trigger] = &[replay(open), Trigger { key: 'p', label: "The prompt lands", run: |s, tx| prompt(s, tx) }];


fn open(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    *s.composer = draft();
    s.composer.focused = true;
    prompt(s, tx);
}

pub(crate) fn draft() -> TextEdit {
    let mut e = TextEdit::new("");
    e.insert("Ask ");
    e.insert_pill("agent:explore", "@explore");
    e.insert(" and ");
    e.insert_pill("skill:opencode", "@opencode");
    e.insert(" about ");
    e.insert_pill("file:src/stream.rs", "@src/stream.rs");
    e.insert(" and ");
    e.insert_pill("file:assets/screenshot.png", "@assets/screenshot.png");
    e.insert(" in ");
    e.insert_pill("file:src/ui/", "@src/ui/");
    e.insert(", see ");
    e.insert_pill("reference:/repo/docs", "@docs");
    e.insert(" and ");
    e.insert_pill(format!("session:{OTHER}"), "@Migrate config loader to the new schema");
    let [project, model, subagent] = catalog();
    e.insert(". Review ");
    e.insert_pill(project.key(), &format!("@{}", project.name()));
    e.insert(" using ");
    e.insert_pill(model.key(), &format!("@{}", model.name()));
    e.insert(" with ");
    e.insert_pill(subagent.key(), &format!("@{}", subagent.name()));
    e
}

fn catalog() -> [CatalogRef; 3] {
    [
        CatalogRef::Project { name: "harbor".into(), id: "686172626f720000".into(), directory: "/Users/demo/code/harbor".into() },
        CatalogRef::Model { name: "Gemini 2.5 Pro".into(), provider: "google".into(), id: "gemini-2.5-pro".into() },
        CatalogRef::Subagent { name: "gpt-6-astra-high".into(), provider: "openai".into(), id: "gpt-6-astra".into(), variant: Some("high".into()) },
    ]
}

/// The sent prompt: its text and the mentions the server records for it.
fn prompt(s: &mut App, tx: &mut Tx) {
    let edit = draft();
    let pills: Vec<_> = edit.pills().collect();
    let wire = opencode_feature_mentions::wire(&edit.text, &pills, "/repo", str::to_owned);
    let prompt = opencode_kit::prompt::Prompt {
        text: wire.text,
        display_text: Some(wire.display),
        catalog_mentions: wire.catalog_mentions,
        files: wire.files,
        agents: wire.agents,
        skills: wire.skills,
        ..Default::default()
    };
    let mut data = prompt.body();
    let n = s.transcripts.get(&sid(s)).map_or(0, |t| t.messages.len());
    data["messageID"] = format!("msg_zzzzmention{n:04}").into();
    emit(s, "session.prompted", data, tx);
}

/// Timeline › Session mention (p279): Kit's prompt naming a known session and one this window
/// hasn't loaded, with the stale offsets a local echo once left (`the @WORK …`, five bytes at
/// 4). Each reads as one badge, its title or short id; pressing one opens that session.
pub const SESSION_KEYS: &[Trigger] = &[replay(open_sessions)];

fn open_sessions(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    let n = s.transcripts.get(&sid(s)).map_or(0, |t| t.messages.len());
    let id = format!("msg_zzzzsesmention{n:04}");
    let text = format!("the @session:{OTHER} session, and @session:ses_fx999900aaaaaaaaaaaaaaaaaa too");
    opencode_kit::mention::set_user_mentions(&id, vec![opencode_kit::mention::UserMention { range: 4..9, kind: opencode_kit::mention::MentionKind::Session }]);
    emit(s, "session.prompted", json!({ "messageID": id, "text": text }), tx);
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Composer/Mentions", KEYS),
    crate::stories::Story::session("Timeline/Session mention", SESSION_KEYS),
]);
