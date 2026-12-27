//! Timeline › Media tools story: live monochrome 16:9 render progress card (both frame-0
//! before progress arrives and mid-render with rolling odometer `rendered_s`/`eta_s` + preview
//! window action), plus completed image/video/speech tool outputs handed off to the unified
//! media gallery (`crates/session-view/src/media/gallery.rs`).

use std::sync::{Arc, OnceLock};

use opencode_kit::model::{Assistant, Message, Part, ToolPart, ToolPayload, ToolStatus};
use rune::El;
use serde_json::json;

use crate::App;
use crate::palette::Pal;
use crate::stories::{Story, frame, sid, stage};

const IMAGE: &str = "C:\\Users\\you\\AppData\\Local\\Temp\\opencode\\session\\media\\sunburst.png";
const CLIP: &str = "C:\\Users\\you\\AppData\\Local\\Temp\\opencode\\session\\media\\bay-time.mp4";
const VOICE: &str = "C:\\Users\\you\\AppData\\Local\\Temp\\opencode\\session\\media\\intro-voice.wav";

fn picture() -> &'static [u8] {
    static PIC: OnceLock<Vec<u8>> = OnceLock::new();
    PIC.get_or_init(|| {
        let (w, h) = (1440u32, 810u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let t = (x as f32 / w as f32 * 0.75 + y as f32 / h as f32 * 0.25).clamp(0.0, 1.0);
                rgba.extend_from_slice(&[
                    (200.0 + 55.0 * t) as u8,
                    (110.0 + 100.0 * t) as u8,
                    (50.0 + 60.0 * t) as u8,
                    255,
                ]);
            }
        }
        rune::ClipboardImage::from_rgba(w, h, &rgba).map(|img| img.png().to_vec()).unwrap_or_default()
    })
}

fn serve_media(s: &mut App) {
    s.composer_ext.attach.store.markdown.set_fetch(
        Arc::new(|_: &str, path: &str| {
            let res = if path.ends_with("sunburst.png") {
                Ok(picture().to_vec())
            } else {
                Err("not in the storybook".into())
            };
            Box::pin(async move { res })
        }),
        Arc::new(|_: &str| Box::pin(async { Err("offline".into()) })),
    );
}

fn tool(id: &str, name: &str, status: ToolStatus, input: serde_json::Value, metadata: serde_json::Value) -> Part {
    Part::Tool(Box::new(ToolPart {
        id: id.into(),
        name: name.into(),
        status,
        files: None,
        payload: ToolPayload::new(name, input, metadata),
    }))
}

fn setup(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    serve_media(s);
    let finished = Assistant {
        id: "msg_zzmediatools".into(),
        completed: Some(1).into(),
        parts: vec![
            tool(
                "call_media_image",
                "generate_image",
                ToolStatus::Completed,
                json!({ "prompt": "A sunburst over the bay, long exposure, sails catching the first light" }),
                json!({
                    "state": "completed",
                    "path": IMAGE,
                    "paths": [IMAGE],
                    "mimeTypes": ["image/png"],
                    "attachments": [{ "type": "image", "path": IMAGE, "mimeType": "image/png" }],
                }),
            ),
            tool(
                "call_media_video",
                "generate_video",
                ToolStatus::Completed,
                json!({ "prompt": "The tide coming in over the rocks at dusk", "duration": 30, "resolution": "2k", "aspect": "16:9" }),
                json!({
                    "state": "completed",
                    "jobID": "job_media_video",
                    "path": CLIP,
                    "paths": [CLIP],
                    "mimeTypes": ["video/mp4"],
                    "durationSeconds": 30,
                    "width": 2048,
                    "height": 1152,
                    "attachments": [{ "type": "video", "path": CLIP, "mimeType": "video/mp4" }],
                }),
            ),
            tool(
                "call_media_speech",
                "generate_speech",
                ToolStatus::Completed,
                json!({ "input": "The tide turns twice a day, and the bay keeps its own time." }),
                json!({
                    "state": "completed",
                    "path": VOICE,
                    "paths": [VOICE],
                    "mimeTypes": ["audio/wav"],
                    "format": "wav",
                    "attachments": [{ "type": "audio", "path": VOICE, "mimeType": "audio/wav" }],
                }),
            ),
        ]
        .into(),
        ..Default::default()
    };
    let rendering = Assistant {
        id: "msg_zzmediarender".into(),
        parts: vec![
            tool(
                "call_media_frame0",
                "generate_video",
                ToolStatus::Running,
                json!({ "prompt": "Fog rolling beneath the Golden Gate Bridge at dawn", "duration": 30 }),
                json!({}),
            ),
            tool(
                "call_media_render",
                "generate_video",
                ToolStatus::Running,
                json!({ "prompt": "The lighthouse beam sweeping the fog at night", "duration": 30, "resolution": "2k" }),
                json!({
                    "jobID": "job_media_render",
                    "progress": 0.4,
                    "window": 2,
                    "totalWindows": 5,
                    "renderedSeconds": 13,
                    "durationSeconds": 30,
                    "etaSeconds": 42,
                    "previewUrls": ["https://media.example.com/windows/w1.mp4"],
                }),
            ),
        ]
        .into(),
        ..Default::default()
    };
    let session = sid(s);
    if let Some(t) = s.transcripts.get_mut(&session)
        && !t.messages.iter().any(|m| m.id() == finished.id)
    {
        t.messages.push(Message::Assistant(finished));
        t.messages.push(Message::Assistant(rendering));
        s.running.insert(session);
        s.timeline_fx.expanded.extend([
            "c-call_media_image".to_owned(),
            "tool:call_media_image".to_owned(),
            "tool:call_media_video".to_owned(),
            "tool:call_media_speech".to_owned(),
            "c-call_media_frame0".to_owned(),
            "tool:call_media_frame0".to_owned(),
            "tool:call_media_render".to_owned(),
        ]);
    }
}

fn view(s: &App, p: &Pal) -> El {
    let w = match *s.fixture_run.variant {
        1 => 520.0,
        _ => 860.0,
    };
    frame(p, "story-session")
        .w(w)
        .max_w(w)
        .h_full()
        .max_h(760.0)
        .child(crate::view::story_session(s, p))
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story {
        path: "Timeline/Media tools",
        scene: |s| {
            setup(s);
            stage(s, view);
        },
        knobs: &[],
        keys: &[],
        variants: &[("Wide", 0), ("Narrow", 1)],
    },
]);

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("media-tools", setup),
]);
