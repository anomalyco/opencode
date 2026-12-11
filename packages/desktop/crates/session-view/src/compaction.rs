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

use rune_knobs::{Group, Knob};
use unicode_segmentation::UnicodeSegmentation;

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

/// Piece `piece` of compaction `c`, a divider at `run`.
pub fn view<S: TimelineHost>(s: &S, p: &Pal, c: &Compaction, piece: Piece, run: Run) -> El {
    match piece {
        Piece::Quiet => quiet_view(s, p, c, run),
        Piece::Start => divider(s, p, opencode_i18n::t!("ui.messagePart.compaction.started"), run),
        Piece::End => {
            let label = [outcome(c).to_owned(), usage(c).unwrap_or_default()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ");
            divider(s, p, &label, run).key("ended").transition(Transition::none())
        }
        Piece::Error => error_card(p, error(c).unwrap_or_default()),
    }
}

fn settled_software<S: TimelineHost>(s: &S) -> bool {
    s.is_settled_software()
}

/// Allocation-free memo stamp for a settled (`status != Running`) compaction row.
pub(crate) fn memo_stamp<S: TimelineHost>(s: &S, c: &Compaction, piece: Piece, run: Run) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let k = s.knobs();
    let state = (piece == Piece::Quiet)
        .then(|| s.expanded().get_parts("cmp-", &c.id, "-quiet"))
        .flatten();
    let open = state == Some(crate::disclosure::Disclosure::Open);
    let shutting = matches!(state, Some(crate::disclosure::Disclosure::Shutting { .. }));
    let (async_ver, width_bits) = if open || shutting {
        let body = summary(c);
        let has_math = rune_kit::math::may_have_math(body);
        if has_math && let Some(m) = s.math_client() {
            m.hold();
        }
        let math_ver = has_math.then(crate::timeline::math_version_tracked);
        let hidden = crate::timeline::group_hash::has_mermaid_fence(body).then(|| (s.diagrams().open_id(), rune_kit::mermaid::web_ready_generation()));
        let (w, _) = crate::timeline::group_hash::markdown_width(s, body);
        (Some((math_ver, hidden)), w.to_bits())
    } else {
        (None, 0)
    };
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
        ([open, shutting, s.reduced_motion(), settled_software(s), s.software_decorative_reduced()], async_ver),
        [
            crate::style::sticky_top().to_bits(),
            crate::disclosure::fold(k).duration.to_bits(),
            k.get(&crate::disclosure::FOLD_FEATHER).to_bits(),
            k.get(&DIVIDER_GAP).to_bits(),
            width_bits,
        ],
    )
        .hash(&mut h);
    h.finish()
}

/// A compaction the server admitted but hasn't started.
pub fn queued<S: TimelineHost>(s: &S, p: &Pal, run: Run) -> El {
    divider(s, p, opencode_i18n::t!("ui.messagePart.compaction.queued"), run)
}

/// Line to line, in points, for dividers stacked back to back.
pub const DIVIDER_GAP: Knob = Knob::new("Divider gap", 16.0, 48.0, 28.0).step(2.0).about("Line to line for stacked dividers");

pub const GROUP: Group = Group::new("Dividers", "dividers", &[DIVIDER_GAP]).under("Timeline");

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
    /// Another divider: the two lines sit [`DIVIDER_GAP`] apart.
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

/// Stack half-gap when `beside` is another divider ([`DIVIDER_GAP`] line to line); non-divider
/// block spacing (`L` 32 pt / `S` 16 pt) is owned by `timeline::rhythm` (`timeline-next/spacing.ts`,
/// `separator.tsx`, `compaction.tsx`).
pub fn side<S: TimelineHost>(s: &S, beside: Beside) -> f32 {
    match beside {
        Beside::Other | Beside::Spaced => 0.0,
        Beside::Divider => (s.knobs().get(&DIVIDER_GAP).max(WORDS) - WORDS) / 2.0,
    }
}

/// The room over and under a divider's words at `run`, in its own row: 8 pt when it starts the
/// session (`timeline_top` supplies the other 8 pt), `L - LANE_TEXT_BOTTOM` below an active turn
/// tail, else none where the row above holds it ([`Over`]).
pub fn space<S: TimelineHost>(s: &S, run: Run) -> (f32, f32) {
    let over = match run.over {
        Over::Own => 8.0,
        Over::Tail => (crate::timeline::rhythm::L - crate::working::LANE_TEXT_BOTTOM).max(0.0).round(),
        Over::Above | Over::Waiting => 0.0,
    };
    (over, side(s, run.below))
}

/// Flat muted hairlines flank the label (OpenCode b181df309d, `timeline-separator.tsx`).
pub fn divider<S: TimelineHost>(s: &S, p: &Pal, label: &str, run: Run) -> El {
    divider_of(s, p, text(label.to_owned()).key("label").font(UI).color(p.faint).truncate_fade(), run)
}

/// The divider around any `words`, such as a label with its value (a moved session's folder).
pub fn divider_of<S: TimelineHost>(s: &S, p: &Pal, words: El, run: Run) -> El {
    // The lines keep some length when long words (a moved session's folder) fill the row.
    let line = |key: &'static str| el().key(key).h(1.0).grow(1.0).min_w(24.0).fill(p.border_muted);
    col().w_full().child(divider_bar(line("start"), words, line("end"), space(s, run)).key("separator"))
}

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

fn quiet_view<S: TimelineHost>(s: &S, p: &Pal, c: &Compaction, run: Run) -> El {
    let running = c.status == CompactionStatus::Running;
    // Only the active divider needs a phase. Read the untracked poll clock and wall clock so
    // an active compaction divider never subscribes `timeline-fade` to the 165 Hz frame clock.
    let start = if running { s.working_state().poll_clock() - s.now_ms_untracked().saturating_sub(c.created).max(0) as f64 / 1000.0 } else { 0.0 };
    let body = summary(c);
    let expandable = !running && !body.is_empty();
    let key = Piece::Quiet.key(&c.id);
    let open = expandable && s.expanded().contains(&key);
    // Shutting, the summary stays mounted under the row's clip until the fold lands.
    let shutting = expandable && !open && crate::disclosure::is_shutting(s, &key);
    // Keep active compaction indicator animated under reduced motion (`session-compaction.css:192-200`, `opencode#67976`).
    let lit = running;
    let words = quiet_label(s, p, running, open, start);
    let (over, under) = space(s, run);
    let mut divider = divider_bar(quiet_line(s, p, lit, start, false), words, quiet_line(s, p, lit, start, true), (over, under))
        // A server status is not an entrance. Only ongoing work inside this divider cycles.
        .key("divider")
        .label(if running { opencode_i18n::t!("ui.messagePart.compaction.running") } else { opencode_i18n::t!("ui.messagePart.compaction.done") })
        .transition(Transition::none());
    if expandable {
        let id = c.id.clone();
        divider = divider.role("button").expanded(open).radius(4.0).focus_default(p).hover_group_focus().cursor(Cursor::Pointer).on_press(move |s: &mut S, tx: &mut Tx| press(s, tx, &id));
    }
    let summary_gap = if open || shutting {
        (crate::timeline::rhythm::M - under - crate::timeline::rhythm::prose_top_inset(body)).max(0.0).round()
    } else {
        0.0
    };
    let mut bar = col().key("bar").w_full().child(divider);
    let mut out = col().w_full();
    if open || shutting {
        // While open it sticks to the timeline's top until the summary scrolls past, so it shuts
        // from anywhere in it; the summary softens into its fill as a tool group's steps do.
        // Shutting from there, the summary slides away under it, never over it. Absorb solid bottom
        // room out of `summary_gap` with a matching negative bottom margin so scrolling lines never
        // press against `Compacted` while unstuck and closing flow heights stay unchanged.
        const STICKY_UNDER: f32 = 12.0;
        let pad_under = STICKY_UNDER.min(summary_gap);
        let soft = rune::Shadow { y: 10.0, blur: 20.0, color: p.bg_base, ..Default::default() };
        bar = bar
            .pb(pad_under)
            .mb(-pad_under)
            .fill(p.bg_base)
            .sticky_top(crate::style::sticky_top())
            .stuck_shadow(soft);
        // Stuck below the session header, the bar reaches up `rhythm::S` (16 pt, or the tighter
        // stacked-divider gap) into the `L` (32 pt) room held by the row above so scrolling
        // summary text stays covered above the words without changing unstuck row height.
        if run.over == Over::Above {
            let room = if run.above == Beside::Divider {
                side(s, Beside::Divider) * 2.0
            } else {
                crate::timeline::rhythm::S
            };
            bar = bar.pt(room);
            out = out.mt(-room);
        }
    }
    let mut out = out.child(bar);
    if open || shutting {
        let summary = col()
            .key("summary")
            .w_full()
            // Match official QuietCompaction (`compaction.tsx:176`, `gap-[var(--timeline-gap-m)]`).
            .pt(summary_gap)
            .pb(if run.below == Beside::Divider { 8.0 } else { 0.0 })
            .transition(Transition::none())
            .child({
                let (width, bool_code_ov) = crate::timeline::group_hash::markdown_width(s, body);
                let wrap = crate::style::CodeWrap::default()
                    .with_overflow_frame(bool_code_ov.then(|| crate::genui::column_frame_key(s)).flatten());
                crate::style::markdown_styled_wrap::<S, (&[std::ops::Range<usize>], rune_kit::Highlight)>(
                    p, body, 0.0, false, crate::style::markdown_style(p, p.muted, width),
                    Vec::new(), Vec::new(), None, &[], None, None, wrap,
                )
            })
            .children(usage(c).map(|u| text(u).key("usage").font(UI).color(p.faint).mt(8.0)));
        // Shutting, the summary stays laid out below a row that is only the divider, and the
        // row's clip folds it away; the box keeps its path, so a press never remounts it.
        let held = col().key("summary-box").w_full().transition(Transition::none());
        out = out.child(if open { held } else { held.h(0.0) }.child(summary));
    }
    out
}

/// Opens or shuts quiet compaction `id`'s summary immediately without layout or growth motion.
/// The timeline holds as a tool group's does (Desktop's virtualizer: its `QuietCompaction` keeps
/// no anchor of its own): opening at the timeline's end keeps the end and the divider rides up,
/// scrolled up the summary pushes what's below it down; shutting holds the divider where it was
/// pressed, stuck to the top or not.
pub fn press<S: TimelineHost>(s: &mut S, tx: &mut Tx, id: &str) {
    let row = Piece::Quiet.key(id);
    crate::disclosure::press_fold(s, tx, &row, &row, &format!("{row}/bar"), 0.0);
}

/// A divider's hairline that brightens when the compaction ends, with a light that gathers
/// toward the label while it runs. `end`: the line after the label, which mirrors the first.
fn quiet_line<S: TimelineHost>(s: &S, p: &Pal, lit: bool, start: f64, end: bool) -> El {
    let sw_quiet = s.software_decorative_reduced();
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
        line = line.child(light(s, p, start, end));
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
fn light<S: TimelineHost>(s: &S, p: &Pal, start: f64, end: bool) -> El {
    let peak = Color { a: p.muted.a * 0.55, ..p.muted };
    let clear = Color { a: 0.0, ..p.muted };
    let (from, to) = if end { (-SLIDE.0, -SLIDE.1) } else { SLIDE };
    let slide = LoopSpec {
        delay: loop_delay(s.working_state().poll_clock(), start),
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
fn quiet_label<S: TimelineHost>(s: &S, p: &Pal, running: bool, open: bool, start: f64) -> El {
    // The words' shared start stays while the rest rolls: "Compact" with "ing" and "ed". They part
    // between whole characters as read (`splitEnding`, opencode#65644), so a vowel sign stays with
    // its consonant (Bengali); a space where they part goes with the endings, so it is drawn
    // whatever the text does with a run's trailing space (Hindi).
    let (running_w, done_w) = (opencode_i18n::t!("ui.messagePart.compaction.running"), opencode_i18n::t!("ui.messagePart.compaction.done"));
    let shared = running_w.grapheme_indices(true).zip(done_w.graphemes(true)).take_while(|((_, a), b)| a == b).last().map_or(0, |((at, g), _)| at + g.len());
    let shared = running_w[..shared].trim_end().len();
    let (stem, ing, ed) = (&running_w[..shared], &running_w[shared..], &done_w[shared..]);
    let width = |w: &str| rune::text::measure(w, &[], UI, None).0;
    let ending_w = width(ing).max(width(ed)).ceil();
    let calm = s.reduced_motion();
    let software = settled_software(s);
    let sw_quiet = s.software_decorative_reduced();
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
