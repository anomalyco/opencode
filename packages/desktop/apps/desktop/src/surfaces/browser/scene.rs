//! `--scene browser`: the fixture's session with two pages in its side panel and the keyboard in
//! the composer, for driving the pane's keys headless (`--script`).

use browser_pane::EngineStatus;

use crate::App;

fn scene(s: &mut App) {
    crate::open_scene(s);
    s.finish_stream();
    for (url, title) in [("http://localhost:3000/", "Local Preview"), ("https://github.com/anomalyco/rune", "anomalyco/rune")] {
        let id = s.workspace_panes.browser.host.insert_mock_tab(url, title, EngineStatus::Ready);
        s.register_existing_browser_tab(id);
    }
    s.kernel.slots.get_mut(&crate::panels::SIDE).focus.blur();
    s.composer.focused = true;
}

/// `--scene browser-note-cards` (`opencode#67505`): exercises browser element notes in both the
/// composer cards (with comment -> selector subtitle; without comment -> selector title over
/// "Browser annotation") and a sent user bubble inline reference (selector only, no repeated
/// "Browser annotation").
fn browser_note_cards(s: &mut App) {
    use opencode_kit::model::{Assistant, Message, NoteComment, Part, PromptComment};
    crate::scenes::open_settled(s);
    let commented = NoteComment {
        origin: "browser".into(),
        label: "Browser annotation".into(),
        title: Some("button.submit".into()),
        subtitle: Some("Browser annotation".into()),
        icon: Some("select-element".into()),
        subject: "element button.submit".into(),
        comment: "Tighten button padding".into(),
        href: Some("1".into()),
        live_subject: None,
        live_href: None,
    };
    let bare = NoteComment {
        origin: "browser".into(),
        label: "Browser annotation".into(),
        title: Some("nav > a.pricing".into()),
        subtitle: Some("Browser annotation".into()),
        icon: Some("select-element".into()),
        subject: "element nav > a.pricing".into(),
        comment: String::new(),
        href: Some("1".into()),
        live_subject: None,
        live_href: None,
    };
    let q = s.kernel.slots.get_mut(&crate::quote::QUOTE);
    q.push(commented.clone());
    q.push(bare);
    if let crate::Route::Session { id: sid, .. } = (*s.route).clone() {
        let msg_id = "msg_zzzzbrowsernotes0001".to_owned();
        opencode_kit::model::set_user_comments(&msg_id, vec![PromptComment::Note(commented)]);
        if let Some(t) = s.transcripts.get_mut(&sid) {
            t.messages.push(Message::User { id: msg_id, text: "Check the button alignment".into() });
            // Pair the prompt with a completed reply so fixture mode stays settled (no Working sheen).
            t.messages.push(Message::Assistant(Assistant {
                id: "msg_zzzzbrowsernotes0002".into(),
                completed: Some(1).into(),
                parts: vec![Part::Text { text: "Checked the button alignment.".into() }].into(),
                ..Default::default()
            }));
        }
    }
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("browser", scene),
    ("browser-note-cards", browser_note_cards),
]);
