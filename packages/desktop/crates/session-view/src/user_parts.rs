//! User-bubble inline parts shared across timeline hosts: `@` mention badges and quote cards.

use std::ops::Range;

use opencode_kit::mention::{self, MentionKind};
pub use opencode_kit::mention::{
    BubbleMark, bubble_marks, mention_bubble, mention_kind_of, recorded_mentions, session_link,
    session_of_link, session_of_raw_link, session_raw_link, short_session_id,
};
use opencode_kit::model::{FileComment, PromptComment, Quote};
use opencode_ui::virtual_key::with_u64_key;
use rune::{Color, El, Icon, LinkPaint, PillStyle, Span, TextStyle, Tx, col, el, icon, row, text};

use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::palette::Pal;

/// `attachment-card.css`: 11/14, with room for Inter's descenders where it truncates.
pub const CARD_TITLE: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0).tracking(0.05);
pub const CARD_SUBTITLE: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0).tracking(0.05);

const BUTTON: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
const PREVIEW: usize = 200;
const TOOLTIP: usize = 600;
const BOUNDED: usize = 5;

pub use opencode_ui::style::{OUTLINE_QUOTE, SESSION};

pub static COMMENT: Icon = Icon {
    name: "comment",
    view: 16.0,
    body: r#"<path d="M13.5 2.5H2.5V13.5H4.5L5.5 11.5H13.5V2.5Z" stroke="currentColor" stroke-miterlimit="10" stroke-linecap="square"/>"#,
};

// ---------------------------------------------------------------------------------------------
// Mention badges

/// Leading glyph distinguishing each `@` mention kind inside the calm neutral whisper chip.
pub fn mention_glyph(kind: MentionKind) -> &'static Icon {
    use rune_theme_opencode::icons as ic;
    match kind {
        MentionKind::Image => &ic::OUTLINE_PHOTO,
        MentionKind::File => &ic::FILE_DOCUMENT,
        MentionKind::Agent => &ic::OUTLINE_BRAIN,
        MentionKind::Directory => &ic::FOLDER,
        MentionKind::Skill => &ic::POST_SKILL,
        MentionKind::Session => &SESSION,
        MentionKind::Catalog(target) => match target.as_ref() {
            mention::CatalogRef::Project { .. } => &ic::FOLDER,
            mention::CatalogRef::Model { provider, id, .. } | mention::CatalogRef::Subagent { provider, id, .. } => {
                opencode_ui::provider_mark::icon_for(provider, None, Some(id)).unwrap_or(&opencode_ui::provider_mark::CUSTOM)
            }
        },
    }
}

/// A mention's badge: one calm neutral whisper chip (`p.text` at 7.5% dark / 6.5% light) with a
/// leading kind glyph and `margin_x(0.0)` so a leading mention aligns flush with wrapped lines
/// underneath (adding an inset `p.border` edge under forced high-contrast themes).
pub fn mention_style(p: &Pal, kind: MentionKind) -> PillStyle {
    let fill = p.text.alpha(if p.dark { 0.075 } else { 0.065 });
    let style = PillStyle::new()
        .bg(fill)
        .fg(p.text)
        .icon(mention_glyph(kind))
        .radius(5.0)
        .pad_x(4.0)
        .margin_x(0.0);
    if p.forced { style.ring(p.border, 0.5) } else { style }
}


/// Live composer pill look, resolving `attachment:<key>` pills against attached media and pill
/// labels so pasted screenshots and image attachments show the photo glyph while typing.
pub fn composer_pill_style(
    p: &Pal,
    edit: &rune::TextEdit,
    inline: &[opencode_kit::model::Attachment],
    paths: &[opencode_kit::prompt::PathAttachment],
) -> impl Fn(&str) -> PillStyle + 'static {
    use opencode_kit::mention::has_image_ext;
    use opencode_kit::prompt::{inline_attachment_key, path_attachment_key};
    let mut dirs = std::collections::HashSet::new();
    let mut images = std::collections::HashSet::new();
    for f in inline {
        if f.mime.starts_with("image/") || has_image_ext(&f.name) {
            images.insert(inline_attachment_key(f));
        }
    }
    for f in paths {
        if f.mime == opencode_kit::prompt::DIRECTORY_MIME {
            dirs.insert(path_attachment_key(&f.path));
        } else if f.mime.starts_with("image/") || has_image_ext(&f.name) || has_image_ext(&f.path) {
            images.insert(path_attachment_key(&f.path));
        }
    }
    for (r, id) in edit.pills() {
        if let Some(key) = id.strip_prefix("attachment:")
            && !dirs.contains(key)
            && edit.text.get(r).is_some_and(has_image_ext)
        {
            images.insert(key.to_owned());
        }
    }
    let p = *p;
    move |id: &str| {
        let kind = match id.strip_prefix("attachment:") {
            Some(k) if dirs.contains(k) => Some(MentionKind::Directory),
            Some(k) if images.contains(k) => Some(MentionKind::Image),
            _ => mention_kind_of(id),
        };
        kind.map_or_else(PillStyle::new, |k| mention_style(&p, k))
    }
}

/// What resting on a session badge says.
pub fn session_tip(id: &str, title: Option<&str>) -> String {
    match title {
        Some(t) => opencode_i18n::t!("rune.session.mention.openTitled", title = t, id = id),
        None => opencode_i18n::t!("rune.session.mention.open", id = id),
    }
}

pub struct BubblePill {
    pub range: Range<usize>,
    pub style: PillStyle,
    pub image: Option<rune::Pixels>,
    pub help: Option<String>,
}

pub type BubbleBadges = (
    String,
    Vec<BubblePill>,
    Vec<Span>,
    Vec<rune::Link>,
    Vec<Range<usize>>,
);

/// Single-pass ASCII pre-scan of `body` for the exact byte triggers that can produce a mention
/// badge (`@`, `ses_`) or a plain URL link (`http://`, `https://`).
///
/// Every recorded mention in `opencode_kit::mention::recorded_mentions` requires its slice to
/// start with `'@'`, `@session:ses_` and `plain_session_ids` require `"ses_"`, and
/// `crate::tools::plain::urls` requires `"http://"` or `"https://"`. Because all trigger bytes
/// are ASCII (`< 0x80`), they never appear inside multi-byte UTF-8 sequences.
fn scan_body_triggers(body: &str) -> (bool, bool, bool) {
    let b = body.as_bytes();
    let (mut has_at, mut has_ses, mut has_url) = (false, false, false);
    for (i, &byte) in b.iter().enumerate() {
        match byte {
            b'@' => has_at = true,
            b'_' if !has_ses && i >= 3 && &b[i - 3..i] == b"ses" => has_ses = true,
            b':' if !has_url
                && b.get(i + 1..i + 3) == Some(b"//")
                && ((i >= 4 && &b[i - 4..i] == b"http") || (i >= 5 && &b[i - 5..i] == b"https")) =>
            {
                has_url = true;
            }
            _ => {}
        }
        if has_at && has_ses && has_url {
            break;
        }
    }
    (has_at, has_ses, has_url)
}

mod ops {
    use crate::TimelineHost;
    use crate::session_chips::SessionRef;

    pub(super) trait BubbleBadgeOps: 'static {
        fn session_ref(&self, id: &str) -> Option<SessionRef>;
        fn session_title(&self, id: &str) -> Option<String>;
        fn can_open_session(&self) -> bool;
        fn project_image(&self, directory: &str, dark: bool) -> Option<rune::Pixels>;
        fn has_chip_preview(&self) -> bool;
        fn reply_link_help(&self, url: &str) -> Option<String>;
    }

    const _: Option<&dyn BubbleBadgeOps> = None;

    impl<S: TimelineHost> BubbleBadgeOps for S {
        fn session_ref(&self, id: &str) -> Option<SessionRef> {
            <S as TimelineHost>::session_ref(self, id)
        }

        fn session_title(&self, id: &str) -> Option<String> {
            <S as TimelineHost>::session_title(self, id)
        }

        fn project_image(&self, directory: &str, dark: bool) -> Option<rune::Pixels> {
            self.mention_project_image(directory, dark)
        }

        fn can_open_session(&self) -> bool {
            <S as TimelineHost>::can_open_session(self)
        }

        fn has_chip_preview(&self) -> bool {
            <S as TimelineHost>::HAS_CHIP_PREVIEW
        }

        fn reply_link_help(&self, url: &str) -> Option<String> {
            <S as TimelineHost>::reply_link_help(url)
        }
    }
}

/// Message `id`'s bubble text, mention badges, and linkified plain URLs: pills styled by kind (a
/// session's with its icon), 40%-opacity underline spans for plain http(s) URLs outside mention
/// badges, pressable links in text order (session badges when the host can open them, plus plain
/// URLs matching `packages/session-ui/src/message/message-content.tsx` `CurrentHighlightedText`
/// and `packages/session-ui/src/components/message-part.css:195-213`), and LTR path ranges.
#[inline]
pub fn bubble_badges<S: TimelineHost>(s: &S, p: &Pal, id: &str, body: &str, ink: Color) -> BubbleBadges {
    bubble_badges_inner(s, p, id, body, ink)
}

#[inline(never)]
fn bubble_badges_inner(s: &dyn ops::BubbleBadgeOps, p: &Pal, id: &str, body: &str, ink: Color) -> BubbleBadges {
    let (has_at, has_ses, has_url) = scan_body_triggers(body);
    if !has_at && !has_ses && !has_url {
        return (body.to_owned(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    }
    let mentions = if has_at { Some(mention::user_mentions(id)) } else { None };
    let mentions_slice = mentions.as_deref().unwrap_or(&[]);
    let (text, marks) = if !mentions_slice.is_empty() || has_ses {
        let title = |sid: &str| s.session_ref(sid).map(|r| r.title).filter(|t| !t.trim().is_empty()).or_else(|| s.session_title(sid));
        bubble_marks(body, mentions_slice, title)
    } else {
        (body.to_owned(), Vec::new())
    };
    if marks.is_empty() && !has_url {
        return (text, Vec::new(), Vec::new(), Vec::new(), Vec::new());
    }
    let mut links: Vec<(usize, rune::Link)> = marks
        .iter()
        .filter(|_| s.can_open_session())
        .filter_map(|m| {
            let sid = m.session.as_deref()?;
            let mut link = rune::Link::new(m.range.clone(), session_link(sid)).role("button");
            if !s.has_chip_preview() {
                link = link.help(session_tip(sid, m.title.as_deref()));
            }
            Some((m.range.start, link))
        })
        .collect();
    let mut spans = Vec::new();
    if has_url {
        for r in crate::tools::plain::urls(&text) {
            if marks.iter().any(|m| m.range.start < r.end && r.start < m.range.end) {
                continue;
            }
            let url = &text[r.clone()];
            let start = r.start;
            let (span, link) = plain_url_item(r, url, ink, s.reply_link_help(url));
            spans.push(span);
            links.push((start, link));
        }
    }
    if links.len() > 1 {
        links.sort_by_key(|(start, _)| *start);
    }
    let links = links.into_iter().map(|(_, link)| link).collect();
    let paths = marks
        .iter()
        .filter(|m| matches!(m.kind, MentionKind::File | MentionKind::Image | MentionKind::Directory))
        .map(|m| m.range.clone())
        .collect();
    let pills = marks
        .into_iter()
        .map(|m| {
            let (image, help) = match &m.kind {
                MentionKind::Catalog(target) => {
                    let image = match target.as_ref() {
                        mention::CatalogRef::Project { directory, .. } => s.project_image(directory, p.dark),
                        _ => None,
                    };
                    (image, Some(target.expansion()))
                }
                _ => (None, None),
            };
            BubblePill { range: m.range, style: mention_style(p, m.kind).fg(ink), image, help }
        })
        .collect();
    (text, pills, spans, links, paths)
}

fn plain_url_item(r: Range<usize>, url: &str, ink: Color, help: Option<String>) -> (Span, rune::Link) {
    let span = Span::new(r.start, r.end).underline(ink.alpha(0.4));
    (span, rune::Link::new(r, url).hover(LinkPaint::new().underline(ink)).help(help.unwrap_or_else(|| url.to_owned())))
}

/// Plain http(s) URL spans and links for `display` without `@mention` or `ses_` rewriting
/// (preserving raw-text `Find` offsets), skipping a trailing URL cut mid-token in `body`.
pub(crate) fn plain_url_badges(display: &str, body: &str, ink: Color, help: fn(&str) -> Option<String>) -> BubbleBadges {
    let (mut spans, mut links) = (Vec::new(), Vec::new());
    let cut = body.get(display.len()..).is_some_and(|rest| rest.starts_with(|c: char| !c.is_whitespace()));
    for r in crate::tools::plain::urls(display) {
        if cut && display[r.end..].bytes().all(|b| b",.;:!?)]".contains(&b)) { continue; }
        let url = &display[r.clone()];
        let (span, link) = plain_url_item(r, url, ink, help(url));
        spans.push(span);
        links.push(link);
    }
    (display.to_owned(), Vec::new(), spans, links, Vec::new())
}

// ---------------------------------------------------------------------------------------------
// Quote cards

pub fn quote_preview(text: &str) -> String {
    crate::tools::plain::one_line(&text.chars().take(PREVIEW).collect::<String>())
}


fn tooltip(q: &Quote) -> String {
    let text: String = if q.text.chars().count() > TOOLTIP { format!("{}…", q.text.chars().take(TOOLTIP).collect::<String>()) } else { q.text.clone() };
    match q.comment() {
        Some(c) => format!("{c}\n\n{text}"),
        None => text,
    }
}

/// A comment's two-line card (`CommentCard`): a quote's, or a file comment's, whose title is
/// the comment over the file's icon and its name with the lines (`format.ts:3`).
pub fn comment_card(p: &Pal, c: &PromptComment, hint: bool, active: bool, wide: bool) -> El {
    match c {
        PromptComment::Quote(q) => quote_card(p, q, hint, active, wide),
        PromptComment::File(f) => file_card(p, f, active, wide),
        PromptComment::Note(n) => note_card(p, n, active, wide),
    }
}

/// A note an MCP app left on a prompt: `label` names its server, `title` is set when the app
/// sent the message, and `subtitle` summarizes the context it carried.
pub(crate) fn is_app_note(n: &opencode_kit::model::NoteComment) -> bool {
    n.origin == "mcp-app" && n.comment.trim().is_empty()
}

/// An app note's source and its context summary.
pub(crate) fn app_note_parts(n: &opencode_kit::model::NoteComment) -> (&str, Option<&str>) {
    fn filled(s: &Option<String>) -> Option<&str> {
        s.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
    (filled(&n.title).unwrap_or(&n.label), filled(&n.subtitle))
}
/// A note's two-line card (`packages/session-ui/src/message/comment-card.tsx:57-88,140-147`,
/// `opencode#67505`): when commented, shows the comment over the note's `title` (selector) or
/// `label`; when uncommented, shows `title` (selector) or `label` over `subtitle` or `label`.
fn note_card(p: &Pal, n: &opencode_kit::model::NoteComment, active: bool, wide: bool) -> El {
    let comment = n.comment.trim();
    let app = is_app_note(n);
    let (title_trimmed, subtitle_trimmed) = if app {
        let (source, detail) = app_note_parts(n);
        (Some(detail.unwrap_or(source)), Some(source))
    } else {
        (
            n.title.as_deref().map(str::trim).filter(|t| !t.is_empty()),
            n.subtitle.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        )
    };
    let heading_raw = if comment.is_empty() {
        title_trimmed.unwrap_or(&n.label)
    } else {
        comment
    };
    let detail = if comment.is_empty() {
        subtitle_trimmed.unwrap_or(&n.label)
    } else {
        title_trimmed.unwrap_or(&n.label)
    };
    let glyph = match n.icon.as_deref() {
        _ if app => &rune_theme_opencode::icons::CUBE,
        Some("select-element") => &rune_theme_opencode::icons::SELECT_ELEMENT,
        _ => &rune_theme_opencode::icons::GLOBE,
    };
    let title = text(crate::tools::plain::one_line(heading_raw)).key("title").font(CARD_TITLE).color(p.text).truncate().w_full();
    let subtitle = row()
        .key("subtitle")
        .w_full()
        .h(16.0)
        .gap(4.0)
        .center_y()
        .min_w(0.0)
        .child(icon(glyph, 12.0).color(p.muted))
        .child(text(detail.to_owned()).font(CARD_SUBTITLE).color(p.muted).dir(rune::Direction::Ltr).truncate());
    let tip = if !detail.is_empty() && detail != heading_raw {
        format!("{heading_raw}\n{detail}")
    } else {
        heading_raw.to_owned()
    };
    comment_card_frame(p, active, wide, title, subtitle).help(tip).help_above()
}

fn comment_card_frame(p: &Pal, active: bool, wide: bool, title: El, subtitle: El) -> El {
    let glass = opencode_ui::glass::is_active();
    let fill = if glass {
        if active { p.row_active } else { p.hover }
    } else if p.dark {
        p.hover
    } else {
        p.bg_base
    };
    let ring = if active && glass {
        rune::Shadow { spread: 1.0, color: p.q.border_strong, inset: true, ..rune::Shadow::default() }
    } else {
        Pal::ring_in(if active { p.q.border_strong } else { p.border })
    };
    let c = col()
        .key("card")
        .padding(8.0)
        .gap(6.0)
        .radius(6.0)
        .fill(fill)
        .box_shadow(ring)
        .child(title)
        .child(subtitle);
    if wide { c.w_full() } else { c.w(160.0) }
}

/// `getFilenameTruncated`: a name over `max` characters keeps its extension after an ellipsis.
pub fn filename_truncated(path: &str, max: usize) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= max {
        return name.to_owned();
    }
    let dot = name.rfind('.').filter(|&d| d > 0).map(|d| name[..d].chars().count());
    let extension: String = dot.map_or_else(String::new, |d| chars[d..].iter().collect());
    let available = max as i64 - extension.chars().count() as i64 - 1;
    if available <= 0 {
        return chars[..max - 1].iter().collect::<String>() + "…";
    }
    chars[..available as usize].iter().collect::<String>() + "…" + &extension
}

fn file_card(p: &Pal, f: &FileComment, active: bool, wide: bool) -> El {
    let title = text(crate::tools::plain::one_line(&f.comment)).key("title").font(CARD_TITLE).color(p.text).truncate().w_full();
    let subtitle = row()
        .key("subtitle")
        .w_full()
        // `attachment-card-subtitle` is 16 tall: its 14 px line with the 12 px icon inline.
        .h(16.0)
        .gap(4.0)
        .center_y()
        .min_w(0.0)
        .child(icon(rune_theme_opencode::file_icons::file(&f.path), 12.0).color(p.text))
        .child(rune::el::text_fmt(format_args!("{}{}", filename_truncated(&f.path, 14), f.lines_label())).font(CARD_SUBTITLE).color(p.muted).truncate());
    comment_card_frame(p, active, wide, title, subtitle).help(f.comment.clone()).help_above()
}

/// The icon of the source a quote came from (`source.icon`, an icon name of Desktop's). Ours
/// knows the terminal's and file's by name; a quote from the conversation, or from a source whose
/// icon ours doesn't have, has none.
pub fn source_glyph(q: &Quote) -> Option<&'static Icon> {
    match q.source_icon() {
        Some("terminal") => Some(&rune_theme_opencode::icons::TERMINAL),
        Some("file") => Some(&rune_theme_opencode::icons::FILE_DOCUMENT),
        _ => None,
    }
}

/// A quote's two-line card.
pub fn quote_card(p: &Pal, q: &Quote, hint: bool, active: bool, wide: bool) -> El {
    let comment = q.comment();
    let quote = quote_preview(&q.text);
    let title = comment.map_or_else(|| quote.clone(), crate::tools::plain::one_line);
    // A quote from outside the timeline names its source (`comment-card.tsx:135-137`): the
    // source's icon in place of the quote glyph, and its label while there's no comment.
    let glyph: &Icon = source_glyph(q).unwrap_or(&OUTLINE_QUOTE);
    let label = if comment.is_some() { quote } else { q.source_label().unwrap_or(opencode_i18n::t!("ui.commentCard.quote")).to_owned() };
    // The quoted text starts as it is, whatever its first letter: official's card draws it as
    // plain text (`packages/session-ui/src/message/attachment-card.css`,
    // `attachment-card-title`; `comment-card.tsx:54`), with nothing over its start.
    let mut title = text(title).key("title").font(CARD_TITLE).color(p.text).truncate().w_full();
    let tip = tooltip(q);
    if comment.is_none() {
        title = title.help_when_truncated(tip.clone());
    }
    // `attachment-card-subtitle` is 16 tall, as on a file's card.
    let line = |key: &str, glyph, label: String, color| {
        row().key(key).w_full().h(16.0).gap(4.0).center_y().min_w(0.0)
            .child(icon(glyph, 12.0).color(color))
            .child(text(label).font(CARD_SUBTITLE).color(color).truncate())
    };
    let mut subtitle = el().key("subtitle").w_full().h(16.0);
    if hint {
        let edit = if comment.is_some() { opencode_i18n::t!("ui.commentCard.editComment") } else { opencode_i18n::t!("ui.commentCard.addComment") };
        subtitle = if crate::style::hover_none() && comment.is_none() {
            subtitle.child(line("comment-line", &COMMENT, edit.to_owned(), p.text))
        } else {
            subtitle.child(line("quote-line", glyph, label, p.muted).group_opacity(1.0, 0.0))
                .child(line("comment-line", &COMMENT, edit.to_owned(), p.text).absolute(0.0, 0.0).group_opacity(0.0, 1.0))
        };
    } else {
        subtitle = subtitle.child(line("quote-line", glyph, label, p.muted));
    }
    let c = comment_card_frame(p, active, wide, title, subtitle);
    if comment.is_some() && !active { c.help(tip) } else { c }
}

/// A sent prompt's comment cards (`UserMessageComments`), when it has any; under its words. Where
/// the host shows quotes inline (`TimelineHost::inline_quotes`), those instead.
pub fn quotes_on_message<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, body: &str, pending: bool) -> Option<El> {
    if s.inline_quotes() {
        return crate::user_quotes::view(s, p, session, id, pending);
    }
    let quotes = opencode_kit::model::user_comments(id);
    if quotes.is_empty() {
        return None;
    }
    let bounded = !body.trim().is_empty();
    let open = !bounded || s.quote_more_open(id) || quotes.len() <= BOUNDED;
    let shown = if open { &quotes[..] } else { &quotes[..BOUNDED] };
    let mut c = col().key("quotes").w_full().gap(8.0);
    c = if bounded { c.max_w(318.0).mt(8.0) } else { c.max_w(320.0) };
    for (i, q) in shown.iter().enumerate() {
        c = c.child(with_u64_key("quote-", i as u64, |k| comment_card(p, q, false, false, true).key(k)));
    }
    if !open {
        let id = id.to_owned();
        c = c.child(
            row()
                .key("show-more")
                .role("button")
                .label_static(opencode_i18n::t!("ui.common.showMore"))
                .h(24.0)
                .px(9.0)
                .center_y()
                .radius(4.0)
                .focus_inset(p)
                .hover(p.hover)
                .press(p.pressed)
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    s.open_quote_more(id.clone());
                })
                .child(text(opencode_i18n::t!("ui.common.showMore")).font(BUTTON).color(p.muted)),
        );
    }
    Some(c)
}
