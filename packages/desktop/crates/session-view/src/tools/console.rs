//! Shell: "Shell" and its command; open, Desktop's console card (`ConsoleOutput`) of the command
//! over its output, which Execute's output row opens too.

pub(in crate::tools) mod open_card;
mod shell_notice;
mod slot;
use open_card::{output_view_opt, section};
pub(crate) use shell_notice::{
    FinishedShellStamp, ResolvedShellOutput, finished_stamp as finished_shell_stamp,
    item_key_visible as shell_event_key_visible, lookup_finished as lookup_finished_shell,
    resolve_output as resolve_shell_output, shell_console,
};

use std::borrow::Cow;
use std::sync::Arc;

use opencode_kit::model::{ToolPart, ToolStatus};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Color, El, Tx, col, row, text, text_static};

use super::log;
use super::plain::one_line;
use super::{Call, Ctx, Display, Phase, Press, Trigger, body, disclosure, output, trigger};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{INSTANT, TOOL_CODE, readable};

/// Desktop caps a console, a call's input and an error at 240 px and scrolls the rest.
pub const MAX_H: f32 = 240.0;

pub(in crate::tools) struct OpenConsoleArgs<'a> {
    pub(in crate::tools) session: &'a str,
    pub(in crate::tools) id: &'a str,
    pub(in crate::tools) command: Option<(&'a str, Display, bool)>,
    pub(in crate::tools) out: &'a str,
    pub(in crate::tools) shared: Option<Arc<str>>,
}

pub(in crate::tools) struct ScriptConsoleArgs<'a> {
    pub(in crate::tools) session: &'a str,
    pub(in crate::tools) notice_id: &'a str,
    pub(in crate::tools) call_id: Option<&'a str>,
    pub(in crate::tools) code: Option<&'a str>,
    pub(in crate::tools) result: Option<(&'a str, bool)>,
}

/// A shell call: "Shell" and its command on one line; open, the console. It opens while it
/// runs, its output streaming in.
pub fn shell<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, true);
    let out_len = shell_notice::current_output_len(s, Some(cx.session), c);
    let (command, t) = shell_trigger(c, d, out_len);
    if out_len > log::INLINE {
        let card = large_output_shell(s, p, cx, c, d, out_len);
        return shell_hover_wrap(trigger(s, p, cx, c, d, t, Press::Toggle(super::key(c.id)), None), card);
    }
    // Open, the console starts the small gap under the trigger's line, which ends 6 above the
    // trigger's foot (`timeline-next.css:395-402`, `:486-494`).
    let (line, decorated) = super::trigger_line(s, p, cx, c, d, t, Press::Toggle(super::key(c.id)), None);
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
fn shell_trigger<'a>(c: &Call<'a>, d: Display, out_len: usize) -> (&'a str, Trigger) {
    let command = c.summary().command().unwrap_or("");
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
    (command, t)
}

fn large_output_shell<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx<'_>,
    c: &Call<'_>,
    d: Display,
    out_len: usize,
) -> El {
    // Size and the recovery action are useful even while shut. Opening this card changes
    // only its two actual excerpts, never mounts another scrolling console or its chrome.
    let partial = c.summary().truncated || d.phase != Phase::Completed;
    let (session, id) = (cx.session.to_owned(), c.id.to_owned());
    let action = large_output_action_face(p, partial).on_press(move |s: &mut S, tx: &mut Tx| {
        if partial {
            if let Some(value) = super::raw_output(s, &session, &id) {
                tx.copy(value);
            }
        } else {
            s.save_tool_output(&session, &id, tx)
        }
    });
    let excerpt = if d.mounted() {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            open_card::large_output_excerpt(
                p,
                s.knobs(),
                &shell_notice::current_output(s, Some(cx.session), c),
                d.shutting,
            )
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            log::split_bridge::open_card_large_output_excerpt(
                p,
                s.knobs(),
                cx.session,
                c.id,
                d,
                || shell_notice::current_output(s, Some(cx.session), c),
            )
        }
    } else {
        None
    };
    large_output_card(p, out_len, partial, action, excerpt)
}

#[inline(never)]
fn large_output_action_face(p: &Pal, partial: bool) -> El {
    let base = row().key(if partial { "copy-preview" } else { "save-raw" }).role("button")
        .focusable(true).focus_default(p).px(8.0).min_h(28.0).center().radius(6.0).fill(p.layer2).hover(p.hover);
    if partial {
        let save = [opencode_i18n::t!("ui.message.copy"), " · ", opencode_i18n::t!("plugin.file.view.preview")].concat();
        let caption = text(save.as_str()).font(crate::style::UI_MED).color(p.text);
        base.label(save).child(caption)
    } else {
        let save = opencode_i18n::t!("rune.scale.save");
        base.label_static(save).child(text_static(save).font(crate::style::UI_MED).color(p.text))
    }
}

#[inline(never)]
fn large_output_card(p: &Pal, out_len: usize, partial: bool, action: El, excerpt: Option<El>) -> El {
    let count = opencode_i18n::integer(out_len as i64);
    let measure = [if partial { "≥ " } else { "" }, count.as_str(), " B"].concat();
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
pub(in crate::tools) struct CommandFold {
    dy: f32,
    motion: rune::Anim,
    display: Display,
}

impl CommandFold {
    #[inline(never)]
    pub(in crate::tools) fn new(springing: bool, knobs: &rune_knobs::Knobs, display: Display) -> Self {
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
        let first = text(head).font(TOOL_CODE).color(p.text).wrap_anywhere();
        // Keep the first log row's path without mounting a nested virtual list.
        if virtualized { col().child(first.key("0").w_full()) } else { first }
    }

    #[inline(never)]
    fn wrap_words(self, p: &Pal, id: &str, ink: El, measure_node: Option<El>, virtualized: bool, decorated: bool) -> El {
        with_prefixed_key("command-area-", id, |area_key| {
            let mut ink = ink.key("ink").shrink_by(0.0).transition(rune::Transition::none());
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
                let layout = if decorated || shutting_virt { slot::measure(id, area_key, shutting_virt) } else { None };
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
        })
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
#[inline]
pub fn follow<'a>(c: &Call<'a>, running: impl Fn(&str) -> bool) -> Option<(&'a str, bool)> {
    let id = follow_shell_id(c)?;
    Some((id, running(id)))
}

#[inline(never)]
fn follow_shell_id<'a>(c: &Call<'a>) -> Option<&'a str> {
    let sum = c.summary();
    let (id, st) = (sum.shell_id().filter(|s| !s.is_empty())?, sum.meta_status());
    let saved = st.is_some_and(|s| matches!(s, "completed" | "exited" | "timeout" | "killed"));
    if saved || *c.status == opencode_kit::model::ToolStatus::Pending {
        return None;
    }
    Some(id)
}

/// Whether shell call `c`'s console shows: Desktop reads a shell's output only while its
/// console is mounted, as its card is open.
pub fn console_open<S: TimelineHost>(s: &S, c: &Call) -> bool {
    let default = super::default_open(s, c);
    with_prefixed_key("tool:", c.id, |k| crate::disclosure::is_open(s, k, default)) || shell_notice::event_open(s, c)
}

/// Whether `tool` is a shell call whose console may read its shell ([`follow`]), or a script
/// holding such calls.
pub fn has_followable_shell(tool: &ToolPart) -> bool {
    match tool.name.as_str() {
        "shell" => follow_shell_id(&Call::from_payload(&tool.id, &tool.name, &tool.status, &tool.payload)).is_some(),
        "execute" => tool.status != ToolStatus::Pending
            && tool.payload.summary().execute().is_some_and(|e| e.followed_shells().next().is_some()),
        _ => false,
    }
}

/// Visits each shell call of `tool` whose console shows (`open`) and may read its shell: the call
/// itself, or the rows a script's inner calls flatten into. `may_open` rules out a script's row
/// by its ID before that row is built.
pub fn each_open_shell(
    tool: &ToolPart,
    may_open: impl Fn(&str) -> bool,
    open: impl Fn(&Call<'_>) -> bool,
    mut visit: impl FnMut(&Call<'_>),
) {
    if tool.name == "shell" {
        let call = Call::from_payload(&tool.id, &tool.name, &tool.status, &tool.payload);
        if follow_shell_id(&call).is_some() && open(&call) { visit(&call); }
        return;
    }
    let Some(exec) = tool.payload.summary().execute().filter(|_| tool.name == "execute") else { return };
    for (index, inner) in exec.followed_shells() {
        let id = format!("{}:call:{index}", tool.id);
        if !may_open(&id) { continue; }
        let status = inner.status.tool_status();
        let payload = opencode_kit::model::ToolPayload::from_synthetic(inner, &tool.id, None);
        let call = Call::from_payload(&id, &inner.tool, &status, &payload);
        if follow_shell_id(&call).is_some() && open(&call) { visit(&call); }
    }
}

/// Whether the console of a script's shell row `id` may show, without building the row.
pub fn script_console_may_open<S: TimelineHost>(s: &S, id: &str) -> bool {
    s.flatten_code_mode() && with_prefixed_key("tool:", id, |k| crate::disclosure::is_open(s, k, true))
}

/// Shell output inset (`timeline-next.css:745`, `opencode#67341`): `padding: 10px 12px`.
const PAD_X: f32 = 12.0;
const PAD_Y: f32 = 10.0;
const RADIUS: f32 = 6.0;
/// The ring's width in CSS px (`message-part.css:806`): it lays out on whole device pixels and the
/// sections sit inside it, rounded concentrically.
const RING: f32 = 0.5;

/// Threshold above which console text virtualizes into bounded chunks instead of shaping as one
/// giant `wrap_anywhere` `text` node (`4 KiB` or `120` lines).
const VIRTUAL_CONSOLE_BYTES: usize = 4 * 1024;
const VIRTUAL_CONSOLE_LINES: usize = 120;
const VIRTUAL_CHUNK_BYTES: usize = 1024;

#[derive(Clone, Copy)]
pub(in crate::tools) enum ConsoleFold {
    Static,
    Command(CommandFold),
}

#[inline(never)]
pub(in crate::tools) fn console_shell(p: &Pal, mut stack: El, fold: ConsoleFold, fade: bool) -> El {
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

pub(super) fn highlight_cache_bytes() -> usize {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let highlight = open_card::highlight_cache_bytes();
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let highlight = log::split_bridge::open_card_highlight_cache_bytes();
    highlight.saturating_add(slot::cache_bytes()).saturating_add(shell_notice::cache_bytes())
}

pub(super) fn rest_trim(full_rest: bool) {
    if full_rest {
        slot::clear_on_rest();
        shell_notice::clear_on_rest();
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    open_card::rest_trim(full_rest);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    log::split_bridge::open_card_rest_trim(full_rest);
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

/// Desktop's console card (`ConsoleOutput`, `message-part.css:801-918`): the command over its
/// result, each with a copy button, scrolling together inside one region capped at [`MAX_H`]
/// (`bash-scroll`, no scroll bar). The ring stays whole round all four corners, the scroll
/// viewport clipped concentrically inside it.
pub fn console<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, command: Option<(&str, Display, bool)>, out: &str, shared: Option<Arc<str>>) -> El {
    if let Some((cmd, d, decorated)) = command
        && !d.mounted()
        && out.is_empty()
    {
        let f = CommandFold::new(crate::disclosure::springing(s), s.knobs(), d);
        // A shimmering Shell title has the ordinary label width. Its static
        // replacement uses a heavier font, so keep measuring that case.
        let bold = d.busy() && s.software_decorative_reduced();
        return console_collapsed(p, id, cmd, f, decorated || bold);
    }
    let args = OpenConsoleArgs { session, id, command, out, shared };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { open_card::open_console(s, p, args) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { log::split_bridge::open_card_console(s, p, args) }
}

#[inline(never)]
fn console_collapsed(p: &Pal, id: &str, cmd: &str, f: CommandFold, decorated: bool) -> El {
    let virtualized = exceeds_inline_console(cmd);
    let words = f.wrap_words(p, id, CommandFold::collapsed_ink(p, cmd, virtualized), None, virtualized, decorated);
    let stack = col().key("bash-body").w_full().child(col().key("command").w_full().child(section_text(p, words, 0.0)));
    console_shell(p, stack, ConsoleFold::Command(f), false)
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
    let args = ScriptConsoleArgs { session, notice_id, call_id, code, result };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { open_card::script_console(s, p, args, copy_code, copy_result) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { log::split_bridge::open_card_script_console(s, p, args, copy_code, copy_result) }
}

/// Resolve by identity on a user action; mounting the card never clones a whole raw output.
#[inline]
pub fn with_call<S: TimelineHost, R>(s: &S, session: &str, id: &str, f: impl FnOnce(Call<'_>) -> R) -> Option<R> {
    s.with_transcript(session, |t| {
        if let Some(call) = find_call_in_transcript(t, id) {
            return Some(f(call));
        }
        let synth = find_synthetic_call(t, id)?;
        Some(f(Call::from_payload(&synth.id, &synth.name, &synth.status, &synth.payload)))
    })
    .flatten()
}

#[inline(never)]
fn find_call_in_transcript<'a>(t: &'a opencode_kit::model::Transcript, id: &str) -> Option<Call<'a>> {
    use opencode_kit::model::{Message, Part};
    for m in t.messages.iter().rev() {
        let a = match m { Message::Assistant(a) => a, Message::Note { step, .. } => step, _ => continue };
        for part in a.parts.iter().rev() {
            if let Part::Tool(t) = part && &*t.id == id {
                return Some(Call::from_payload(&t.id, &t.name, &t.status, &t.payload));
            }
        }
    }
    None
}

#[inline(never)]
fn find_synthetic_call(
    t: &opencode_kit::model::Transcript,
    id: &str,
) -> Option<crate::turns::codemode::SyntheticTool> {
    let (parent_id, idx) = id.rsplit_once(":call:")?;
    idx.parse::<usize>().ok()?;
    let parent = find_call_in_transcript(t, parent_id)?;
    if parent.name != "execute" {
        return None;
    }
    let parts = crate::turns::codemode::flatten_execute_parts(
        parent.id,
        parent.status,
        parent.payload,
        &[],
        false,
    )?;
    parts.into_iter().find(|p| p.id == id)
}

pub fn current_output<'a, S: TimelineHost>(s: &'a S, c: &Call<'a>) -> Cow<'a, str> {
    shell_notice::current_output(s, s.active_session_id(), c)
}

/// Uncompressed byte length of [`current_output`] without decompressing cold payloads.
pub fn current_output_len<S: TimelineHost>(s: &S, c: &Call<'_>) -> usize {
    shell_notice::current_output_len(s, s.active_session_id(), c)
}

pub fn output_view<S: TimelineHost>(p: &Pal, session: &str, id: &str, raw: &str, shell: bool) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { open_card::output_view_opt::<S>(p, session, Some(id), raw, None, shell) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { log::split_bridge::open_card_output_view::<S>(p, session, id, raw, shell) }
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
