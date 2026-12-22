//! Compactions in the timeline, as Desktop draws them (`message-content.tsx`,
//! `session-compaction.css`, `timeline-separator.tsx`).
//!
//! Every compaction is a quiet divider: light gathers along its lines toward the label while it
//! runs, the label reads Compacting, then Compacted, and pressing it opens the summary (Desktop's
//! `quiet-compaction`). One that failed is loud: a divider opens it, a divider saying how it
//! ended closes it, and an error card follows. One the server admitted but hasn't started is a
//! divider of its own.

use std::f32::consts::FRAC_PI_2;
use std::sync::OnceLock;

use opencode_kit::model::{Compaction, CompactionStatus, Tokens};
use rune::{AnimExt, Color, Curve, Cursor, Cycle, Easing, Effect, El, LoopSpec, Spring, SpringPair, Transition, Tx, col, el, row, text};

use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{BUBBLE, UI, readable};

/// One pass of the light along the lines and of the glint on the label, in seconds.
const CYCLE: f32 = 3.2;
/// Nominal sample rate for the compaction beam and glint (matches Soft Radar and text shimmer).
const COMPACTION_FPS: f32 = rune::AnimRate::DEFAULT_ICON_FPS;

/// One row of a compaction in the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Piece {
    Quiet,
    Start,
    /// The divider that says how it ended.
    End,
    Error,
}

impl Piece {
    pub fn key(self, id: &str) -> String {
        let name = match self {
            Piece::Quiet => "quiet",
            Piece::Start => "start",
            Piece::End => "end",
            Piece::Error => "error",
        };
        format!("cmp-{id}-{name}")
    }
}

/// Quiet unless it failed: a manual compaction and an automatic one look the same.
pub fn quiet(c: &Compaction) -> bool {
    c.status != CompactionStatus::Failed
}

/// The rows `c` takes, top to bottom. A failed compaction has no summary to open, so it draws
/// only the divider saying how it ended (`compaction.tsx:95-97`, `opencode#67519`).
pub fn pieces(c: &Compaction) -> Vec<Piece> {
    if quiet(c) {
        return vec![Piece::Quiet];
    }
    let mut v = vec![Piece::End];
    if error(c).is_some() {
        v.push(Piece::Error);
    }
    v
}

/// Whether `piece` draws as a divider.
pub fn is_divider(piece: Piece) -> bool {
    piece != Piece::Error
}

#[inline(never)]
fn end_divider_el(p: &Pal, c: &Compaction, run: Run) -> El {
    let label = [outcome(c).to_owned(), usage(c).unwrap_or_default()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ");
    divider_inner(p, &label, run).key("ended").transition(Transition::none())
}

/// Piece `piece` of compaction `c`, a divider at `run`.
pub fn view<S: TimelineHost>(s: &S, p: &Pal, c: &Compaction, piece: Piece, run: Run) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { view_impl(s, p, c, piece, run) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::compaction_view(s, p, c, piece, run) }
}
fn view_impl<S: TimelineHost>(s: &S, p: &Pal, c: &Compaction, piece: Piece, run: Run) -> El {
    match piece {
        Piece::Quiet => quiet_view(s, p, c, run),
        Piece::Start => divider_inner(p, opencode_i18n::t!("ui.messagePart.compaction.started"), run),
        Piece::End => end_divider_el(p, c, run),
        Piece::Error => error_card(p, error(c).unwrap_or_default()),
    }
}

type MermaidStamp = (Option<u64>, u64);
type AsyncStamp = Option<(Option<u64>, Option<MermaidStamp>, Option<u64>)>;

#[inline(never)]
fn hash_memo_stamp(
    c: &Compaction,
    piece: Piece,
    run: Run,
    flags: [bool; 5],
    async_ver: AsyncStamp,
    knobs: &rune_knobs::Knobs,
    width_bits: u32,
) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let tokens = c.tokens.as_ref().map(|t| (t.input, t.output, t.reasoning, t.cache_read, t.cache_write));
    let mut h = DefaultHasher::new();
    (
        &c.id,
        std::mem::discriminant(&c.status),
        c.manual,
        &c.summary,
        c.native,
        &c.error,
        c.created,
        tokens,
        piece,
        run,
        (flags, async_ver),
        [
            crate::style::sticky_top().to_bits(),
            crate::disclosure::fold(knobs).duration.to_bits(),
            knobs.get(&crate::disclosure::FOLD_FEATHER).to_bits(),
            width_bits,
        ],
    )
        .hash(&mut h);
    h.finish()
}

mod ops {
    use rune::Tx;
    use rune_knobs::Knobs;

    use crate::TimelineHost;
    use crate::diagram::Diagrams;
    use crate::disclosure::Disclosures;

    pub(super) trait CompactionOps: 'static {
        fn expanded(&self) -> &Disclosures;
        fn math_client(&self) -> Option<&rune_kit::math::Client>;
        fn diagrams(&self) -> &Diagrams;
        fn code_blocks_version(&self) -> u64;
        fn markdown_width(&self, body: &str) -> (f32, bool);
        fn reduced_motion(&self) -> bool;
        fn is_settled_software(&self) -> bool;
        fn software_decorative_reduced(&self) -> bool;
        fn knobs(&self) -> &Knobs;
        fn press_fold(&mut self, tx: &mut Tx, key: &str, row: &str, header: &str, hint: f32);
    }

    const _: Option<&dyn CompactionOps> = None;

    impl<S: TimelineHost> CompactionOps for S {
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn math_client(&self) -> Option<&rune_kit::math::Client> { <S as TimelineHost>::math_client(self) }
        fn diagrams(&self) -> &Diagrams { <S as TimelineHost>::diagrams(self) }
        fn code_blocks_version(&self) -> u64 { <S as TimelineHost>::code_blocks_version(self) }
        fn markdown_width(&self, body: &str) -> (f32, bool) { crate::timeline::group_hash::markdown_width(self, body) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn is_settled_software(&self) -> bool { <S as TimelineHost>::is_settled_software(self) }
        fn software_decorative_reduced(&self) -> bool { <S as TimelineHost>::software_decorative_reduced(self) }
        fn knobs(&self) -> &Knobs { <S as TimelineHost>::knobs(self) }
        fn press_fold(&mut self, tx: &mut Tx, key: &str, row: &str, header: &str, hint: f32) {
            let _ = crate::disclosure::press_fold(self, tx, key, row, header, hint);
        }
    }
}

#[inline(never)]
fn memo_stamp_ops(s: &dyn ops::CompactionOps, c: &Compaction, piece: Piece, run: Run) -> u64 {
    let state = (piece == Piece::Quiet).then(|| s.expanded().get_parts("cmp-", &c.id, "-quiet")).flatten();
    let open = state == Some(crate::disclosure::Disclosure::Open);
    let shutting = matches!(state, Some(crate::disclosure::Disclosure::Shutting { .. }));
    let (async_ver, width_bits) = if open || shutting {
        let body = summary(c);
        let has_math = rune_kit::math::may_have_math(body);
        if has_math && let Some(m) = s.math_client() {
            m.hold();
        }
        let math_ver = has_math.then(crate::timeline::math_version_tracked);
        let has_fence = body.contains("```") || body.contains("~~~");
        let hidden = (has_fence && crate::timeline::group_hash::has_mermaid_fence(body)).then(|| (s.diagrams().open_id(), rune_kit::mermaid::web_ready_generation()));
        let (w, _) = s.markdown_width(body);
        (Some((math_ver, hidden, has_fence.then(|| s.code_blocks_version()))), w.to_bits())
    } else {
        (None, 0)
    };
    let flags = [open, shutting, s.reduced_motion(), s.is_settled_software(), s.software_decorative_reduced()];
    hash_memo_stamp(c, piece, run, flags, async_ver, s.knobs(), width_bits)
}

/// Allocation-free memo stamp for a settled (`status != Running`) compaction row.
#[inline]
pub(crate) fn memo_stamp<S: TimelineHost>(s: &S, c: &Compaction, piece: Piece, run: Run) -> u64 {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { memo_stamp_ops(s, c, piece, run) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::compaction_memo_stamp(s, c, piece, run) }
}

/// A compaction the server admitted but hasn't started.
pub fn queued<S: TimelineHost>(_s: &S, p: &Pal, run: Run) -> El {
    divider_inner(p, opencode_i18n::t!("ui.messagePart.compaction.queued"), run)
}

/// Line to line, in points, for dividers stacked back to back.
pub const DIVIDER_GAP_PT: f32 = 28.0;

/// The height of a divider's words, which its lines run through the middle of.
pub const WORDS: f32 = 16.0;

/// What sits beside a divider, on one side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Beside {
    /// Rows with no room of their own toward it, as a reply's text: the turn's usual 16.
    #[default]
    Other,
    /// A row that brings its own room: a prompt (its copy line under it), Working, the end.
    Spaced,
    /// Another divider: the two lines sit [`DIVIDER_GAP_PT`] apart.
    Divider,
}

/// What sits above and below a divider, and who holds the room over its words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Run {
    pub above: Beside,
    pub below: Beside,
    pub over: Over,
}

/// Who holds the room over a divider's words. The row above holds the room between two rows,
/// never the lower row (official `timeline-next/spacing.ts` `timelineGaps`, where a divider is a
/// row like any other; `packages/app/AGENTS.md` "Rows that load above the reader"): a divider
/// that took it on top would change when the row before it loads, and move what is on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Over {
    /// The divider: it starts the session, and nothing loads above it.
    #[default]
    Own,
    /// The divider: it follows the running turn's tail (`Working` lane), so a queued compaction
    /// arriving beneath the tail carries its own `L` clearance without altering the tail's height.
    Tail,
    /// The row above it, under what that row shows.
    Above,
    /// Nobody yet: older messages are still to load above it, and the row that lands there will.
    Waiting,
}

#[inline(never)]
fn side_pt(beside: Beside) -> f32 {
    match beside {
        Beside::Other | Beside::Spaced => 0.0,
        Beside::Divider => (DIVIDER_GAP_PT - WORDS) / 2.0,
    }
}

#[inline(never)]
fn space_pt(run: Run) -> (f32, f32) {
    let over = match run.over {
        Over::Own => 8.0,
        Over::Tail => (crate::timeline::rhythm::L - crate::working::LANE_TEXT_BOTTOM).max(0.0).round(),
        Over::Above | Over::Waiting => 0.0,
    };
    (over, side_pt(run.below))
}

#[inline(never)]
fn divider_inner(p: &Pal, label: &str, run: Run) -> El {
    divider_of_inner(p, text(label.to_owned()).key("label").font(UI).color(p.faint).truncate_fade(), run)
}

#[inline(never)]
pub(crate) fn divider_of_inner(p: &Pal, words: El, run: Run) -> El {
    // The lines keep some length when long words (a moved session's folder) fill the row.
    let line = |key: &'static str| el().key(key).h(1.0).grow(1.0).min_w(24.0).fill(p.border_muted);
    col().w_full().child(divider_bar(line("start"), words, line("end"), space_pt(run)).key("separator"))
}

/// Stack half-gap when `beside` is another divider ([`DIVIDER_GAP_PT`] line to line); non-divider
/// block spacing (`L` 32 pt / `S` 16 pt) is owned by `timeline::rhythm` (`timeline-next/spacing.ts`,
/// `separator.tsx`, `compaction.tsx`).
pub fn side<S: TimelineHost>(_s: &S, beside: Beside) -> f32 { side_pt(beside) }

/// The room over and under a divider's words at `run`, in its own row: 8 pt when it starts the
/// session (`timeline_top` supplies the other 8 pt), `L - LANE_TEXT_BOTTOM` below an active turn
/// tail, else none where the row above holds it ([`Over`]).
pub fn space<S: TimelineHost>(_s: &S, run: Run) -> (f32, f32) { space_pt(run) }

/// Flat muted hairlines flank the label (OpenCode b181df309d, `timeline-separator.tsx`).
pub fn divider<S: TimelineHost>(_s: &S, p: &Pal, label: &str, run: Run) -> El { divider_inner(p, label, run) }

/// The divider around any `words`, such as a label with its value (a moved session's folder).
pub fn divider_of<S: TimelineHost>(_s: &S, p: &Pal, words: El, run: Run) -> El { divider_of_inner(p, words, run) }

/// A divider's row: `words` between its two lines, with `(over, under)` room around them.
fn divider_bar(start: El, words: El, end: El, (over, under): (f32, f32)) -> El {
    row().w_full().pt(over).pb(under).gap(12.0).center_y().child(start).child(words).child(end)
}

/// How far a divider's line runs from its outer end before it reaches full strength, as a
/// fraction of the line.
const RAMP: f32 = 0.7;

/// Paints a quiet compaction's hairline: from nothing at its outer end to the strong border
/// [`RAMP`] of the way in. `end`: the line after the words, which mirrors the first.
fn hairline(p: &Pal, line: El, end: bool) -> El {
    let strong = p.q.border_strong;
    let clear = Color { a: 0.0, ..strong };
    line.linear_gradient(if end { -FRAC_PI_2 } else { FRAC_PI_2 }, [(0.0, clear), (RAMP, strong)])
}

fn summary(c: &Compaction) -> &str {
    if c.status == CompactionStatus::Failed { "" } else { c.summary.trim() }
}

/// What a failure says in its card: none for a cancel or an interruption, which the divider says.
fn error(c: &Compaction) -> Option<&str> {
    let (ty, message) = c.error.as_ref().filter(|_| c.status == CompactionStatus::Failed)?;
    (!matches!(ty.as_str(), "aborted" | "compaction.interrupted") && !message.is_empty()).then_some(message.as_str())
}

pub fn outcome(c: &Compaction) -> &'static str {
    match (c.status, c.error.as_ref().map(|e| e.0.as_str())) {
        (CompactionStatus::Failed, Some("aborted")) => opencode_i18n::t!("ui.messagePart.compaction.cancelled"),
        (CompactionStatus::Failed, Some("compaction.interrupted")) => opencode_i18n::t!("ui.messagePart.compaction.interrupted"),
        (CompactionStatus::Failed, _) => opencode_i18n::t!("ui.messagePart.compaction.failed"),
        (CompactionStatus::Completed, _) if c.native => opencode_i18n::t!("ui.messagePart.providerCompaction"),
        _ => opencode_i18n::t!("ui.messagePart.compaction"),
    }
}

/// The compaction request's own usage, "12.3K in · 1.1K out": none while it runs or when it
/// used nothing.
pub fn usage(c: &Compaction) -> Option<String> {
    let t: &Tokens = c.tokens.as_ref().filter(|_| c.status != CompactionStatus::Running)?;
    let input = t.input + t.cache_read + t.cache_write;
    let output = t.output + t.reasoning;
    (input + output > 0).then(|| opencode_i18n::t!("ui.messagePart.compaction.usage", input = compact(input), output = compact(output)))
}

/// `Intl.NumberFormat` with compact notation and at most one fraction digit: 999, 1K, 12.3K, 1.5M.
pub fn compact(n: u64) -> String {
    let mut v = n as f64;
    let mut unit = 0;
    const UNITS: [&str; 5] = ["", "K", "M", "B", "T"];
    while unit + 1 < UNITS.len() && (v * 10.0).round() / 10.0 >= 1000.0 {
        v /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        return n.to_string();
    }
    let r = (v * 10.0).round() / 10.0;
    let s = if r.fract() == 0.0 { format!("{r:.0}") } else { format!("{r:.1}") };
    format!("{s}{}", UNITS[unit])
}

/// Desktop's error card: the danger accent down its left edge and the message in body text.
fn error_card(p: &Pal, message: &str) -> El {
    let accent = el().key("accent").pin(Some(0.0), Some(8.0), None, Some(8.0)).w(2.0).radius(2.0).fill(p.danger);
    let body = readable(p, text(message.to_owned()).font(BUBBLE).color(p.text).wrap_anywhere().w_full());
    row().key("error-card").w_full().pt(10.0).pb(10.0).pl(10.0).pr(12.0).child(accent).child(body)
}

// ---------------------------------------------------------------------------------------------
// The quiet divider

struct QuietDividerSpec {
    running: bool,
    expandable: bool,
    open: bool,
    start: f64,
    poll_clock: f64,
    motion_flags: [bool; 3],
    run: Run,
}

#[inline(never)]
fn quiet_divider_face(p: &Pal, spec: QuietDividerSpec) -> El {
    let sw_quiet = spec.motion_flags[2];
    let words = quiet_label(p, spec.running, spec.open, spec.start, spec.motion_flags);
    let left = quiet_line(p, spec.running, spec.start, spec.poll_clock, sw_quiet, false);
    let right = quiet_line(p, spec.running, spec.start, spec.poll_clock, sw_quiet, true);
    let divider = divider_bar(left, words, right, space_pt(spec.run))
        // A server status is not an entrance. Only ongoing work inside this divider cycles.
        .key("divider")
        .label(if spec.running { opencode_i18n::t!("ui.messagePart.compaction.running") } else { opencode_i18n::t!("ui.messagePart.compaction.done") })
        .transition(Transition::none());
    if spec.expandable {
        divider.role("button").expanded(spec.open).radius(4.0).focus_default(p).hover_group_focus().cursor(Cursor::Pointer)
    } else {
        divider
    }
}

#[inline(never)]
fn quiet_layout_frame(p: &Pal, c: &Compaction, run: Run, divider: El, flags: [bool; 3], summary_md: Option<El>) -> El {
    let [expandable, open, shutting] = flags;
    let (over, under) = space_pt(run);
    let summary_gap = if open || shutting {
        (crate::timeline::rhythm::M - under - crate::timeline::rhythm::prose_top_inset(summary(c))).max(0.0).round()
    } else {
        0.0
    };
    let mut bar = col().key("bar").w_full().child(divider);
    if expandable {
        // Keep `bar` opaque before opening so opening at the pinned end never tweens its fill
        // from transparent and lets rising summary lines bleed through `"Compacted"` (`style.rs`).
        bar = bar.fill(p.bg_base);
    }
    let mut bar_anchor = None;
    if open || shutting {
        // While open it sticks to the timeline's top until the summary scrolls past, so it shuts
        // from anywhere in it; the summary softens into its fill as a tool group's steps do.
        // Shutting from there, the summary slides away under it, never over it. Keep `bar`'s
        // in-flow height (`over + WORDS + under`) invariant across Open, Shutting, Shut, and every
        // `Over` variant; cover the bottom room with an out-of-flow opaque strip (matching
        // `turns/view.rs`) so scrolling lines never press against `Compacted`.
        const STICKY_UNDER: f32 = 12.0;
        let pad_under = STICKY_UNDER.min(summary_gap);
        let sticky = crate::style::sticky_top();
        let soft = rune::Shadow { y: 10.0, blur: 20.0, color: p.bg_base, ..Default::default() };
        bar = bar.fill(p.bg_base).sticky_top(sticky).stuck_shadow(soft);
        if pad_under > 0.0 {
            bar = bar.child(el().key("pad").pin(Some(0.0), Some(over + WORDS), Some(0.0), None).h(pad_under).fill(p.bg_base).inert().a11y_hidden());
        }
        (bar_anchor, bar) = crate::recall::track_sticky_header(&format!("{}/bar", Piece::Quiet.key(&c.id)), sticky, bar);
    }
    let mut out = col().w_full().children(bar_anchor).child(bar);
    if let Some(md) = summary_md {
        let summary_el = col().key("summary").w_full()
            // Match official QuietCompaction (`compaction.tsx:176`, `gap-[var(--timeline-gap-m)]`).
            .pt(summary_gap)
            .pb(if run.below == Beside::Divider { 8.0 } else { 0.0 })
            .transition(Transition::none())
            .child(md)
            .children(usage(c).map(|u| text(u).key("usage").font(UI).color(p.faint).mt(8.0)));
        // Shutting, the summary stays laid out below a row that is only the divider, and the
        // row's clip folds it away; the box keeps its path, so a press never remounts it.
        let held = col().key("summary-box").w_full().transition(Transition::none());
        out = out.child(if open { held } else { held.h(0.0) }.child(summary_el));
    }
    out
}

fn quiet_view<S: TimelineHost>(s: &S, p: &Pal, c: &Compaction, run: Run) -> El {
    let running = c.status == CompactionStatus::Running;
    // Only the active divider needs a phase. Read the untracked poll clock and wall clock so
    // an active compaction divider never subscribes `timeline-fade` to the 165 Hz frame clock.
    let poll_clock = if running { s.working_state().poll_clock() } else { 0.0 };
    let start = if running { poll_clock - s.now_ms_untracked().saturating_sub(c.created).max(0) as f64 / 1000.0 } else { 0.0 };
    let body = summary(c);
    let expandable = !running && !body.is_empty();
    let key = Piece::Quiet.key(&c.id);
    let open = expandable && s.expanded().contains(&key);
    // Shutting, the summary stays mounted under the row's clip until the fold lands.
    let shutting = expandable && !open && crate::disclosure::is_shutting(s, &key);
    let motion_flags = [s.reduced_motion(), s.is_settled_software(), s.software_decorative_reduced()];
    let mut divider = quiet_divider_face(p, QuietDividerSpec { running, expandable, open, start, poll_clock, motion_flags, run });
    if expandable {
        let id = c.id.clone();
        divider = divider.on_press(move |s: &mut S, tx: &mut Tx| press(s, tx, &id));
    }
    let summary_md = (open || shutting).then(|| {
        let (width, bool_code_ov) = crate::timeline::group_hash::markdown_width(s, body);
        let wrap = crate::style::CodeWrap::default()
            .with_overflow_frame(bool_code_ov.then(|| crate::genui::column_frame_key(s)).flatten());
        crate::style::markdown_styled_wrap::<S>(
            p, body, 0.0, false, crate::style::markdown_style(p, p.muted, width),
            &[], Vec::new(), None, &[], None, None, wrap,
        )
    });
    quiet_layout_frame(p, c, run, divider, [expandable, open, shutting], summary_md)
}

#[inline(never)]
fn press_ops(s: &mut dyn ops::CompactionOps, tx: &mut Tx, id: &str) {
    let row = Piece::Quiet.key(id);
    s.press_fold(tx, &row, &row, &format!("{row}/bar"), 0.0);
}

/// Opens or shuts quiet compaction `id`'s summary immediately without layout or growth motion.
/// The timeline holds as a tool group's does (Desktop's virtualizer: its `QuietCompaction` keeps
/// no anchor of its own): opening at the timeline's end keeps the end and the divider rides up,
/// scrolled up the summary pushes what's below it down; shutting holds the divider where it was
/// pressed, stuck to the top or not.
#[inline]
pub fn press<S: TimelineHost>(s: &mut S, tx: &mut Tx, id: &str) {
    press_ops(s, tx, id);
}

/// A divider's hairline that brightens when the compaction ends, with a light that gathers
/// toward the label while it runs. `end`: the line after the label, which mirrors the first.
#[inline(never)]
fn quiet_line(p: &Pal, lit: bool, start: f64, poll_clock: f64, sw_quiet: bool, end: bool) -> El {
    let op_motion: rune::Anim = if sw_quiet { crate::style::INSTANT } else { Curve::tween(0.36, Easing::EASE_OUT).into() };
    let base = el()
        .key("base")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .opacity(if lit { 0.6 } else { 1.0 })
        .opacity_motion(op_motion);
    let base = hairline(p, base, end);
    let mut line = el().key(if end { "end" } else { "start" }).h(1.0).grow(1.0).min_w(0.0).clip_soft(0.0).child(base);
    if lit && !sw_quiet {
        line = line.child(light(p, start, poll_clock, end));
    }
    line
}

/// The light's width, as a fraction of its line.
const BEAM: f32 = 0.4;
/// Where the light starts and ends each pass, in light widths from the line's outer end.
const SLIDE: (f32, f32) = (-1.0, 2.5);
/// Where the light is brightest, as a fraction of its width from its outer edge.
const PEAK: f32 = 0.65;

/// The light: [`BEAM`] of the line wide, it slides in from the outer end and off past the label
/// in the first 70% of each cycle, fading up as it comes and out as it reaches the label. It fades
/// out over 360 ms when the compaction ends.
#[inline(never)]
fn light(p: &Pal, start: f64, poll_clock: f64, end: bool) -> El {
    let peak = Color { a: p.muted.a * 0.55, ..p.muted };
    let clear = Color { a: 0.0, ..p.muted };
    let (from, to) = if end { (-SLIDE.0, -SLIDE.1) } else { SLIDE };
    let slide = LoopSpec {
        delay: loop_delay(poll_clock, start),
        ..LoopSpec::slide(f64::from(CYCLE), [from, 0.0], [to, 0.0]).easing(travel()).fps(COMPACTION_FPS)
    };
    let beam = el()
        .key("beam")
        .pin((!end).then_some(0.0), Some(0.0), end.then_some(0.0), None)
        .w_frac(BEAM)
        .h_full()
        .linear_gradient(if end { -FRAC_PI_2 } else { FRAC_PI_2 }, [(0.0, clear), (PEAK, peak), (1.0, clear)])
        .looping(slide);
    el().key("light").absolute(0.0, 0.0).w_full().h_full().cycle(cycle(start, light_stops())).a11y_hidden().transition(fade_out(0.36)).child(beam)
}

/// "Compact" with its ending: "ing" rolls up and out, then "ed" rolls up into its place, in a box
/// as wide as the wider so nothing beside it moves. While it runs, a brighter copy warms the
/// label each time the lights land on it.
#[inline(never)]
fn quiet_label(p: &Pal, running: bool, open: bool, start: f64, [calm, software, sw_quiet]: [bool; 3]) -> El {
    // Keep the shared start on a grapheme boundary (`splitEnding`, opencode#65644) without `unicode-segmentation`:
    // marks stay with their base (Bengali/Divehi/Dzongkha); a split-point space moves to the endings (Hindi).
    let (running_w, done_w) = (opencode_i18n::t!("ui.messagePart.compaction.running"), opencode_i18n::t!("ui.messagePart.compaction.done"));
    let ext = |u: u32| matches!(u, 0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7 | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC | 0x06DF..=0x06E4 | 0x06E7..=0x06E8 | 0x06EA..=0x06ED | 0x07A6..=0x07B0 | 0x0A70..=0x0A71 | 0x0A75 | 0x0D81..=0x0D83 | 0x0DCA..=0x0DDF | 0x0DF2..=0x0DF3 | 0x0E31 | 0x0E33..=0x0E3A | 0x0E47..=0x0E4E | 0x0EB1 | 0x0EB3..=0x0EBC | 0x0EC8..=0x0ECE)
        || matches!(u, 0x0F71..=0x0F84 | 0x0F86..=0x0F87 | 0x0F8D..=0x0FBC | 0x0FC6 | 0x102D..=0x1037 | 0x1039..=0x103E | 0x1160..=0x11FF | 0x135D..=0x135F | 0x17B4..=0x17D3 | 0x17DD | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x200C..=0x200D | 0x20D0..=0x20FF | 0x302A..=0x302F | 0x3099..=0x309A | 0xD7B0..=0xD7FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0xFF9E..=0xFF9F | 0x1F3FB..=0x1F3FF | 0xE0100..=0xE01EF) || (matches!(u, 0x0900..=0x0D7F) && matches!(u & 0x7F, 0x01..=0x03 | 0x3B..=0x3C | 0x3E..=0x4D | 0x51..=0x53 | 0x57 | 0x62..=0x63) && u != 0x0B83);
    let link = |u: u32| matches!(u, 0x094D | 0x09CD | 0x0ACD | 0x0B4D | 0x0C4D | 0x0D4D | 0x1039 | 0x17D2); let lead = |u: u32| matches!(u, 0x1100..=0x115F | 0xA960..=0xA97C);
    let joins = |p: &str, n: char| { let u = u32::from(n); ext(u) || (n == '\n' && p.ends_with('\r')) || (!n.is_ascii() && (p.ends_with('\u{200D}') || (n.is_alphabetic() && p.chars().rev().map(u32::from).find(|&c| !ext(c) || link(c) || c == 0x200C).is_some_and(link)))) || (matches!(u, 0x1F1E6..=0x1F1FF) && (p.chars().rev().take_while(|&c| matches!(u32::from(c), 0x1F1E6..=0x1F1FF)).count() & 1) == 1) || ((lead(u) || matches!(u, 0xAC00..=0xD7A3)) && p.chars().next_back().is_some_and(|c| lead(u32::from(c)))) };
    let mut shared = running_w.char_indices().zip(done_w.chars()).take_while(|((_, a), b)| a == b).last().map_or(0, |((i, a), _)| i + a.len_utf8());
    while shared > 0 && [running_w, done_w].into_iter().any(|s| s[shared..].chars().next().is_some_and(|n| joins(&running_w[..shared], n))) { shared = running_w[..shared].char_indices().next_back().map_or(0, |(i, _)| i); }
    let shared = running_w[..shared].trim_end().len();
    let (stem, ing, ed) = (&running_w[..shared], &running_w[shared..], &done_w[shared..]);
    let width = |w: &str| rune::text::measure(w, &[], UI, None).0;
    let ending_w = width(ing).max(width(ed)).ceil();
    let quiet = calm || sw_quiet;
    let shift = if quiet { 0.0 } else { 3.0 };
    let blur = if quiet || software { 0.0 } else { 2.0 };
    let out: rune::Anim = if sw_quiet { crate::style::INSTANT } else { Curve::tween(0.2, Easing::cubic(0.4, 0.0, 1.0, 1.0)).into() };
    let into: rune::Anim = if sw_quiet { crate::style::INSTANT } else { Curve::tween(0.28, Easing::cubic(0.2, 0.8, 0.2, 1.0)).delay(0.08) };
    let morph = |t: El, shown: bool, dy: f32, anim: rune::Anim| {
        let el = t
            .absolute(0.0, 0.0)
            .opacity(if shown { 1.0 } else { 0.0 })
            .offset(0.0, if shown { 0.0 } else { dy })
            .opacity_motion(anim)
            .offset_motion(anim);
        if software { el } else { el.blur(if shown { 0.0 } else { blur }).blur_motion(anim) }
    };
    // The stem and its ending light up as one word, on hover and while open.
    let lit = |t: El| t.font(UI).color(if open { p.muted } else { p.faint }).group_color(p.muted);
    let done = lit(text(ed).key("done"));
    let ending = el()
        .key("ending")
        .w(ending_w)
        .h(16.0)
        .child(morph(text(ing).key("running").font(UI).color(p.faint), running, -shift, out))
        .child(morph(done, !running, shift, into));
    let mut label = row().key("label").child(lit(text(stem).key("stem"))).child(ending);
    if running && !quiet {
        let glint = row()
            .key("glint")
            .absolute(0.0, 0.0)
            .cycle(cycle(start, glint_stops()))
            .a11y_hidden()
            .transition(fade_out(0.2))
            .child(text(stem).font(UI).color(p.muted))
            .child(el().w(ending_w).h(16.0).child(text(ing).font(UI).color(p.muted).absolute(0.0, 0.0)));
        label = label.child(glint);
    }
    label
}

/// Shows at once and fades out over about `secs` when removed.
fn fade_out(secs: f32) -> Transition {
    Transition { insertion: Effect::IDENTITY, removal: Effect::opacity(0.0), pop_layout: true, springs: SpringPair::new(Spring::NONE, Spring::new(secs, 0.0)) }
}

/// The wait that puts a loop mounting `now` in step with cycles counted from `start`.
fn loop_delay(now: f64, start: f64) -> f64 {
    let period = f64::from(CYCLE);
    if now < start {
        return start - now;
    }
    let d = (start - now).rem_euclid(period);
    if d > period - 1e-6 { 0.0 } else { d }
}

/// An opacity cycle with `stops` that starts at `start` on the app clock.
fn cycle(start: f64, stops: &'static [(f32, f32)]) -> Cycle {
    Cycle { period: CYCLE, phase: (start / f64::from(CYCLE)).rem_euclid(1.0) as f32, stops, still: 0.0, fps: COMPACTION_FPS }
}

/// Points along `curve` from (`x0`, `y0`) to (`x1`, `y1`), the first left out.
fn eased(curve: Easing, (x0, y0): (f32, f32), (x1, y1): (f32, f32), n: usize) -> impl Iterator<Item = (f32, f32)> {
    (1..=n).map(move |i| {
        let u = i as f32 / n as f32;
        (x0 + (x1 - x0) * u, y0 + (y1 - y0) * curve.eval(u))
    })
}

/// The light's travel: one ease-in-out over the first 70% of the cycle, then out of sight.
fn travel() -> Easing {
    static STOPS: OnceLock<&'static [[f32; 2]]> = OnceLock::new();
    let stops = STOPS.get_or_init(|| {
        let mut v = vec![[0.0, 0.0]];
        v.extend(eased(Easing::cubic(0.4, 0.0, 0.6, 1.0), (0.0, 0.0), (0.7, 1.0), 28).map(|(x, y)| [x, y]));
        v.push([1.0, 1.0]);
        Box::leak(v.into_boxed_slice())
    });
    Easing::Piecewise(stops)
}

/// The light's opacity: up by 14% of the cycle on the travel's curve, held to 49.5%, out by 70%,
/// and never brighter than the line's own [`RAMP`] where its peak is, so the line's outer end
/// stays faint while the light crosses it.
fn light_stops() -> &'static [(f32, f32)] {
    static STOPS: OnceLock<&'static [(f32, f32)]> = OnceLock::new();
    STOPS.get_or_init(|| {
        let mut shape = vec![(0.0, 0.0)];
        shape.extend(eased(Easing::cubic(0.4, 0.0, 0.6, 1.0), (0.0, 0.0), (0.14, 1.0), 8));
        shape.extend([(0.495, 1.0), (0.7, 0.0), (1.0, 0.0)]);
        let shape = Cycle { period: 1.0, phase: 0.0, stops: Box::leak(shape.into_boxed_slice()), still: 0.0, fps: Cycle::DISPLAY_RATE };
        let travel = travel();
        let ramp = |t: f32| {
            let peak = BEAM * (SLIDE.0 + (SLIDE.1 - SLIDE.0) * travel.eval(t) + PEAK);
            (peak / RAMP).clamp(0.0, 1.0)
        };
        let mut v: Vec<(f32, f32)> = (0..=56).map(|i| i as f32 * 0.7 / 56.0).map(|t| (t, shape.sample(f64::from(t)) * ramp(t))).collect();
        v.push((1.0, 0.0));
        Box::leak(v.into_boxed_slice())
    })
}

/// The glint: dark to 49%, up to 0.75 by 57%, out by 82%.
fn glint_stops() -> &'static [(f32, f32)] {
    static STOPS: OnceLock<&'static [(f32, f32)]> = OnceLock::new();
    STOPS.get_or_init(|| {
        let mut v = vec![(0.0, 0.0), (0.49, 0.0)];
        v.extend(eased(Easing::cubic(0.2, 0.8, 0.2, 1.0), (0.49, 0.0), (0.57, 0.75), 8));
        v.extend(eased(Easing::cubic(0.4, 0.0, 0.6, 1.0), (0.57, 0.75), (0.82, 0.0), 10));
        v.push((1.0, 0.0));
        Box::leak(v.into_boxed_slice())
    })
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub use split_bridge::{TurnNoticesLoadState, has_request, install_split_hooks, register_host, set_load_state, take_any_rendered, take_requests};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod split_bridge {
    use std::{any::Any, cell::Cell, hash::{DefaultHasher, Hash, Hasher}, rc::Rc};
    use opencode_i18n::t;
    use opencode_kit::model::{Compaction, CompactionStatus, Notice, NoticeKind, Retry, StepError};
    use opencode_ui::virtual_key::with_prefixed_key;
    use rune::{El, Tracked, Transition, Tx, col, row, text};
    use super::{Piece, Run, WORDS, memo_stamp_ops, space_pt, view_impl};
    use crate::{TimelineHost, focus::FocusExt, palette::Pal, style::UI, turn_errors};

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum TurnNoticesLoadState { #[default] Idle, Loading, Ready, Failed { stale: bool } }
    #[derive(Clone, Copy)]
    pub(crate) struct NoticeArgs<'a> { pub(crate) row_key: &'a str, pub(crate) notice: &'a Notice, pub(crate) alongside: Option<&'a Notice>, pub(crate) from: Option<&'a Notice>, pub(crate) run: Run }
    #[derive(Clone, Copy)]
    struct TurnNoticesHooks {
        compaction_view: fn(&dyn Any, &Pal, &Compaction, Piece, Run) -> El, compaction_memo_stamp: fn(&dyn Any, &Compaction, Piece, Run) -> u64,
        step_error: fn(&dyn Any, &Pal, Option<&StepError>, &str, i64) -> El, retry_copy: fn(&dyn Any, &Retry) -> (String, String),
        grouped_notice: fn(&dyn Any, &Pal, &Notice) -> El, notice_in_row: fn(&dyn Any, &Pal, NoticeArgs<'_>) -> El,
    }
    thread_local! {
        static HOOKS: Cell<Option<TurnNoticesHooks>> = const { Cell::new(None) };
        static READY_GEN: Tracked<()> = Tracked::new(());
        static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
        static LOAD_STATE: Cell<TurnNoticesLoadState> = const { Cell::new(TurnNoticesLoadState::Idle) };
        static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
        static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
        static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
        static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
        static ANY_RENDERED: Cell<bool> = const { Cell::new(false) };
    }
    pub fn register_host(wake: fn(), reload: fn(&mut dyn Any)) { HOST_WAKE.set(Some(wake)); HOST_RELOAD.set(Some(reload)); }
    pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
    pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
    pub fn take_any_rendered() -> bool { ANY_RENDERED.replace(false) }
    pub fn set_load_state(next: TurnNoticesLoadState) {
        if LOAD_STATE.replace(next) != next { MEMO_GEN.with(|c| c.set(c.get().wrapping_add(1))); READY_GEN.with(Tracked::touch); }
    }
    fn subscribe_ready() { READY_GEN.with(|c| Tracked::token(c).record()); MEMO_GEN.with(rune::memo::track_generation); }
    fn request_load() { if LOAD_STATE.get() == TurnNoticesLoadState::Idle && !LOAD_REQ.replace(true) && let Some(w) = HOST_WAKE.get() { w(); } }
    fn request_retry() {
        if !matches!(LOAD_STATE.get(), TurnNoticesLoadState::Failed { stale: false }) { return; }
        RETRY_REQ.set(true); LOAD_REQ.set(true); set_load_state(TurnNoticesLoadState::Loading);
        if let Some(w) = HOST_WAKE.get() { w(); }
    }
    fn view_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, c: &Compaction, piece: Piece, run: Run) -> El { h.downcast_ref::<S>().map_or_else(rune::el, |s| view_impl(s, p, c, piece, run)) }
    fn stamp_hook<S: TimelineHost>(h: &dyn Any, c: &Compaction, piece: Piece, run: Run) -> u64 { h.downcast_ref::<S>().map_or(0, |s| memo_stamp_ops(s, c, piece, run)) }
    fn err_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, e: Option<&StepError>, fb: &str, ms: i64) -> El { h.downcast_ref::<S>().map_or_else(rune::el, |s| turn_errors::step_error_impl(s, p, e, fb, ms)) }
    fn retry_hook<S: TimelineHost>(h: &dyn Any, r: &Retry) -> (String, String) { h.downcast_ref::<S>().map_or_else(Default::default, |s| turn_errors::retry_copy_impl(s, r)) }
    fn gn_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, n: &Notice) -> El { h.downcast_ref::<S>().map_or_else(rune::el, |s| turn_errors::grouped_notice_impl(s, p, n)) }
    fn notice_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, a: NoticeArgs<'_>) -> El { h.downcast_ref::<S>().map_or_else(rune::el, |s| turn_errors::notice_in_row_impl(s, p, a.row_key, a.notice, a.alongside, a.from, a.run)) }
    pub fn install_split_hooks<S: TimelineHost>() {
        HOOKS.set(Some(TurnNoticesHooks { compaction_view: view_hook::<S>, compaction_memo_stamp: stamp_hook::<S>, step_error: err_hook::<S>, retry_copy: retry_hook::<S>, grouped_notice: gn_hook::<S>, notice_in_row: notice_hook::<S> }));
    }
    pub(super) fn compaction_view<S: TimelineHost>(s: &S, p: &Pal, c: &Compaction, piece: Piece, run: Run) -> El {
        if let Some(h) = HOOKS.get() { return (h.compaction_view)(s, p, c, piece, run); }
        let (prefix, label, pad, h) = match piece {
            Piece::Quiet if c.status == CompactionStatus::Running => ("tn-cq-", t!("ui.messagePart.compaction.running"), space_pt(run), WORDS),
            Piece::Quiet => ("tn-cq-", t!("ui.messagePart.compaction.done"), space_pt(run), WORDS),
            Piece::Start => ("tn-cs-", t!("ui.messagePart.compaction.started"), space_pt(run), WORDS),
            Piece::End if c.status == CompactionStatus::Failed => ("tn-ce-", t!("ui.messagePart.compaction.failed"), space_pt(run), WORDS),
            Piece::End => ("tn-ce-", t!("ui.messagePart.compaction"), space_pt(run), WORDS),
            Piece::Error => ("tn-cx-", t!("ui.messagePart.compaction.failed"), (10.0, 10.0), 20.0),
        };
        unloaded_row::<S>(p, prefix, &c.id, label, pad, h)
    }
    pub(super) fn compaction_memo_stamp<S: TimelineHost>(s: &S, c: &Compaction, piece: Piece, run: Run) -> u64 {
        if let Some(h) = HOOKS.get() { return (h.compaction_memo_stamp)(s, c, piece, run); }
        subscribe_ready(); ANY_RENDERED.set(true);
        let mut h = DefaultHasher::new();
        (0x746e_756e_u32, &c.id, std::mem::discriminant(&c.status), piece, run, LOAD_STATE.get()).hash(&mut h);
        h.finish()
    }
    pub(crate) fn step_error<S: TimelineHost>(s: &S, p: &Pal, id: &str, err: Option<&StepError>, fallback: &str, base_ms: i64) -> El {
        if let Some(h) = HOOKS.get() { return (h.step_error)(s, p, err, fallback, base_ms); }
        unloaded_row::<S>(p, "tn-err-", id, t!("common.requestFailed"), (0.0, 0.0), 20.0)
    }
    pub(crate) fn retry_copy<S: TimelineHost>(s: &S, r: &Retry) -> (String, String) {
        if let Some(h) = HOOKS.get() { return (h.retry_copy)(s, r); }
        ANY_RENDERED.set(true); subscribe_ready(); request_load();
        let info = match LOAD_STATE.get() {
            TurnNoticesLoadState::Failed { stale: true } => t!("rune.plugins.reload"),
            TurnNoticesLoadState::Failed { stale: false } => t!("common.requestFailed"),
            TurnNoticesLoadState::Idle | TurnNoticesLoadState::Loading | TurnNoticesLoadState::Ready => t!("common.loading"),
        };
        (r.message.clone(), info.to_owned())
    }
    pub(crate) fn grouped_notice<S: TimelineHost>(s: &S, p: &Pal, n: &Notice) -> El {
        if let Some(h) = HOOKS.get() { return (h.grouped_notice)(s, p, n); }
        unloaded_row::<S>(p, "tn-gn-", &n.id, notice_label(&n.kind), (0.0, 0.0), 20.0)
    }
    pub(crate) fn notice_in_row<S: TimelineHost>(s: &S, p: &Pal, a: NoticeArgs<'_>) -> El {
        if let Some(h) = HOOKS.get() { return (h.notice_in_row)(s, p, a); }
        let (pad, h) = if turn_errors::is_divider(a.notice) { (space_pt(a.run), WORDS) } else { ((0.0, 0.0), 20.0) };
        unloaded_row::<S>(p, "tn-n-", a.row_key, notice_label(&a.notice.kind), pad, h)
    }
    fn notice_label(kind: &NoticeKind) -> &'static str {
        match kind {
            NoticeKind::Agent { .. } => t!("ui.sessionTimeline.notice.agentChanged"), NoticeKind::Model { .. } => t!("ui.sessionTimeline.notice.model"),
            NoticeKind::Moved { .. } => t!("ui.sessionTimeline.notice.movedTo"), NoticeKind::Instructions { .. } => t!("ui.sessionTimeline.notice.instructionsUpdated"),
            NoticeKind::Restart => t!("ui.sessionTimeline.notice.restart"), _ => "",
        }
    }
    fn unloaded_row<S: TimelineHost>(p: &Pal, prefix: &'static str, id: &str, label: &'static str, pad: (f32, f32), h: f32) -> El {
        request_load(); ANY_RENDERED.set(true);
        let state = LOAD_STATE.get();
        let inputs = (p.theme, p.generation, p.dark, opencode_i18n::locale().id(), opencode_i18n::direction() as u8, label, h.to_bits(), state);
        let inner = with_prefixed_key(prefix, id, |k| rune::region_with(k, inputs, || { subscribe_ready(); unloaded_face::<S>(p, label, h, state) }));
        col().w_full().pt(pad.0).pb(pad.1).transition(Transition::none()).child(inner)
    }
    fn unloaded_face<S: TimelineHost>(p: &Pal, label: &'static str, h: f32, state: TurnNoticesLoadState) -> El {
        let mut base = row().w_full().min_h(h).gap(6.0).center_y();
        if !label.is_empty() { base = base.child(text(label).key("title").font(UI).color(p.muted)); }
        let TurnNoticesLoadState::Failed { stale } = state else { return base.child(text(t!("common.loading")).key("status").font(UI).color(p.faint)); };
        let lbl = if stale { t!("rune.plugins.reload") } else { t!("common.retry") };
        base.child(row().key("action").role("button").label_static(lbl).h(20.0).px(6.0).center().radius(4.0).hover(p.hover).press(p.pressed).focus_default(p).on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            if stale {
                if let Some(reload) = HOST_RELOAD.get() { reload(s); }
            } else { request_retry(); }
        }).child(text(lbl).font(UI).color(p.text)))
    }
}
