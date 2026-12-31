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

// Fixture scene reads `OPENCODE_FOCUS_*` env vars during dev/snap runs only.
#[allow(clippy::disallowed_methods)]
fn browser_focus(s: &mut App) {
    use opencode_kit::model::{Assistant, Message, Part, ToolPart, ToolPayload, ToolStatus};
    use crate::shell::focus_mode::{OverlayPhase, ReelCue, ReelTone};
    scene(s);
    if let crate::Route::Session { id: sid, .. } = (*s.route).clone() {
        if let Some(t) = s.transcripts.get_mut(&sid) {
            t.messages.push(Message::User {
                id: "msg_focus_u1".into(),
                text: "Tighten the hero headline tracking and give the CTA pill a crisp subtle shadow.".into(),
            });
            t.messages.push(Message::Assistant(Assistant {
                id: "msg_focus_a1".into(),
                completed: None.into(),
                parts: vec![
                    Part::Tool(Box::new(ToolPart {
                        id: "tool_focus_1".into(),
                        name: "read".into(),
                        payload: ToolPayload::new("read", serde_json::json!({ "filePath": "src/components/Hero.tsx" }), serde_json::Value::Null),
                        files: None,
                        status: ToolStatus::Completed,
                    })),
                    Part::Tool(Box::new(ToolPart {
                        id: "tool_focus_2".into(),
                        name: "edit".into(),
                        payload: ToolPayload::new("edit", serde_json::json!({ "filePath": "src/styles/hero.css" }), serde_json::Value::Null),
                        files: None,
                        status: ToolStatus::Running,
                    })),
                    Part::Text {
                        text: "I updated `.hero-title` tracking from `-0.015em` to **`-0.035em`** and tightened the line height to `1.04`.\n\nNext, I am adding a layered shadow on `.cta-pill` and checking hover contrast.".into(),
                    },
                ].into(),
                ..Default::default()
            }));
        }
        s.running.insert(sid);
    }
    let phase = match std::env::var("OPENCODE_FOCUS_PHASE").ok().as_deref() {
        Some("expanded") => OverlayPhase::Expanded,
        _ => OverlayPhase::Reel,
    };
    let cue = match std::env::var("OPENCODE_FOCUS_CUE").ok().as_deref() {
        Some("none") => None,
        Some("tool") => Some(ReelCue {
            tone: ReelTone::Active,
            verb: "Editing".into(),
            detail: "hero.css".into(),
            diff: Some((14, 3)),
            ..ReelCue::default()
        }),
        Some("thinking") => Some(ReelCue {
            tone: ReelTone::Active,
            verb: "Thinking".into(),
            detail: "Checking hero typography scale".into(),
            ..ReelCue::default()
        }),
        Some("done") => Some(ReelCue {
            tone: ReelTone::Done,
            verb: String::new(),
            detail: "Updated the heading to blue.".into(),
            badge: "6s".into(),
            ..ReelCue::default()
        }),
        Some("overflow") => Some(ReelCue {
            tone: ReelTone::Active,
            verb: String::new(),
            detail: "Updated https://example.com/very/long/unbreakable/path/segment_without_spaces_0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ/index.html and verified trailing fade.".into(),
            extend_detail: true,
            ..ReelCue::default()
        }),
        _ => Some(ReelCue {
            tone: ReelTone::Active,
            verb: String::new(),
            detail: "Next, I am adding a layered shadow on .cta-pill and checking hover contrast.".into(),
            extend_detail: true,
            ..ReelCue::default()
        }),
    };
    crate::shell::focus_mode::enter_for_scene(s, phase, cue);
}

/// `--scene browser-pairing`: Browse pairing banner shown FIRST (alone), suppressing cookie-import
/// even though `welcomed` is still `false`.
fn browser_pairing(s: &mut App) {
    scene(s);
    super::browse::pairing::set_gate_for_scene(s, super::browse::BannerGate::Browse);
    let detected = super::browse::pairing::detect_default_browser();
    let browser_name = detected
        .name
        .filter(|_| detected.family != super::browse::pairing::DefaultBrowser::Safari)
        .or(Some("Helium"));
    s.kernel.slots.get_mut(&super::prompts::BROWSER_PROMPTS).pairing.state =
        super::browse::PairingState::Offer {
            firefox: detected.family == super::browse::pairing::DefaultBrowser::Firefox,
            browser_name,
        };
}

/// `--scene browser-pairing-dismissed`: right after dismissing the Browse pairing banner, neither
/// banner shows on existing tabs (`BannerGate::WaitNextTab`, no instant swap).
fn browser_pairing_dismissed(s: &mut App) {
    browser_pairing(s);
    super::browse::pairing::dismiss_pairing(s);
}

/// `--scene browser-pairing-next-tab`: after dismissing Browse pairing and opening the next NEW
/// browser tab, the gate advances to `CookieImport` and the cookie-import banner shows alone.
fn browser_pairing_next_tab(s: &mut App) {
    browser_pairing_dismissed(s);
    s.open_new_browser_tab("https://opencode.ai/");
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("browser", scene),
    ("browser-note-cards", browser_note_cards),
    ("browser-focus", browser_focus),
    ("browser-pairing", browser_pairing),
    ("browser-pairing-dismissed", browser_pairing_dismissed),
    ("browser-pairing-next-tab", browser_pairing_next_tab),
]);
