//! Markdown rendering, detection, visual line counting, and row memo stamps for user bubbles.
//!
//! Gated behind the `User message Markdown` (`⌘⇧K` › Timeline, default `On`) knob. Plain human
//! messages with no Markdown syntax (`has_markdown == false`, including multi-paragraph prose,
//! bare URLs, `@` mentions, and `<angle>` text) stay on the plain `text(...)` path so they render
//! pixel-identical to plain mode.

mod height;
mod protected;
mod scan;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::mention;
use rune::{Color, El};
use rune_kit::markdown::Dialect;
use rune_kit::{Highlight, Markdown};

pub use height::{visual_height, visual_height_capped};
use protected::protected_spans;
pub(in crate::timeline) use scan::{cache_bytes, rest_trim};
pub(crate) use scan::{
    MAX_USER_MARKDOWN_BYTES, UserMarkdownScan, content_hash, register_rest_hook, scan_prose,
    scan_prose_cached, scan_str, scan_str_with_hash,
};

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

/// Whether `src` contains Markdown block or inline syntax beyond plain paragraphs and bare URLs.
pub fn has_markdown(src: &str) -> bool {
    scan_str(src).has_markdown()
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

/// Whether a user prompt of `len` bytes (`has_markdown`: whether Markdown rendering is active on
/// this frame) renders raw text without `bubble_badges` mention/session rewriting, regardless of
/// whether the prompt is folded or expanded.
#[inline]
pub fn skips_bubble_badges(len: usize, has_markdown: bool) -> bool {
    len > MAX_USER_MARKDOWN_BYTES
        || (!has_markdown && len > super::user_large::LARGE_EXPANDED_PLAIN_BYTES)
}

/// Like [`active_on`], avoiding `ColdStr` decompression on cached settled [`opencode_kit::model::ProseText`].
#[inline]
pub(crate) fn active_on_prose(text: &opencode_kit::model::ProseText) -> bool {
    enabled() && scan_prose(text).has_markdown()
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

#[inline(never)]
fn prepare_mentions(
    id: &str,
    body: &str,
    rewrite_sessions: bool,
    session_ref: &dyn Fn(&str) -> Option<crate::session_chips::SessionRef>,
    session_title: &dyn Fn(&str) -> Option<String>,
) -> PreparedMentions {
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
        let info = session_ref(sid);
        let title = info
            .as_ref()
            .map(|i| i.title.as_str())
            .filter(|t| !t.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| session_title(sid));
        let shown = title
            .as_deref()
            .map(crate::session_chips::short_session_label)
            .unwrap_or_else(|| std::borrow::Cow::Borrowed(short_session_id(sid)));
        let url = session_link(sid);
        out.push_str("[@");
        crate::session_chips::escape_into(&mut out, &shown);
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

/// Bucketed timeline viewport width for `MarkdownStyle::text_width` inside user bubbles with
/// code blocks or table pipes, keeping narrow-pane table and code-overflow sizing accurate
/// without subscribing ordinary bubbles to pane resize drags.
#[inline]
pub(crate) fn block_viewport<S: TimelineHost>(s: &S, session: &str, live: bool) -> f32 {
    let sid = (!session.is_empty()).then_some(session);
    let w = if live {
        crate::genui::table_width_for(s, sid)
    } else {
        crate::genui::block_width_for(s, sid)
    };
    w + crate::style::sides()
}

struct MemoAuxHost<'a> {
    wrap_code_blocks: &'a dyn Fn() -> bool,
    code_wrap_row_stamp: &'a dyn Fn() -> u64,
    copied_stamp: &'a dyn Fn() -> u64,
    code_blocks_version: &'a dyn Fn() -> u64,
    session_dir: &'a dyn Fn() -> Option<&'a str>,
    code_links_version: &'a dyn Fn() -> u64,
    diagram_open_id: &'a dyn Fn() -> Option<u64>,
    media_store: &'a dyn Fn() -> &'a crate::images::MediaStore,
    block_viewport: &'a dyn Fn() -> f32,
}

#[inline(never)]
fn memo_aux_in(
    row_key: &str,
    scan: UserMarkdownScan,
    host: &MemoAuxHost<'_>,
    hidden_diagram: &dyn Fn() -> Option<u64>,
) -> u64 {
    let mut h = DefaultHasher::new();
    if scan.has_code_block() {
        (host.wrap_code_blocks)().hash(&mut h);
        (host.code_wrap_row_stamp)().hash(&mut h);
        (host.copied_stamp)().hash(&mut h);
        (host.code_blocks_version)().hash(&mut h);
    }
    let has_tick = scan.has_tick();
    let has_media = scan.has_media();
    if has_tick || has_media {
        (host.session_dir)().hash(&mut h);
    }
    if has_tick {
        (host.code_links_version)().hash(&mut h);
    }
    if scan.has_mermaid() {
        let open_id = (host.diagram_open_id)();
        let hidden = open_id.and_then(|_| hidden_diagram());
        (crate::diagram::shown_id(), open_id, hidden, rune_kit::mermaid::web_ready_generation())
            .hash(&mut h);
    }
    if has_media {
        let m = (host.media_store)();
        (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str())).hash(&mut h);
    }
    if scan.has_math() {
        super::row_height::math_row_version_tracked(row_key).hash(&mut h);
    }
    if scan.needs_block_width() {
        (host.block_viewport)().to_bits().hash(&mut h);
    }
    h.finish().max(1)
}

#[inline]
fn memo_aux_with<S: TimelineHost>(
    s: &S,
    session: &str,
    row_key: &str,
    scan: UserMarkdownScan,
    hidden_diagram: &dyn Fn() -> Option<u64>,
) -> u64 {
    if !scan.is_active() {
        return 0;
    }
    memo_aux_in(
        row_key,
        scan,
        &MemoAuxHost {
            wrap_code_blocks: &|| s.wrap_code_blocks(),
            code_wrap_row_stamp: &|| s.code_wrap_row_info(row_key).0,
            copied_stamp: &|| crate::copied::stamp(s),
            code_blocks_version: &|| s.code_blocks_version(),
            session_dir: &|| s.session_directory(session),
            code_links_version: &|| s.code_links_version(session),
            diagram_open_id: &|| s.diagrams().open_id(),
            media_store: &|| s.media_store(),
            block_viewport: &|| block_viewport(s, session, scan.has_pipe()),
        },
        hidden_diagram,
    )
}

/// Auxiliary memo stamp for Markdown-specific host state on a user row (`0` for plain rows).
/// Note: callers (`memo_user_row`, `memo_pending_row`) already bail on `"ses_"`.
#[inline]
pub fn memo_aux<S: TimelineHost>(s: &S, session: &str, row_key: &str, body: &str) -> u64 {
    memo_aux_with(s, session, row_key, scan_str(body), &|| s.diagrams().hidden_in(body))
}

#[inline]
pub(crate) fn memo_aux_scan<S: TimelineHost>(
    s: &S,
    session: &str,
    row_key: &str,
    body: &str,
    scan: UserMarkdownScan,
) -> u64 {
    memo_aux_with(s, session, row_key, scan, &|| s.diagrams().hidden_in(body))
}

#[inline]
pub(crate) fn memo_aux_prose<S: TimelineHost>(
    s: &S,
    session: &str,
    row_key: &str,
    text: &opencode_kit::model::ProseText,
    scan: UserMarkdownScan,
) -> u64 {
    memo_aux_with(s, session, row_key, scan, &|| text.with_str(|b| s.diagrams().hidden_in(b)))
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
    view_scanned(s, p, session, id, body, pending, ink, width, scan_str(body), None)
}

type CodeLinks = Rc<std::collections::HashMap<String, Option<String>>>;
type TrackedRewrite = (crate::session_chips::ChipRewrite, Vec<crate::session_chips::RewriteEdit>);

struct ViewScannedArgs<'a> {
    session: &'a str,
    id: &'a str,
    body: &'a str,
    pending: bool,
    ink: Color,
    width: f32,
    scan: UserMarkdownScan,
    find_limit: Option<usize>,
}

mod ops {
    use std::ops::Range;
    use std::rc::Rc;

    use rune_kit::{Highlight, Markdown};

    use super::{CodeLinks, CodeWrap, MarkdownExtras, TrackedRewrite, configure_markdown};
    use crate::TimelineHost;
    use crate::images::markdown::MdMedia;
    use crate::palette::Pal;
    use crate::session_chips::SessionRef;

    pub(super) trait UserMdOps: 'static {
        fn has_find_row_hits(&self, row_key: &str) -> bool;
        fn session_ref(&self, sid: &str) -> Option<SessionRef>;
        fn session_title(&self, sid: &str) -> Option<String>;
        fn project_image(&self, dir: &str, dark: bool) -> Option<rune::Pixels>;
        fn rewrite_tracked_with_tips(&self, src: &str) -> Option<TrackedRewrite>;
        fn find_markdown_highlights(&self, p: &Pal, row_key: &str) -> Vec<(&[Range<usize>], Highlight)>;
        fn code_wrap(&self, row_key: &str) -> CodeWrap;
        fn copied_shared(&self) -> Rc<[String]>;
        fn code_links(&self, session: &str, src: &str) -> Option<CodeLinks>;
        fn configure_markdown(&self, p: &Pal, md: Markdown, extras: MarkdownExtras<'_>) -> Markdown;
        fn md_media(&self, session: &str) -> MdMedia;
        fn markdown_pictures(&self, p: &Pal, md: Markdown, media: MdMedia) -> Markdown;
    }

    const _: Option<&dyn UserMdOps> = None;

    impl<S: TimelineHost> UserMdOps for S {
        fn has_find_row_hits(&self, row_key: &str) -> bool { <S as TimelineHost>::find_row_hits(self, row_key).is_some() }
        fn session_ref(&self, sid: &str) -> Option<SessionRef> { <S as TimelineHost>::session_ref(self, sid) }
        fn project_image(&self, dir: &str, dark: bool) -> Option<rune::Pixels> {
            self.mention_project_image(dir, dark)
        }
        fn session_title(&self, sid: &str) -> Option<String> { <S as TimelineHost>::session_title(self, sid) }
        fn rewrite_tracked_with_tips(&self, src: &str) -> Option<TrackedRewrite> {
            crate::session_chips::rewrite_tracked_with_tips(self, src)
        }
        fn find_markdown_highlights(&self, p: &Pal, row_key: &str) -> Vec<(&[Range<usize>], Highlight)> {
            <S as TimelineHost>::find_markdown_highlights(self, p, row_key)
        }
        fn code_wrap(&self, row_key: &str) -> CodeWrap { CodeWrap::of(self, row_key) }
        fn copied_shared(&self) -> Rc<[String]> { crate::copied::shared(self) }
        fn code_links(&self, session: &str, src: &str) -> Option<CodeLinks> {
            <S as TimelineHost>::code_links(self, session, src, false)
        }
        fn configure_markdown(&self, p: &Pal, md: Markdown, extras: MarkdownExtras<'_>) -> Markdown {
            configure_markdown::<S>(p, md, extras)
        }
        fn md_media(&self, session: &str) -> MdMedia { crate::images::md_media(self, session) }
        fn markdown_pictures(&self, p: &Pal, md: Markdown, media: MdMedia) -> Markdown {
            crate::images::markdown_pictures::<S>(p, md, media)
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn view_scanned<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    id: &str,
    body: &str,
    pending: bool,
    ink: Color,
    width: f32,
    scan: UserMarkdownScan,
    find_limit: Option<usize>,
) -> El {
    view_scanned_inner(s, p, ViewScannedArgs { session, id, body, pending, ink, width, scan, find_limit })
}

#[inline(never)]
fn view_scanned_inner(s: &dyn ops::UserMdOps, p: &Pal, a: ViewScannedArgs<'_>) -> El {
    let ViewScannedArgs { session, id, body, pending, ink, width, scan, find_limit } = a;
    let mut row_key = String::with_capacity(2 + id.len());
    row_key.push_str("u-");
    row_key.push_str(id);
    let find_highlights = if !pending && s.has_find_row_hits(&row_key) {
        let mut hits = s.find_markdown_highlights(p, &row_key);
        if let Some(limit) = find_limit {
            hits.retain(|(ranges, _)| !ranges.is_empty() && ranges.iter().all(|r| r.end <= limit));
        }
        hits
    } else {
        Vec::new()
    };
    let has_find_hits = !find_highlights.is_empty();
    let PreparedMentions { ranges: mut mention_ranges, rewritten: session_src, mut tips } =
        prepare_mentions(id, body, !has_find_hits, &|sid| s.session_ref(sid), &|sid| s.session_title(sid));
    let after_sessions = session_src.as_deref().unwrap_or(body);
    let chip_src = if !has_find_hits {
        s.rewrite_tracked_with_tips(after_sessions).map(|(chips, edits)| {
            tips.extend(chips.tips);
            if !mention_ranges.is_empty() {
                remap_ranges(&mut mention_ranges, &edits);
            }
            (chips.text, chips.added)
        })
    } else {
        None
    };
    let (md_src, chip_added) = match &chip_src {
        Some((t, added)) => (t.as_str(), Some(*added)),
        None => (after_sessions, None),
    };
    let rewritten = session_src.is_some() || chip_src.is_some();

    let mut highlights: Vec<(&[Range<usize>], Highlight)> = Vec::new();
    if !mention_ranges.is_empty() {
        let mention_fill = p.text.alpha(if p.dark { 0.075 } else { 0.065 });
        let mut chip = Highlight::new().bg(mention_fill).fg(ink).pad(2.5).radius(5.0).vpad(1.0);
        if p.forced {
            chip = chip.ring(p.border, 0.5);
        }
        highlights.extend(mention_ranges.iter().map(|r| (std::slice::from_ref(r), chip.clone())));
    }
    if !find_highlights.is_empty() {
        highlights.extend(find_highlights);
    }

    let style = user_markdown_style(p, ink, width.max(1.0));
    let has_fence = scan.has_fence();
    let has_code = scan.has_code_block();
    let code_wrap = if has_code { s.code_wrap(&row_key) } else { CodeWrap::default() };
    let copied = if has_code { s.copied_shared() } else { crate::copied::empty() };
    let has_tick = scan.has_tick()
        || chip_added.is_some_and(|a| a.has_tick)
        || (session_src.is_some() && md_src.contains('`'));
    let code_links = has_tick.then(|| s.code_links(session, md_src)).flatten();
    let has_session_refs = !tips.is_empty()
        || chip_added.is_some_and(|a| a.has_raw)
        || md_src.contains("session-raw:");
    let link_opts = MarkdownLinkOpts {
        check_can_open_session: true,
        instant_external: true,
        session: (!session.is_empty()).then(|| session.to_owned()),
        message: Some(Rc::from(id)),
    };
    let tips = if tips.is_empty() { crate::style::empty_tips() } else { Rc::from(tips) };
    let md = s.configure_markdown(
        p,
        Markdown::borrowed().dialect(DIALECT).copy_source(!rewritten),
        MarkdownExtras { style, highlights: &highlights, copied, tips, has_session_refs, may_have_links: true, has_fence, code_links, code_wrap, link_opts, selectable: true, streaming: false, diff_index_offset: 0, diff_src: md_src },
    );
    let md = catalog_pills(s, md, p, id, body, ink);
    let media = crate::images::markdown::MdMedia {
        message: Some(Rc::from(id)),
        scope: Some(Rc::from(row_key.as_str())),
        ..s.md_media(session)
    };

    let build_el = || {
        let mut text_key = String::with_capacity(5 + id.len());
        text_key.push_str("text-");
        text_key.push_str(id);
        let mut root = s.markdown_pictures(p, md, media)
            .build_str(&crate::palette::kit(p), md_src)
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
    if scan.has_math() {
        rune_kit::math::collect(&row_key, build_el)
    } else {
        build_el()
    }
}

// Markdown invokes this hook with rendered paragraphs, without source offsets.
// Only substitute when every occurrence belongs to a picked pill; literal text
// that happens to match a reference must not become a chip.
fn catalog_pills(s: &dyn ops::UserMdOps, md: Markdown, p: &Pal, id: &str, body: &str, ink: Color) -> Markdown {
    use mention::{CatalogRef, MentionKind};
    use rune::{InlineAlign, InlineBox, text};
    use rune_kit::{InlineBoxItem, InlineDecorations};

    let mentions = mention::user_mentions(id);
    let mut pills = Vec::new();
    for m in recorded_mentions(body, &mentions) {
        let MentionKind::Catalog(target) = &m.kind else { continue };
        let raw = &body[m.range.clone()];
        if pills.iter().any(|(token, _, _, _, _)| token == raw)
            || body.matches(raw).count() != mentions.iter().filter(|b| b.kind == m.kind).count()
        {
            continue;
        }
        let image = match target.as_ref() {
            CatalogRef::Project { directory, .. } => s.project_image(directory, p.dark),
            _ => None,
        };
        let style = crate::user_parts::mention_style(p, m.kind.clone()).fg(ink);
        pills.push((raw.to_string(), target.name().to_owned(), style, image, target.expansion()));
    }
    if pills.is_empty() { return md; }
    md.on_inline_text(move |ctx, content| {
        let mut out = InlineDecorations::new();
        for (token, label, style, image, tip) in &pills {
            for (start, _) in content.match_indices(token) {
                let range = start..start + token.len();
                if !ctx.is_plain(range.clone()) { continue; }
                let (w, h) = rune::text::measure(label, &[], ctx.font(), None);
                let slot = InlineBox::new(w.ceil() + 26.0, h).align(InlineAlign::TextCenter);
                let chip = text(label.as_str()).font(ctx.font()).color(ink).help(tip.clone()).help_above();
                let chip = match image {
                    Some(image) => chip.pill_with_image(0..label.len(), *style, image.clone()),
                    None => chip.pill(0..label.len(), *style),
                };
                out.push_inline_box(InlineBoxItem::replace(range, slot, chip).copy_replaced(true));
            }
        }
        out
    })
}
