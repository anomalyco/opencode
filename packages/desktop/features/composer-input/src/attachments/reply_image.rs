//! Kit's captures of a reply's screenshots letterboxed in 4:3 boxes (t1378): a Read tool returns
//! a tall and a wide screenshot as `media:` refs, then three (a bento block). `--scene reply-image`.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, OnceLock};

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
fn push_bytes(out: &mut [u8], pos: &mut usize, data: &[u8]) {
    let end = *pos + data.len();
    out[*pos..end].copy_from_slice(data);
    *pos = end;
}

#[cfg(not(target_arch = "wasm32"))]
fn push_chunk(out: &mut [u8], pos: &mut usize, kind: [u8; 4], data: &[u8]) {
    push_bytes(out, pos, &(data.len() as u32).to_be_bytes());
    let start = *pos;
    push_bytes(out, pos, &kind);
    push_bytes(out, pos, data);
    let crc = crc32(&out[start..*pos]);
    push_bytes(out, pos, &crc.to_be_bytes());
}

/// A screenshot the size of Kit's (1560×1728 tall, 1600×1000 wide, 1179×2556 phone): a dark page
/// of headings and rows encoded directly as a 2-bit indexed `PLTE` + `sRGB` (Perceptual) PNG
/// into a single `Arc<[u8]>` allocation to avoid intermediate RGBA8, filtered, and `Vec -> Arc` buffers.
#[cfg(not(target_arch = "wasm32"))]
fn screenshot(w: u32, h: u32) -> Arc<[u8]> {
    const MAX_PNG_U31: u32 = i32::MAX as u32;
    const MAX_STORED_BLOCK: usize = 65_535;
    const ADLER_MOD: u32 = 65_521;
    // Largest run length before `u32` Adler-32 accumulators can overflow (`zlib` `NMAX`).
    const ADLER_NMAX: usize = 5_552;
    // 6 distinct non-blank row patterns: heading, 3 line widths (k = 2, 3, 4), button, button+line.
    const ROW_KINDS: usize = 6;
    // Signature (8) + IHDR (25) + sRGB (13) + PLTE (24) + IDAT framing (12) + IEND (12).
    const PNG_FRAME_BYTES: usize = 8 + 25 + 13 + 24 + 12 + 12;
    const PALETTE: [u8; 12] = [
        24, 27, 31, // 0: background (matches zero-padded trailing bits)
        120, 128, 138, // 1: line
        225, 228, 232, // 2: heading
        46, 160, 110, // 3: button
    ];
    if w == 0 || h == 0 || w > MAX_PNG_U31 || h > MAX_PNG_U31 {
        return Arc::default();
    }
    let (Ok(wu), Ok(hu)) = (usize::try_from(w), usize::try_from(h)) else {
        return Arc::default();
    };
    let Some(stride) = wu.div_ceil(4).checked_add(1) else {
        return Arc::default();
    };
    let Some(raw_len) = stride.checked_mul(hu) else {
        return Arc::default();
    };
    let blocks = raw_len.div_ceil(MAX_STORED_BLOCK);
    let Some(zlib_len) = 2usize
        .checked_add(raw_len)
        .and_then(|n| n.checked_add(blocks.checked_mul(5)?))
        .and_then(|n| n.checked_add(4))
    else {
        return Arc::default();
    };
    let Ok(idat_len) = u32::try_from(zlib_len) else {
        return Arc::default();
    };
    if idat_len > MAX_PNG_U31 {
        return Arc::default();
    }
    let Some(total) = PNG_FRAME_BYTES.checked_add(zlib_len) else {
        return Arc::default();
    };

    // `repeat_n` implements `TrustedLen`, so `Arc<[u8]>` allocates its header and payload once.
    let mut arc: Arc<[u8]> = std::iter::repeat_n(0u8, total).collect();
    let Some(out) = Arc::get_mut(&mut arc) else {
        return Arc::default();
    };
    let mut pos = 0usize;
    push_bytes(out, &mut pos, b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = 2; // 2 bits per pixel
    ihdr[9] = 3; // indexed color (PLTE)
    push_chunk(out, &mut pos, *b"IHDR", &ihdr);
    // PNG requires `sRGB` before `PLTE`; `0` = Perceptual (matches `ClipboardImage::from_rgba`).
    push_chunk(out, &mut pos, *b"sRGB", &[0]);
    push_chunk(out, &mut pos, *b"PLTE", &PALETTE);

    push_bytes(out, &mut pos, &idat_len.to_be_bytes());
    let idat_start = pos;
    push_bytes(out, &mut pos, b"IDAT");
    push_bytes(out, &mut pos, &[0x78, 0x01]);

    let Some(rows_len) = stride.checked_mul(ROW_KINDS) else {
        return Arc::default();
    };
    let right = w.saturating_sub(120);
    let specs = [
        (true, false, 0u32),
        (false, false, right.saturating_sub(320)),
        (false, false, right.saturating_sub(480)),
        (false, false, right.saturating_sub(640)),
        (false, true, 0u32),
        (false, true, right.saturating_sub(640)),
    ];
    let mut rows = vec![0u8; rows_len];
    for (dst, (heading, button, line_right)) in rows.chunks_exact_mut(stride).zip(specs) {
        // `dst[0]` stays `0` (PNG filter type None).
        for (i, byte) in dst[1..].iter_mut().enumerate() {
            let x = (i as u32) * 4;
            let mut packed = 0u8;
            for lane in 0..4u32 {
                let px = x + lane;
                if px >= w {
                    break;
                }
                if px > 120 && px < right {
                    let idx = if button && px < 420 {
                        3u8
                    } else if heading && px < 700 {
                        2u8
                    } else if px < line_right {
                        1u8
                    } else {
                        0u8
                    };
                    packed |= idx << (6 - lane * 2);
                }
            }
            *byte = packed;
        }
    }

    let mut remaining = raw_len;
    let mut block_rem = 0usize;
    let (mut s1, mut s2) = (1u32, 0u32);
    let mut nmax_rem = ADLER_NMAX;
    for y in 0..h {
        let r = y % 240;
        let kind = if r < 36 {
            Some(0usize)
        } else if (96..114).contains(&r) {
            Some(1)
        } else if (144..162).contains(&r) {
            Some(2)
        } else if (192..210).contains(&r) {
            Some(if y < 240 { 5 } else { 3 })
        } else if (180..240).contains(&y) {
            Some(4)
        } else {
            None
        };
        let row = kind.map(|k| &rows[k * stride..(k + 1) * stride]);
        let mut off = 0usize;
        while off < stride {
            if block_rem == 0 {
                block_rem = remaining.min(MAX_STORED_BLOCK);
                let len = block_rem as u16;
                out[pos] = u8::from(block_rem == remaining);
                pos += 1;
                push_bytes(out, &mut pos, &len.to_le_bytes());
                push_bytes(out, &mut pos, &(!len).to_le_bytes());
            }
            let take = (stride - off).min(block_rem);
            if let Some(src) = row {
                push_bytes(out, &mut pos, &src[off..off + take]);
            } else {
                // `out` was zero-initialized by `repeat_n(0u8, total)`.
                pos += take;
            }
            off += take;
            block_rem -= take;
            remaining -= take;
        }
        if let Some(mut rest) = row {
            while !rest.is_empty() {
                let take = rest.len().min(nmax_rem);
                for &b in &rest[..take] {
                    s1 += u32::from(b);
                    s2 += s1;
                }
                rest = &rest[take..];
                nmax_rem -= take;
                if nmax_rem == 0 {
                    s1 %= ADLER_MOD;
                    s2 %= ADLER_MOD;
                    nmax_rem = ADLER_NMAX;
                }
            }
        } else if stride <= nmax_rem {
            s2 += s1 * (stride as u32);
            nmax_rem -= stride;
            if nmax_rem == 0 {
                s1 %= ADLER_MOD;
                s2 %= ADLER_MOD;
                nmax_rem = ADLER_NMAX;
            }
        } else {
            s1 %= ADLER_MOD;
            s2 = ((u64::from(s2) + u64::from(s1) * (stride as u64)) % u64::from(ADLER_MOD)) as u32;
            nmax_rem = ADLER_NMAX;
        }
    }
    s1 %= ADLER_MOD;
    s2 %= ADLER_MOD;
    debug_assert_eq!(remaining, 0);
    debug_assert_eq!(block_rem, 0);
    push_bytes(out, &mut pos, &((s2 << 16) | s1).to_be_bytes());
    debug_assert_eq!(pos - idat_start, 4 + zlib_len);
    let idat_crc = crc32(&out[idat_start..pos]);
    push_bytes(out, &mut pos, &idat_crc.to_be_bytes());
    push_chunk(out, &mut pos, *b"IEND", &[]);
    debug_assert_eq!(pos, total);
    arc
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
    #[cfg(not(target_arch = "wasm32"))]
    {
        static SHOTS: OnceLock<[Arc<[u8]>; 3]> = OnceLock::new();
        let [tall, wide, phone] = SHOTS.get_or_init(|| {
            std::thread::scope(|scope| {
                let tall = scope.spawn(|| screenshot(1560, 1728));
                let wide = scope.spawn(|| screenshot(1600, 1000));
                let phone = screenshot(1179, 2556);
                [
                    tall.join().unwrap_or_else(|_| screenshot(1560, 1728)),
                    wide.join().unwrap_or_else(|_| screenshot(1600, 1000)),
                    phone,
                ]
            })
        });
        media.stage_fixture_media_arc(TALL, Some(Arc::clone(tall)));
        media.stage_fixture_media_arc(WIDE, Some(Arc::clone(wide)));
        media.stage_fixture_media_arc(PHONE, Some(Arc::clone(phone)));
    }
    #[cfg(target_arch = "wasm32")]
    {
        media.fixture_media(TALL, Some(PLACEHOLDER_PNG.to_vec()));
        media.fixture_media(WIDE, Some(PLACEHOLDER_PNG.to_vec()));
        media.fixture_media(PHONE, Some(PLACEHOLDER_PNG.to_vec()));
    }
}
