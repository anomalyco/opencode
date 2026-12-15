//! Formats error reports for script plugins: one-line escaped text cut to the mailbox limit, with stack tracebacks
//! cut to the first and last ten frames.

const FRAMES: usize = 10;

/// Formats plugin `id`'s error `message` and `frames` into the mailbox report layout, skipping the middle past
/// `2 * FRAMES` frames.
pub(crate) fn format<'a>(id: &str, message: &str, frames: impl IntoIterator<Item = &'a str>) -> String {
    let mut frames: Vec<String> = frames.into_iter().map(|frame| plain(frame, crate::mailbox::REPORT)).collect();
    if frames.len() > 2 * FRAMES {
        let skipped = frames.len() - 2 * FRAMES;
        frames.splice(FRAMES..frames.len() - FRAMES, [format!("... ({skipped} frames)")]);
    }
    let message = plain(message, crate::mailbox::REPORT);
    if frames.is_empty() {
        return format!("{id}: {message}");
    }
    format!("{id}: {message}\nstack traceback:\n\t{}", frames.join("\n\t"))
}

fn plain(text: &str, most: usize) -> String {
    let end = |s: &str| (0..=most.min(s.len())).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0);
    let raw = &text[..end(text)];
    let mut escaped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() {
            escaped.extend(ch.escape_default());
        } else {
            escaped.push(ch);
        }
    }
    if escaped.len() <= most && raw.len() == text.len() {
        return escaped;
    }
    format!("{}... ({} bytes)", &escaped[..end(&escaped)], text.len())
}

#[cfg(test)]
mod tests {
    use super::{format, plain};

    #[test]
    fn plain_escapes_control_chars_and_cuts_at_char_boundary() {
        assert_eq!(plain("hello\n\x1bworld", 64), "hello\\n\\u{1b}world");
        assert_eq!(plain(&"é".repeat(10), 5), "éé... (20 bytes)");
    }

    #[test]
    fn format_keeps_first_and_last_ten_frames() {
        let frames: Vec<String> = (0..25).map(|i| format!("f.ts:{i}")).collect();
        let out = format("p", "boom", frames.iter().map(String::as_str));
        assert!(out.starts_with("p: boom\nstack traceback:\n\tf.ts:0\n"));
        assert!(out.contains("\t... (5 frames)\n"));
        assert!(out.ends_with("\tf.ts:24"));
    }
}
