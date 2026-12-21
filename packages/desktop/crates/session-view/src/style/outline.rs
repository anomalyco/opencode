//! Non-generic reasoning-row and Markdown builder helpers outlined from [`super`].

use std::collections::HashMap;
use std::rc::Rc;

use rune::{El, col, el, row, text};
use rune_kit::Markdown;

use super::{
    CODE_LINK, CodeLinks, HOVER_FADE, TRIGGER_INSET, ThoughtPart, UI, arrow, content_w, hover_none,
    markdown_style, mix_table_fmt_epoch,
    reasoning::{THOUGHT, thought_font, thought_height_hint_streaming},
    thought_height_hint,
};
use crate::focus::FocusExt;
use crate::palette::Pal;

pub(super) struct ReasoningHeaderMeta {
    pub(super) has_details: bool,
    pub(super) label: String,
    pub(super) word: &'static str,
    pub(super) heading_drum: Option<(String, String)>,
    pub(super) tooltip: Option<String>,
    pub(super) hint: f32,
}

#[inline(never)]
pub(super) fn reasoning_header_meta(
    parts: &[ThoughtPart<'_>],
    secs: Option<i64>,
    streaming: bool,
    open: bool,
) -> ReasoningHeaderMeta {
    let has_details = parts.iter().any(|part| !part.body.is_blank());
    let open = open && has_details;
    let thinking_word = opencode_i18n::t!("ui.sessionTurn.status.thinking");
    let thought_word = opencode_i18n::t!("ui.message.thought");
    let raw_heading = parts.iter().rev().find_map(|part| part.body.heading());
    let heading = (!open).then_some(raw_heading.as_deref()).flatten();
    let settled_secs = (!streaming).then_some(secs).flatten().filter(|&n| n > 0);
    let duration = settled_secs.map(|n| crate::turns::elapsed(n * 1000));
    let long_duration = settled_secs.is_some_and(|n| n >= 10);
    let label = match (streaming, heading, duration.as_deref()) {
        (true, Some(head), _) => format!("{thinking_word} {head}"),
        (true, None, _) => thinking_word.to_string(),
        (false, Some(head), Some(took)) => format!("{thought_word} {head} \u{00b7} {took}"),
        (false, Some(head), None) => format!("{thought_word} {head}"),
        (false, None, Some(took)) => format!("{thought_word} {took}"),
        (false, None, None) => thought_word.to_string(),
    };
    let heading_drum = (raw_heading.is_some() || duration.is_some()).then(|| {
        let secondary = match (open, raw_heading.as_deref(), duration.as_deref()) {
            (false, Some(head), Some(took)) if long_duration => format!("{head}\t\u{00b7} {took}"),
            (false, Some(head), _) => head.to_owned(),
            (false, None, Some(took)) if long_duration => format!("\t{took}"),
            (true, _, Some(took)) => format!("\t{took}"),
            _ => String::new(),
        };
        let sec_label = secondary.trim_start_matches('\t').replace('\t', " ");
        (secondary, sec_label)
    });
    let tooltip = (!open)
        .then(|| {
            duration
                .as_ref()
                .map(|took| format!("{thought_word} \u{00b7} {took}"))
        })
        .flatten();
    let hint = if !open {
        0.0
    } else if streaming || parts.iter().any(|part| part.streaming) {
        thought_height_hint_streaming(parts)
    } else {
        thought_height_hint(parts)
    };
    ReasoningHeaderMeta {
        has_details,
        label,
        word: if streaming {
            thinking_word
        } else {
            thought_word
        },
        heading_drum,
        tooltip,
        hint,
    }
}

#[inline(never)]
pub(super) fn reasoning_heading_drum(
    p: &Pal,
    key: &str,
    secondary: String,
    sec_label: String,
    has_details: bool,
    quiet: bool,
) -> El {
    let tnum = UI.features("'tnum' 1");
    let line = UI.line_px();
    let (muted, faint) = (p.muted, p.faint);
    let render_face = move |words: &str, _live: bool| -> El {
        let head_el = |w: &str| {
            let h = text(w.to_owned()).key("a").font(UI).color(muted);
            if quiet {
                h.shrink().min_w(0.0).truncate_fade()
            } else {
                h
            }
        };
        let base = row().key("label").min_w(0.0).h(line).center_y();
        let label = match words.split_once('\t') {
            Some(("", took)) => base.child(text(took.to_owned()).key("a").font(tnum).color(muted)),
            Some((head, tail_dur)) => base
                .gap(6.0)
                .child(head_el(head))
                .child(text(tail_dur.to_owned()).key("b").font(tnum).color(faint)),
            None => base.child(head_el(words)),
        };
        if quiet {
            label.shrink()
        } else {
            label.w_full()
        }
    };
    let measure_face = move |words: &str| -> f32 {
        match words.split_once('\t') {
            Some(("", took)) => rune::text::measure(took, &[], tnum, None).0,
            Some((head, tail_dur)) => {
                rune::text::measure(head, &[], UI, None).0
                    + 6.0
                    + rune::text::measure(tail_dur, &[], tnum, None).0
            }
            None => rune::text::measure(words, &[], UI, None).0,
        }
    };
    let edge_x = if has_details {
        6.0
    } else {
        opencode_ui::roll::EDGE_X
    };
    opencode_ui::drum::Drum::new(format!("heading/{key}"), secondary, UI, p.muted)
        .label(sec_label)
        .lead(6.0)
        .pad_y(TRIGGER_INSET)
        .edge_x(edge_x)
        .shrink(true)
        .reduced(quiet)
        .face(&render_face)
        .measure(&measure_face)
        .build()
        .key("heading")
}

#[inline(never)]
pub(super) fn reasoning_trigger_base(
    label: String,
    streaming: bool,
    quiet: bool,
    title: El,
    heading_el: Option<El>,
    tooltip: Option<String>,
) -> El {
    let mut trigger = row()
        .key("trigger")
        .label(label)
        .busy(streaming)
        .w_full()
        .min_w(0.0)
        .h(28.0)
        .gap(0.0)
        .center_y()
        .radius(4.0);
    if !quiet {
        trigger = trigger
            .animate_layout()
            .animated_changes()
            .motion(opencode_ui::roll::SLIDE);
    }
    trigger = trigger.child(title.key("thought")).children(heading_el);
    if let Some(tip) = tooltip {
        trigger = trigger.help(tip).help_above().help_anchor("thought");
    }
    trigger
}

#[inline(never)]
pub(super) fn reasoning_trigger_details_chrome(p: &Pal, trigger: El, open: bool) -> El {
    let a = el()
        .key("arrow")
        .w(16.0)
        .h(24.0)
        .ml(6.0)
        .width_leads()
        .center()
        .child(arrow(p, open));
    trigger
        .role("button")
        .expanded(open)
        .focus_default(p)
        .hover_group_focus()
        // The triangle fades in under the pointer or keyboard focus (`collapsible.css:26-29`).
        .hover_motion(HOVER_FADE, HOVER_FADE)
        .child(if open || hover_none() {
            a
        } else {
            a.group_opacity(0.0, 1.0)
        })
}

#[inline(never)]
pub(super) fn wrap_reasoning_head(
    p: &Pal,
    trigger: El,
    has_details: bool,
    open_or_closing: bool,
    sticky: f32,
    hold: &str,
    body: Option<El>,
) -> El {
    let mut head = row().key("head").w_full().child(trigger);
    if has_details {
        head = head.fill(p.bg_base);
    }
    let mut head_anchor = None;
    if open_or_closing {
        let soft = rune::Shadow {
            y: 10.0,
            blur: 20.0,
            color: p.bg_base,
            ..Default::default()
        };
        head = head.sticky_top(sticky).stuck_shadow(soft);
        (head_anchor, head) = crate::recall::track_sticky_header(hold, sticky, head);
    }
    col()
        .w_full()
        .children(head_anchor)
        .child(head)
        .children(body)
}

#[inline(never)]
pub(super) fn thought_markdown_style(p: &Pal) -> rune_kit::MarkdownStyle {
    markdown_style(p, p.muted, content_w() - 48.0)
        .body_font(thought_font())
        .heading_font(1, THOUGHT)
        .heading_font(2, THOUGHT)
        .heading_font(3, THOUGHT)
        .heading_font(4, THOUGHT)
}

#[inline(never)]
pub(super) fn finish_reasoning_body(section: El, top_offset: f32, closing: bool) -> El {
    let fade_in =
        rune::Transition::asymmetric(rune::Transition::opacity(), rune::Transition::none())
            .springs(rune::SpringPair::new(
                rune::Spring::new(0.12, 0.0),
                rune::Spring::NONE,
            ));
    let section = if top_offset != 0.0 {
        section.mt(top_offset)
    } else {
        // Keep `TRIGGER_INSET` inside `body_slot`: `reasoning_body` trims the trailing line's
        // own bottom half-leading via `.mb(-trim)`, so the row's external bottom overhang stays
        // constant `TRIGGER_INSET` across Open (streaming and settled), Shutting, and Shut.
        section.pb(TRIGGER_INSET)
    };
    let section = if closing {
        section
    } else {
        section.transition(fade_in).enter_in_instant()
    };
    crate::disclosure::body_slot(section, closing)
}

#[derive(Clone, Copy)]
pub(super) struct LinkHelpFns {
    pub(super) has_chip_preview: bool,
    pub(super) version: fn() -> Option<u64>,
    pub(super) lookup: fn(&str) -> Option<String>,
}

#[inline(never)]
pub(super) fn apply_markdown_link_help(
    mut md: Markdown,
    code_links: Option<&CodeLinks>,
    code_key: Option<u64>,
    tips: Rc<[(String, String)]>,
    host: LinkHelpFns,
) -> Markdown {
    use crate::user_parts::{session_of_link, session_of_raw_link};
    let LinkHelpFns { has_chip_preview, version, lookup } = host;
    if let Some(ver) = version() {
        md = md.link_help_key((code_key, &*tips, ver, opencode_i18n::locale().id()));
    }
    // A verified inline-code path shows its resolved target when workspace suffix search
    // redirected a bare/partial name (or when shadowed by an external path), and `None` when
    // it opens the exact path written. Attacker-authored `opencode-code-path:` Markdown links
    // NEVER suppress their hover URL.
    if code_links.is_none() && tips.is_empty() {
        md.link_help(move |url| {
            if session_of_raw_link(url).is_some()
                || (has_chip_preview && session_of_link(url).is_some())
            {
                None
            } else {
                lookup(url)
            }
        })
    } else {
        let code_help = code_links.map(Rc::clone);
        md.link_help(move |url| {
            if let Some(code) = url.strip_prefix(CODE_LINK)
                && let Some(tip) = code_help.as_ref().and_then(|f| f.get(code))
            {
                return tip.clone();
            }
            if session_of_raw_link(url).is_some()
                || (has_chip_preview && session_of_link(url).is_some())
            {
                return None;
            }
            tips.iter()
                .find(|(l, _)| l == url)
                .map(|(_, t)| t.clone())
                .or_else(|| lookup(url))
        })
    }
}

#[inline(never)]
pub(super) fn apply_markdown_overrides(
    mut md: Markdown,
    wrap_overrides: Option<Rc<HashMap<String, bool>>>,
    wrap_scope: &Rc<str>,
    wrap_default: bool,
    code_index_offset: usize,
    has_session_refs: bool,
    p: &Pal,
) -> Markdown {
    if let Some(overrides) = wrap_overrides {
        let scope = Rc::clone(wrap_scope);
        let mut scoped: Vec<(&str, bool)> = overrides
            .iter()
            .filter_map(|(k, &v)| {
                k.strip_prefix(&*scope)
                    .filter(|r| r.starts_with(':'))
                    .map(|r| (r, v))
            })
            .collect();
        scoped.sort_unstable_by_key(|(k, _)| *k);
        md = md
            .code_wrap_key((wrap_default, code_index_offset, &scoped))
            .code_wrap(move |index, _| {
                overrides
                    .get(&format!("{scope}:{}", index + code_index_offset))
                    .copied()
                    .unwrap_or(wrap_default)
            });
    }
    if has_session_refs {
        let pal = *p;
        md = md.link_style(move |url| crate::session_chips::look(&pal, url));
    }
    md
}

#[inline(never)]
pub(super) fn apply_markdown_code_links(
    md: Markdown,
    p: &Pal,
    code_links: Option<CodeLinks>,
) -> Markdown {
    match code_links {
        Some(found) => md.code_link(p.v2.text_code_path, move |code| {
            found
                .contains_key(code)
                .then(|| format!("{CODE_LINK}{code}"))
        }),
        None => md,
    }
}

pub(super) struct MarkdownBaseSpec<'a> {
    pub(super) raw_src_len: usize,
    pub(super) md_src_len: usize,
    pub(super) streaming: bool,
    pub(super) animate: bool,
    pub(super) rewritten: bool,
    pub(super) stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    pub(super) edit_state: crate::table_fmt::StreamEditState,
    pub(super) split: bool,
    pub(super) prefix: bool,
    pub(super) windowed: bool,
    pub(super) scope: &'a str,
}

#[inline(never)]
pub(super) fn build_markdown_base(spec: MarkdownBaseSpec<'_>) -> Markdown {
    let verified_key = spec
        .stream_key
        .filter(|k| (spec.streaming || spec.split) && !spec.rewritten && k.len == spec.raw_src_len)
        .and_then(|k| match spec.edit_state {
            crate::table_fmt::StreamEditState::Identity => Some(
                rune_kit::markdown::StreamSourceKey::new(k.source_id, k.epoch, spec.md_src_len),
            ),
            crate::table_fmt::StreamEditState::SettledPrefixOnly { edit_epoch } => {
                let epoch = mix_table_fmt_epoch(k.epoch, edit_epoch);
                Some(rune_kit::markdown::StreamSourceKey::new(
                    k.source_id,
                    epoch,
                    spec.md_src_len,
                ))
            }
            crate::table_fmt::StreamEditState::UnsettledOrUncached => None,
        });
    let base = verified_key.map_or_else(
        || Markdown::borrowed().streaming(spec.streaming),
        |key| Markdown::borrowed().streaming(spec.streaming).stream_key(key),
    );
    let base = if !spec.split && !spec.scope.is_empty() {
        base.key(format!("{}-markdown", spec.scope))
    } else if spec.windowed && spec.prefix && !spec.scope.is_empty() {
        base.key(format!("{}-md-prefix", spec.scope))
    } else {
        base
    };
    base.streaming_motion(spec.animate).windowed(spec.windowed)
}

#[inline(never)]
pub(super) fn finish_markdown_el(
    p: &Pal,
    mut md: Markdown,
    md_src: &str,
    animate: bool,
    fade: f32,
    tentative: Option<rune::Direction>,
    favicons_only: Option<Rc<crate::images::markdown::MdStore>>,
) -> El {
    if animate && fade > 0.0 {
        md = md.reveal(fade);
    }
    if let Some(d) = tentative {
        md = md.dir_tentative(d);
    }
    if let Some(favicons) = favicons_only {
        md = md
            .link_favicon_key(favicons.favicon_key())
            .link_favicon(move |url| favicons.favicon(url));
    }
    md.build_str(&crate::palette::kit(p), md_src)
        .selection_group(false)
}

fn find_frontmatter_close(mut cursor: &str) -> Option<&str> {
    while !cursor.is_empty() {
        let (raw, after) = cursor.split_once('\n').unwrap_or((cursor, ""));
        let trimmed = raw.strip_suffix('\r').unwrap_or(raw).trim_end_matches([' ', '\t']);
        if trimmed == "---" || trimmed == "..." {
            return Some(after);
        }
        cursor = after;
    }
    None
}

enum Frontmatter<'a> {
    Done(&'a str),
    Unclosed(&'a str),
}

fn split_yaml_frontmatter(src: &str) -> Frontmatter<'_> {
    let body = src.strip_prefix('\u{feff}').unwrap_or(src);
    let Some((first_raw, rest)) = body.split_once('\n') else {
        return Frontmatter::Done(body);
    };
    let first = first_raw.strip_suffix('\r').unwrap_or(first_raw).trim_end_matches([' ', '\t']);
    if first != "---" {
        return Frontmatter::Done(body);
    }
    match find_frontmatter_close(rest) {
        Some(after) => Frontmatter::Done(after),
        // No closing delimiter: scan as normal Markdown rather than swallowing the reply.
        None => Frontmatter::Unclosed(body),
    }
}

fn min_heading_level_blocks(blocks: &[rune_kit::markdown::Block]) -> u8 {
    use rune_kit::markdown::Block;
    let mut min_level = u8::MAX;
    let mut stack = vec![blocks];
    while let Some(slice) = stack.pop() {
        for block in slice {
            match block {
                Block::Heading(level, _) => {
                    min_level = min_level.min(*level);
                    if min_level <= 1 {
                        return 1;
                    }
                }
                Block::Quote(inner) => stack.push(inner),
                Block::List { items, .. } => {
                    for item in items {
                        stack.push(item);
                    }
                }
                _ => {}
            }
        }
    }
    min_level
}

fn offset_for_min_level(min_level: u8) -> u8 {
    if min_level == u8::MAX { 0 } else { 4u8.saturating_sub(min_level) }
}

fn min_heading_level_cached(src: &str) -> u8 {
    match super::heading::scan_min_heading_level(src) {
        super::heading::HeadingScan::Exact(level) => level,
        super::heading::HeadingScan::Fallback => {
            let blocks = rune_kit::markdown::parse_cached_with(src, super::REPLY_DIALECT);
            min_heading_level_blocks(&blocks)
        }
    }
}

fn min_heading_level_uncached(src: &str) -> u8 {
    match super::heading::scan_min_heading_level(src) {
        super::heading::HeadingScan::Exact(level) => level,
        super::heading::HeadingScan::Fallback => {
            let blocks = rune_kit::markdown::parse_with(src, super::REPLY_DIALECT);
            min_heading_level_blocks(&blocks)
        }
    }
}

const SETTLED_HEADING_SLOTS: usize = 4;

#[derive(Clone, Copy)]
enum SettledHeading {
    Done(u8),
    Unclosed(u8),
}

#[derive(Clone, Copy)]
struct SettledHeadingEntry {
    source_id: u64,
    epoch: u64,
    len: usize,
    value: SettledHeading,
}

struct SettledHeadingCache {
    slots: [Option<SettledHeadingEntry>; SETTLED_HEADING_SLOTS],
    next: usize,
}

impl SettledHeadingCache {
    fn get(&self, key: rune_kit::markdown::StreamSourceKey) -> Option<SettledHeading> {
        self.slots.iter().flatten().find_map(|entry| {
            (entry.source_id == key.source_id && entry.epoch == key.epoch && entry.len == key.len)
                .then_some(entry.value)
        })
    }

    fn insert(&mut self, key: rune_kit::markdown::StreamSourceKey, value: SettledHeading) {
        let entry = SettledHeadingEntry {
            source_id: key.source_id,
            epoch: key.epoch,
            len: key.len,
            value,
        };
        if let Some(slot) = self.slots.iter_mut().find(|slot| {
            slot.is_some_and(|e| e.source_id == key.source_id && e.epoch == key.epoch)
        }) {
            *slot = Some(entry);
            return;
        }
        let idx = self.next;
        self.slots[idx] = Some(entry);
        self.next = (idx + 1) % SETTLED_HEADING_SLOTS;
    }
}

thread_local! {
    static SETTLED_HEADINGS: std::cell::RefCell<SettledHeadingCache> = const {
        std::cell::RefCell::new(SettledHeadingCache {
            slots: [None; SETTLED_HEADING_SLOTS],
            next: 0,
        })
    };
}

fn compute_settled_heading(settled: &str) -> SettledHeading {
    match split_yaml_frontmatter(settled) {
        Frontmatter::Done(body) => SettledHeading::Done(min_heading_level_cached(body)),
        Frontmatter::Unclosed(body) => SettledHeading::Unclosed(min_heading_level_cached(body)),
    }
}

/// Returns the `Markdown::heading_level_offset` (`0..=3`) that maps the shallowest heading
/// emitted by `rune_kit::markdown` (backed by `rune_markdown`) in `src` to `h4` (under the
/// session `h1`, turn `h2`, and reply `h3`), avoiding `h3 -> h5` skips on `##` replies.
/// Scans in a single zero-allocation pass and falls back to `rune_kit::markdown` (shared parse
/// cache for settled replies, uncached while streaming) only on ambiguous block constructs.
pub(crate) fn reply_heading_offset(src: &str, streaming: bool) -> u8 {
    let (Frontmatter::Done(body) | Frontmatter::Unclosed(body)) = split_yaml_frontmatter(src);
    let min_level = if streaming {
        min_heading_level_uncached(body)
    } else {
        min_heading_level_cached(body)
    };
    offset_for_min_level(min_level)
}

/// Like [`reply_heading_offset`] for a split streaming reply (`settled` + `tail`), skipping `tail`
/// when `settled` already contains an `h1` and handling YAML frontmatter opened in `settled` and
/// closed inside `tail`.
pub(crate) fn reply_heading_offset_split(settled: &str, tail: &str) -> u8 {
    reply_heading_offset_split_keyed(settled, tail, None)
}

/// Like [`reply_heading_offset_split`], caching the `settled` prefix outcome in a fixed 4-slot
/// thread-local table keyed by a verified `StreamSourceKey` so steady prefixes are not rescanned
/// on every streamed frame.
pub(crate) fn reply_heading_offset_split_keyed(
    settled: &str,
    tail: &str,
    settled_key: Option<rune_kit::markdown::StreamSourceKey>,
) -> u8 {
    let key = settled_key.filter(|k| k.len == settled.len());
    let settled_state = key
        .and_then(|k| SETTLED_HEADINGS.with_borrow(|cache| cache.get(k)))
        .unwrap_or_else(|| {
            let value = compute_settled_heading(settled);
            if let Some(k) = key {
                SETTLED_HEADINGS.with_borrow_mut(|cache| cache.insert(k, value));
            }
            value
        });
    let settled_min = match settled_state {
        SettledHeading::Done(min) => min,
        SettledHeading::Unclosed(min) => {
            if let Some(after) = find_frontmatter_close(tail) {
                return offset_for_min_level(min_heading_level_uncached(after));
            }
            min
        }
    };
    if settled_min <= 1 {
        return 3;
    }
    offset_for_min_level(settled_min.min(min_heading_level_uncached(tail)))
}

pub(super) struct WrapSplitArgs<'a> {
    pub(super) src: &'a str,
    pub(super) rewritten: Option<String>,
    pub(super) fade: f32,
    pub(super) streaming: bool,
    pub(super) animate: bool,
    pub(super) style: rune_kit::MarkdownStyle,
    pub(super) highlights: &'a [(&'a [std::ops::Range<usize>], rune_kit::Highlight)],
    pub(super) copied: Rc<[String]>,
    pub(super) make_message: &'a mut dyn FnMut() -> Option<Rc<str>>,
    pub(super) make_media: &'a mut dyn FnMut() -> Option<super::MdMedia>,
    pub(super) chips: &'a [(String, String)],
    pub(super) tentative: Option<rune::Direction>,
    pub(super) code_links: Option<CodeLinks>,
    pub(super) code_wrap: super::CodeWrap,
    pub(super) hints: Option<super::MarkdownHints>,
    pub(super) stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    pub(super) split_opts: super::SplitMarkdownOpts,
    pub(super) configure: &'a dyn Fn(&Pal, Markdown, super::MarkdownExtras<'_>, usize) -> Markdown,
    pub(super) pictures: &'a dyn Fn(&Pal, Markdown, super::MdMedia) -> Markdown,
}

#[inline(never)]
pub(super) fn markdown_styled_wrap_split_inner(p: &Pal, a: WrapSplitArgs<'_>) -> El {
    let WrapSplitArgs {
        src, rewritten, fade, streaming, animate, style, highlights, copied,
        make_message, make_media, chips, tentative, code_links, code_wrap, hints,
        stream_key, split_opts, configure, pictures,
    } = a;
    let is_rewritten = rewritten.is_some();
    let raw_src = rewritten.as_deref().unwrap_or(src);
    let hints = if is_rewritten { None } else { hints };
    let table_key = if is_rewritten { None } else { split_opts.table_key };
    let build = |enhanced: &crate::table_fmt::EnhancedView<'_>| -> El {
        let md_src = enhanced.text;
        let has_session_refs = !chips.is_empty()
            || hints.map_or_else(|| md_src.contains("session-raw:"), |h| h.has_ses_raw);
        let remapped_ranges: Vec<Vec<std::ops::Range<usize>>> =
            if !highlights.is_empty() && enhanced.is_edited() {
                highlights
                    .iter()
                    .map(|(rs, _)| {
                        super::normalize_highlight_ranges(rs)
                            .into_iter()
                            .map(|r| enhanced.remap_range(r))
                            .collect()
                    })
                    .collect()
            } else {
                Vec::new()
            };
        let remapped_highlights: Vec<(&[std::ops::Range<usize>], rune_kit::Highlight)> =
            if remapped_ranges.is_empty() {
                Vec::new()
            } else {
                remapped_ranges
                    .iter()
                    .zip(highlights)
                    .map(|(rs, (_, hl))| (rs.as_slice(), hl.clone()))
                    .collect()
            };
        let highlights = if remapped_highlights.is_empty() { highlights } else { remapped_highlights.as_slice() };
        let (has_img, has_link) = hints.map_or((true, true), |h| (h.has_img, h.has_link));
        let media = if has_img || has_link { make_media() } else { None };
        let may_have_any_link = has_img
            || has_link
            || code_links.is_some()
            || md_src.contains("](")
            || md_src.contains('<')
            || md_src.contains("]:");
        let link_opts = super::MarkdownLinkOpts {
            check_can_open_session: false,
            instant_external: false,
            session: None,
            message: if may_have_any_link {
                make_message().or_else(|| media.as_ref().and_then(|m| m.message.clone()))
            } else {
                None
            },
        };
        let has_fence = hints.map_or_else(
            || (md_src.contains("```") || md_src.contains("~~~")) && super::wrap::may_have_mermaid_diagram(md_src),
            |h| h.has_fence && h.has_mermaid,
        );
        let role = split_opts.table_key.map(|key| key.role);
        let split = matches!(
            role,
            Some(crate::table_fmt::StreamRole::Prefix | crate::table_fmt::StreamRole::Tail)
        );
        let base = build_markdown_base(MarkdownBaseSpec {
            raw_src_len: raw_src.len(),
            md_src_len: md_src.len(),
            streaming,
            animate,
            rewritten: is_rewritten,
            stream_key,
            edit_state: enhanced.stream_edit_state(),
            split,
            prefix: matches!(role, Some(crate::table_fmt::StreamRole::Prefix)),
            windowed: split_opts.windowed,
            scope: &code_wrap.scope,
        });
        let code_ok = streaming && !is_rewritten && !enhanced.is_edited();
        let md = configure(
            p,
            base.heading_level_offset(split_opts.heading_level_offset),
            super::MarkdownExtras {
                style,
                highlights,
                copied,
                tips: super::shared_tips(chips),
                has_session_refs,
                may_have_links: may_have_any_link || has_session_refs,
                has_fence,
                code_links,
                code_wrap: code_wrap.bind_stream_slice(code_ok, role, md_src.len()),
                link_opts,
                selectable: true, streaming: streaming || split_opts.reply_streaming, diff_index_offset: split_opts.diff_index_offset, diff_src: md_src,
            },
            split_opts.code_index_offset,
        );
        let (md, favicons_only) = match media {
            Some(m) if has_img => (pictures(p, md, m), None),
            Some(m) if has_link => (md, Some(m.store)),
            _ => (md, None),
        };
        finish_markdown_el(p, md, md_src, animate, fade, tentative, favicons_only)
    };
    if hints.is_some_and(|h| !h.has_pipe) {
        build(&crate::table_fmt::EnhancedView::borrowed(raw_src))
    } else {
        crate::table_fmt::with_enhanced_tables(raw_src, streaming, table_key, build)
    }
}
