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

#[cfg(not(target_arch = "wasm32"))]
fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut i = 0usize;
        while i < 256 {
            let mut crc = i as u32;
            let mut bit = 0u32;
            while bit < 8 {
                crc = if (crc & 1) != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    };
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc = TABLE[((crc ^ u32::from(b)) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
}

#[cfg(not(target_arch = "wasm32"))]
fn push_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// A screenshot the size of Kit's (1560×1728 tall, 1600×1000 wide, 1179×2556 phone): a dark page
/// of headings and rows encoded directly as a 2-bit indexed `PLTE` + `sRGB` (Perceptual) PNG
/// with stored DEFLATE blocks to avoid allocating intermediate RGBA8 and filtered buffers.
#[cfg(not(target_arch = "wasm32"))]
fn screenshot(w: u32, h: u32) -> Vec<u8> {
    const MAX_PNG_U31: u32 = i32::MAX as u32;
    const MAX_STORED_BLOCK: usize = 65_535;
    const ADLER_MOD: u32 = 65_521;
    // Signature (8) + IHDR (25) + sRGB (13) + PLTE (24) + IDAT framing (12) + IEND (12).
    const PNG_FRAME_BYTES: usize = 8 + 25 + 13 + 24 + 12 + 12;
    const PALETTE: [u8; 12] = [
        24, 27, 31, // 0: background (matches zero-padded trailing bits)
        120, 128, 138, // 1: line
        225, 228, 232, // 2: heading
        46, 160, 110, // 3: button
    ];
    if w == 0 || h == 0 || w > MAX_PNG_U31 || h > MAX_PNG_U31 {
        return Vec::new();
    }
    let (Ok(wu), Ok(hu)) = (usize::try_from(w), usize::try_from(h)) else {
        return Vec::new();
    };
    let Some(stride) = wu.div_ceil(4).checked_add(1) else {
        return Vec::new();
    };
    let Some(raw_len) = stride.checked_mul(hu) else {
        return Vec::new();
    };
    let blocks = raw_len.div_ceil(MAX_STORED_BLOCK);
    let Some(zlib_len) = 2usize
        .checked_add(raw_len)
        .and_then(|n| n.checked_add(blocks.checked_mul(5)?))
        .and_then(|n| n.checked_add(4))
    else {
        return Vec::new();
    };
    let Ok(idat_len) = u32::try_from(zlib_len) else {
        return Vec::new();
    };
    if idat_len > MAX_PNG_U31 {
        return Vec::new();
    }
    let Some(total) = PNG_FRAME_BYTES.checked_add(zlib_len) else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = 2; // 2 bits per pixel
    ihdr[9] = 3; // indexed color (PLTE)
    push_chunk(&mut out, *b"IHDR", &ihdr);
    // PNG requires `sRGB` before `PLTE`; `0` = Perceptual (matches `ClipboardImage::from_rgba`).
    push_chunk(&mut out, *b"sRGB", &[0]);
    push_chunk(&mut out, *b"PLTE", &PALETTE);

    out.extend_from_slice(&idat_len.to_be_bytes());
    let idat_start = out.len();
    out.extend_from_slice(b"IDAT");
    out.extend_from_slice(&[0x78, 0x01]);

    let mut remaining = raw_len;
    let mut block_rem = 0usize;
    let (mut s1, mut s2) = (1u32, 0u32);
    let mut emit = |buf: &mut Vec<u8>, byte: u8| {
        if block_rem == 0 {
            block_rem = remaining.min(MAX_STORED_BLOCK);
            let len = block_rem as u16;
            buf.push(u8::from(block_rem == remaining));
            buf.extend_from_slice(&len.to_le_bytes());
            buf.extend_from_slice(&(!len).to_le_bytes());
        }
        buf.push(byte);
        block_rem -= 1;
        remaining -= 1;
        s1 += u32::from(byte);
        if s1 >= ADLER_MOD {
            s1 -= ADLER_MOD;
        }
        s2 += s1;
        if s2 >= ADLER_MOD {
            s2 -= ADLER_MOD;
        }
    };

    let right = w.saturating_sub(120);
    for y in 0..h {
        emit(&mut out, 0);
        let is_heading_y = y % 240 < 36;
        let is_line_y = y % 240 > 70 && y % 48 < 18;
        let is_button_y = (180..240).contains(&y);
        let line_right = right.saturating_sub((y / 48 % 5) * 160);
        for x in (0..w).step_by(4) {
            let mut packed = 0u8;
            for lane in 0..4u32 {
                let px = x + lane;
                if px >= w {
                    break;
                }
                if px > 120 && px < right {
                    let idx = if is_button_y && px < 420 {
                        3u8
                    } else if is_heading_y && px < 700 {
                        2u8
                    } else if is_line_y && px < line_right {
                        1u8
                    } else {
                        0u8
                    };
                    packed |= idx << (6 - lane * 2);
                }
            }
            emit(&mut out, packed);
        }
    }
    debug_assert_eq!(remaining, 0);
    debug_assert_eq!(block_rem, 0);
    out.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
    debug_assert_eq!(out.len() - idat_start, 4 + zlib_len);
    let idat_crc = crc32(&out[idat_start..]);
    out.extend_from_slice(&idat_crc.to_be_bytes());
    push_chunk(&mut out, *b"IEND", &[]);
    debug_assert_eq!(out.len(), total);
    out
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
