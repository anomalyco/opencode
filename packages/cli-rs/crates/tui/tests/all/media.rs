//! Rich media: transcript tiles, the poster players, the viewer.

use crate::support::{self, Fake, Harness, user};

use std::sync::Arc;

use base64::Engine;
use opencode_local::cli_config::Info;
use opencode_tui::{Deps, Route};
use opencode_util::temp::TempDir;
use serde_json::{Value, json};

const ID: &str = "ses_media";

fn fixture(name: &str) -> String {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tui/test/fixture/media").join(name);
    base64::engine::general_purpose::STANDARD.encode(std::fs::read(file).unwrap())
}

fn file(name: &str, mime: &str, data: &str) -> Value {
    json!({ "type": "file", "uri": format!("data:{mime};base64,{data}"), "mime": mime, "name": name })
}

fn tool(id: &str, content: Vec<Value>) -> Value {
    json!({
        "type": "tool", "id": id, "name": "screenshot", "time": { "created": 2000, "ran": 2000, "completed": 2100 },
        "state": { "status": "completed", "input": {}, "content": content },
    })
}

/// A session whose second message is an assistant reply with `tools`, under `info`.
fn open(width: u16, height: u16, first: Value, tools: Vec<Value>, info: Info) -> (Harness, TempDir) {
    let reply = json!({
        "id": "msg_2", "type": "assistant", "agent": "build", "model": { "id": "m", "providerID": "p" },
        "time": { "created": 2000, "completed": 3000 }, "content": tools, "finish": "stop",
        "tokens": { "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } }, "cost": 0,
    });
    let messages = [first, reply];
    let fake = Fake::new(move |seen| {
        let path = format!("/api/session/{ID}");
        match (seen.method.as_str(), seen.path.as_str()) {
            ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
            ("GET", p) if p == path => (200, json!({ "data": support::session(ID, "Media") })),
            ("GET", p) if p == format!("{path}/message") => {
                (200, json!({ "data": messages.iter().rev().cloned().collect::<Vec<_>>(), "cursor": {} }))
            }
            _ => support::base(seen, "/work"),
        }
    });
    let home = opencode_util::temp::tempdir().unwrap();
    let deps = Deps {
        config: support::config(Info { animations: Some(false), ..info }),
        route: Route::Session { id: opencode_api::generated::SessionID(ID.into()) },
        roots: support::roots(support::paths(home.path()), "test"),
        ..support::deps(Arc::new(fake))
    };
    (support::mount(width, height, deps), home)
}

fn rich() -> Info {
    support::decode(r#"{ "experimental": { "rich_media": true }, "session": { "verbosity": "high" } }"#)
}

#[test]
fn transcript_tiles_open_the_viewer_over_the_session_media() {
    let png = fixture("image.png");
    let mut prompt = user("msg_1", 1000, "Look at this");
    prompt["files"] =
        json!([{ "data": png, "mime": "image/png", "name": "photo.png", "source": { "type": "inline" } }]);
    // Another picture: the viewer shows each file once, and two copies of one data URI are one file.
    let dot = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";
    let shots = tool(
        "call_1",
        vec![file("clip.mp4", "video/mp4", &fixture("video-only.mp4")), file("shot.png", "image/png", dot)],
    );
    let (h, _home) = open(100, 40, prompt, vec![shots], rich());
    // A video tile on screen gets a poster player and its duration.
    let screen = h.wait_for("▶ 0:0");
    assert!(screen.contains("Look at this"), "{screen}");
    let (x, y) = h.find("▶ 0:0");
    h.app.click(x, y);
    let screen = h.wait_for("2 of 3");
    assert!(screen.contains("clip.mp4") && screen.contains("esc"), "{screen}");
    h.app.press("[");
    let screen = h.wait_for("1 of 3");
    assert!(screen.contains("photo.png"), "{screen}");
    h.app.press("escape");
    h.wait_gone("1 of 3");
    assert!(!h.tui.media.viewer_open());
}

#[test]
fn posters_open_one_player_a_frame_up_to_four() {
    let video = fixture("video-only.mp4");
    let shots =
        (0..6).map(|index| tool(&format!("call_{index}"), vec![file(&format!("v{index}.mp4"), "video/mp4", &video)]));
    let (h, _home) = open(120, 60, user("msg_1", 1000, "Record"), shots.collect(), rich());
    h.wait_for("screenshot");
    let mut counts = vec![h.tui.media.poster_players()];
    while counts.len() < 12 {
        h.app.render();
        counts.push(h.tui.media.poster_players());
    }
    assert!(counts.windows(2).all(|pair| pair[1] <= pair[0] + 1), "{counts:?}");
    assert_eq!(counts.last(), Some(&4), "{counts:?}");
}
