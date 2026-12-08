//! Work that runs on (`timeline-next/event-row.tsx`, as of anomalyco/opencode 0cfe2c2610,
//! #64017): a run of background shells read like a group's label, "◯ 2 shells · ✓ 1 shell",
//! opening to each command; and a subagent's event, a row of its own: a mark for what happened,
//! its agent, and its task, which opens its session. Marks only (t1582): each status is a bare
//! glyph whose word is its tooltip and accessible name, with no chip around it.

use opencode_ui::inline::InlineSwap;
use opencode_ui::roll::SLIDE;
use rune::{Color, El, Icon, Spring, Transition, Tx, col, el, icon, row, text};

use super::events::{self, Event, Verb};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{INSTANT, ROW_GAP, TOOL_CODE, UI, UI_MED, arrow, readable};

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

fn counted_detail(odo_key: String, phrase: &str, count: usize, color: Color, animate: bool) -> El {
    let plain = || {
        text(phrase.to_owned())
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
    let num = crate::odometer::odometer(odo_key.clone(), digits, count as f64, UI, color);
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

/// The row of `events` in session `session` under disclosure `key`; `open` lists them, a press on
/// the label runs `press`, and clicking the nested rail runs `collapse` (which only collapses and
/// never re-opens mid-fold). Nothing when nothing in it has happened yet.
#[allow(clippy::too_many_arguments)]
pub fn view<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    key: &str,
    events: &[Event],
    open: bool,
    press: impl Fn(&mut S, &mut Tx) + 'static,
    collapse: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let (buckets, failed) = events::summarize_shells(events);
    if buckets.is_empty() {
        return col();
    }
    let animate = s.smooth_timeline() && !s.reduced_motion();
    let id_key = key.strip_prefix("c-").unwrap_or(key);
    let items: Vec<&Event> = events.iter().filter(|e| e.title.is_some()).collect();
    let mut words = row().key("words").gap(6.0).center_y().shrink().min_w(0.0);
    let mut label = Vec::new();
    for (k, b) in buckets.iter().enumerate() {
        let detail = opencode_i18n::plural!("ui.timeline.event.shells", b.count);
        let verb = events::verb_word(b.verb);
        label.push(format!("{verb} {detail}"));
        // A bucket whose every shell failed takes the cross, so "Ran 2 shells" never ticks.
        let all_failed = events.iter().filter(|e| e.kind == events::Kind::Shell && e.verb == b.verb).all(|e| e.failed);
        let m = if all_failed { Mark::Failed } else { Mark::of_verb(b.verb) };
        let odo_key = format!("odo-ev-{session}-{id_key}-b{k}");
        let mut bucket = row()
            .key(format!("bucket-{k}"))
            .gap(6.0)
            .center_y()
            .shrink()
            .min_w(0.0);
        if k > 0 {
            bucket = bucket.child(text("\u{00b7}").key("sep").font(UI).color(p.muted));
        }
        bucket = bucket.child(
            row()
                .key("body")
                .gap(5.0)
                .center_y()
                .shrink()
                .min_w(0.0)
                .child(mark_with(p, m, verb, animate))
                .child(counted_detail(odo_key, &detail, b.count, p.text, animate)),
        );
        words = words.child(bucket);
    }
    // Failures keep their count in words, in the danger colour; where every one failed it says
    // so without counting them again.
    if failed > 0 {
        let all = failed == events.len();
        let words_failed = if all {
            opencode_i18n::t!("ui.timeline.event.allFailed").to_owned()
        } else {
            opencode_i18n::t!("ui.timeline.event.failed", count = failed)
        };
        label.push(words_failed.clone());
        let count_el = if all {
            let el = text(words_failed).key("count").font(UI).color(p.danger);
            if animate {
                el.transition_motion(Spring::new(WORD_IN, 0.0), Spring::new(GLYPH_OUT, 0.0))
            } else {
                el.transition(Transition::none())
            }
        } else {
            counted_detail(format!("odo-ev-{session}-{id_key}-failed"), &words_failed, failed, p.danger, animate)
        };
        let failed_row = row()
            .key("failed")
            .gap(5.0)
            .ml(4.0)
            .center_y()
            .child(mark_with(p, Mark::Failed, opencode_i18n::t!("ui.toolErrorCard.failed"), animate))
            .child(count_el);
        words = words.child(failed_row);
    }
    // `self_start`: its hover fill hugs its words rather than the timeline's width. One outer
    // `animate_layout` layer propagates `RowLayout::Horizontal`, `SLIDE`, and `quiet_row` mount
    // suppression down the trigger subtree without replay on mount or virtual recycling.
    let mut trigger = row().key("trigger").h(28.0).gap(4.0).center_y().self_start().shrink().min_w(0.0).child(words);
    if animate {
        trigger = trigger.animate_layout().animated_changes().motion(SLIDE);
    }
    if items.is_empty() {
        trigger = trigger.role("group").label(label.join(" · "));
    } else {
        let a = el().key("arrow").w(16.0).h(24.0).ml(2.0).center().child(arrow(p, open));
        trigger = hoverable(p, trigger)
            .role("button")
            .label(label.join(" · "))
            .expanded(open)
            .on_press_tx(press)
            .child(if open || crate::style::hover_none() { a } else { a.group_opacity(0.0, 1.0) });
    }
    // The trigger is the row's own `trigger`, which a fold holds in place (`disclosure::toggle_group`).
    let c = col().w_full().child(trigger);
    // Shutting, the list stays mounted under the row's clip while its height falls; its wrapper
    // is there open and shut alike, so the list never remounts on the way out.
    let shutting = crate::disclosure::is_shutting(s, key);
    if items.is_empty() || (!open && !shutting) {
        return c;
    }
    // Rows 28 tall around a 16 pt line, 4 apart: 16 from text to text (`--timeline-gap-s`).
    let mut list = col().key("items").w_full().gap(ROW_GAP);
    for (k, e) in items.into_iter().enumerate() {
        list = list.child(item(s, p, session, k, e));
    }
    let body = crate::disclosure::reveal(s.knobs(), crate::style::nested_collapsible(p, ROW_GAP, list, collapse));
    c.child(crate::disclosure::body_slot(body, shutting))
}

/// One shell an events row lists (`TimelineEventItem`): "Shell", its command on one line as a
/// Shell call's row shows it, and a cross when it failed. A command over several lines keeps
/// all of them in its tooltip and accessible name.
fn item<S: TimelineHost>(_s: &S, p: &Pal, _session: &str, k: usize, e: &Event) -> El {
    let shell = opencode_i18n::t!("ui.tool.shell");
    let command = e.title.clone().unwrap_or_default();
    let failed = opencode_i18n::t!("ui.toolErrorCard.failed");
    let said = if e.failed { format!("{shell} {command}, {failed}") } else { format!("{shell} {command}") };
    let code_font = TOOL_CODE;
    let line = text(crate::tools::plain::one_line(&command)).key("title").dir(rune::Direction::Ltr).font(code_font).color(p.text).truncate_fade();
    row().key(format!("item-{k}")).h(28.0).gap(6.0).center_y().shrink().min_w(0.0).role("group").label(said).help(command)
        .child(text(shell).key("name").font(UI).color(p.muted))
        .child(crate::style::align_baseline(readable(p, line).shrink().min_w(0.0), UI, code_font))
        .children(crate::tools::codemode::repeat_badge(p, e.count))
        .children(e.failed.then(|| mark(p, Mark::Failed, failed)))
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
    /// A session notice that only tells: a server restart, a job's report.
    Info,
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
            Mark::Info => "word-info",
        }
    }
}

/// A bare status mark: a 14 pt glyph with no box, its `word` the tooltip and the name a screen
/// reader hears. Started a faint ring, Updated a quiet blue ↻, Completed a green ✓, Failed a red
/// ✕, Stopped a muted ■, Info a faint ⓘ.
pub fn mark(p: &Pal, m: Mark, word: &str) -> El {
    mark_with(p, m, word, false)
}

fn mark_with(p: &Pal, m: Mark, word: &str, animate: bool) -> El {
    let (glyph, ink): (&'static Icon, Color) = match m {
        Mark::Started => (&RING, p.faint),
        Mark::Updated => (&AGAIN, mix_srgb(p.info, p.muted, 0.7)),
        Mark::Completed => (&CHECK, p.success),
        Mark::Failed => (&CROSS, p.danger),
        Mark::Stopped => (&SQUARE, p.muted),
        Mark::Info => (&INFO, p.faint),
    };
    let glyph_el = icon(glyph, GLYPH).key(glyph.name).absolute(0.0, 0.0).color(ink);
    let glyph_el = if animate {
        glyph_el.transition_motion(Spring::new(GLYPH_IN, 0.0), Spring::new(GLYPH_OUT, 0.0))
    } else {
        glyph_el.transition(Transition::none())
    };
    el()
        .key("mark")
        .size(GLYPH, GLYPH)
        .role("img")
        .label(word.to_owned())
        .help(word.to_owned())
        .child(glyph_el)
}

/// An interactive event row's hover: a quiet fill that comes and goes at once, 6 past its words
/// each side with a 4 radius, and the shared ring 2 outside it while the keyboard has it. No underline.
fn hoverable(p: &Pal, row: El) -> El {
    row.ml(-6.0).px(6.0).radius(4.0).hover(p.hover).hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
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
static INFO: Icon = Icon {
    name: "event-info",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M8 7.4v3.4M8 5.3v.1" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/>"#,
};

/// State colour for a subagent status pill or mark (`timeline-next.css:309-328`).
fn state_ink(p: &Pal, m: Mark) -> Color {
    match m {
        Mark::Started => p.faint,
        Mark::Updated => mix_srgb(p.info, p.muted, 0.7),
        Mark::Completed => p.success,
        Mark::Failed => p.danger,
        Mark::Stopped => p.muted,
        Mark::Info => p.faint,
    }
}

/// A subagent's event, a row of its own (`TimelineEventItem`, anomalyco/opencode #65164):
/// a 3x10 rounded coloured bar and its status word in the state's colour, its agent's name in
/// muted ("Explore", none for `general`: [`events::agent_name`]), and its task when it names
/// one. 28 tall around its 16 pt line like the timeline's other rows; no hover fill or title
/// underline, keeping focus ring and click-to-open.
pub fn subagent<S: TimelineHost>(s: &S, p: &Pal, session: &str, e: &Event) -> El {
    let animate = s.smooth_timeline() && !s.reduced_motion();
    let m = Mark::of(e);
    let name = events::agent_name(e.agent.as_deref()).unwrap_or_default();
    let status = events::subagent_status(e);
    let ink = state_ink(p, m);
    let title = e.title.clone().unwrap_or_default();
    let child = s.resolve_subagent(session, e.session.as_deref(), &title).map(str::to_owned).filter(|_| s.can_open_subagent());
    let said = [status, name.as_str(), title.as_str()].iter().filter(|w| !w.is_empty()).copied().collect::<Vec<_>>().join(" ");
    let word = text(status).key(m.word_key()).font(UI_MED).color(ink);
    let word = if animate {
        word.transition_motion(Spring::new(WORD_IN, 0.0), Spring::new(GLYPH_OUT, 0.0))
    } else {
        word.transition(Transition::none())
    };
    let badge = row()
        .key("status")
        .gap(6.0)
        .center_y()
        .child(el().key("bar").size(3.0, 10.0).radius(1.5).fill(ink))
        .child(word);
    let shown_title = crate::tools::plain::one_line(&title);
    let mut line = row().key("subagent").h(28.0).gap(8.0).center_y().shrink().min_w(0.0).label(said);
    if animate {
        line = line.animate_layout().animated_changes().motion(SLIDE);
    }
    let line = line
        .child(badge)
        .children((!name.is_empty()).then(|| text(name.clone()).key("subagent-agent").font(UI).color(p.muted)))
        .children((!shown_title.is_empty()).then(|| text(shown_title).key("title").dir(rune::Direction::Auto).font(UI).color(p.text).truncate_fade().shrink().min_w(0.0)))
        .children(crate::tools::codemode::repeat_badge(p, e.count));
    let Some(child) = child else { return row().w_full().child(line.role("group")) };
    let (parent, agent) = (session.to_owned(), e.agent.clone().unwrap_or_default());
    let line = line.role("link").radius(4.0).focus_default(p)
        .on_press_tx(move |s: &mut S, tx: &mut Tx| {
            // A click with a modifier opens nothing (`event-row.tsx`).
            if crate::plain_click(tx) {
                tx.instant();
                s.open_subagent(&parent, &child, &title, &agent, tx);
            }
        });
    row().w_full().child(line)
}
