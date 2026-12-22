//! Audio files and named clipboard data share the MIME type sent in the prompt.

// Canonical extension, wire MIME, and other pasteboard names (including macOS UTIs).
// Only the types in `packages/core/src/mime.ts` `audioVideo` travel inline. Opus in
// an Ogg container goes as audio/ogg; .mp4 and .webm could be video.
const FORMATS: &[(&str, &str, &[&str])] = &[
    ("wav", "audio/wav", &["audio/x-wav", "audio/wave", "com.microsoft.waveform-audio"]),
    ("flac", "audio/flac", &["audio/x-flac", "org.xiph.flac"]),
    ("aiff", "audio/aiff", &["audio/x-aiff", "public.aiff-audio", "public.aifc-audio"]),
    ("m4a", "audio/mp4", &["audio/m4a", "audio/x-m4a", "public.mpeg-4-audio", "com.apple.m4a-audio"]),
    ("mp3", "audio/mpeg", &["audio/mp3", "public.mp3"]),
    ("ogg", "audio/ogg", &["audio/opus", "org.xiph.ogg-audio", "org.xiph.opus"]),
    ("aac", "audio/aac", &["audio/x-aac", "public.aac-audio"]),
];

pub(super) fn mime_for_extension(ext: &str) -> Option<&'static str> {
    let ext = match ext {
        "wave" => "wav",
        "aif" | "aifc" => "aiff",
        "oga" | "opus" => "ogg",
        _ => ext,
    };
    FORMATS.iter().find_map(|&(e, mime, _)| (ext == e).then_some(mime))
}

/// Preserve the exact name for the OS read, even for a MIME with parameters.
pub fn clipboard_format(offered: &[String]) -> Option<(String, &'static str, &'static str)> {
    for &(ext, mime, aliases) in FORMATS {
        if let Some(raw) = offered.iter().find(|name| {
            let ty = name.split(';').next().unwrap_or_default().trim();
            ty.eq_ignore_ascii_case(mime) || aliases.iter().any(|alias| ty.eq_ignore_ascii_case(alias))
        }) {
            return Some((raw.clone(), mime, ext));
        }
    }
    None
}

/// Match the server's container checks (`packages/ai/src/utils/media-type.ts`).
/// In particular, Ogg video and ISO-BMFF images must not be sent as audio.
pub fn has_magic(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "audio/wav" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE"),
        "audio/flac" => bytes.starts_with(b"fLaC"),
        "audio/aiff" => bytes.starts_with(b"FORM") && matches!(bytes.get(8..12), Some(b"AIFF" | b"AIFC")),
        "audio/mp4" => bytes.get(4..12) == Some(b"ftypM4A "),
        "audio/mpeg" => match bytes {
            [b'I', b'D', b'3', 2..=4, ..] => true,
            [0xff, b, c, ..] => b & 0xe0 == 0xe0 && b & 0x18 != 0x08
                && matches!(b & 6, 2 | 4) && c & 0xf0 != 0xf0 && c & 0x0c != 0x0c,
            _ => false,
        },
        "audio/ogg" => bytes.starts_with(b"OggS\0") && bytes.get(28..35) != Some(b"\x80theora"),
        "audio/aac" => matches!(bytes, [0xff, b, _, ..] if b & 0xf6 == 0xf0),
        _ => false,
    }
}
