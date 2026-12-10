//! Live thought summary heading extraction and linear-masked vertical drum beside "Thinking".

use opencode_ui::drum::Drum;
use opencode_ui::roll::HEADING_STAGGER;
use rune::El;

use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::UI;

/// Renders the thought-summary heading beside shimmering "Thinking" in a unified linear-masked
/// vertical drum (`Drum`), with `lead` leading gap opening/closing smoothly with the cell.
pub fn heading_row<S: TimelineHost>(s: &S, p: &Pal, key: &str, heading: &str) -> El {
    heading_row_with(s, p, key, heading, 0.0, 0.0)
}

/// Like [`heading_row`], with a leading gap (`lead`) that opens/closes with the cell and an
/// optional stagger delay when entering alongside `Working -> Thinking`.
pub fn heading_row_with<S: TimelineHost>(s: &S, p: &Pal, key: &str, heading: &str, lead: f32, delay: f32) -> El {
    heading_row_edge(s, p, key, heading, lead, delay, opencode_ui::roll::EDGE_X)
}

/// Like [`heading_row_with`], with an explicit trailing fade-ramp width (`edge_x`) so an
/// adjacent disclosure chevron (`ml(6.0)`) stays outside the ramp throughout open/close glides.
pub fn heading_row_edge<S: TimelineHost>(s: &S, p: &Pal, key: &str, heading: &str, lead: f32, delay: f32, edge_x: f32) -> El {
    Drum::new(format!("heading/{key}"), heading, UI, p.muted)
        .lead(lead)
        .edge_x(edge_x)
        .delay(delay)
        .shrink(true)
        .reduced(s.reduced_motion())
        .build()
}

/// Stagger delay when a heading enters on the same frame as `Working -> Thinking`.
pub const STAGGER: f32 = HEADING_STAGGER;

/// Extracts the latest completed heading from a streaming reasoning body, matching Desktop's
/// `reasoningHeading` (`packages/session-ui/src/timeline/projection.ts`): picks the latest by
/// position among HTML `<h1..6>`, ATX `#` headings, and standalone bold lines (`**...**` or
/// `__...__`), falling back to the last setext heading (`===` / `---`). Partial/unclosed bold
/// headings still streaming at the tail are ignored so the previous heading stays visible.
pub fn reasoning_heading(src: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    let mut setext: Option<String> = None;
    let mut consider = |index: usize, candidate: String| {
        if !candidate.is_empty() && best.as_ref().is_none_or(|(at, _)| index >= *at) {
            best = Some((index, candidate));
        }
    };

    if src.contains('<')
        && let Some((idx, val)) = last_html_heading(src)
    {
        consider(idx, val);
    }

    let bytes = src.as_bytes();
    let mut pos = 0;
    let mut prev_line: Option<&str> = None;
    while pos <= bytes.len() {
        let line_start = pos;
        let mut line_end = pos;
        while line_end < bytes.len() && bytes[line_end] != b'\n' && bytes[line_end] != b'\r' {
            line_end += 1;
        }
        let line = &src[line_start..line_end];

        if let Some(atx) = parse_atx_heading(line) {
            consider(line_start, clean_heading(atx));
        }
        if let Some(strong) = parse_strong_heading(line) {
            consider(line_start, clean_heading(strong));
        }
        if let Some(prev) = prev_line
            && !prev.is_empty()
            && is_setext_underline(line)
        {
            let cleaned = clean_heading(prev);
            if !cleaned.is_empty() {
                setext = Some(cleaned);
            }
        }

        prev_line = Some(line);
        if line_end >= bytes.len() {
            break;
        }
        pos = if bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n') {
            line_end + 2
        } else {
            line_end + 1
        };
    }

    best.map(|(_, value)| value).or(setext)
}

fn parse_atx_heading(line: &str) -> Option<&str> {
    let mut indent = 0usize;
    let mut offset = 0usize;
    for ch in line.chars() {
        if ch.is_whitespace() && indent < 3 {
            indent += 1;
            offset += ch.len_utf8();
        } else {
            break;
        }
    }
    let rest = &line[offset..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &rest[hashes..];
    let first = *after.as_bytes().first()?;
    if first != b' ' && first != b'\t' {
        return None;
    }
    let content = after.trim_start_matches([' ', '\t']);
    let trimmed = content.trim_end_matches([' ', '\t']);
    if trimmed.is_empty() {
        return None;
    }
    let without_hashes = trimmed.trim_end_matches('#');
    let result = if without_hashes.len() < trimmed.len() && without_hashes.ends_with([' ', '\t']) {
        without_hashes.trim_end_matches([' ', '\t'])
    } else {
        trimmed
    };
    (!result.is_empty()).then_some(result)
}

fn parse_strong_heading(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if let Some(inner) = trimmed.strip_prefix("**").and_then(|s| s.strip_suffix("**"))
        && !inner.is_empty()
        && !inner.contains("**")
    {
        return Some(inner);
    }
    if let Some(inner) = trimmed.strip_prefix("__").and_then(|s| s.strip_suffix("__"))
        && !inner.is_empty()
        && !inner.contains("__")
    {
        return Some(inner);
    }
    None
}

fn is_setext_underline(line: &str) -> bool {
    let trimmed = line.trim_end();
    !trimmed.is_empty() && (trimmed.bytes().all(|b| b == b'=') || trimmed.bytes().all(|b| b == b'-'))
}

fn last_html_heading(src: &str) -> Option<(usize, String)> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut best: Option<(usize, String)> = None;
    while i + 3 < bytes.len() {
        if bytes[i] == b'<'
            && matches!(bytes[i + 1], b'h' | b'H')
            && (b'1'..=b'6').contains(&bytes[i + 2])
            && !bytes.get(i + 3).is_some_and(u8::is_ascii_alphanumeric)
        {
            let Some(open_end_rel) = src[i + 3..].find('>') else { break };
            let inner_start = i + 3 + open_end_rel + 1;
            if let Some((inner_end, after_close)) = find_closing_h_tag(src, inner_start) {
                let stripped = strip_html_tags(&src[inner_start..inner_end]);
                let cleaned = clean_heading(&stripped);
                if !cleaned.is_empty() {
                    best = Some((i, cleaned));
                }
                i = after_close;
                continue;
            }
        }
        i += 1;
    }
    best
}

fn find_closing_h_tag(src: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    let mut j = from;
    while j + 4 < bytes.len() {
        if bytes[j] == b'<'
            && bytes[j + 1] == b'/'
            && matches!(bytes[j + 2], b'h' | b'H')
            && (b'1'..=b'6').contains(&bytes[j + 3])
            && bytes[j + 4] == b'>'
        {
            return Some((j, j + 5));
        }
        j += 1;
    }
    None
}

fn strip_html_tags(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_tag = false;
    for ch in src.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn clean_heading(raw: &str) -> String {
    let no_code = strip_inline_code(raw);
    let no_links = strip_markdown_links(&no_code);
    let mut out = String::with_capacity(no_links.len());
    let mut space = false;
    for ch in no_links.chars() {
        if matches!(ch, '*' | '_' | '~') {
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() {
                space = true;
            }
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(ch);
    }
    out
}

fn strip_inline_code(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(start) = rest.find('`') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('`')
            && end > 0
        {
            out.push_str(&after[..end]);
            rest = &after[end + 1..];
        } else {
            out.push('`');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn strip_markdown_links(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find(']')
            && close > 0
            && after_open[close + 1..].starts_with('(')
            && let Some(paren_end) = after_open[close + 2..].find(')')
        {
            out.push_str(&after_open[..close]);
            rest = &after_open[close + 2 + paren_end + 1..];
        } else {
            out.push('[');
            rest = after_open;
        }
    }
    out.push_str(rest);
    out
}

/// Trailing live reasoning parts of the active turn (`packages/session-ui/src/timeline-next/projection.ts`:
/// `trailingThoughts`, `TimelineRow.Thinking`), owned by `TurnTail` when `Category::Thinking` is
/// `Placement::Grouped` so clicking `Thinking <heading>` expands the live thoughts in place under
/// the same disclosure key (`r-{msg}-{ordinal}`) they keep once settled.
pub struct LiveThoughts<'a> {
    pub key: String,
    pub parts: Vec<crate::style::ThoughtPart<'a>>,
    pub heading: Option<String>,
    pub has_details: bool,
}

/// Internal [`LiveThoughts`] paired with parallel `(message_index, part_index, message_id)`
/// locations so expanded live thinking in `TurnTail` can attach verified append proofs and scans
/// without adding private fields to public [`LiveThoughts`].
pub(crate) struct IndexedLiveThoughts<'a> {
    pub(crate) thoughts: LiveThoughts<'a>,
    pub(crate) locs: Vec<(usize, usize, &'a str)>,
}

fn walk_trailing_thoughts_indexed<'a>(
    messages: &'a [opencode_kit::model::Message],
    detail: &crate::detail::Detail,
    executing: bool,
    mut keep_going: impl FnMut(usize, usize, &'a str, usize, &'a str, bool) -> bool,
) -> bool {
    use opencode_kit::model::{Message, NoticeKind, Part};
    let mut saw_live = false;
    for (mi, m) in messages.iter().enumerate().rev() {
        let a = match m {
            Message::Assistant(a) => a,
            Message::Notice(n) if n.kind != NoticeKind::Idle && (crate::detail::notice_placement(n, detail) == crate::detail::Placement::Hidden || crate::timeline::echoes_user_shell(n, messages)) => continue,
            _ => break,
        };
        if crate::turns::step_halted(a) || (!saw_live && a.completed.is_some() && !executing) {
            break;
        }
        saw_live = true;
        let mut ordinal = None;
        for (pi, part) in a.parts.iter().enumerate().rev() {
            match part {
                Part::Text { text } if text.trim().is_empty() => {}
                Part::Reasoning { text, completed, .. } => {
                    let ord = ordinal.get_or_insert_with(|| a.parts.iter().filter(|p| matches!(p, Part::Reasoning { .. })).count());
                    *ord = ord.saturating_sub(1);
                    if !keep_going(mi, pi, &a.id, *ord, text.as_str(), completed.is_none()) {
                        return true;
                    }
                }
                Part::Tool(t)
                    if crate::activity::rules::rule_summary(&t.name, t.payload.summary()).hidden
                        || (crate::activity::rules::stopped_summary(&t.status, t.payload.summary()) && t.payload.summary().input.empty_input) => {}
                _ => return false,
            }
        }
    }
    false
}

/// Walks consecutive trailing reasoning parts of the active unended run at the end of `messages`
/// in reverse (`(msg_id, ordinal, body, streaming)`), without allocating, while `keep_going`
/// returns `true`. Returns `true` when `keep_going` stopped early.
pub(crate) fn walk_trailing_thoughts<'a>(
    messages: &'a [opencode_kit::model::Message],
    detail: &crate::detail::Detail,
    executing: bool,
    mut keep_going: impl FnMut(&'a str, usize, &'a str, bool) -> bool,
) -> bool {
    walk_trailing_thoughts_indexed(messages, detail, executing, |_, _, msg, ord, body, streaming| {
        keep_going(msg, ord, body, streaming)
    })
}

/// Collects the consecutive trailing reasoning parts of the active unended run at the end of
/// `messages` along with parallel `(message_index, part_index, message_id)` locations.
pub(crate) fn live_thoughts_indexed<'a>(messages: &'a [opencode_kit::model::Message], detail: &crate::detail::Detail, executing: bool) -> Option<IndexedLiveThoughts<'a>> {
    let mut found: Vec<(usize, usize, &'a str, usize, &'a str, bool)> = Vec::new();
    walk_trailing_thoughts_indexed(messages, detail, executing, |mi, pi, msg, ord, body, streaming| {
        found.push((mi, pi, msg, ord, body, streaming));
        true
    });
    if found.is_empty() {
        return None;
    }
    found.reverse();
    let has_details = found.iter().any(|(_, _, _, _, body, _)| !body.trim().is_empty());
    let (_, _, msg, idx, _, _) = found.iter().copied().find(|(_, _, _, _, body, _)| !body.trim().is_empty()).unwrap_or(found[0]);
    let mut parts = Vec::with_capacity(found.len());
    let mut locs = Vec::with_capacity(found.len());
    for (mi, pi, msg_id, _, body, streaming) in found {
        if !has_details || streaming || !body.trim().is_empty() {
            parts.push(crate::style::ThoughtPart { body, streaming });
            locs.push((mi, pi, msg_id));
        }
    }
    let heading = parts.iter().rev().find_map(|p| reasoning_heading(p.body));
    Some(IndexedLiveThoughts {
        thoughts: LiveThoughts { key: format!("r-{msg}-{idx}"), parts, heading, has_details },
        locs,
    })
}

/// Collects the consecutive trailing reasoning parts of the active unended run at the end of
/// `messages`, matching `turns::ends_in_thought` and `turns::fold_with_flags`.
pub fn live_thoughts<'a>(messages: &'a [opencode_kit::model::Message], detail: &crate::detail::Detail, executing: bool) -> Option<LiveThoughts<'a>> {
    live_thoughts_indexed(messages, detail, executing).map(|it| it.thoughts)
}
