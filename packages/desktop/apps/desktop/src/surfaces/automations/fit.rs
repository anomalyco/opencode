//! The automation with nothing below the fold: its header, what it does, how its last run went
//! and where it runs are all on screen at once. A script, arguments or output too long for that
//! scrolls in a box of its own rather than pushing what follows off the page.

use std::rc::Rc;

use opencode_ui::palette::Pal;
use rune::{El, TextStyle, Tx, col, row};
use session_view::scroller::{Bar, scroller};

use crate::App;

use super::detail::{self, DO_ARGS, DO_BODY, LAST_OUTPUT};
use super::parts::{BODY, Body, CODE, Pieces, SHELL_CODE, Section};
use super::source::Entry;

/// The least the automation is wide for how its last run went to stand beside what it does, and
/// the gap between the two.
const BESIDE: f32 = 720.0;
const BETWEEN: f32 = 24.0;
/// The least a box that scrolls shows: a few lines.
const LEAST: f32 = 72.0;
/// The boxes that scroll, to rewind when another automation takes their place.
const BOXES: [&str; 4] = ["auto-do-scroll", "auto-args-scroll", "auto-out-scroll", "auto-failure-output"];

/// What each box gets of `room` when their contents are `wants` tall: all of it while that is
/// no more than an equal share of the room left, else that share. None is a box left its own
/// height.
pub(super) fn shares(wants: &[f32], room: f32) -> Vec<Option<f32>> {
    let mut order: Vec<usize> = (0..wants.len()).collect();
    order.sort_by(|a, b| wants[*a].total_cmp(&wants[*b]));
    let mut caps = vec![None; wants.len()];
    let mut left = room.max(0.0);
    for (done, i) in order.into_iter().enumerate() {
        let fair = left / (wants.len() - done) as f32;
        if wants[i] <= fair {
            left -= wants[i];
            continue;
        }
        caps[i] = Some(fair.max(LEAST));
        left -= fair;
    }
    caps
}

/// A box `cap` tall at most that scrolls what it cannot show, and gives way when the page is
/// shorter than was reckoned.
pub(super) fn boxed(p: &Pal, key: impl Into<String>, cap: Option<f32>, content: El) -> El {
    let viewport = col().w_full().shrink().min_h(0.0).scroll_fade(rune::ScrollFade::strength(12.0)).scroll_margin(16.0);
    let viewport = match cap {
        Some(cap) => viewport.max_h(cap),
        None => viewport,
    };
    scroller(key).bar(Bar::ScrollView).build::<App>(p, viewport, content)
}

/// Starts the boxes at their tops, for the automation shown next.
pub(super) fn rewind(tx: &mut Tx) {
    for key in BOXES {
        tx.scroll_to_instant(key, 0.0, 0.0);
    }
}

/// How tall `body` is at `width`, near enough to share room by: each line's wrapped lines from
/// its length, at `em` of the font's size a character.
fn tall(body: &str, style: TextStyle, em: f32, width: f32) -> f32 {
    let per = (width / (style.size * em)).max(1.0);
    let lines: f32 = body.trim_end().split('\n').map(|line| (line.chars().count() as f32 / per).ceil().max(1.0)).sum();
    lines * style.line_px()
}

/// The automation in a column `width` wide and `height` tall, `inset` from the list.
pub(super) fn article(s: &App, p: &Pal, entry: &Rc<Entry>, multi_project: bool, width: f32, height: f32, inset: f32) -> El {
    let info = &entry.row;
    let failed = detail::failed(entry);
    let (desc, kind) = detail::action_desc(p, entry);
    let (style, em) = match kind {
        Body::Prompt => (BODY, 0.5),
        Body::Command => (SHELL_CODE, 0.6),
        _ => (CODE, 0.6),
    };
    let body = entry.action_body();
    let blank = body.trim().is_empty();
    let args = entry.pretty_args();
    let output = entry.last_output_body();

    // What is on the page whatever the bodies hold: the header, the cards' own lines, the facts
    // and the gaps between them. The bodies share the rest.
    let stacked = width < 560.0;
    let heading_w = if stacked { width } else { width - 260.0 };
    let wraps = |words: &str, px: f32, most: f32| (words.chars().count() as f32 * px / heading_w).ceil().clamp(1.0, most);
    let head = wraps(&entry.name, 8.0, 3.0) * 20.0 + 24.0 + wraps(&entry.trigger, 6.6, 4.0) * 20.0 + if stacked { 36.0 } else { 0.0 };
    let facts = 24.0 + if entry.creator.is_some() { 20.0 } else { 0.0 } + if info.expires.is_some() { 20.0 } else { 0.0 };
    let action = 56.0 + if blank { 0.0 } else { 12.0 } + if args.is_some() { 40.0 } else { 0.0 };
    let result = match (failed, output.is_some()) {
        (true, true) => 94.0 + 20.0,
        (true, false) => 88.0 + 20.0,
        (false, true) => 50.0 + 20.0,
        (false, false) => 0.0,
    };
    // A panel wide enough is three columns: the list, what the automation does, and how its last
    // run went over where it runs, each the page's height. What it does gets the wider share.
    let beside = width >= BESIDE;
    let do_w = if beside { ((width - BETWEEN) * if width >= 1200.0 { 0.6 } else { 0.56 }).floor() } else { width };
    let out_w = if beside { width - BETWEEN - do_w } else { width };
    let below = height - 4.0 - 24.0 - head - 20.0;
    let wants = [
        if blank { 0.0 } else { tall(&body, style, em, do_w - 32.0 - if matches!(kind, Body::Script) { 36.0 } else { 0.0 }) },
        args.as_deref().map_or(0.0, |args| tall(args, CODE, 0.6, do_w - 68.0)),
        output.as_deref().map_or(0.0, |out| tall(out, CODE, 0.6, out_w - 32.0)),
    ];
    let caps = if beside {
        let mut caps = shares(&wants[..2], below - action);
        caps.extend(shares(&wants[2..], below - result - facts));
        caps
    } else {
        shares(&wants, below - action - result - 20.0 - facts)
    };

    let Pieces { copy, clip, .. } = Section { slot: DO_BODY, body, kind }.pieces(s, p, &entry.key, false);
    let mut card = detail::card(p)
        .padding(16.0)
        .gap(12.0)
        .shrink()
        .min_h(0.0)
        .child(detail::caption(desc, (!blank).then_some(copy)))
        .children((!blank).then(|| boxed(p, BOXES[0], caps[0], clip)));
    if let Some(args) = args {
        let Pieces { copy, clip, .. } = Section { slot: DO_ARGS, body: args, kind: Body::Arguments }.pieces(s, p, &entry.key, false);
        card = card.child(col().key("auto-args").w_full().shrink().min_h(0.0).gap(4.0).child(detail::args_label(p, copy)).child(boxed(p, BOXES[1], caps[1], clip)));
    }
    let result = if failed {
        // The header already resumes a paused automation, so a failure offers only the fix.
        let words = detail::failure_words(s, p, entry, caps[2]);
        Some(detail::card(p).key("auto-failure-card").role("alert").padding(16.0).gap(12.0).shrink().min_h(0.0).child(words).child(row().child(detail::fix_button(p, entry))))
    } else {
        output.map(|out| {
            let Pieces { copy, clip, .. } = Section { slot: LAST_OUTPUT, body: out, kind: Body::Output }.pieces(s, p, &entry.key, false);
            let well = detail::well(p).shrink().min_h(0.0).child(boxed(p, BOXES[2], caps[2], clip));
            col().key("auto-last-run").w_full().shrink().min_h(0.0).gap(6.0).child(detail::output_label(s, p, entry, copy)).child(well)
        })
    };
    let column = col()
        .key("auto-detail-column")
        .w_full()
        .max_w(width)
        .h_full()
        .min_h(0.0)
        .gap(20.0)
        .child(detail::head(s, p, entry, multi_project, width).w_full());
    let facts = detail::facts(s, p, entry);
    let column = if beside {
        let does = col().key("auto-detail-does").w(do_w).shrink().min_w(0.0).h_full().min_h(0.0).child(card);
        let went = col().key("auto-detail-went").w(out_w).shrink().min_w(0.0).h_full().min_h(0.0).gap(20.0).children(result).child(facts);
        column.child(row().key("auto-detail-sides").w_full().grow(1.0).shrink().min_h(0.0).gap(BETWEEN).child(does).child(went))
    } else {
        column.child(card).children(result).child(facts)
    };
    col()
        .key("auto-detail-article")
        .role("article")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .pl(inset)
        .pr(super::view::GUTTER)
        .pt(4.0)
        .pb(24.0)
        .child(column)
}