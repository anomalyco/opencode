//! Timeline › Media references story: an assistant reply that names an image in inline code
//! shows it under that line in a gallery labelled "Referenced file". A later reply in the same
//! turn that never names the file does not inherit its card above the reply footer.

use std::sync::{Arc, OnceLock};

use opencode_kit::model::{Assistant, Message, Part};
use rune::El;

use crate::App;
use crate::palette::Pal;
use crate::stories::{Story, frame, sid, stage};

const RELAY: &str = "C:\\Users\\you\\Videos\\relay\\relay.png";

fn picture() -> &'static [u8] {
    static PIC: OnceLock<Vec<u8>> = OnceLock::new();
    PIC.get_or_init(|| {
        let (w, h) = (960u32, 540u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let t = (x as f32 / w as f32 * 0.7 + y as f32 / h as f32 * 0.3).clamp(0.0, 1.0);
                rgba.extend_from_slice(&[
                    (50.0 + 120.0 * t) as u8,
                    (80.0 + 90.0 * t) as u8,
                    (190.0 - 60.0 * t) as u8,
                    255,
                ]);
            }
        }
        rune::ClipboardImage::from_rgba(w, h, &rgba)
            .map(|img| img.png().to_vec())
            .unwrap_or_default()
    })
}

fn serve_media(s: &mut App) {
    s.composer_ext.attach.store.markdown.set_fetch(
        Arc::new(|_: &str, path: &str| {
            if path.ends_with("relay.png") {
                Ok(picture().to_vec())
            } else {
                Err("not in the storybook".into())
            }
        }),
        Arc::new(|_: &str| Err("offline".into())),
    );
}

fn setup(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    s.settings.transcript_media = Some(true);
    serve_media(s);
    let relay = Assistant {
        id: "msg_zzmediarelay".into(),
        completed: Some(1).into(),
        parts: vec![Part::Text {
            text: format!("The other session finished its reference render at `{RELAY}`.")
                .into(),
        }]
        .into(),
        ..Default::default()
    };
    let reply = Assistant {
        id: "msg_zzmediareference".into(),
        completed: Some(2).into(),
        parts: vec![Part::Text {
            text: "I checked the reconnect fix and the summary is ready.".into(),
        }]
        .into(),
        ..Default::default()
    };
    let session = sid(s);
    if let Some(t) = s.transcripts.get_mut(&session)
        && !t.messages.iter().any(|m| m.id() == relay.id)
    {
        t.messages.push(Message::Assistant(relay));
        t.messages.push(Message::Assistant(reply));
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
        path: "Timeline/Media references",
        scene: |s| {
            setup(s);
            stage(s, view);
        },
        knobs: &[],
        keys: &[],
        variants: &[("Wide", 0), ("Narrow", 1)],
    },
]);
