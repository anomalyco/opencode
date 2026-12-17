//! Shell: "Shell" and its command; open, Desktop's console card (`ConsoleOutput`) of the command
//! over its output, which Execute's output row opens too.

mod shell_notice;
mod slot;
pub(crate) use shell_notice::{
    FinishedShellStamp, ResolvedShellOutput, finished_stamp as finished_shell_stamp,
    item_key_visible as shell_event_key_visible, lookup_finished as lookup_finished_shell,
    resolve_output as resolve_shell_output, shell_console,
};

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use rune::{Color, El, GrowthSpec, Span, Tx, col, el, row, text};

use super::plain::one_line;
use super::log::{self, Excerpt};
use super::{Call, Ctx, Display, Phase, Press, Trigger, body, disclosure, output, trigger};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{INSTANT, TOOL_CODE, readable};

/// Desktop caps a console, a call's input and an error at 240 px and scrolls the rest.
pub const MAX_H: f32 = 240.0;

/// A claimed job has no follow-up notice. Keep its result one click away without
/// expanding or decompressing the output when the row is folded.
pub fn job_result<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, true);
    let failed = c.summary().wait_output() == opencode_kit::model::WaitOutput::FailedResult;
    let t = Trigger {
        title: opencode_i18n::t!("rune.session.jobResult").into(),
        tag: failed.then(|| (opencode_i18n::t!("ui.toolErrorCard.failed").to_owned(), true)),
        ..Default::default()
    };
    let line = trigger(s, p, cx, c, d, t, Press::Toggle(super::key(c.id)), None);
    disclosure(s, line, d, || {
        let stack = col().key("bash-body").w_full();
        body(output_console(s, p, cx.session, c.id, (&output(c), c.payload.output_arc(c.status)), stack, ConsoleFold::Job(d)), false, GAP)
    })
}

/// A shell call: "Shell" and its command on one line; open, the console. It opens while it
/// runs, its output streaming in.
pub fn shell<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, true);
    let sum = c.summary();
    let command = sum.command().unwrap_or("");
    let out_len = shell_notice::current_output_len(s, Some(cx.session), c);
    // packages/session-ui/src/timeline-next/tools/shell.tsx:46: while open with
    // an inline console, the command moves from the trigger into the console.
    let inline = out_len <= log::INLINE;
    let writing = command.is_empty() && d.phase == Phase::Pending;
    let subtitle = (!inline || (writing && !d.open())).then(|| {
        if writing { opencode_i18n::t!("ui.tool.shell.writingCommand").to_owned() } else { one_line(command) }
    });
    let t = Trigger {
        title: opencode_i18n::t!("ui.tool.shell").into(), compact: true, subtitle, code: !writing,
        console_command: !command.is_empty() && inline, tag: outcome(c), ..Default::default()
    };
    if out_len > log::INLINE {
        // Size and the recovery action are useful even while shut. Opening this card changes
        // only its two actual excerpts, never mounts another scrolling console or its chrome.
        let partial = sum.truncated || d.phase != Phase::Completed;
        let (session, id) = (cx.session.to_owned(), c.id.to_owned());
        let action = large_output_action_face(p, partial).on_press(move |s: &mut S, tx: &mut Tx| {
            if partial { if let Some(value) = super::raw_output(s, &session, &id) { tx.copy(value); } } else { s.save_tool_output(&session, &id, tx) }
        });
        let excerpt = d.mounted().then(|| large_output_excerpt(p, s.knobs(), &shell_notice::current_output(s, Some(cx.session), c), d.shutting)).flatten();
        let card = large_output_card(p, out_len, partial, action, excerpt);
        return shell_hover_wrap(trigger(s, p, cx, c, d, t, Press::Toggle(super::key(c.id)), None), card);
    }
    // Open, the console starts the small gap under the trigger's line, which ends 6 above the
    // trigger's foot (`timeline-next.css:395-402`, `:486-494`).
    let (line, decorated) = super::trigger_line(s, p, cx, c, d, t, Press::Toggle(super::key(c.id)), None);
    let line = crate::history::trigger::<S>(cx.session, c, line);
    if command.is_empty() {
        return disclosure(s, line, d, || {
            let out = shell_notice::current_output_shared(s, Some(cx.session), c);
            body(console(s, p, cx.session, c.id, None, out.as_str(), out.arc()), false, GAP)
        });
    }
    // Keep the command's path through the viewport even when folded. Only the open
    // or closing card needs output, scrolling, copy buttons or a ring.
    let out = if d.mounted() { shell_notice::current_output_shared(s, Some(cx.session), c) } else { shell_notice::SharedOutput::EMPTY };
    let card = console(s, p, cx.session, c.id, Some((command, d, decorated)), out.as_str(), out.arc());
    let slot = crate::disclosure::body_slot(crate::disclosure::reveal(s.knobs(), body(card, false, GAP)), !d.open());
    // The moving viewport crosses the trigger. Keep the trigger clickable for a reversal.
    shell_hover_wrap(line.paint_order(1), slot)
}

#[inline(never)]
fn large_output_action_face(p: &Pal, partial: bool) -> El {
    let save = if partial { format!("{} · {}", opencode_i18n::t!("ui.message.copy"), opencode_i18n::t!("plugin.file.view.preview")) } else { opencode_i18n::t!("rune.scale.save").into() };
    row().key(if partial { "copy-preview" } else { "save-raw" }).role("button").label(save.clone())
        .focusable(true).focus_default(p).px(8.0).min_h(28.0).center().radius(6.0).fill(p.layer2).hover(p.hover)
        .child(text(save).font(crate::style::UI_MED).color(p.text))
}

#[inline(never)]
fn large_output_excerpt(p: &Pal, knobs: &rune_knobs::Knobs, out: &str, shutting: bool) -> Option<El> {
    let Excerpt::Ends { first, last, .. } = Excerpt::new(out) else { return None };
    let (head, tail) = (super::plain::clean(first), super::plain::clean(last));
    let excerpt = readable(p, rune::el::text_fmt(format_args!("{head}\n…\n{tail}")).font(TOOL_CODE).color(p.muted).wrap_anywhere()).key("excerpt").w_full().pt(4.0);
    // The size and its action stay; only the excerpt folds away, with top padding inside
    // the slot so a zero-height closing wrapper leaves no flex gap behind.
    Some(crate::disclosure::body_slot(crate::disclosure::reveal(knobs, excerpt), shutting))
}

#[inline(never)]
fn large_output_card(p: &Pal, out_len: usize, partial: bool, action: El, excerpt: Option<El>) -> El {
    let measure = format!("{}{} B", if partial { "≥ " } else { "" }, opencode_i18n::integer(out_len as i64));
    let label = opencode_i18n::t!("rune.scale.tooLarge", size = measure);
    let summary = row().key("size").w_full().gap(8.0).center_y().child(text(label).font(crate::style::UI).color(p.muted).wrap()).child(action);
    col().key("large-output").w_full().padding(12.0).fill(p.bg_base).child(summary).children(excerpt)
}

#[inline(never)]
fn shell_hover_wrap(first: El, second: El) -> El {
    col().w_full().hover_group_focus().child(first).child(second)
}

const GAP: f32 = crate::timeline::rhythm::S - 6.0;

/// Move the clip with the ink in row coordinates. Counter-shift the stack so the
/// output, copy buttons and section fills stay put. The scrolling ancestor then
/// contributes exactly once, including on a reversal at the pinned end.
#[derive(Clone, Copy)]
struct CommandFold {
    dy: f32,
    motion: rune::Anim,
    display: Display,
}

impl CommandFold {
    #[inline(never)]
    fn new(springing: bool, knobs: &rune_knobs::Knobs, display: Display) -> Self {
        let motion = if springing { crate::disclosure::fold(knobs).into() } else { INSTANT };
        let dy = if display.open() {
            0.0
        } else {
            let top = (28.0 - TOOL_CODE.line_px()) * 0.5 + crate::style::baseline_shift(crate::style::UI, TOOL_CODE);
            top - (28.0 + GAP + crate::scroller::border_width(RING) + PAD_Y)
        };
        Self { dy, motion, display }
    }

    #[inline(never)]
    fn collapsed_ink(p: &Pal, cmd: &str, virtualized: bool) -> El {
        // Preserve whitespace and the first soft break. Even Wide fits far
        // fewer than 256 mono cells. Only shorten a printable ASCII prefix;
        // otherwise keep the first line up to the log's own chunk boundary.
        let end = if virtualized { cmd.floor_char_boundary(VIRTUAL_CHUNK_BYTES.min(cmd.len())) } else { cmd.len() };
        let line = cmd[..end].split('\n').next().unwrap_or_default();
        let head = line.get(..256).filter(|s| s.bytes().all(|b| b.is_ascii_graphic() || b == b' ')).unwrap_or(line);
        let first = text(head.to_owned()).font(TOOL_CODE).color(p.text).wrap_anywhere();
        // Keep the first log row's path without mounting a nested virtual list.
        if virtualized { col().child(first.key("0").w_full()) } else { first }
    }

    #[inline(never)]
    fn wrap_words(self, p: &Pal, id: &str, ink: El, measure_node: Option<El>, virtualized: bool, decorated: bool) -> El {
        let mut ink = ink.key("ink").shrink_by(0.0).transition(rune::Transition::none());
        let area_key = format!("command-area-{id}");
        let mut area = col().w_full();
        let mut clip = col().key("command-clip").clip_soft(0.0).reflow_motion(self.motion);
        let mut dx = 0.0;
        if self.display.open() {
            clip = clip.w_full();
            ink = ink.w_full();
        } else {
            clip = clip.h(TOOL_CODE.line_px());
            // Ordinary folded rows must not subscribe to their own layout:
            // that rebuilds each virtual row a second time on entry.
            let shutting_virt = self.display.shutting && virtualized;
            let layout = if decorated || shutting_virt { slot::measure(id, &area_key, shutting_virt) } else { None };
            dx = match layout {
                Some(slot::SlotLayout::Exact { offset, w, width }) => { clip = clip.w(w); ink = ink.w(width); offset }
                Some(slot::SlotLayout::Flex { offset, trim }) => { clip = clip.self_stretch().mr(trim); ink = ink.self_stretch().mr(-trim); offset }
                None => {
                    // The trigger mirrors but the console and its offset are physical.
                    // Give the ink back both end insets so it wraps at the open width.
                    let title_gap = rune::text::measure(opencode_i18n::t!("ui.tool.shell"), &[], crate::style::UI, None).0 + 6.0;
                    let arrow_gap = 16.0 + 6.0;
                    let inset = PAD_X + crate::scroller::border_width(RING);
                    let trim = (title_gap + arrow_gap - 2.0 * inset).max(0.0);
                    clip = clip.self_stretch().mr(trim);
                    ink = ink.self_stretch().mr(-trim);
                    let start = if opencode_i18n::direction() == opencode_i18n::Direction::Rtl { arrow_gap } else { title_gap };
                    start - inset
                }
            };
            if let Some(m) = measure_node {
                // Keep the result at its natural position while the clip closes.
                area = area.child(m.key("measure").w_full().inert().a11y_hidden().opacity(0.0).transition(rune::Transition::none()));
                clip = clip.pin(Some(0.0), Some(0.0), Some(0.0), None);
                if virtualized {
                    // The console is no longer scrollable. Resolve the log's
                    // visible rows from the top, not from the outer timeline.
                    clip = clip.scroll(rune::ScrollSpec { stick_bottom: false });
                }
            }
        }
        area.key(area_key).child(self.shift(clip, dx, self.dy).child(readable(p, ink)))
    }

    fn words<S: TimelineHost>(self, p: &Pal, id: &str, cmd: &str, decorated: bool) -> El {
        let virtualized = exceeds_inline_console(cmd);
        let wrapped = || if virtualized {
            log::rows::<S>(p, cmd, TOOL_CODE, p.text, false, TOOL_CODE.line_px())
        } else {
            text(cmd.to_owned()).font(TOOL_CODE).color(p.text).wrap_anywhere()
        };
        let ink = if self.display.mounted() { wrapped() } else { Self::collapsed_ink(p, cmd, virtualized) };
        let measure_node = (!self.display.open() && self.display.shutting).then(wrapped);
        self.wrap_words(p, id, ink, measure_node, virtualized, decorated)
    }

    fn shift(self, node: El, dx: f32, dy: f32) -> El {
        node.animated_changes().offset(dx, dy).offset_motion(self.motion)
    }
}

/// How a command ended, where it did not succeed (`shellOutcome`): stopped, timed out, or the
/// exit code.
fn outcome(c: &Call) -> Option<(String, bool)> {
    if c.is_stopped() {
        return Some((opencode_i18n::t!("ui.timeline.shell.stopped").to_owned(), false));
    }
    let sum = c.summary();
    if sum.interrupted || sum.meta_status() == Some("killed") {
        return Some((opencode_i18n::t!("ui.timeline.shell.stopped").to_owned(), false));
    }
    if sum.timeout || sum.meta_status() == Some("timeout") {
        return Some((opencode_i18n::t!("ui.timeline.shell.timedOut").to_owned(), true));
    }
    sum.exit()
        .filter(|e| *e != 0)
        .map(|e| (opencode_i18n::t!("ui.timeline.shell.exit", code = e), true))
}

/// The shell a shell call's console reads its output from, and whether it reads it again each
/// second, as Desktop's `run-machine.ts` decides: a call the model is still writing, or whose
/// result carries the shell's final output (`completed`, `exited`, `timeout`, `killed`), reads
/// nothing; only a call with a live owner (as resolved by the host) polls;
/// any other reads once. None for a call with no shell.
pub fn follow<'a>(c: &Call<'a>, running: impl Fn(&str) -> bool) -> Option<(&'a str, bool)> {
    let sum = c.summary();
    let (id, st) = (sum.shell_id().filter(|s| !s.is_empty())?, sum.meta_status());
    let saved = st.is_some_and(|s| matches!(s, "completed" | "exited" | "timeout" | "killed"));
    if saved || *c.status == opencode_kit::model::ToolStatus::Pending {
        return None;
    }
    Some((id, running(id)))
}

/// Whether shell call `c`'s console shows: Desktop reads a shell's output only while its
/// console is mounted, as its card is open.
pub fn console_open<S: TimelineHost>(s: &S, c: &Call) -> bool {
    crate::disclosure::is_open(s, &super::key(c.id), super::default_open(s, c)) || shell_notice::event_open(s, c)
}

/// Shell output inset (`timeline-next.css:745`, `opencode#67341`): `padding: 10px 12px`.
const PAD_X: f32 = 12.0;
const PAD_Y: f32 = 10.0;
const RADIUS: f32 = 6.0;
/// The ring's width in CSS px (`message-part.css:806`): it lays out on whole device pixels and the
/// sections sit inside it, rounded concentrically.
const RING: f32 = 0.5;

const MAX_JSON_FORMAT_BYTES: usize = 256 * 1024;
const MAX_SYNTAX_BYTES: usize = 64 * 1024;
/// Threshold above which console text virtualizes into bounded chunks instead of shaping as one
/// giant `wrap_anywhere` `text` node (`4 KiB` or `120` lines).
const VIRTUAL_CONSOLE_BYTES: usize = 4 * 1024;
const VIRTUAL_CONSOLE_LINES: usize = 120;
const VIRTUAL_CHUNK_BYTES: usize = 1024;
const VIRTUAL_CHUNK_LINES: usize = 4;

#[derive(Clone, Copy)]
enum ConsoleFold {
    Static,
    Command(CommandFold),
    Job(Display),
}

#[inline(never)]
fn console_shell(p: &Pal, mut stack: El, fold: ConsoleFold, fade: bool) -> El {
    // A terminal reads left to right in any window; its Copy buttons stay at its right.
    // `border: 0.5px solid border-base` (`message-part.css:806`) takes its device pixel in layout, as
    // Chromium's does, so the sections' fills never round onto it at a fractional offset.
    let ring = crate::scroller::border_width(RING);
    let inner = (RADIUS - ring).max(0.0);
    // `bash-scroll`: one region at most `MAX_H` tall scrolling command and output together, with
    // no scroll bar (`message-part.css:727-730,815-824`, `tool-renderer.tsx:1988`, `opencode#65785`):
    // click-focusable for keyboard scrolling (`tab_index(-1)`), not a Tab stop, and draws no ring.
    let mut viewport = col().key("scroll").w_full().max_h(MAX_H).shrink().min_h(0.0);
    if fade {
        viewport = viewport.scroll_edge_fade(24.0);
    }
    let mut shell = col().key("console").dir(rune::Direction::Ltr).w_full();
    if let ConsoleFold::Command(f) = fold {
        // Fold the viewport and its border to the padded first line while the
        // output is still mounted. Releasing it at rest must change neither height.
        if !f.display.open() {
            viewport = viewport.h(TOOL_CODE.line_px() + 2.0 * PAD_Y);
        }
        viewport = f.shift(viewport.reflow_motion(f.motion), 0.0, f.dy);
        shell = shell.reflow_motion(f.motion);
        stack = f.shift(stack, 0.0, -f.dy);
        if !f.display.mounted() {
            return shell.padding(ring).inert().child(viewport.child(stack));
        }
    } else if let ConsoleFold::Job(d) = fold {
        // Only standalone results end at calls_row's trigger inset. Keep both
        // arcs on that edge, fading the ink inside the stationary surface.
        let inset = crate::style::TRIGGER_INSET;
        shell = shell.growth_card(inset, 0.0);
        viewport = viewport.growth_card(inset + ring, 0.0).fill(p.layer1)
            .clip_fade(0.0, 0.0, 0.0, PAD_Y).clip_fade_while_moving();
        if d.shutting {
            // Keep the scroller mounted for a reversal without accepting input.
            shell = shell.inert();
        }
    }
    let viewport = viewport.corners([inner; 4]).clip_corners([inner; 4]);
    let viewport = if matches!(fold, ConsoleFold::Command(f) if f.display.shutting) {
        // Return the first line, even if the reader scrolled down into the output.
        viewport.inert().child(stack)
    } else {
        crate::scroller::scroller("scroll").hidden(
            viewport.focusable(true).tab_index(-1).no_focus_ring().role("group")
                .label_static(opencode_i18n::t!("ui.tool.execute.output")),
            stack,
        )
    };
    shell
        .max_h(MAX_H + 2.0 * ring)
        .radius(RADIUS)
        .border(RING, p.border)
        .border_layout()
        .fill(p.bg_base)
        .hover_group_focus()
        .hover_motion(crate::style::HOVER_FADE, crate::style::HOVER_FADE)
        .child(viewport)
}

const HIGHLIGHT_CACHE_CAP: usize = 4;
const HIGHLIGHT_CACHE_MAX_BYTES: usize = 256 << 10;
const HIGHLIGHT_CACHE_MAINT_CAP: usize = 2;
const HIGHLIGHT_CACHE_MAINT_BYTES: usize = 128 << 10;

#[derive(Clone, Copy, PartialEq, Eq)]
struct HighlightKey {
    lang: &'static str,
    len: usize,
    hash_fx: u64,
    hash_sip: u64,
    theme_key: u64,
}

struct HighlightEntry {
    key: HighlightKey,
    spans: Rc<[Span]>,
}

impl HighlightEntry {
    fn retained_bytes(&self) -> usize {
        self.spans.len().saturating_mul(std::mem::size_of::<Span>())
    }
}

thread_local! {
    static HIGHLIGHT_CACHE: RefCell<Vec<HighlightEntry>> = const { RefCell::new(Vec::new()) };
    static HIGHLIGHT_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn highlight_cache_bytes() -> usize {
    HIGHLIGHT_CACHE.with(|cell| {
        cell.try_borrow()
            .map(|c| {
                c.capacity()
                    .saturating_mul(std::mem::size_of::<HighlightEntry>())
                    .saturating_add(c.iter().map(HighlightEntry::retained_bytes).sum::<usize>())
            })
            .unwrap_or(0)
    }).saturating_add(slot::cache_bytes()).saturating_add(shell_notice::cache_bytes())
}

pub(super) fn rest_trim(full_rest: bool) {
    if full_rest { slot::clear_on_rest(); shell_notice::clear_on_rest(); }
    HIGHLIGHT_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return };
        if full_rest {
            cache.clear();
        } else {
            let mut total: usize = cache.iter().map(HighlightEntry::retained_bytes).sum();
            while cache.len() > HIGHLIGHT_CACHE_MAINT_CAP || total > HIGHLIGHT_CACHE_MAINT_BYTES {
                let evicted = cache.remove(0);
                total = total.saturating_sub(evicted.retained_bytes());
            }
        }
        cache.shrink_to_fit();
    });
}

fn ensure_highlight_rest_hook() {
    HIGHLIGHT_REST_HOOK.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(|| rest_trim(true));
        }
    });
}

#[inline]
fn hash_color(c: Color, h: &mut impl Hasher) {
    c.r.to_bits().hash(h);
    c.g.to_bits().hash(h);
    c.b.to_bits().hash(h);
    c.a.to_bits().hash(h);
}

fn syntax_theme_key(p: &Pal) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    (p.dark, p.theme, p.generation, p.readable, p.forced, rune::theme::blends_srgb()).hash(&mut h);
    let s = &p.syntax;
    for c in [
        s.comment, s.string, s.keyword, s.primitive, s.property, s.ty, s.constant,
        s.punctuation, s.variable, s.parameter, s.info, s.operator, s.regexp,
        p.diff_add, p.diff_del, p.text, p.muted,
    ] {
        hash_color(c, &mut h);
    }
    h.finish()
}

fn cached_highlight_spans(p: &Pal, prefix: &str, lang: &'static str) -> Rc<[Span]> {
    ensure_highlight_rest_hook();
    let key = HighlightKey {
        lang,
        len: prefix.len(),
        hash_fx: {
            let mut h = rustc_hash::FxHasher::default();
            prefix.hash(&mut h);
            h.finish()
        },
        hash_sip: {
            let mut h = DefaultHasher::new();
            prefix.hash(&mut h);
            h.finish()
        },
        theme_key: syntax_theme_key(p),
    };
    let hit = HIGHLIGHT_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return None };
        let idx = cache.iter().position(|e| e.key == key)?;
        let last = cache.len() - 1;
        if idx != last {
            let entry = cache.remove(idx);
            cache.push(entry);
        }
        Some(Rc::clone(&cache[last].spans))
    });
    if let Some(spans) = hit {
        return spans;
    }
    let theme = super::diff::syntax(p);
    let hl = rune_kit::syntax::Highlighter::builtin().highlight(Some(lang), prefix);
    let spans: Rc<[Span]> = Rc::from(theme.spans(&hl, 0));
    let entry = HighlightEntry { key, spans: Rc::clone(&spans) };
    if entry.retained_bytes() <= HIGHLIGHT_CACHE_MAX_BYTES {
        HIGHLIGHT_CACHE.with(|cell| {
            let Ok(mut cache) = cell.try_borrow_mut() else { return };
            if let Some(idx) = cache.iter().position(|e| e.key == key) {
                cache.remove(idx);
            }
            cache.push(entry);
            let mut total: usize = cache.iter().map(HighlightEntry::retained_bytes).sum();
            while cache.len() > HIGHLIGHT_CACHE_CAP || (total > HIGHLIGHT_CACHE_MAX_BYTES && cache.len() > 1) {
                let evicted = cache.remove(0);
                total = total.saturating_sub(evicted.retained_bytes());
            }
        });
    }
    spans
}

fn exceeds_inline_console(raw: &str) -> bool {
    raw.len() > VIRTUAL_CONSOLE_BYTES
        || raw
            .strip_suffix('\n')
            .unwrap_or(raw)
            .lines()
            .take(VIRTUAL_CONSOLE_LINES + 1)
            .count()
            > VIRTUAL_CONSOLE_LINES
}

fn chunk_ends(raw: &str) -> Vec<u32> {
    let mut ends = Vec::new();
    let mut start = 0usize;
    while start < raw.len() {
        let cut = raw.floor_char_boundary((start + VIRTUAL_CHUNK_BYTES).min(raw.len()));
        let part = &raw[start..cut];
        let mut lf = part.match_indices('\n').take(VIRTUAL_CHUNK_LINES).map(|(i, _)| i + 1);
        let n = lf
            .by_ref()
            .nth(VIRTUAL_CHUNK_LINES - 1)
            .or_else(|| (cut < raw.len()).then(|| part.rfind('\n').map(|i| i + 1)).flatten())
            .unwrap_or(part.len());
        let step = if n > 0 { n } else { raw.ceil_char_boundary(start + 1) - start };
        start += step;
        ends.push(start as u32);
    }
    ends
}

fn slice_chunk_spans(spans: &[Span], chunk_start: usize, shown_end: usize) -> Vec<Span> {
    if spans.is_empty() || chunk_start >= shown_end {
        return Vec::new();
    }
    let first = spans.partition_point(|sp| (sp.end as usize) <= chunk_start);
    let mut out = Vec::new();
    for sp in &spans[first..] {
        let s = sp.start as usize;
        if s >= shown_end {
            break;
        }
        let e = (sp.end as usize).min(shown_end);
        let a = s.max(chunk_start);
        if a < e {
            let mut shifted = sp.clone();
            shifted.start = (a - chunk_start) as u32;
            shifted.end = (e - chunk_start) as u32;
            out.push(shifted);
        }
    }
    out
}

#[inline(never)]
fn highlighted_chunk_row(pal: &Pal, text_rc: &str, ends: &[u32], spans: &[Span], i: usize) -> El {
    let begin = if i == 0 { 0 } else { ends[i - 1] as usize };
    let end = ends[i] as usize;
    let slice = &text_rc[begin..end];
    let shown = slice.strip_suffix('\n').unwrap_or(slice);
    let chunk_spans = slice_chunk_spans(spans, begin, begin + shown.len());
    let line = text(shown.to_owned()).font(TOOL_CODE).color(pal.text).spans(chunk_spans).wrap_anywhere();
    readable(pal, line).w_full().min_h(20.0)
}

fn highlighted_code<S: TimelineHost>(p: &Pal, raw: &str, lang: &'static str, limit: usize) -> El {
    if raw.len() > MAX_SYNTAX_BYTES {
        return log::visible::<S>(p, raw, TOOL_CODE, p.text, false, 20.0);
    }
    let trimmed = raw.strip_suffix('\n').unwrap_or(raw);
    let prefix = &trimmed[..trimmed.floor_char_boundary(limit.min(trimmed.len()))];
    let spans = cached_highlight_spans(p, prefix, lang);
    if !exceeds_inline_console(trimmed) {
        return text(trimmed.to_owned()).font(TOOL_CODE).color(p.text).spans_shared(spans).wrap_anywhere();
    }
    let ends: Rc<[u32]> = chunk_ends(trimmed).into();
    let row_count = ends.len();
    let text_rc: Rc<str> = Rc::from(trimmed);
    let pal = *p;
    col()
        .w_full()
        .key("code-rows")
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            row_count,
            20.0 * VIRTUAL_CHUNK_LINES as f32,
            |_: &S, i, emit| opencode_ui::virtual_key::emit_index_key("", i, emit),
            move |_: &S, i| highlighted_chunk_row(&pal, &text_rc, &ends, &spans, i),
        )
        .virtual_rows_version(())
        .virtual_rows_append_only()
        .virtual_overscan(0.5, 0.25)
}

/// Desktop's console card (`ConsoleOutput`, `message-part.css:801-918`): the command over its
/// result, each with a copy button, scrolling together inside one region capped at [`MAX_H`]
/// (`bash-scroll`, no scroll bar). The ring stays whole round all four corners, the scroll
/// viewport clipped concentrically inside it.
pub fn console<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, command: Option<(&str, Display, bool)>, out: &str, shared: Option<Arc<str>>) -> El {
    let mut stack = col().key("bash-body").w_full();
    let fold = command.map(|(_, d, _)| CommandFold::new(crate::disclosure::springing(s), s.knobs(), d));
    if let (Some((cmd, _, decorated)), Some(f)) = (command, fold) {
        // A shimmering Shell title has the ordinary label width. Its static
        // replacement uses a heavier font, so keep measuring that case.
        let bold = f.display.busy() && (s.reduced_motion() || s.software_decorative_reduced());
        let words = f.words::<S>(p, id, cmd, decorated || bold);
        let section = if f.display.mounted() {
            let (sess, cid) = (session.to_owned(), id.to_owned());
            let copy = move |s: &mut S| with_call(s, &sess, &cid, |c| c.summary().command().unwrap_or("").to_owned());
            section(s, p, id, Part { name: "command", fill: p.bg_base, label: opencode_i18n::t!("ui.message.copy"), rule: false }, words, copy)
        } else {
            col().key("command").w_full().child(section_text(p, words, 0.0))
        };
        stack = stack.child(section);
    }
    let fold = fold.map_or(ConsoleFold::Static, ConsoleFold::Command);
    output_console(s, p, session, id, (out, shared), stack, fold)
}

fn output_console<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, (out, shared): (&str, Option<Arc<str>>), mut stack: El, fold: ConsoleFold) -> El {
    if let Some(status) = crate::history::output(s, p, session, id, out) {
        stack = stack.child(col().key("result").w_full().fill(p.layer1).px(PAD_X).py(PAD_Y).child(status));
    } else if !out.is_empty() {
        // A line break that ends the output opens no empty line, as in a `pre`.
        let words = output_view_opt::<S>(p, session, Some(id), out, shared, true);
        let (sess, cid) = (session.to_owned(), id.to_owned());
        let copy = move |s: &mut S| with_call(s, &sess, &cid, |c| super::plain::clean(&shell_notice::current_output(s, Some(&sess), &c)).into_owned());
        let rule = matches!(fold, ConsoleFold::Command(_));
        let result = section(s, p, id, Part { name: "result", fill: p.layer1, label: opencode_i18n::t!("ui.message.copyOutput"), rule }, words, copy);
        stack = stack.child(if matches!(fold, ConsoleFold::Job(_)) { result.fill(Color::TRANSPARENT) } else { result });
    }
    console_shell(p, stack, fold, false)
}

/// Reuses [`console`]'s card, hairline border, scroll viewport, and hover-reveal copy buttons
/// to display an expanded background Code Mode script. Errors precede the code; successful output follows it
/// (with JS/JSON syntax highlighting and JSON pretty-printing from `details`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn script_console<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    notice_id: &str,
    call_id: Option<&str>,
    code: Option<&str>,
    result: Option<(&str, bool)>,
    copy_code: impl Fn(&mut S) -> Option<String> + 'static,
    copy_result: impl Fn(&mut S) -> Option<String> + 'static,
) -> El {
    let failed = matches!(result, Some((_, true)));
    let code = code.map(|src| {
        let words = highlighted_code::<S>(p, src, "js", src.len());
        section(s, p, notice_id, Part { name: "code", fill: p.bg_base, label: opencode_i18n::t!("ui.tool.execute.copyCode"), rule: failed }, words, copy_code)
    });
    let result = result.map(|(raw, is_error)| {
        let (fill, label, words) = if is_error {
            let tint = opencode_ui::palette::over(p.layer1, p.danger, if p.dark { 0.08 } else { 0.05 });
            let w = super::execute::report::<S>(p, raw);
            (tint, opencode_i18n::t!("ui.toolErrorCard.copyError"), w)
        } else {
            let (formatted, json_len) = if raw.len() <= MAX_JSON_FORMAT_BYTES {
                super::details::format_execute_output(raw)
            } else {
                (String::new(), None)
            };
            let shown = if formatted.is_empty() { raw } else { formatted.as_str() };
            let w = match json_len {
                Some(n) if shown.len() <= MAX_SYNTAX_BYTES => highlighted_code::<S>(p, shown, "json", n),
                _ => output_view_opt::<S>(p, session, call_id, shown, None, true),
            };
            (p.layer1, opencode_i18n::t!("ui.tool.execute.copyOutput"), w)
        };
        let part = Part { name: "result", fill, label, rule: !is_error && code.is_some() };
        section(s, p, notice_id, part, words, copy_result)
    });
    let stack = col().key("bash-body").w_full();
    let stack = if failed { stack.children(result).children(code) } else { stack.children(code).children(result) };
    console_shell(p, stack, ConsoleFold::Static, failed)
}

/// Resolve by identity on a user action; mounting the card never clones a whole raw output.
pub fn with_call<S: TimelineHost, R>(s: &S, session: &str, id: &str, f: impl FnOnce(Call<'_>) -> R) -> Option<R> {
    use opencode_kit::model::{Message, Part};
    s.with_transcript(session, |t| {
        for m in t.messages.iter().rev() {
            let a = match m { Message::Assistant(a) => a, Message::Note { step, .. } => step, _ => continue };
            for part in a.parts.iter().rev() {
                if let Part::Tool(t) = part && &*t.id == id {
                    return Some(f(Call::from_payload(&t.id, &t.name, &t.status, &t.payload)));
                }
            }
        }
        None
    }).flatten()
}

pub fn current_output<'a, S: TimelineHost>(s: &'a S, c: &Call<'a>) -> Cow<'a, str> {
    shell_notice::current_output(s, s.active_session_id(), c)
}

/// Uncompressed byte length of [`current_output`] without decompressing cold payloads.
pub fn current_output_len<S: TimelineHost>(s: &S, c: &Call<'_>) -> usize {
    shell_notice::current_output_len(s, s.active_session_id(), c)
}

pub fn output_view<S: TimelineHost>(p: &Pal, session: &str, id: &str, raw: &str, shell: bool) -> El {
    output_view_opt::<S>(p, session, Some(id), raw, None, shell)
}

#[inline(never)]
fn save_raw_button_face(p: &Pal) -> El {
    let save = opencode_i18n::t!("rune.scale.save");
    row().key("save-raw").role("button").focusable(true).focus_default(p).label_static(save)
        .px(8.0).min_h(28.0).center().radius(6.0).fill(p.layer2).hover(p.hover)
        .child(text(save).font(crate::style::UI_MED).color(p.text))
}

#[inline(never)]
fn excerpt_card_frame(p: &Pal, bytes: usize, save_btn: Option<El>, body_el: El) -> El {
    let notice = opencode_i18n::t!("rune.scale.tooLarge", size = format!("{} B", opencode_i18n::integer(bytes as i64)));
    let head = row().w_full().gap(8.0).center_y().child(text(notice).font(crate::style::UI).color(p.muted).wrap()).children(save_btn);
    col().w_full().padding(12.0).radius(6.0).fill(p.bg_base).border(0.5, p.ring).gap(4.0).child(head).child(body_el)
}

fn output_view_opt<S: TimelineHost>(p: &Pal, session: &str, id: Option<&str>, raw: &str, shared: Option<Arc<str>>, shell: bool) -> El {
    let (font, ink, lh) = if shell { (TOOL_CODE, p.muted, 20.0) } else { (crate::style::MD, p.text, 22.4) };
    match Excerpt::new(raw) {
        Excerpt::Whole(t) => log::visible_shared::<S>(p, t, shared, font, ink, shell, lh),
        Excerpt::Ends { first, last, bytes } => {
            let save_btn = id.map(|id| {
                let (session, id) = (session.to_owned(), id.to_owned());
                save_raw_button_face(p).on_press(move |s: &mut S, tx: &mut Tx| s.save_tool_output(&session, &id, tx))
            });
            excerpt_card_frame(p, bytes, save_btn, log::visible::<S>(p, &format!("{first}\n…\n{last}"), font, ink, shell, lh))
        }
    }
}

/// `content` in a region at most [`MAX_H`] tall that scrolls the rest, with no scroll bar, as Desktop hides it
/// (`message-part.css:746-755`).
pub fn capped(content: El) -> El {
    // `tool-output` (`tool-renderer.tsx:1725,1758,1796`, `message-part.css:727-730`, `opencode#65785`):
    // click-focusable for keyboard scrolling (`tab_index(-1)`), not a Tab stop, and draws no ring.
    crate::scroller::scroller("scroll").hidden(
        col()
            .w_full()
            .max_h(MAX_H)
            .focusable(true)
            .tab_index(-1)
            .no_focus_ring()
            .role("group")
            .label_static(opencode_i18n::t!("ui.tool.execute.output")),
        content,
    )
}

/// One section of a console.
struct Part {
    name: &'static str,
    fill: Color,
    label: &'static str,
    /// A hairline over it, as it follows the command.
    rule: bool,
}

fn section_text(p: &Pal, words: El, rule_h: f32) -> El {
    col().key("text").w_full().pt(PAD_Y + rule_h).px(PAD_X).pb(PAD_Y).child(readable(p, words).w_full())
}

#[inline(never)]
fn section_frame(p: &Pal, part: Part, words: El, button: El) -> El {
    let rule_h = if part.rule { crate::scroller::border_width(RING) } else { 0.0 };
    let backdrop = el().key("backdrop").absolute(-24.0, -4.0).size(52.0, 36.0).clip_fade_linear(24.0, 8.0, 0.0, 8.0).child(el().w_full().h_full().fill(part.fill));
    let holder = crate::style::hover_reveal(el().key("copy-holder").size(24.0, 24.0).pin(None, Some(4.0 + rule_h), Some(4.0), None)).child(backdrop).child(button);
    // `border-block-start: 0.5px` (`message-part.css:901`) takes one snapped device pixel above
    // `bash-pre`'s 10×12 pt padding (`timeline-next.css:745`, `opencode#67341`).
    let inset = section_text(p, words, rule_h);
    let mut sec = col().key(part.name).w_full().fill(part.fill).child(inset).child(holder);
    // `border-block-start: 0.5px solid border-base` (`message-part.css:901`): one whole device
    // pixel, drawn after the copy button's backdrop, which stops below it.
    if part.rule {
        sec = sec.child(el().key("rule").absolute(0.0, 0.0).w_full().h(rule_h).fill(p.border));
    }
    sec
}

/// One section of the console: its text on its fill, 12 pt in from each edge, and its copy
/// button 4 pt in from the top right. A backdrop of the section's fill sits behind the button,
/// fading out to its left, top and bottom, so text under it softens rather than being cut.
fn section<S: TimelineHost>(
    s: &S, p: &Pal, id: &str, part: Part, words: El, copy: impl Fn(&mut S) -> Option<String> + 'static,
) -> El {
    let copy_key = format!("copy-tool-{id}-{}", part.name);
    let glyph = crate::copied::glyph(s, &copy_key, 14.0, p.icon_muted);
    let button = crate::copied::icon_button_with::<S>(
        p, "copy", copy_key.clone(), crate::copied::is_copied(s, &copy_key), part.label, true, glyph, copy,
    );
    section_frame(p, part, words, button)
}
