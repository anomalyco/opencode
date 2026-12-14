//! Markdown rendering, detection, visual line counting, and row memo stamps for user bubbles.
//!
//! Gated behind the `User message Markdown` (`⌘⇧K` › Timeline, default `On`) knob. Plain human
//! messages with no Markdown syntax (`has_markdown == false`, including multi-paragraph prose,
//! bare URLs, `@` mentions, and `<angle>` text) stay on the plain `text(...)` path so they render
//! pixel-identical to plain mode.

mod height;
mod protected;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::mention;
use rune::{Color, El};
use rune_kit::markdown::{Block, Dialect, parse_cached_with};
use rune_kit::{Highlight, Markdown};

pub use height::{visual_height, visual_height_capped};
use protected::protected_spans;

use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{
    CodeWrap, MarkdownExtras, MarkdownLinkOpts, configure_markdown, user_markdown_style,
};
use crate::user_parts::{recorded_mentions, session_link, short_session_id};

/// Parse dialect used to render and index Markdown user bubbles: inline-code HTTP(S) URLs are
/// clickable, single newlines become line breaks (matching Shift+Return in the composer), and
/// raw `<tag>` text stays literal.
pub const DIALECT: Dialect = Dialect::new().autolink_code(true).hard_breaks(true).html_as_text(true);

/// Detection dialect: identical to [`DIALECT`] with bare-URL autolinking off so plain prompts
/// containing a bare `https://…` link keep using the plain-text bubble renderer.
const CHECK_DIALECT: Dialect = Dialect::new().autolink(false).hard_breaks(true).html_as_text(true);

/// Fast byte pre-scan returning `false` when `src` has no Markdown syntax bytes, ordered-list
/// markers (`<digit>.` / `<digit>)`), or 4-space/tab line indents.
fn may_have_markdown(src: &str) -> bool {
    let mut line_start = true;
    let mut spaces = 0u8;
    let mut prev_digit = false;
    for &b in src.as_bytes() {
        if matches!(
            b,
            b'#' | b'*' | b'_' | b'`' | b'~' | b'[' | b'<' | b'>' | b'-' | b'+' | b'|' | b'$' | b'\\' | b'=' | b'\t'
        ) {
            return true;
        }
        if prev_digit && (b == b'.' || b == b')') {
            return true;
        }
        if b == b'\n' {
            line_start = true;
            spaces = 0;
            prev_digit = false;
            continue;
        }
        if line_start {
            if b == b' ' {
                spaces += 1;
                if spaces >= 4 {
                    return true;
                }
            } else {
                line_start = false;
            }
        }
        prev_digit = b.is_ascii_digit();
    }
    false
}

/// Whether `src` contains a fenced code block (```` ``` ```` / `~~~`) or a 4-column indented line
/// that can parse as an indented code block.
fn has_indented_code_line(src: &str) -> bool {
    src.split('\n').any(|line| {
        let mut cols = 0usize;
        for &b in line.as_bytes() {
            match b {
                b' ' => cols += 1,
                b'\t' => cols += 4 - (cols % 4),
                b'\r' => return false,
                _ => return cols >= 4,
            }
            if cols >= 4 {
                return !line.trim().is_empty();
            }
        }
        false
    })
}

/// Whether `src` contains a fenced code block or a 4-column indented line.
pub(crate) fn has_code_block(src: &str) -> bool {
    src.contains("```") || src.contains("~~~") || has_indented_code_line(src)
}

/// Whether `src` contains Markdown block or inline syntax beyond plain paragraphs and bare URLs.
pub fn has_markdown(src: &str) -> bool {
    if src.trim().is_empty() || !may_have_markdown(src) {
        return false;
    }
    // Reuse `DIALECT` directly when no bare URL (or character reference that could decode to one)
    // can trigger GFM autolinking, avoiding duplicate entries in `rune-kit`'s 8 MiB parse cache.
    let dialect = if src.contains("://") || src.contains("www.") || src.contains('&') {
        CHECK_DIALECT
    } else {
        DIALECT
    };
    let blocks = parse_cached_with(src, dialect);
    blocks.iter().any(|b| match b {
        Block::Para(inl) => !inl.spans.is_empty() || !inl.links.is_empty(),
        _ => true,
    })
}

/// Whether `User message Markdown` (`⌘⇧K` › Timeline) is enabled on this UI thread.
#[inline]
pub fn enabled() -> bool {
    opencode_ui::readability::user_markdown()
}

/// Whether `src` should render through [`view`] on this frame.
#[inline]
pub fn active_on(src: &str) -> bool {
    enabled() && has_markdown(src)
}

fn remap_ranges(ranges: &mut Vec<Range<usize>>, edits: &[(Range<usize>, usize)]) {
    ranges.retain_mut(|r| {
        let mut delta = 0isize;
        for (orig, new_len) in edits {
            if orig.end <= r.start {
                delta += *new_len as isize - orig.len() as isize;
            } else if orig.start < r.end {
                return false;
            } else {
                break;
            }
        }
        r.start = (r.start as isize + delta) as usize;
        r.end = (r.end as isize + delta) as usize;
        true
    });
}

/// Collects non-interactive recorded `@` mention byte ranges (painted via `Highlight`, never as
/// fake focusable links) and, when `rewrite_sessions` holds, rewrites `@session:ses_<id>` tokens
/// outside code/links into clickable session links.
struct PreparedMentions {
    ranges: Vec<Range<usize>>,
    rewritten: Option<String>,
    tips: Vec<(String, String)>,
}

fn prepare_mentions<S: TimelineHost>(s: &S, id: &str, body: &str, rewrite_sessions: bool) -> PreparedMentions {
    let mentions = mention::user_mentions(id);
    let has_session_tok = rewrite_sessions && body.contains("@session:ses_");
    if mentions.is_empty() && !has_session_tok {
        return PreparedMentions { ranges: Vec::new(), rewritten: None, tips: Vec::new() };
    }
    let protected = protected_spans(body);
    let overlaps = |r: &Range<usize>| protected.iter().any(|p| p.start < r.end && r.start < p.end);
    let mut ranges: Vec<Range<usize>> = recorded_mentions(body, &mentions)
        .filter(|m| !overlaps(&m.range))
        .map(|m| m.range.clone())
        .collect();
    if !has_session_tok {
        return PreparedMentions { ranges, rewritten: None, tips: Vec::new() };
    }
    let mut session_toks: Vec<(Range<usize>, &str)> = mention::session_tokens(body)
        .into_iter()
        .filter(|(r, _)| !overlaps(r))
        .collect();
    if session_toks.is_empty() {
        return PreparedMentions { ranges, rewritten: None, tips: Vec::new() };
    }
    // Tokens never overlap, so starts are unique and the unstable sort is exact.
    session_toks.sort_unstable_by_key(|(r, _)| r.start);

    let mut out = String::with_capacity(body.len() + 32);
    let mut tips = Vec::with_capacity(session_toks.len());
    let mut edits = Vec::with_capacity(session_toks.len());
    let mut at = 0usize;
    for (r, sid) in session_toks {
        if r.start < at {
            continue;
        }
        out.push_str(&body[at..r.start]);
        let before = out.len();
        let info = s.session_ref(sid);
        let title = info
            .as_ref()
            .map(|i| i.title.as_str())
            .filter(|t| !t.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| s.session_title(sid));
        let shown = title.as_deref().unwrap_or_else(|| short_session_id(sid));
        let url = session_link(sid);
        out.push_str("[@");
        crate::session_chips::escape_into(&mut out, shown);
        out.push_str("](");
        out.push_str(&url);
        out.push(')');
        tips.push((url, crate::user_parts::session_tip(sid, title.as_deref())));
        edits.push((r.clone(), out.len() - before));
        at = r.end;
    }
    out.push_str(&body[at..]);
    remap_ranges(&mut ranges, &edits);
    PreparedMentions { ranges, rewritten: Some(out), tips }
}

/// Auxiliary memo stamp for Markdown-specific host state on a user row (`0` for plain rows).
/// Note: callers (`memo_user_row`, `memo_pending_row`) already bail on `"ses_"`.
pub fn memo_aux<S: TimelineHost>(s: &S, session: &str, row_key: &str, body: &str) -> u64 {
    if !active_on(body) {
        return 0;
    }
    let mut h = DefaultHasher::new();
    let has_fence = body.contains("```") || body.contains("~~~");
    if has_fence || has_indented_code_line(body) {
        s.wrap_code_blocks().hash(&mut h);
        crate::timeline::group_hash::code_wrap_stamp(s.code_wrap_overrides(), row_key).hash(&mut h);
        crate::copied::stamp(s).hash(&mut h);
    }
    let has_tick = body.contains('`');
    let has_media = body.contains("![") || body.contains("://") || body.contains("www.");
    if has_tick || has_media {
        s.session_directory(session).hash(&mut h);
    }
    if has_tick {
        s.code_links_version(session).hash(&mut h);
    }
    if has_fence && crate::timeline::group_hash::has_mermaid_fence(body) {
        (crate::diagram::shown_id(), s.diagrams().open_id(), s.diagrams().hidden_in(body), rune_kit::mermaid::web_ready_generation()).hash(&mut h);
    }
    if has_media {
        let m = s.media_store();
        (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str())).hash(&mut h);
    }
    if rune_kit::math::may_have_math(body) {
        super::row_height::math_row_version_tracked(row_key).hash(&mut h);
    }
    h.finish().max(1)
}

/// Renders `body` as compact user-bubble Markdown (`rune_kit::Markdown`) with `bubble_font`,
/// scaled-down headings, readable inline-code fill on `p.layer2` / `p.layer1`, paint-only
/// non-interactive `@mention` whisper chips, clickable links, session chips, inline-code file
/// links, Find highlights, and original-Markdown source copy.
#[allow(clippy::too_many_arguments)]
pub fn view<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    id: &str,
    body: &str,
    pending: bool,
    ink: Color,
    width: f32,
) -> El {
    let mut row_key = String::with_capacity(2 + id.len());
    row_key.push_str("u-");
    row_key.push_str(id);
    let has_find_hits = !pending && s.find_row_hits(&row_key).is_some();
    let PreparedMentions { ranges: mut mention_ranges, rewritten: session_src, mut tips } = prepare_mentions(s, id, body, !has_find_hits);
    let after_sessions = session_src.as_deref().unwrap_or(body);
    let chip_src = if !has_find_hits {
        crate::session_chips::rewrite_tracked(after_sessions, |sid| s.session_ref(sid)).map(|(rewritten, edits)| {
            tips.extend(crate::session_chips::tips(s, after_sessions));
            if !mention_ranges.is_empty() {
                remap_ranges(&mut mention_ranges, &edits);
            }
            rewritten
        })
    } else {
        None
    };
    let md_src = chip_src.as_deref().unwrap_or(after_sessions);
    let rewritten = session_src.is_some() || chip_src.is_some();

    let mut highlights: Vec<(Vec<Range<usize>>, Highlight)> = Vec::new();
    if !mention_ranges.is_empty() {
        let mention_fill = p.text.alpha(if p.dark { 0.075 } else { 0.065 });
        let mut chip = Highlight::new().bg(mention_fill).fg(ink).pad(2.5).radius(5.0).vpad(1.0);
        if p.forced {
            chip = chip.ring(p.border, 0.5);
        }
        highlights.extend(mention_ranges.into_iter().map(|r| (vec![r], chip.clone())));
    }
    if has_find_hits {
        highlights.extend(
            s.find_markdown_highlights(p, &row_key)
                .into_iter()
                .map(|(rs, hl)| (rs.to_vec(), hl)),
        );
    }

    let style = user_markdown_style(p, ink, width.max(1.0));
    let has_fence = md_src.contains("```") || md_src.contains("~~~");
    let has_code = has_fence || has_indented_code_line(md_src);
    let code_wrap = if has_code { CodeWrap::of(s, &row_key) } else { CodeWrap::default() };
    let copied = if has_code { crate::copied::shared(s) } else { crate::copied::empty() };
    let code_links = md_src.contains('`').then(|| s.code_links(session, md_src, false)).flatten();
    let has_session_refs = !tips.is_empty() || md_src.contains("session-raw:");
    let link_opts = MarkdownLinkOpts {
        check_can_open_session: true,
        instant_external: true,
        session: (!session.is_empty()).then(|| session.to_owned()),
        message: Some(Rc::from(id)),
    };
    let tips = if tips.is_empty() { crate::style::empty_tips() } else { Rc::from(tips) };
    let md = configure_markdown::<S, _>(
        p,
        Markdown::new(md_src).dialect(DIALECT).copy_source(!rewritten),
        MarkdownExtras { style, highlights, copied, tips, has_session_refs, has_fence, code_links, code_wrap, link_opts },
    );
    let media = crate::images::markdown::MdMedia {
        message: Some(Rc::from(id)),
        scope: Some(Rc::from(row_key.as_str())),
        ..crate::images::md_media(s, session)
    };

    let build_el = || {
        let mut text_key = String::with_capacity(5 + id.len());
        text_key.push_str("text-");
        text_key.push_str(id);
        let mut root = crate::images::markdown_pictures::<S>(p, md, media)
            .build(&crate::palette::kit(p))
            .selection_group(false)
            .key(text_key);
        if rewritten {
            let raw: Rc<str> = Rc::from(body);
            root = root.selection_copy(move |sel| {
                (sel.texts().iter().any(rune::SelectedText::is_selected)
                    && sel.texts().iter().all(|t| t.is_whole() || t.is_empty()))
                .then(|| raw.to_string())
            });
        }
        root
    };
    if rune_kit::math::may_have_math(body) {
        rune_kit::math::collect(&row_key, build_el)
    } else {
        build_el()
    }
}
