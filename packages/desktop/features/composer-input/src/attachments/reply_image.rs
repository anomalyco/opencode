//! Kit's captures of a reply's screenshots letterboxed in 4:3 boxes (t1378): a Read tool returns
//! a tall and a wide screenshot as `media:` refs, then three (a bento block). `--scene reply-image`.

use opencode_kit::model::{
    Assistant, Attachment, Message, Part, ToolPayload, ToolStatus, Transcript,
};
use serde_json::json;
use session_view::images::MediaStore;

const TALL: &str = "b1378b1378b1378b1378b1378b1378b1378b1378b1378b1378b1378b1378b137";
const WIDE: &str = "c1378c1378c1378c1378c1378c1378c1378c1378c1378c1378c1378c1378c137";
const PHONE: &str = "d1378d1378d1378d1378d1378d1378d1378d1378d1378d1378d1378d1378d137";

/// Valid 1×1 `#181b1f` 8-bit RGB PNG used for `reply-image` fixture attachments on `wasm32`
/// without pulling pure-Rust `image` codecs into `app_bg.wasm`.
#[cfg(target_arch = "wasm32")]
const PLACEHOLDER_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0f, 0x49, 0x44, 0x41, 0x54, 0x78, 0x01, 0x01, 0x04, 0x00, 0xfb, 0xff,
    0x00, 0x18, 0x1b, 0x1f, 0x00, 0xa1, 0x00, 0x53, 0xe0, 0x0f, 0x4c, 0x91, 0x00, 0x00, 0x00, 0x00,
    0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// A screenshot the size of Kit's (1560×1728 tall, 1600×1000 wide): a dark page of headings and rows.
#[cfg(not(target_arch = "wasm32"))]
fn screenshot(w: u32, h: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((w as usize).saturating_mul(h as usize).saturating_mul(4));
    for y in 0..h {
        for x in 0..w {
            let margin = x > 120 && x < w - 120;
            let heading = margin && y % 240 < 36 && x < 700;
            let line = margin && y % 240 > 70 && y % 48 < 18 && x + (y / 48 % 5) * 160 < w - 120;
            let button = margin && (180..240).contains(&y) && x < 420;
            let [r, g, b] = if button {
                [46, 160, 110]
            } else if heading {
                [225, 228, 232]
            } else if line {
                [120, 128, 138]
            } else {
                [24, 27, 31]
            };
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    rune::ClipboardImage::from_rgba(w, h, &rgba)
        .map(|img| img.png().to_vec())
        .unwrap_or_default()
}

#[cfg(target_arch = "wasm32")]
fn screenshot(_w: u32, _h: u32) -> Vec<u8> {
    PLACEHOLDER_PNG.to_vec()
}

/// Appends the `reply-image` scene's user/assistant turns to `transcript` and installs its
/// synthetic screenshots in `media`.
pub fn add_reply_image(transcript: &mut Transcript, media: &MediaStore) {
    transcript.messages.push(Message::User {
        id: "msg_zzreplyimage0".into(),
        text: "Show me the Home tab".into(),
    });
    let shot = |hash: &str, name: &str| Attachment {
        mime: "image/png".into(),
        name: name.into(),
        media: Some(hash.into()),
        ..Default::default()
    };
    let parts = vec![
        Part::tool(
            "call_zzreplyimage",
            "read",
            ToolStatus::Completed,
            vec![shot(TALL, "home-tab.png"), shot(WIDE, "cached-tests.png")],
            ToolPayload::new("read", json!({}), json!(null)),
        ),
        Part::Text {
            text: "The Home tab is merged. This still uses demo data.".into(),
        },
        Part::tool(
            "call_zzreplyimage2",
            "read",
            ToolStatus::Completed,
            vec![
                shot(PHONE, "phone.png"),
                shot(WIDE, "cached-tests.png"),
                shot(TALL, "home-tab.png"),
            ],
            ToolPayload::new("read", json!({}), json!(null)),
        ),
        Part::Text {
            text: "And on the phone, beside the desktop shots.".into(),
        },
    ];
    transcript.messages.push(Message::Assistant(Assistant {
        id: "msg_zzreplyimage1".into(),
        completed: Some(1).into(),
        parts: parts.into(),
        ..Default::default()
    }));
    media.fixture_media(TALL, Some(screenshot(1560, 1728)));
    media.fixture_media(WIDE, Some(screenshot(1600, 1000)));
    media.fixture_media(PHONE, Some(screenshot(1179, 2556)));
}
