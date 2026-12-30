//! Single-line rolling `Drum` status pill anchored above the floating Focus Mode composer.

use opencode_ui::drum::Drum;
use opencode_ui::focus::FocusExt;
use opencode_ui::glass::{self, GlassTier};
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::roll::{EDGE_X, HEADING_STAGGER, SLIDE, WORD_PAD};
use opencode_ui::style::{COMPOSER_RADIUS, UI, UI_SMALL, activity_ring_sized, composer_fill};
use rune::{El, Spring, SpringPair, Transition, Tx, Vec2, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use session_view::TimelineHost as _;

use super::reel::{DRUM_DETAIL_KEY, DRUM_VERB_KEY, ReelCue, ReelTone, set_hover};
use super::state::Event;
use crate::App;

const PILL_H: f32 = 30.0;
const GLYPH_SZ: f32 = 14.0;
const PAD_L: f32 = (PILL_H - GLYPH_SZ) * 0.5;
const PAD_R: f32 = 14.0;
const GLYPH_GAP: f32 = 8.0;
const PAD_Y: f32 = 7.0;

/// The pill rises 5 pt out of the composer and grows from its bottom-left corner, holding its fade
/// until just over half its entrance so it surfaces as a collapsing card has mostly gone instead
/// of crossing its text. It leaves in place (no travel) as the card opens over it, on a 0.18 s
/// fade.
fn pill_transition(quiet: bool) -> Transition {
    if quiet {
        return Transition::none();
    }
    let corner = Vec2::new(0.0, 1.0);
    let mut open = Transition::offset(0.0, 5.0).combined(Transition::scale_anchor(0.97, corner));
    open.insertion.opacity_window = (0.55, 1.0);
    let close = Transition::scale_anchor(0.98, corner);
    Transition::asymmetric(open, close).springs(SpringPair::new(Spring::new(0.30, 0.0), Spring::new(0.18, 0.0)))
}

fn glyph_transition(quiet: bool) -> Transition {
    if quiet {
        return Transition::none();
    }
    Transition::opacity()
        .combined(Transition::scale(0.85))
        .allow_small_scale()
        .springs(SpringPair::new(Spring::new(0.20, 0.0), Spring::new(0.14, 0.0)))
}

fn one_line(s: &str) -> String {
    if !s.contains(['\n', '\r', '\t']) {
        return s.trim().to_owned();
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Renders the left-aligned rounded status pill, strictly single-line and capped at `card_w`.
pub(super) fn render_pill(s: &App, p: &Pal, cue: &ReelCue, card_w: f32) -> El {
    let cap_w = card_w.max(200.0);
    let quiet = s.reduced_motion() || s.software_decorative_reduced();
    let live = cue.tone == ReelTone::Active;
    let is_err = cue.tone == ReelTone::Error;
    let pad_y = PAD_Y.min(WORD_PAD);
    let corners = [COMPOSER_RADIUS; 4];

    let glyph = match cue.tone {
        ReelTone::Active => el().key("glyph-active").size(GLYPH_SZ, GLYPH_SZ).center().transition(glyph_transition(quiet)).child(activity_ring_sized(p, GLYPH_SZ)),
        ReelTone::Done => el().key("glyph-done").size(GLYPH_SZ, GLYPH_SZ).center().transition(glyph_transition(quiet)).child(icon(&ic::CHECK_SMALL, GLYPH_SZ).color(p.icon_muted)),
        ReelTone::Error => el().key("glyph-err").size(GLYPH_SZ, GLYPH_SZ).center().transition(glyph_transition(quiet)).child(icon(&ic::CIRCLE_X, GLYPH_SZ).color(p.danger)),
    };

    // Collapse embedded newlines/tabs so multi-line shell commands or errors always stay on one line.
    let verb_text = one_line(&cue.verb);
    let detail_text = one_line(&cue.detail);
    let diff = cue.diff.filter(|&(a, d)| a > 0 || d > 0);
    let diff_w = diff.map_or(0.0, |(add, del)| {
        let mut w = 6.0;
        if add > 0 { w += rune::text::measure(&format!("+{add}"), &[], UI_SMALL, None).0.ceil(); }
        if add > 0 && del > 0 { w += 4.0; }
        if del > 0 { w += rune::text::measure(&format!("-{del}"), &[], UI_SMALL, None).0.ceil(); }
        w
    });
    let show_badge = !live && !cue.badge.is_empty();
    let badge_w = if show_badge {
        6.0 + rune::text::measure(&cue.badge, &[], UI_SMALL, None).0.ceil()
    } else {
        0.0
    };
    let fixed_w = PAD_L + PAD_R + GLYPH_SZ + GLYPH_GAP + diff_w + badge_w;
    let max_verb_w = if detail_text.is_empty() {
        (cap_w - fixed_w).max(24.0)
    } else {
        ((cap_w - fixed_w) * 0.45).max(60.0)
    };
    let verb_w = if verb_text.is_empty() {
        0.0
    } else {
        (rune::text::measure(&verb_text, &[], UI, None).0.ceil() + 1.0).min(max_verb_w)
    };
    let lead = if verb_text.is_empty() || detail_text.is_empty() { 0.0 } else { 6.0 };
    let avail_detail_w = (cap_w - fixed_w - verb_w - lead).max(0.0);

    let verb_color = if is_err { p.danger } else { p.text };
    // Keep shimmer active on outgoing drum faces while live (matching `session_view::working`) so
    // an outgoing status verb glides through the top fade mask without flashing flat dark.
    let verb_el = Drum::new(DRUM_VERB_KEY, verb_text.as_str(), UI, verb_color)
        .pad_y(pad_y)
        .edge_x(6.0)
        .reduced(quiet)
        .measure(&|w| (rune::text::measure(w, &[], UI, None).0.ceil() + 1.0).min(max_verb_w))
        .face(&|words, _| {
            if live && !words.is_empty() {
                el().key("label")
                    .max_w(max_verb_w)
                    .h(16.0)
                    .clip_x()
                    .child(session_view::working::shimmer(s, p, words, UI))
            } else {
                row().key("label")
                    .w_full()
                    .min_w(0.0)
                    .h(16.0)
                    .center_y()
                    .child(text(words).key("a").font(UI).color(verb_color).nowrap().truncate().w_full().min_w(0.0))
            }
        })
        .build();

    let detail_color = if is_err {
        p.danger
    } else if verb_text.is_empty() {
        p.text
    } else {
        p.muted
    };
    let has_tail = diff.is_some() || show_badge;
    let detail_el = Drum::new(DRUM_DETAIL_KEY, detail_text.as_str(), UI, detail_color)
        .pad_y(pad_y)
        .edge_x(if has_tail { 6.0 } else { EDGE_X })
        .lead(lead)
        .delay(if cue.extend_detail { 0.0 } else { HEADING_STAGGER })
        .extend(cue.extend_detail)
        .shrink(true)
        .reduced(quiet)
        .measure(&|w| (rune::text::measure(w, &[], UI, None).0.ceil() + 1.0).min(avail_detail_w))
        .face(&|words, _| {
            row().key("label")
                .w_full()
                .min_w(0.0)
                .h(16.0)
                .center_y()
                .child(text(words).key("a").font(UI).color(detail_color).nowrap().truncate().w_full().min_w(0.0))
        })
        .build();

    let a11y_label = if verb_text.is_empty() {
        detail_text.clone()
    } else if detail_text.is_empty() {
        verb_text.clone()
    } else {
        format!("{verb_text} {detail_text}")
    };

    let diff_el = diff.map(|(add, del)| {
        let mut r = row()
            .key("focus-reel-diff")
            .ml(6.0)
            .gap(4.0)
            .center_y()
            .transition(if quiet { Transition::none() } else { Transition::opacity() });
        if add > 0 {
            r = r.child(text(format!("+{add}")).font(UI_SMALL).color(p.diff.add_text).nowrap());
        }
        if del > 0 {
            r = r.child(text(format!("-{del}")).font(UI_SMALL).color(p.diff.del_text).nowrap());
        }
        r
    });
    let badge_el = show_badge.then(|| {
        el().key("focus-reel-badge")
            .ml(6.0)
            .transition(if quiet { Transition::none() } else { Transition::opacity() })
            .child(text(cue.badge.clone()).font(UI_SMALL).color(p.faint).nowrap())
    });

    let mut inner = row()
        .key("focus-reel-inner")
        .h(PILL_H)
        .min_h(PILL_H)
        .max_h(PILL_H)
        .max_w(cap_w)
        .min_w(0.0)
        .pl(PAD_L)
        .pr(PAD_R)
        .center_y()
        .clip_corners(corners)
        .child(el().size(GLYPH_SZ, GLYPH_SZ).mr(GLYPH_GAP).center().child(glyph))
        .child(verb_el)
        .child(detail_el)
        .children(diff_el)
        .children(badge_el);

    if !quiet {
        inner = inner.animate_layout().animated_changes().motion(SLIDE).width_leads();
    }

    let mut shell = el()
        .key("focus-reel-pill")
        .role("status")
        .label(a11y_label)
        .help("Click to view full response")
        .help_side(rune::Side::Top)
        .h(PILL_H)
        .max_w(cap_w)
        .corners(corners)
        .focus_default(p)
        .hover(p.hover)
        .transition(pill_transition(quiet))
        .on_hover_change(|app: &mut App, inside: bool, tx: &mut Tx| { set_hover(app, inside, tx); })
        .on_press(|app: &mut App, tx: &mut Tx| { super::dispatch(app, Event::Expand, tx); })
        .child(inner);

    shell = if glass::is_active() {
        glass::apply(shell, GlassTier::Pill)
    } else {
        shell.fill(composer_fill(p)).box_shadow(Pal::ring_out(p.bg_base)).elevate(p.raised)
    };
    if is_err {
        shell = if glass::is_active() {
            shell.outline(1.0, 0.0, p.danger_border)
        } else {
            shell.box_shadow(Pal::ring_out(p.danger_border))
        };
    }
    if !quiet {
        shell = shell.animate_layout().motion(SLIDE).width_leads().animated_changes();
    }

    shell
}
