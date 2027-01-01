//! Work that runs on (`timeline-next/event-row.tsx`, as of anomalyco/opencode 0cfe2c2610,
//! #64017): a run of background shells read like a group's label, "◯ 2 shells · ✓ 1 shell",
//! opening to each command; and a subagent's event, a row of its own: a mark for what happened,
//! its agent, and its task, which opens its session. Marks only (t1582): each status is a bare
//! glyph whose word is its tooltip and accessible name, with no chip around it.

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub use split_bridge::ActivityRowsLoadState;

use opencode_ui::inline::InlineSwap;
use opencode_ui::roll::SLIDE;
use opencode_ui::virtual_key::{format_index_key, with_stack_key_parts};
use rune::{Color, El, Icon, Spring, Transition, Tx, col, el, icon, row, text};

use super::events::{self, Event, Verb};
use super::tiles::{self, SubagentStage, SubagentTimer, TileKind, TileOpts, TileState, TimeSpec};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{ROW_GAP, UI, UI_MED, arrow};

const GLYPH_IN: f32 = 0.12;
const GLYPH_OUT: f32 = 0.07;
const WORD_IN: f32 = 0.14;

fn has_bidi(s: &str) -> bool {
    !s.is_ascii()
        && s.chars().any(|c| {
            matches!(
                c as u32,
                0x0590..=0x08FF
                    | 0x200E
                    | 0x200F
                    | 0x202A..=0x202E
                    | 0x2066..=0x2069
                    | 0xFB1D..=0xFEFF
                    | 0x10800..=0x10FFF
                    | 0x1E800..=0x1EFFF
            )
        })
}

fn counted_detail(odo_key: &str, phrase: &str, count: usize, color: Color, animate: bool) -> El {
    let plain = || {
        text(phrase)
            .key("detail")
            .font(UI)
            .color(color)
            .shrink()
            .min_w(0.0)
            .truncate_fade()
            .transition(Transition::none())
    };
    if !animate || opencode_i18n::direction() == opencode_i18n::Direction::Rtl || has_bidi(phrase) {
        return plain();
    }
    let digits = count.to_string();
    let Some(at) = phrase.find(&digits) else {
        return plain();
    };
    let before = &phrase[..at];
    let after = &phrase[at + digits.len()..];
    let num = crate::odometer::odometer(odo_key, digits, count as f64, UI, color);
    let part_el = |slot: &'static str, part: &str| {
        (!part.is_empty()).then(|| {
            InlineSwap::new(format!("{slot}-{odo_key}"), part, UI, color)
                .extend(true)
                .build()
        })
    };
    row()
        .key("detail")
        .center_y()
        .shrink()
        .min_w(0.0)
        .children(part_el("pre", before))
        .child(num)
        .children(part_el("post", after))
}

fn default_row_key(key: &str) -> std::borrow::Cow<'_, str> {
    if let Some((group, _)) = key.split_once(":events:") {
        std::borrow::Cow::Borrowed(group)
    } else if let Some(id) = key.strip_prefix("ev-") {
        std::borrow::Cow::Owned(format!("n-{id}"))
    } else {
        std::borrow::Cow::Borrowed(key)
    }
}

/// The row of `events` in session `session` under disclosure `key`; `open` lists them, a press on
/// the label runs `press`, and clicking the nested rail runs `collapse` (which only collapses and
/// never re-opens mid-fold). Nothing when nothing in it has happened yet.
#[allow(clippy::too_many_arguments)]
pub fn view<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, key: &str, events: &[Event], open: bool,
    press: impl Fn(&mut S, &mut Tx) + 'static,
    collapse: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let row_key = default_row_key(key);
    view_in_row(s, p, session, key, &row_key, events, open, press, collapse)
}

/// Like [`view`], passing the owning timeline `row_key` so nested shell sub-disclosures anchor to
/// the rendered row (e.g. `c-ev-{id}` for pending notices rather than `n-{id}`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn view_in_row<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, key: &str, row_key: &str, events: &[Event], open: bool,
    press: impl Fn(&mut S, &mut Tx) + 'static,
    collapse: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { view_in_row_impl(s, p, (session, key, row_key), events, open, (press, collapse)) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::view_in_row(s, p, (session, key, row_key), events, open, (press, collapse)) }
}

fn view_in_row_impl<S: TimelineHost, P, C>(
    s: &S, p: &Pal, ids: (&str, &str, &str), events: &[Event], open: bool, (press, collapse): (P, C),
) -> El
where
    P: Fn(&mut S, &mut Tx) + 'static,
    C: Fn(&mut S, &mut Tx) + 'static,
{
    if s.timeline_tiles() {
        return view_tiles(s, p, ids, events, open, (press, collapse));
    }
    grouped_view_in_row(s, p, ids, events, (open, false), (press, collapse))
}

/// Compact bare-mark events row used inside an expanded `ContextGroup`'s `14 pt` nested rail
/// (and as the standalone events row when `Timeline icon tiles` is off).
#[allow(clippy::too_many_arguments)]
pub fn grouped_view<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, key: &str, events: &[Event], open: bool,
    press: impl Fn(&mut S, &mut Tx) + 'static,
    collapse: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let row_key = default_row_key(key);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { grouped_view_in_row(s, p, (session, key, &row_key), events, (open, true), (press, collapse)) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::grouped_view(s, p, (session, key, &row_key), events, open, (press, collapse)) }
}

fn grouped_view_in_row<S: TimelineHost, P, C>(
    s: &S, p: &Pal, ids: (&str, &str, &str), events: &[Event], (open, nested): (bool, bool), (press, collapse): (P, C),
) -> El
where
    P: Fn(&mut S, &mut Tx) + 'static,
    C: Fn(&mut S, &mut Tx) + 'static,
{
    let (session, key, _) = ids;
    let (buckets, failed) = events::summarize_shells(events);
    if buckets.is_empty() {
        return col();
    }
    let live = events.iter().any(|e| shell_live_activity(s, session, e).live());
    let animate = live && s.smooth_timeline() && !s.reduced_motion();
    let (trigger, items, label) = build_grouped_words(p, session, key, events, &buckets, failed, animate);
    let trigger = if items.is_empty() {
        trigger.role("group").label(label)
    } else {
        let a = el().key("arrow").w(16.0).h(24.0).ml(2.0).center().transition(Transition::none()).child(arrow(p, open));
        hoverable(p, trigger).role("button").label(label).expanded(open).on_press(press)
            .child(if open || crate::style::hover_none() { a } else { a.group_opacity(0.0, 1.0) })
    };
    // The trigger is the row's own `trigger`, which a fold holds in place (`disclosure::toggle_group`).
    let c = col().w_full().min_w(0.0).child(row().w_full().min_w(0.0).child(trigger));
    append_event_items(s, p, key, open, c, items, collapse, |k, e| super::shell_event::classic_item(s, p, ids, nested, k, e))
}

fn build_grouped_words<'a>(
    p: &Pal,
    session: &str,
    key: &str,
    events: &'a [Event],
    buckets: &[events::Bucket],
    failed: usize,
    animate: bool,
) -> (El, Vec<&'a Event>, String) {
    let id_key = key.strip_prefix("c-").unwrap_or(key);
    let items: Vec<&Event> = events.iter().filter(|e| e.title.is_some()).collect();
    let (phrases, fail, label) = bucket_phrases(buckets, failed, events.len());
    let mut words = row().key("words").gap(6.0).center_y().shrink().min_w(0.0).transition(Transition::none());
    let mut key_buf = [0u8; 32];
    for (k, (b, (verb, detail))) in buckets.iter().zip(phrases).enumerate() {
        // A bucket whose every shell failed takes the cross, so "Ran 2 shells" never ticks.
        let all_failed = events.iter().filter(|e| e.kind == events::Kind::Shell && e.verb == b.verb).all(|e| e.failed);
        let m = if all_failed { Mark::Failed } else { Mark::of_verb(b.verb) };
        let bucket_key = format_index_key(b"bucket-", k, &mut key_buf);
        let mut bucket = row().key(&*bucket_key).gap(6.0).center_y().shrink().min_w(0.0);
        if k > 0 { bucket = bucket.child(text("\u{00b7}").key("sep").font(UI).color(p.muted)); }
        let odo_suffix = format_index_key(b"-b", k, &mut key_buf);
        let detail_el = with_stack_key_parts(&["odo-ev-", session, "-", id_key, odo_suffix.as_ref()], |odo_key| {
            counted_detail(odo_key, &detail, b.count, p.text, animate)
        });
        let body = row().key("body").gap(5.0).center_y().shrink().min_w(0.0)
            .child(mark_with(p, m, verb, animate))
            .child(detail_el);
        words = words.child(bucket.child(body));
    }
    // Failures keep their count in words, in the danger colour; where every one failed it says
    // so without counting them again.
    if let Some((words_failed, all)) = fail {
        let count_el = if all {
            let el = text(words_failed).key("count").font(UI).color(p.danger);
            if animate { el.transition_motion(Spring::new(WORD_IN, 0.0), Spring::new(GLYPH_OUT, 0.0)) } else { el.transition(Transition::none()) }
        } else {
            with_stack_key_parts(&["odo-ev-", session, "-", id_key, "-failed"], |odo_key| {
                counted_detail(odo_key, &words_failed, failed, p.danger, animate)
            })
        };
        let failed_row = row().key("failed").gap(5.0).ml(4.0).center_y()
            .child(mark_with(p, Mark::Failed, opencode_i18n::t!("ui.toolErrorCard.failed"), animate))
            .child(count_el);
        words = words.child(failed_row);
    }
    // Wrapped in `row().w_full()` below so its hover fill hugs short labels while still shrinking
    // cleanly inside the timeline column when narrow (avoiding `self_start()` min-content overflow).
    // One outer `animate_layout` layer propagates `RowLayout::Horizontal`, `SLIDE`, and `quiet_row`
    // mount suppression down the trigger subtree without replay on mount or virtual recycling.
    let mut trigger = row().key("trigger").h(28.0).gap(4.0).center_y().shrink().min_w(0.0).transition(Transition::none()).child(words);
    if animate { trigger = trigger.animate_layout().animated_changes().motion(SLIDE); }
    (trigger, items, label)
}

type BucketPhrases = (Vec<(&'static str, String)>, Option<(String, bool)>, String);

fn bucket_phrases(buckets: &[events::Bucket], failed: usize, total: usize) -> BucketPhrases {
    const SEP: &str = " · ";
    let mut parts = Vec::with_capacity(buckets.len());
    let mut cap = 0;
    for b in buckets {
        let (verb, detail) = (events::verb_word(b.verb), opencode_i18n::plural!("ui.timeline.event.shells", b.count));
        cap += verb.len() + 1 + detail.len();
        parts.push((verb, detail));
    }
    let fail = (failed > 0).then(|| {
        let all = failed == total;
        let words = if all { opencode_i18n::t!("ui.timeline.event.allFailed").to_owned() } else { opencode_i18n::t!("ui.timeline.event.failed", count = failed) };
        (words, all)
    });
    let fail_len = fail.as_ref().map_or(0, |(w, _)| w.len());
    let mut label = String::with_capacity(cap + fail_len + (parts.len() + usize::from(fail.is_some())).saturating_sub(1) * SEP.len());
    for (k, (verb, detail)) in parts.iter().enumerate() {
        if k > 0 { label.push_str(SEP); }
        label.push_str(verb);
        label.push(' ');
        label.push_str(detail);
    }
    if let Some((words, _)) = &fail {
        if !parts.is_empty() { label.push_str(SEP); }
        label.push_str(words);
    }
    (parts, fail, label)
}

#[allow(clippy::too_many_arguments)]
fn append_event_items<'a, S: TimelineHost>(
    s: &S, p: &Pal, key: &str, open: bool, c: El, items: Vec<&'a Event>,
    collapse: impl Fn(&mut S, &mut Tx) + 'static, mut render_item: impl FnMut(usize, &'a Event) -> El,
) -> El {
    // Shutting, the list stays mounted under the row's clip while its height falls; its wrapper
    // is there open and shut alike, so the list never remounts on the way out.
    let shutting = crate::disclosure::is_shutting(s, key);
    if items.is_empty() || (!open && !shutting) { return c; }
    let list = items.into_iter().enumerate().fold(col().key("items").w_full().gap(ROW_GAP), |l, (k, e)| l.child(render_item(k, e)));
    let body = crate::disclosure::reveal(s.knobs(), crate::style::nested_collapsible(p, ROW_GAP, list, collapse));
    c.child(crate::disclosure::body_slot(body, shutting))
}

/// What an event's mark shows. The timeline is a set of events, so a Started ring never spins
/// while its agent runs, unlike official's (#64102).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Started,
    Updated,
    Completed,
    Failed,
    Stopped,
}

impl Mark {
    fn of(e: &Event) -> Self {
        if e.failed { Mark::Failed } else { Mark::of_verb(e.verb) }
    }

    fn of_verb(v: Verb) -> Self {
        match v {
            Verb::Started => Mark::Started,
            Verb::Updated => Mark::Updated,
            Verb::Stopped => Mark::Stopped,
            Verb::Ran | Verb::Finished => Mark::Completed,
        }
    }

    fn word_key(self) -> &'static str {
        match self {
            Mark::Started => "word-started",
            Mark::Updated => "word-updated",
            Mark::Completed => "word-completed",
            Mark::Failed => "word-failed",
            Mark::Stopped => "word-stopped",
        }
    }
}

/// A bare status mark: a 14 pt glyph with no box, its `word` the tooltip and the name a screen
/// reader hears. Started a faint ring, Updated a quiet blue ↻, Completed a green ✓, Failed a red
/// ✕, Stopped a muted ■.
pub fn mark(p: &Pal, m: Mark, word: &str) -> El {
    mark_with(p, m, word, false)
}

fn mark_with(p: &Pal, m: Mark, word: &str, animate: bool) -> El {
    let glyph: &'static Icon = match m {
        Mark::Started => &RING,
        Mark::Updated => &AGAIN,
        Mark::Completed => &CHECK,
        Mark::Failed => &CROSS,
        Mark::Stopped => &SQUARE,
    };
    let ink = state_ink(p, m);
    let glyph_el = icon(glyph, GLYPH).key(glyph.name).absolute(0.0, 0.0).color(ink);
    let glyph_el = if animate {
        glyph_el.transition_motion(Spring::new(GLYPH_IN, 0.0), Spring::new(GLYPH_OUT, 0.0))
    } else {
        glyph_el.transition(Transition::none())
    };
    mark_frame(word).child(glyph_el)
}

/// A notice's bare mark: the very glyph its `22 pt` tile leads with, in `p.danger` when it failed
/// and `p.faint` otherwise, so a notice never changes icon or loses its failure state in a group.
pub fn notice_mark(p: &Pal, glyph: &'static Icon, failed: bool, word: &str) -> El {
    let ink = if failed { p.danger } else { p.faint };
    mark_frame(word).child(icon(glyph, GLYPH).key(glyph.name).absolute(0.0, 0.0).color(ink).transition(Transition::none()).a11y_hidden())
}

/// A bare mark's `14 pt` slot: no box, its `word` the tooltip and the name a screen reader hears.
fn mark_frame(word: &str) -> El {
    el()
        .key("mark")
        .size(GLYPH, GLYPH)
        .transition(Transition::none())
        .role("img")
        .label(word)
        .help(word)
}

/// An interactive event row's hover: a quiet fill that comes and goes at once, 6 past its words
/// each side with a 4 radius, and the shared ring 2 outside it while the keyboard has it. No underline.
pub(super) fn hoverable(p: &Pal, row: El) -> El {
    row.ml(-6.0).mr(-6.0).px(6.0).radius(4.0).hover(p.hover).hover_group_focus()
        .focus_default(p)
}

/// `color-mix(in srgb, a n%, b)` for opaque `a` and `b`.
fn mix_srgb(a: Color, b: Color, n: f32) -> Color {
    use rune::color::{srgb_decode, srgb_encode};
    let m = |a: f32, b: f32| srgb_decode(srgb_encode(a) * n + srgb_encode(b) * (1.0 - n));
    Color { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b), a: a.a * n + b.a * (1.0 - n) }
}

const GLYPH: f32 = 14.0;

static RING: Icon = Icon {
    name: "subagent-started",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="4.5" fill="none" stroke="currentColor" stroke-width="1.4"/>"#,
};
static AGAIN: Icon = Icon {
    name: "subagent-updated",
    view: 16.0,
    body: r#"<path d="M12.5 8a4.5 4.5 0 1 1-1.4-3.25M12.5 3v2.5H10" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
static CHECK: Icon = Icon {
    name: "subagent-completed",
    view: 16.0,
    body: r#"<path d="M3.8 8.3l2.7 2.7 5.7-6" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
static CROSS: Icon = Icon {
    name: "subagent-failed",
    view: 16.0,
    body: r#"<path d="M5 5l6 6M11 5l-6 6" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/>"#,
};
static SQUARE: Icon = Icon {
    name: "subagent-stopped",
    view: 16.0,
    body: r#"<rect x="4.75" y="4.75" width="6.5" height="6.5" rx="1.2" fill="currentColor"/>"#,
};

/// State colour for a subagent status pill or mark (`timeline-next.css:309-328`).
fn state_ink(p: &Pal, m: Mark) -> Color {
    match m {
        Mark::Started => p.faint,
        Mark::Updated => mix_srgb(p.info, p.muted, 0.7),
        Mark::Completed => p.success,
        Mark::Failed => p.danger,
        Mark::Stopped => p.muted,
    }
}

mod ops {
    use opencode_kit::model::Transcript;

    use crate::TimelineHost;

    pub(super) trait ShellOps: 'static {
        fn is_session_executing(&self, session: &str) -> bool;
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript));
        fn shell_job_running(&self, shell: &str) -> bool;
        fn shell_running(&self, shell: &str) -> bool;
    }

    const _: Option<&dyn ShellOps> = None;

    impl<S: TimelineHost> ShellOps for S {
        fn is_session_executing(&self, session: &str) -> bool { <S as TimelineHost>::is_session_executing(self, session) }
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) { let _ = <S as TimelineHost>::with_transcript(self, session, f); }
        fn shell_job_running(&self, shell: &str) -> bool { <S as TimelineHost>::shell_job_running(self, shell) }
        fn shell_running(&self, shell: &str) -> bool { <S as TimelineHost>::shell_running(self, shell) }
    }
}

#[inline(never)]
fn shell_activity(s: &dyn ops::ShellOps, session: &str, e: &Event) -> crate::tools::CallActivity {
    use crate::tools::{CallActivity, owns_call};
    if e.failed || e.verb != Verb::Started { return CallActivity::Settled; }
    let owner = e.shell_call.as_deref().is_some_and(|call| {
        if !s.is_session_executing(session) { return false; }
        let mut owned = false;
        s.visit_transcript(session, &mut |t| owned = owns_call(t, call));
        owned
    });
    let job = e.shell.as_deref().is_some_and(|id| s.shell_job_running(id));
    let handed_off = !e.running && e.shell.as_deref().is_some_and(|id| s.shell_running(id));
    CallActivity::shell(owner, job, handed_off, !e.running && !handed_off && !job)
}

pub(super) fn shell_live_activity<S: TimelineHost>(s: &S, session: &str, e: &Event) -> crate::tools::CallActivity {
    shell_activity(s, session, e)
}

enum TilesBuilt<'a> { Done(El), Group(El, Vec<&'a Event>) }

#[inline]
fn view_tiles<S: TimelineHost, P, C>(
    s: &S, p: &Pal, ids: (&str, &str, &str), events: &[Event], open: bool, (press, collapse): (P, C),
) -> El
where
    P: Fn(&mut S, &mut Tx) + 'static,
    C: Fn(&mut S, &mut Tx) + 'static,
{
    let (session, key, _) = ids;
    if let [e] = events && e.kind == events::Kind::Shell && let Some(command) = &e.title {
        return super::shell_event::single_tile(s, p, ids, e, command, open, press, collapse);
    }
    let tile_opts = || TileOpts::from_knobs(s.knobs(), 0, s.reduced_motion() || s.software_decorative_reduced());
    match build_view_tiles(s, p, session, events, open, &tile_opts) {
        TilesBuilt::Done(out) => out,
        TilesBuilt::Group(trigger, items) => {
            let trigger = if items.is_empty() { trigger } else { trigger.on_press(press) };
            append_event_items(s, p, key, open, col().w_full().child(trigger), items, collapse, |k, e| {
                super::shell_event::tile_item(s, p, ids, k, e)
            })
        }
    }
}

#[inline(never)]
fn build_view_tiles<'a>(
    s: &dyn ops::ShellOps, p: &Pal, session: &str, events: &'a [Event], open: bool,
    tile_opts: &dyn Fn() -> TileOpts,
) -> TilesBuilt<'a> {
    let (buckets, failed) = events::summarize_shells(events);
    if buckets.is_empty() {
        return TilesBuilt::Done(col());
    }
    let opts = tile_opts();
    let st = if failed > 0 { TileState::Failed }
        else if events.iter().any(|e| shell_activity(s, session, e).live()) { TileState::Running }
        else if buckets.iter().all(|b| b.verb == Verb::Started) { TileState::Idle }
        else { TileState::Done };
    let slot_el = tiles::slot(p, opts, TileKind::Shell, st);
    let items: Vec<&Event> = events.iter().filter(|e| e.title.is_some()).collect();
    let (phrases, fail, label) = bucket_phrases(&buckets, failed, events.len());
    let mut words = row().key("words").gap(6.0).center_y().shrink().min_w(0.0).transition(Transition::none());
    let mut key_buf = [0u8; 32];
    for (k, (verb, detail)) in phrases.into_iter().enumerate() {
        if k > 0 {
            let sep_key = format_index_key(b"sep-", k, &mut key_buf);
            words = words.child(text("·").key(&*sep_key).font(UI).color(p.faint));
        }
        let bucket_key = format_index_key(b"bucket-", k, &mut key_buf);
        words = words.child(
            row().key(&*bucket_key).gap(4.0).center_y().shrink().min_w(0.0)
                .child(text(verb).key("verb").font(UI).color(p.muted))
                .child(text(detail).key("detail").font(UI.features("'tnum' 1")).color(p.text).shrink().min_w(0.0).truncate_fade()),
        );
    }
    let mut left = row().key("left").gap(tiles::TILE_GAP).center_y().shrink().min_w(0.0).child(words);
    if let Some((fw, _)) = fail {
        left = left.child(text(fw).key("failed").font(UI.features("'tnum' 1")).color(p.danger).transition(Transition::none()));
    }
    let trigger = if items.is_empty() {
        tiles::row_line("trigger", slot_el, left, None).role("group").label(label)
    } else {
        let left = left.child(super::script_notice::disclosure_arrow(p, open, 24.0));
        tiles::hoverable_row_line(p, "trigger", slot_el, left, None).role("button").label(label).expanded(open)
    };
    TilesBuilt::Group(trigger, items)
}

/// A subagent's event, a row of its own (`TimelineEventItem`, anomalyco/opencode #65164):
/// a 3x10 rounded coloured bar and its status word in the state's colour, its agent's name in
/// muted ("Explore", none for `general`: [`events::agent_name`]), and its task when it names
/// one. 28 tall around its 16 pt line like the timeline's other rows; no hover fill or title
/// underline, keeping focus ring and click-to-open.
pub fn subagent<S: TimelineHost>(s: &S, p: &Pal, session: &str, e: &Event) -> El {
    subagent_with(s, p, session, e, None, 0)
}

/// Like [`subagent`], passing the originating tool call `(id, status)` and row `stagger` index
/// when rendered from a step so `Timeline icon tiles` can read live elapsed duration, `Needs you`
/// attention state, and gentle per-row phase offsets across stacked running tiles.
pub fn subagent_with<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    e: &Event,
    call: Option<(&str, &opencode_kit::model::ToolStatus)>,
    stagger: usize,
) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { subagent_with_impl(s, p, session, e, call, stagger) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::subagent_with(s, p, session, e, call, stagger) }
}

fn subagent_with_impl<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, e: &Event,
    call: Option<(&str, &opencode_kit::model::ToolStatus)>, stagger: usize,
) -> El {
    if s.timeline_tiles() {
        return subagent_tile(s, p, session, e, call, stagger);
    }
    subagent_classic(s, p, session, e, call)
}

fn subagent_call_flags(
    e: &Event,
    state: crate::subagent_card::State,
    child_waiting: bool,
) -> (bool, bool, bool) {
    let waiting = child_waiting
        && state == crate::subagent_card::State::Running
        && !e.failed
        && !matches!(e.verb, Verb::Stopped | Verb::Finished);
    let failed = e.verb != Verb::Stopped && (e.failed || state == crate::subagent_card::State::Failed);
    let running = !waiting && !failed && e.verb != Verb::Stopped && state == crate::subagent_card::State::Running;
    (waiting, failed, running)
}

/// True when a subagent tool-call tile renders its elapsed time as live (`running || waiting`),
/// shared with `timeline::group_hash::subagent_row_stamp` so `Coarse` bucketing matches the view.
pub(crate) fn subagent_timer_live(
    e: &Event,
    state: crate::subagent_card::State,
    child_waiting: bool,
) -> bool {
    let (waiting, _, running) = subagent_call_flags(e, state, child_waiting);
    running || waiting
}

enum SubagentCall<'a> {
    Call { id: &'a str, run: crate::subagent_card::Run, child_waiting: bool },
    Event { run: Option<crate::subagent_card::Run> },
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn subagent_tile_inner(
    p: &Pal,
    session: &str,
    e: &Event,
    call: SubagentCall<'_>,
    opts: TileOpts,
    model: Option<&opencode_kit::model::ModelRef>,
    resolved: Option<String>,
    can_open: bool,
) -> (El, Option<(String, String)>) {
    let name = events::agent_name(e.agent.as_deref()).unwrap_or_default();
    let title = e.title.clone().unwrap_or_default();
    let (call_id, stage, raw_time, run_err) = match call {
        SubagentCall::Call { id, run, child_waiting } => {
            let (waiting, failed, running) = subagent_call_flags(e, run.state, child_waiting);
            let settled = matches!(e.verb, Verb::Ran | Verb::Finished)
                || run.state == crate::subagent_card::State::Steered
                || run.ms.is_some()
                || run.result.is_some()
                || !run.steps.is_empty();
            let stage = match (waiting, failed, running, e.verb, settled) {
                (true, ..) => SubagentStage::Waiting,
                (_, true, ..) => SubagentStage::Failed,
                (_, _, true, Verb::Updated, _) => SubagentStage::RunningUpdated,
                (_, _, true, ..) => SubagentStage::Running,
                _ if run.state == crate::subagent_card::State::Stopped => SubagentStage::Stopped,
                (_, _, _, Verb::Stopped, _) => SubagentStage::Stopped,
                (_, _, _, Verb::Updated, _) => SubagentStage::Updated,
                (_, _, _, _, true) => SubagentStage::Done,
                _ => SubagentStage::Started,
            };
            let err = run.error.filter(|_| failed).and_then(|err| events::clean_error(Some(&err)));
            let live = run.live_time.filter(|_| running || waiting);
            (Some(id), stage, run.ms.filter(|&ms| ms >= 0).map(|ms| (ms, running || waiting, live)), err)
        }
        SubagentCall::Event { run } => {
            let stage = if e.failed { SubagentStage::Failed }
                else if e.verb == Verb::Stopped { SubagentStage::Stopped }
                else if e.verb == Verb::Updated { SubagentStage::Updated }
                else { SubagentStage::Done };
            let time = run
                .filter(|run| run.state != crate::subagent_card::State::Running)
                .and_then(|run| run.ms)
                .filter(|&ms| ms > 0)
                .map(|ms| (ms, false, None));
            (None, stage, time, None)
        }
    };
    let pres = tiles::present_subagent(p, stage, opts.status, events::subagent_status(e));
    let shown_title = crate::tools::plain::one_line(&title);
    let (title_el, rhs_agent) = if !shown_title.is_empty() {
        (subagent_title_el(shown_title, p.text), (!name.is_empty()).then_some(name.as_str()))
    } else {
        let fallback = if !name.is_empty() { name.clone() } else { opencode_i18n::t!("ui.tool.agent.default").to_owned() };
        (text(fallback).key("title").font(UI).color(p.muted).truncate_fade().shrink().min_w(0.0), None)
    };
    let left = row().key("left").gap(6.0).center_y().shrink().min_w(0.0)
        .children(pres.inline_verb.map(|v| text(v).key("verb").font(UI).color(p.muted)))
        .child(title_el)
        .children(crate::tools::codemode::repeat_badge(p, e.count));
    let odo_key = match (call_id, raw_time.as_ref()) {
        (Some(id), Some(_)) if opts.timer == SubagentTimer::Rolling && !opts.reduced_motion => {
            Some(format!("tile-time-{session}-{id}"))
        }
        _ => None,
    };
    let time = raw_time.as_ref().map(|(ms, running, live)| TimeSpec {
        key: odo_key.as_deref(),
        ms: *ms,
        running: *running,
        mode: opts.timer,
        reduced_motion: opts.reduced_motion,
        live: live.as_ref(),
    });
    let right = tiles::right_meta(p, pres.right_word, rhs_agent, time);
    let glyph = model
        .and_then(|m| opencode_ui::provider_mark::icon_for(&m.provider, None, Some(&m.id)))
        .unwrap_or_else(|| tiles::glyph_of(TileKind::Subagent));
    let slot_el = tiles::slot_with_glyph(p, opts, TileKind::Subagent, pres.tile_state, glyph);
    let err = e.error.clone().or(run_err);
    let said = subagent_said(pres.a11y_word, &name, &title, err.as_deref());
    let (mut line, press) = match resolved.filter(|_| can_open) {
        Some(child) => (tiles::hoverable_row_line(p, "subagent-tile", slot_el, left, right).label(said).role("link"), Some((child, title))),
        None => (tiles::row_line("subagent-tile", slot_el, left, right).label(said).role("group").hover_group(), None),
    };
    if let Some(err) = err {
        line = line.help(err);
    }
    (line, press)
}

fn subagent_tile<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    e: &Event,
    call: Option<(&str, &opencode_kit::model::ToolStatus)>,
    stagger: usize,
) -> El {
    let resolved = s.resolve_subagent(session, e.subagent_target()).map(str::to_owned);
    let call_data = match call {
        Some((id, tool_status)) => SubagentCall::Call {
            id,
            run: s.subagent_run(session, id, resolved.as_deref(), tool_status),
            child_waiting: resolved.as_deref().is_some_and(|c| s.subagent_waiting(c)),
        },
        None => SubagentCall::Event {
            run: resolved.as_deref().map(|c| s.subagent_run(session, "", Some(c), &opencode_kit::model::ToolStatus::Completed)),
        },
    };
    let opts = TileOpts::from_knobs(s.knobs(), stagger, s.reduced_motion() || s.software_decorative_reduced());
    let model = resolved.as_deref().and_then(|c| s.subagent_model_ref(c));
    let can_open = resolved.is_some() && s.can_open_subagent();
    let (mut line, press) = subagent_tile_inner(p, session, e, call_data, opts, model, resolved, can_open);
    if let Some((child, title)) = press {
        line = line.on_press(open_subagent_press::<S>(session, child, title, e.agent.as_deref()));
    }
    col().w_full().child(line)
}

fn subagent_said(status: &str, name: &str, title: &str, error: Option<&str>) -> String {
    let words = [status, name, title];
    let err = error.filter(|e| !e.is_empty());
    let count = words.into_iter().filter(|w| !w.is_empty()).count();
    let base_len = status.len() + name.len() + title.len() + count.saturating_sub(1);
    let mut out = String::with_capacity(base_len + err.map_or(0, |e| e.len() + 2 * usize::from(count > 0)));
    for w in words.into_iter().filter(|w| !w.is_empty()) {
        if !out.is_empty() { out.push(' '); }
        out.push_str(w);
    }
    if let Some(e) = err {
        if !out.is_empty() { out.push_str(", "); }
        out.push_str(e);
    }
    out
}

fn subagent_title_el(shown: String, color: Color) -> El {
    text(shown).key("title").dir(rune::Direction::Auto).font(UI).color(color).truncate_fade().shrink().min_w(0.0)
}

fn open_subagent_press<S: TimelineHost>(parent: &str, child: String, title: String, agent: Option<&str>) -> impl Fn(&mut S, &mut Tx) + 'static {
    let (parent, agent) = (parent.to_owned(), agent.unwrap_or_default().to_owned());
    move |s: &mut S, tx: &mut Tx| {
        // A click with a modifier opens nothing (`event-row.tsx`).
        if crate::plain_click(tx) {
            tx.instant();
            s.open_subagent(&parent, &child, &title, &agent, tx);
        }
    }
}

#[inline]
fn subagent_classic<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, e: &Event, call: Option<(&str, &opencode_kit::model::ToolStatus)>,
) -> El {
    let resolved = s.resolve_subagent(session, e.subagent_target()).map(str::to_owned);
    let run = if e.error.is_none() && e.verb != Verb::Stopped {
        call.map(|(id, st)| s.subagent_run(session, id, resolved.as_deref(), st))
    } else { None };
    let live = run.as_ref().is_some_and(|r| r.state == crate::subagent_card::State::Running);
    let animate = live && s.smooth_timeline() && !s.reduced_motion();
    let child = resolved.filter(|_| s.can_open_subagent());
    let (mut line, press) = subagent_classic_inner(p, e, animate, run, child);
    if let Some((child, title)) = press {
        line = line.on_press(open_subagent_press::<S>(session, child, title, e.agent.as_deref()));
    }
    row().w_full().child(line)
}

#[inline(never)]
fn subagent_classic_inner(
    p: &Pal, e: &Event, animate: bool, run: Option<crate::subagent_card::Run>, child: Option<String>,
) -> (El, Option<(String, String)>) {
    let m = Mark::of(e);
    let name = events::agent_name(e.agent.as_deref()).unwrap_or_default();
    let status = events::subagent_status(e);
    let ink = state_ink(p, m);
    let title = e.title.clone().unwrap_or_default();
    let err = e.error.clone().or_else(|| {
        let run = run?;
        (e.failed || run.state == crate::subagent_card::State::Failed)
            .then_some(run.error)
            .flatten()
            .and_then(|err| events::clean_error(Some(&err)))
    });
    let said = subagent_said(status, &name, &title, err.as_deref());
    let word = text(status).key(m.word_key()).font(UI_MED).color(ink);
    let word = if animate { word.transition_motion(Spring::new(WORD_IN, 0.0), Spring::new(GLYPH_OUT, 0.0)) } else { word.transition(Transition::none()) };
    let badge = row().key("status").gap(6.0).center_y().child(el().key("bar").size(3.0, 10.0).radius(1.5).fill(ink)).child(word);
    let shown_title = crate::tools::plain::one_line(&title);
    let mut line = row().key("subagent").h(28.0).gap(8.0).center_y().shrink().min_w(0.0).transition(Transition::none()).label(said);
    if animate { line = line.animate_layout().animated_changes().motion(SLIDE); }
    if let Some(err) = err {
        line = line.help(err);
    }
    let line = line
        .child(badge)
        .children((!name.is_empty()).then(|| text(name.clone()).key("subagent-agent").font(UI).color(p.muted)))
        .children((!shown_title.is_empty()).then(|| subagent_title_el(shown_title, p.text)))
        .children(crate::tools::codemode::repeat_badge(p, e.count));
    match child {
        Some(child) => (line.role("link").radius(4.0).focus_default(p), Some((child, title))),
        None => (line.role("group"), None),
    }
}
