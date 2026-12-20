//! Code-block wrapping state, hover toolbar cards, and shared Markdown style/scope caches.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;
use std::rc::Rc;

use opencode_kit::model::{Message, Part, ProseText, SharedStr, Transcript};
use rune::{El, Tx, col, el, icon, row};
use rune_kit::MarkdownStyle;
use rune_theme_opencode::icons as ic;

use super::{CODE, HOVER_FADE, content_w, hover_none, sides};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;

const SCOPE_CACHE_LEN: usize = 4;
const STYLE_CACHE_LEN: usize = 4;
const OVERRIDES_CACHE_LEN: usize = 8;
const CODE_COPY_PREFIX: &str = "code-copy-";
const CODE_COPY_KEY_LEN: usize = CODE_COPY_PREFIX.len() + 16;

struct StyleCacheEntry {
    key: (u64, u64),
    style: Rc<MarkdownStyle>,
}

struct OverridesCacheEntry {
    scope: Rc<str>,
    row_stamp: u64,
    has_unwrap: bool,
    map_len: usize,
    map_ptr: usize,
    overrides: Option<Rc<HashMap<String, bool>>>,
}

struct OverridesCache {
    slots: [Option<OverridesCacheEntry>; OVERRIDES_CACHE_LEN],
    next: usize,
}

struct ActiveCodeSource {
    scope: Rc<str>,
    source: CodeSourceRef,
}

thread_local! {
    static EMPTY_SCOPE: Rc<str> = Rc::from("");
    static SCOPE_CACHE: RefCell<[Option<Rc<str>>; SCOPE_CACHE_LEN]> =
        const { RefCell::new([const { None }; SCOPE_CACHE_LEN]) };
    static SCOPE_NEXT: Cell<usize> = const { Cell::new(0) };
    static STYLE_CACHE: RefCell<[Option<StyleCacheEntry>; STYLE_CACHE_LEN]> =
        const { RefCell::new([const { None }; STYLE_CACHE_LEN]) };
    static STYLE_NEXT: Cell<usize> = const { Cell::new(0) };
    static OVERRIDES_CACHE: RefCell<OverridesCache> = const {
        RefCell::new(OverridesCache {
            slots: [const { None }; OVERRIDES_CACHE_LEN],
            next: 0,
        })
    };
    static OVERRIDES_REST_HOOK: Cell<bool> = const { Cell::new(false) };
    static ACTIVE_SOURCE: RefCell<Option<ActiveCodeSource>> = const { RefCell::new(None) };
}

#[inline]
fn empty_scope() -> Rc<str> {
    EMPTY_SCOPE.with(Rc::clone)
}

/// Reuses the `Rc<str>` allocation for hot streaming `TurnText` row scopes rebuilt at 10-60 Hz.
fn intern_scope(scope: &str) -> Rc<str> {
    if scope.is_empty() {
        return empty_scope();
    }
    SCOPE_CACHE.with_borrow_mut(|slots| {
        if let Some(hit) = slots.iter().flatten().find(|s| s.as_ref() == scope) {
            return Rc::clone(hit);
        }
        let rc: Rc<str> = Rc::from(scope);
        let idx = SCOPE_NEXT.get();
        slots[idx] = Some(Rc::clone(&rc));
        SCOPE_NEXT.set((idx + 1) % SCOPE_CACHE_LEN);
        rc
    })
}

/// Identifies the exact assistant text slice backing a streaming reply so `code_card` can resolve
/// an open fenced block's text lazily on press instead of cloning the growing buffer every frame.
/// Pinned to the part's [`opencode_kit::model::TextAppendProof`] epoch so any non-append rewrite
/// between render and press is rejected instead of copying replaced text.
#[derive(Clone)]
pub(crate) struct CodeSourceRef {
    session: SharedStr,
    message: SharedStr,
    part: usize,
    start: usize,
    end: usize,
    append_epoch: NonZeroU64,
}

#[inline(never)]
fn code_source_from_transcript(
    t: &Transcript, session: &str, message: &str, part: usize, len: usize, expected_epoch: u64,
) -> Option<CodeSourceRef> {
    let (epoch, text) = assistant_part(t, message, part)?;
    (epoch.get() == expected_epoch && text.len() >= len).then(|| CodeSourceRef {
        session: SharedStr::new(session),
        message: SharedStr::new(message),
        part,
        start: 0,
        end: len,
        append_epoch: epoch,
    })
}

impl CodeSourceRef {
    /// Captures a lazy slice reference only when `(session, message, part)` still holds a live
    /// `TextAppendProof` matching `expected_epoch` and covers at least `len` bytes.
    #[inline]
    pub(crate) fn for_part<S: TimelineHost>(
        s: &S, session: &str, message: &str, part: usize, len: usize, expected_epoch: u64,
    ) -> Option<Self> {
        s.with_transcript(session, |t| code_source_from_transcript(t, session, message, part, len, expected_epoch)).flatten()
    }

    pub(super) fn frame_key(&self) -> u64 {
        let mut h = DefaultHasher::new();
        (
            self.session.as_str(),
            self.message.as_str(),
            self.part,
            self.start,
            self.append_epoch,
        )
            .hash(&mut h);
        h.finish()
    }
}

fn assistant_part<'a>(
    t: &'a Transcript,
    message: &str,
    part: usize,
) -> Option<(NonZeroU64, &'a ProseText)> {
    let (mi, Message::Assistant(a)) = t
        .messages
        .iter()
        .enumerate()
        .rev()
        .find(|(_, m)| m.id() == message)?
    else {
        return None;
    };
    let proof = t.text_append_proof(mi, part)?;
    let Part::Text { text } = a.parts.get(part)? else {
        return None;
    };
    Some((proof.epoch, text))
}

/// Scopes `source` to `CodeWrap::of(_, scope)` calls on this thread for the duration of `f`
/// (used around `stream_prefix::try_render_split`), restoring any prior value on drop.
/// Passing `None` installs `None` so a nested call cannot inherit an outer scope's source.
pub(crate) fn with_code_source<R>(
    scope: &str,
    source: Option<CodeSourceRef>,
    f: impl FnOnce() -> R,
) -> R {
    struct Guard(Option<Option<ActiveCodeSource>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(prev) = self.0.take() {
                ACTIVE_SOURCE
                    .try_with(|cell| {
                        if let Ok(mut slot) = cell.try_borrow_mut() {
                            *slot = prev;
                        }
                    })
                    .ok();
            }
        }
    }
    let next = source.map(|source| ActiveCodeSource {
        scope: intern_scope(scope),
        source,
    });
    let saved = ACTIVE_SOURCE
        .try_with(|cell| {
            cell.try_borrow_mut().ok().and_then(|mut slot| {
                (next.is_some() || slot.is_some()).then(|| std::mem::replace(&mut *slot, next))
            })
        })
        .ok()
        .flatten();
    let _guard = Guard(saved);
    f()
}

fn active_code_source(scope: &str) -> Option<CodeSourceRef> {
    ACTIVE_SOURCE
        .try_with(|cell| {
            cell.try_borrow().ok().and_then(|slot| {
                slot.as_ref()
                    .filter(|a| a.scope.as_ref() == scope)
                    .map(|a| a.source.clone())
            })
        })
        .ok()
        .flatten()
}

fn clear_overrides_cache_on_rest() {
    OVERRIDES_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                cache.slots = [const { None }; OVERRIDES_CACHE_LEN];
                cache.next = 0;
            }
        })
        .ok();
}

fn ensure_overrides_rest_hook() {
    OVERRIDES_REST_HOOK
        .try_with(|done| {
            if !done.replace(true) {
                rune::register_thread_rest_hook(clear_overrides_cache_on_rest);
            }
        })
        .ok();
}

/// Returns cached `<scope>:*` wrap overrides without scanning the global map on every rebuild.
/// `for_each_code_wrap_row` indexes every `:` prefix (including `-m-`, `-v-`, and `-md-` scopes),
/// so `(0, false)` skips the scan (relying on the 64-bit `DefaultHasher` wrapping sum, where a
/// non-empty all-wrapped row collides with `0` at `~2^-64`, matching `code_wrap_session_stamp`).
#[inline(never)]
fn scoped_wrap_overrides(
    m: &HashMap<String, bool>,
    (row_stamp, has_unwrap): (u64, bool),
    scope: &str,
    scope_rc: &Rc<str>,
) -> Option<Rc<HashMap<String, bool>>> {
    if row_stamp == 0 && !has_unwrap {
        return None;
    }
    let map_len = m.len();
    let map_ptr = std::ptr::from_ref(m).addr();
    if let Some(hit) = OVERRIDES_CACHE
        .try_with(|cell| {
            cell.try_borrow().ok().and_then(|cache| {
                cache.slots.iter().flatten().find_map(|e| {
                    (e.row_stamp == row_stamp
                        && e.has_unwrap == has_unwrap
                        && e.map_len == map_len
                        && e.map_ptr == map_ptr
                        && e.scope.as_ref() == scope)
                        .then(|| e.overrides.as_ref().map(Rc::clone))
                })
            })
        })
        .ok()
        .flatten()
    {
        return hit;
    }
    let mut scoped = HashMap::new();
    for (k, &on) in m {
        if k.strip_prefix(scope).is_some_and(|r| r.starts_with(':')) {
            scoped.insert(k.clone(), on);
        }
    }
    let overrides = (!scoped.is_empty()).then(|| Rc::new(scoped));
    ensure_overrides_rest_hook();
    OVERRIDES_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                let idx = cache
                    .slots
                    .iter()
                    .position(|slot| {
                        slot.as_ref()
                            .is_some_and(|e| e.map_ptr == map_ptr && e.scope.as_ref() == scope)
                    })
                    .unwrap_or_else(|| {
                        let i = cache.next;
                        cache.next = (i + 1) % OVERRIDES_CACHE_LEN;
                        i
                    });
                cache.slots[idx] = Some(OverridesCacheEntry {
                    scope: Rc::clone(scope_rc),
                    row_stamp,
                    has_unwrap,
                    map_len,
                    map_ptr,
                    overrides: overrides.as_ref().map(Rc::clone),
                });
            }
        })
        .ok();
    overrides
}

/// Per-markdown code-block wrapping state (`Settings › Timeline › Wrap code blocks` plus any
/// per-block hover toggles keyed by `"{scope}:{index}"`).
#[derive(Clone)]
pub struct CodeWrap {
    pub default: bool,
    pub scope: Rc<str>,
    pub overrides: Option<Rc<HashMap<String, bool>>>,
    /// When set, `code_card` evaluates narrow-pane overflow for top-level code blocks via a
    /// boolean `layout_with` predicate on this column frame key instead of reading exact width.
    pub(crate) overflow_frame: Option<Rc<str>>,
    pub(crate) source: Option<CodeSourceRef>,
}

impl Default for CodeWrap {
    fn default() -> Self {
        Self {
            default: false,
            scope: empty_scope(),
            overrides: None,
            overflow_frame: None,
            source: None,
        }
    }
}

impl CodeWrap {
    #[inline]
    pub fn of<S: TimelineHost>(s: &S, scope: &str) -> Self {
        let scope_rc = intern_scope(scope);
        let overrides = s
            .code_wrap_overrides()
            .filter(|m| !m.is_empty())
            .and_then(|m| scoped_wrap_overrides(m, s.code_wrap_row_info(scope), scope, &scope_rc));
        Self {
            default: s.wrap_code_blocks(),
            scope: scope_rc,
            overrides,
            overflow_frame: None,
            source: active_code_source(scope),
        }
    }

    /// Stable non-empty Markdown identity scope without host wrap overrides (for reasoning parts).
    pub(crate) fn scoped(scope: &str) -> Self {
        Self {
            default: false,
            scope: intern_scope(scope),
            overrides: None,
            overflow_frame: None,
            source: None,
        }
    }

    pub(crate) fn with_overflow_frame(mut self, frame: Option<Rc<str>>) -> Self {
        self.overflow_frame = frame;
        self
    }

    pub(crate) fn with_code_source(mut self, source: Option<CodeSourceRef>) -> Self {
        self.source = source;
        self
    }

    pub(super) fn bind_stream_slice(
        mut self,
        eligible: bool,
        role: Option<crate::table_fmt::StreamRole>,
        slice_len: usize,
    ) -> Self {
        use crate::table_fmt::StreamRole;
        self.source = if !eligible {
            None
        } else {
            self.source.and_then(|mut src| match role {
                None | Some(StreamRole::Full) => (src.end == slice_len).then_some(src),
                Some(StreamRole::Tail) => {
                    src.start = src.end.checked_sub(slice_len)?;
                    Some(src)
                }
                Some(StreamRole::Prefix | StreamRole::Unkeyed) => None,
            })
        };
        self
    }
}

/// Strips optional CommonMark blockquote/list-marker prefixes before a fence opener.
#[inline]
pub(crate) fn strip_fence_container(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len()
        && matches!(
            bytes[i],
            b' ' | b'\t' | b'>' | b'-' | b'*' | b'+' | b'.' | b')' | b'0'..=b'9'
        )
    {
        i += 1;
    }
    &line[i..]
}

/// Scans only CommonMark fence opening lines (backtick or tilde fences after optional container prefix)
/// for a `mermaid` language tag or HTML/backslash escape (`&` / `\\`, e.g. `merm&#97;id`),
/// skipping prose scans and avoiding `diagram_frame` wiring on regular code blocks.
pub(crate) fn may_have_mermaid_diagram(s: &str) -> bool {
    for line in s.lines() {
        let stripped = strip_fence_container(line);
        let rest = stripped.as_bytes();
        let fence = match rest.first().copied() {
            Some(b @ (b'`' | b'~')) => b,
            _ => continue,
        };
        let ticks = rest.iter().take_while(|&&b| b == fence).count();
        if ticks < 3 {
            continue;
        }
        let info = &stripped[ticks..];
        let info = info.trim_start_matches([' ', '\t']);
        let word = info
            .split(|c: char| c.is_whitespace() || c == ',')
            .next()
            .unwrap_or("");
        if word.eq_ignore_ascii_case("mermaid") || word.contains('&') || word.contains('\\') {
            return true;
        }
    }
    false
}

/// Returns a shared `Rc<MarkdownStyle>` cached by 128-bit style hash so `10-60 Hz` rebuilds of
/// replies containing diagrams skip `Rc::new(style.clone())`.
pub(super) fn shared_markdown_style(style: &MarkdownStyle) -> Rc<MarkdownStyle> {
    let mut fx = rustc_hash::FxHasher::default();
    style.hash(&mut fx);
    let mut sip = DefaultHasher::new();
    style.hash(&mut sip);
    let key = (fx.finish(), sip.finish());
    STYLE_CACHE.with_borrow_mut(|slots| {
        if let Some(hit) = slots.iter().flatten().find(|e| e.key == key) {
            return Rc::clone(&hit.style);
        }
        let rc = Rc::new(style.clone());
        let idx = STYLE_NEXT.get();
        slots[idx] = Some(StyleCacheEntry {
            key,
            style: Rc::clone(&rc),
        });
        STYLE_NEXT.set((idx + 1) % STYLE_CACHE_LEN);
        rc
    })
}

/// A code block with Desktop's hover toolbar (`markdown.css`'s `markdown-code-toolbar`): optional
/// plugin actions, per-block Wrap button (when the block overflows), and Copy button, sitting 4 pt
/// in from the top right over an opaque background fade that stops 1 pt inside the block's 0.5 pt
/// border (`anomalyco/opencode#64545`, `#64576`).
fn code_line_width_cached(source: &str) -> f32 {
    const KEPT: usize = 512;
    thread_local! {
        static CACHE: RefCell<crate::timeline::lru::SessionLru<(u64, usize, u64), f32, KEPT>> =
            RefCell::new(crate::timeline::lru::SessionLru::new());
        static PITCH: Cell<Option<(u64, bool, f32)>> = const { Cell::new(None) };
    }
    if source.is_empty() {
        return 0.0;
    }
    let epoch = rune::text::font_epoch();
    let mut h = DefaultHasher::new();
    source.hash(&mut h);
    let key = (h.finish(), source.len(), epoch);
    CACHE.with_borrow_mut(|c| {
        *c.get_or_insert_with(key, || {
            let (fixed_pitch, wide_ascii) = match PITCH.get() {
                Some((e, fp, wa)) if e == epoch => (fp, wa),
                _ => {
                    let w0 = rune::text::measure("0", &[], CODE, None).0;
                    let wi = rune::text::measure("i", &[], CODE, None).0;
                    let ww = rune::text::measure("W", &[], CODE, None).0;
                    let fp = w0 > 0.0 && (w0 - wi).abs() < 0.01 && (w0 - ww).abs() < 0.01;
                    let wa = w0.max(wi).max(ww).max(CODE.size) * 1.1;
                    PITCH.set(Some((epoch, fp, wa)));
                    (fp, wa)
                }
            };
            let mut max_w = 0.0f32;
            let mut widest_ascii: Option<(usize, &str)> = None;
            for raw in source.split('\n') {
                let trimmed = raw.strip_suffix('\r').unwrap_or(raw);
                for line in trimmed.split('\r') {
                    if line.is_empty() {
                        continue;
                    }
                    let bytes = line.as_bytes();
                    if fixed_pitch
                        && bytes
                            .iter()
                            .all(|&b| (0x20..0x7f).contains(&b) || b == b'\t')
                    {
                        let mut cols = 0usize;
                        for &b in bytes {
                            cols += if b == b'\t' { 4 - (cols % 4) } else { 1 };
                        }
                        if widest_ascii.is_none_or(|(best, _)| cols > best) {
                            widest_ascii = Some((cols, line));
                        }
                    } else if !bytes.contains(&b'\t')
                        && bytes.iter().all(|&b| (0x20..0x7f).contains(&b))
                        && (bytes.len() as f32) * wide_ascii <= max_w
                    {
                        continue;
                    } else {
                        max_w = max_w.max(rune::text::measure(line, &[], CODE, None).0);
                    }
                }
            }
            if let Some((_, line)) = widest_ascii {
                max_w = max_w.max(rune::text::measure(line, &[], CODE, None).0);
            }
            max_w
        })
        .0
    })
}

fn code_card_overflows(
    c: &rune_kit::CodeFrame<'_>,
    scale: f32,
    overflow_frame: Option<&str>,
) -> bool {
    if c.overflows_at(scale) {
        return true;
    }
    let Some(frame) = overflow_frame else {
        return false;
    };
    let widest = code_line_width_cached(c.source);
    if widest <= 0.0 {
        return false;
    }
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let border_side = (0.5 * s + 1.0 / 64.0).floor().max(1.0) / s;
    let needed = widest + 24.0 + 2.0 * border_side;
    if frame == "q-details-wrap" {
        return rune::memo::layout_with(frame, move |r| r[2] > 0.0 && r[2] < needed).unwrap_or(false);
    }
    let max_w = content_w().max(0.0);
    let side_pad = sides();
    let pred = move |r: [f32; 4]| (r[2] - side_pad).clamp(0.0, max_w) < needed;
    if let Some(held_w) = crate::timeline::held_width() {
        if !crate::timeline::keep_layout_rect("timeline-area") {
            let _ = crate::timeline::keep_layout_rect(frame);
        }
        return pred([0.0, 0.0, held_w, 0.0]);
    }
    rune::memo::layout_with("timeline-area", pred)
        .or_else(|| rune::memo::layout_with(frame, pred))
        .unwrap_or(false)
}

struct CodeCardFns {
    copy: fn(&Pal, bool, usize, CopyPayload) -> El,
    wrap: fn(&Pal, String, bool, bool) -> El,
    actions: fn(&Pal, Option<&str>, &str) -> Vec<El>,
    has_code_blocks: bool,
    code_block: fn(&Pal, &str, &str, &str, bool) -> Option<El>,
}

struct CodeCardMeta<'a> {
    copied: &'a [String], wrap_default: bool, scope: &'a str,
    overflow_frame: Option<&'a str>, code_index_offset: usize, code_source: Option<&'a CodeSourceRef>, streaming: bool,
}

#[inline]
pub(super) fn diff_card<S: TimelineHost>(
    p: &Pal, card: El, d: &rune_kit::DiffFrame<'_>, scope: &str, streaming: bool,
) -> El {
    let key = format!("{scope}:diff:{}", d.index);
    let live = streaming && d.open;
    S::markdown_code_block(p, "diff", &key, d.source, live)
        .or_else(|| S::markdown_code_block(p, "patch", &key, d.source, live))
        .unwrap_or(card)
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn code_card<S: TimelineHost>(
    p: &Pal, card: El, c: &rune_kit::CodeFrame<'_>, copied: &[String], wrap_default: bool,
    scope: &str, overflow_frame: Option<&str>, code_index_offset: usize, code_source: Option<&CodeSourceRef>, streaming: bool,
) -> El {
    code_card_inner(p, card, c, &CodeCardMeta { copied, wrap_default, scope, overflow_frame, code_index_offset, code_source, streaming },
        CodeCardFns { copy: copy_button::<S>, wrap: wrap_button::<S>, actions: S::code_block_actions, has_code_blocks: S::has_markdown_code_blocks(), code_block: S::markdown_code_block })
}

#[inline(never)]
fn code_card_inner(p: &Pal, card: El, c: &rune_kit::CodeFrame<'_>, m: &CodeCardMeta<'_>, fns: CodeCardFns) -> El {
    let abs_index = c.index + m.code_index_offset;
    if fns.has_code_blocks
        && let Some(lang) = c.language.filter(|l| !l.is_empty())
    {
        let key = format!("{}:{abs_index}", m.scope);
        if let Some(custom) = (fns.code_block)(p, lang, &key, c.source, m.streaming && c.open) {
            return custom;
        }
    }
    let done = is_code_copied(m.copied, abs_index, c.source);
    let payload = match m.code_source.filter(|_| c.open && !c.source.is_empty()) {
        Some(src) => CopyPayload::Lazy { src: src.clone(), local_index: c.index, expected_len: c.source.len() },
        None => CopyPayload::Owned(c.source.to_owned()),
    };
    let copy = (fns.copy)(p, done, abs_index, payload);
    let actions = if c.open { Vec::new() } else { (fns.actions)(p, c.language, c.source) };
    let wrap = (!c.open && code_card_overflows(c, crate::scroller::device_scale(), m.overflow_frame))
        .then(|| (fns.wrap)(p, format!("{}:{abs_index}", m.scope), c.wrapped, m.wrap_default));
    // `markdown.css:421-432` (UP-065 #64576): opaque code background behind the hover buttons,
    // fading 24 pt left and 8 pt down so lines soften instead of cutting, stopping 1 pt inside
    // the block's 0.5 pt hairline border (`inset: -3px -3px -8px -24px` around the 4 pt-inset buttons).
    let backdrop = el()
        .key("code-actions-bg")
        .pin(Some(-24.0), Some(-3.0), Some(-3.0), Some(-8.0))
        .clip_fade_linear(24.0, 0.0, 0.0, 8.0)
        .inert()
        .child(el().w_full().h_full().radius(5.0).fill(p.code_bg));
    let buttons = row()
        .key("code-actions")
        .gap(2.0)
        .pin(None, Some(4.0), Some(4.0), None)
        .child(backdrop)
        .children(actions)
        .children(wrap)
        .child(copy);
    // It also shows while the keyboard is on it or a plugin's action beside it
    // (`markdown.css:379-382`'s `:focus-within`), and always where nothing hovers: its
    // `opacity: 0` is `@media (hover: hover)` only (`markdown.css:359`).
    let idle = if hover_none() { 1.0 } else { 0.0 };
    col()
        .w_full()
        .hover_group_focus()
        .hover_motion(HOVER_FADE, HOVER_FADE)
        .child(card)
        .child(buttons.group_opacity(idle, 1.0))
}

#[inline(never)]
fn wrap_button_face(p: &Pal, wrapped: bool) -> El {
    let label = if wrapped { opencode_i18n::t!("ui.message.unwrapLines") } else { opencode_i18n::t!("ui.message.wrapLines") };
    row()
        .key("wrap").role("button").label(label).help(label).help_above()
        .size(24.0, 24.0).center().radius(6.0).focus_default(p).hover(p.hover).press(p.pressed)
        .child(icon(&ic::TEXT_WRAP, 16.0).color(p.icon_muted))
}

/// The 24 pt ghost button that toggles soft-wrapping for one code block (`markdown.tsx:240-264`).
#[inline]
fn wrap_button<S: TimelineHost>(p: &Pal, key: String, wrapped: bool, wrap_default: bool) -> El {
    wrap_button_face(p, wrapped).on_press(move |s: &mut S, _tx: &mut Tx| {
        let next = !wrapped;
        // Choosing the default again follows Settings › Timeline › Wrap code blocks from then on.
        s.set_code_wrap_override(key.clone(), (next != wrap_default).then_some(next));
    })
}

enum CopyPayload {
    Lazy {
        src: CodeSourceRef,
        local_index: usize,
        expected_len: usize,
    },
    Owned(String),
}

#[inline]
fn code_copy_hash(abs_index: usize, source: &str) -> u64 {
    let mut h = DefaultHasher::new();
    (abs_index, source).hash(&mut h);
    h.finish()
}

fn format_code_copy_key(buf: &mut [u8; CODE_COPY_KEY_LEN], hash: u64) -> &str {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let prefix = CODE_COPY_PREFIX.as_bytes();
    buf[..prefix.len()].copy_from_slice(prefix);
    for (i, slot) in buf[prefix.len()..].iter_mut().enumerate() {
        *slot = HEX[((hash >> (60 - i * 4)) & 0xf) as usize];
    }
    std::str::from_utf8(buf).unwrap_or("")
}

fn is_code_copied(copied: &[String], abs_index: usize, source: &str) -> bool {
    if !copied.iter().any(|k| k.starts_with(CODE_COPY_PREFIX)) {
        return false;
    }
    let mut buf = [0u8; CODE_COPY_KEY_LEN];
    let key = format_code_copy_key(&mut buf, code_copy_hash(abs_index, source));
    copied.iter().any(|k| k.as_str() == key)
}

/// Returns the `target`-th code block body in pre-order traversal, counting both `Block::Code`
/// and `Block::Mermaid` to match `rune_kit`'s `CodeFrame::index`.
fn nth_code_block(blocks: Vec<rune_kit::markdown::Block>, target: usize) -> Option<String> {
    use rune_kit::markdown::Block;
    let mut seen = 0usize;
    let mut stack = vec![blocks.into_iter()];
    while let Some(top) = stack.last_mut() {
        let Some(block) = top.next() else {
            stack.pop();
            continue;
        };
        match block {
            Block::Code(code) => {
                if seen == target {
                    return Some(code);
                }
                seen += 1;
            }
            Block::Mermaid(_) => {
                if seen == target {
                    return None;
                }
                seen += 1;
            }
            Block::Quote(inner) => stack.push(inner.into_iter()),
            Block::List { items, .. } => {
                for item in items.into_iter().rev() {
                    stack.push(item.into_iter());
                }
            }
            _ => {}
        }
    }
    None
}

#[inline(never)]
fn resolve_open_code_in(t: &Transcript, src: &CodeSourceRef, local_index: usize, expected_len: usize) -> Option<String> {
    let (epoch, text) = assistant_part(t, src.message.as_str(), src.part)?;
    if epoch != src.append_epoch {
        return None;
    }
    text.with_str(|raw| {
        let slice = raw.get(src.start..src.end)?;
        let blocks = rune_kit::markdown::parse_with(slice, super::REPLY_DIALECT);
        let code = nth_code_block(blocks, local_index)?;
        (code.len() == expected_len).then_some(code)
    })
}

/// The 24 pt ghost button that copies a code block, reusing `copied::icon_button_lazy` so
/// `"code-copy-<hash>"` hashing/formatting stays deferred until a code tick is active or pressed.
fn copy_button<S: TimelineHost>(p: &Pal, done: bool, abs_index: usize, payload: CopyPayload) -> El {
    let glyph = icon(if done { &ic::CHECK } else { &ic::OUTLINE_COPY }, 16.0).color(p.icon_muted);
    crate::copied::icon_button_lazy::<S>(
        p,
        "copy",
        done,
        opencode_i18n::t!("ui.message.copy"),
        true,
        glyph,
        move |s| match &payload {
            CopyPayload::Lazy { src, local_index, expected_len } => s
                .with_transcript(src.session.as_str(), |t| resolve_open_code_in(t, src, *local_index, *expected_len))
                .flatten(),
            CopyPayload::Owned(text) => Some(text.clone()),
        },
        move |body| {
            let mut buf = [0u8; CODE_COPY_KEY_LEN];
            format_code_copy_key(&mut buf, code_copy_hash(abs_index, body)).to_owned()
        },
    )
}
