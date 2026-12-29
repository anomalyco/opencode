//! Full-composer dictation takeover (`Settings › Experimental › Dictation feedback › Full composer`).
//!
//! Mounted via `ComposerHost::composer_face` only when the draft has no text (and no attachments,
//! quotes, or shell mode). Keeps the composer card's exact outer frame, width, corner radius, and
//! resting height, hides the placeholder, text input, and left-side pickers, and stages Hex's wide
//! braided `DotScope` inside its isolated `RetainedRegion`.
//!
//! - Before live words arrive: the scope floats centered in the whole card, flanked by a quiet
//!   `Cancel` (`×`) at bottom-left and `Stop` + `Send` pinned in their exact normal bottom-right
//!   `28×28` slots.
//! - Once streamed `partials` arrive: the live transcript renders at the exact same font and
//!   `16/12/16/8` inset as `prompt` (so the finished transcript lands with zero jump), and the
//!   same keyed `DotScope` glides smoothly down into the center of the `44 pt` bottom row.
//! - During `Finishing`: the scope runs Hex's `Processing::Flow` animation while `Stop` quiets and
//!   `Cancel` hides until the transcript lands and restores focus to `prompt`.

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::{bubble_font, composer_fill};
use opencode_ui::widgets::{submit_button, submit_ink};
use rune::{Cx, Direction, El, Span, Spring, SpringPair, TextStyle, Transition, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use crate::dot_scope::ScopeKind;
use crate::machine::Phase;
use crate::meter::MeterColors;
use crate::view::HEARD_KEY;
use crate::{Dictation, DictationHost, DictationTarget, SubmitKind, cancel, submit, toggle};

const TOOLBAR_H: f32 = 44.0;
const TRANSCRIPT_MAX_H: f32 = 180.0;
const NARROW_COMPOSER_W: f32 = 500.0;
const STAGE_SPRING: Spring = Spring::new(0.32, 0.0);

/// Whether `d` is in an active prompt-owned recording or finishing phase eligible for takeover.
pub fn can_takeover(d: &Dictation) -> bool {
    let rec = match &d.phase {
        Phase::Starting { rec, .. } | Phase::Listening { rec, .. } | Phase::Finishing { rec, .. } => rec,
        Phase::Idle | Phase::Ready { .. } | Phase::Failed { .. } => return false,
    };
    matches!(*rec.target, DictationTarget::Prompt { shell: false, .. })
}

/// Builds the full-composer dictation face. Returns `None` outside `Starting | Listening | Finishing`.
pub fn takeover<H: DictationHost + 'static>(host: &H, p: &Pal) -> Option<Vec<El>> {
    let d = host.dictation();
    let (rec, heard, starting, finishing, send_latched, slow_start) = match &d.phase {
        Phase::Starting { rec, slow, .. } => (rec, None, true, false, false, *slow),
        Phase::Listening { rec, heard, .. } => (rec, heard.as_ref(), false, false, false, false),
        Phase::Finishing { rec, heard, send, .. } => (rec, heard.as_ref(), false, true, send.is_some(), false),
        Phase::Idle | Phase::Ready { .. } | Phase::Failed { .. } => return None,
    };

    let font = bubble_font(p.dark);
    // Matches `session_view::composer::view::editor_min_h` (`line_px + 16 top + 8 bottom`).
    let min_editor_h = font.line_px() + 24.0;
    let rest_h = min_editor_h + TOOLBAR_H;
    let reduced = host.reduced_motion();
    let stage_motion = if reduced { Spring::NONE } else { STAGE_SPRING };
    let narrow = rune::memo::layout_with("composer", |r| r[2] < NARROW_COMPOSER_W).unwrap_or(false);
    let kind = if narrow { ScopeKind::TakeoverNarrow } else { ScopeKind::TakeoverWide };
    let (sw, sh) = kind.size();
    d.meter.set_scope_kind(kind);

    let has_words = heard.is_some_and(|w| !w.stable.is_empty() || !w.tentative.is_empty());
    let top = if let Some(w) = heard.filter(|_| has_words) {
        let mut full = String::with_capacity(w.stable.len() + w.tentative.len());
        full.push_str(&w.stable);
        full.push_str(&w.tentative);
        let surface = composer_fill(p);
        let mut label = text(full)
            .key(HEARD_KEY)
            .instant_changes()
            .font(font)
            .color(p.text)
            .wrap_anywhere()
            .w_full()
            .dir(Direction::Auto)
            .dir_by_paragraph()
            .launch_fill(if surface.a >= 1.0 { surface } else { opencode_ui::palette::flat(surface, p.bg_base) })
            .drawn_rect_into(&rec.preview);
        if !w.tentative.is_empty() {
            let start = w.stable.len();
            let end = start + w.tentative.len();
            label = label.spans(vec![Span::new(start, end).color(p.muted)]);
        }
        col()
            .key("dictation-takeover-words")
            .w_full()
            .min_h(min_editor_h)
            .max_h(TRANSCRIPT_MAX_H)
            .pl(16.0)
            .pr(12.0)
            .pt(16.0)
            .pb(8.0)
            .justify_end()
            .clip_soft(0.0)
            .child(label)
    } else {
        col().key("dictation-takeover-words").w_full().h(min_editor_h)
    };

    // Keep the scope pinned across the full card width so it stays mathematically centered
    // regardless of the asymmetric `Cancel` vs `Stop + Send` widths, and glides smoothly from
    // the card's vertical center down into the `44 pt` bottom row once live words arrive.
    let scope_bottom = if has_words {
        (TOOLBAR_H - sh) * 0.5
    } else if slow_start {
        // Lift slightly so the scope and quiet "Preparing dictation…" caption form one lockup.
        (rest_h - sh) * 0.5 + 8.5
    } else {
        // Subtle 2.5 pt optical lift counterbalances the bottom-right Stop + Send cluster.
        (rest_h - sh) * 0.5 + 2.5
    };
    let colors = MeterColors::from_pal(p);
    let region = &d.meter.region;
    let scope_host = el()
        .key("mic-meter-host")
        .transition(Transition::none())
        .motion(Spring::NONE)
        .size(sw, sh)
        .retained(region, move |s: &H, _: &mut Cx<H>| s.dictation().meter.render_scope(kind, colors));
    let scope_stage = el()
        .key("dictation-scope-stage")
        .inert()
        .a11y_hidden()
        .pin(Some(0.0), None, Some(0.0), Some(scope_bottom))
        .h(sh)
        .center()
        .motion(stage_motion)
        .child(scope_host);

    let preparing = (slow_start && !has_words).then(|| {
        const CAPTION: TextStyle = TextStyle::new(11.5, 440.0).lh(15.0);
        el().key("dictation-takeover-preparing")
            .inert()
            .role("status")
            .label_static(opencode_i18n::t!("rune.dictation.preparing"))
            .pin(Some(0.0), None, Some(0.0), Some(21.0))
            .center()
            .child(text(opencode_i18n::t!("rune.dictation.preparing")).font(CAPTION).color(p.muted.alpha(0.75)))
    });

    let cancel_btn = if finishing {
        el().key("dictation-cancel-slot").size(28.0, 28.0)
    } else {
        el().key("dictation-cancel")
            .role("button")
            .label_static(opencode_i18n::t!("common.cancel"))
            .help(opencode_i18n::t!("common.cancel"))
            .help_keys(vec![opencode_i18n::t!("common.key.esc").to_owned()])
            .help_above()
            .size(28.0, 28.0)
            .radius(6.0)
            .center()
            .hover(p.hover)
            .press(p.pressed)
            .preserve_focus_on_press(true)
            .tab_index(-1)
            .focus_inset(p)
            .on_press(|s: &mut H, tx: &mut Tx| {
                tx.follow_edge();
                cancel(s);
                let now = tx.clock();
                crate::meter::poll(s, now, tx);
                s.focus_dictation_prompt(tx);
            })
            // `ic::CLOSE` sits inside a generous viewBox; 20 pt matches the idle `+` glyph optically.
            .child(icon(&ic::CLOSE, 20.0).color(p.icon_muted))
    };

    let (stop_fill, stop_border, stop_ink) = if finishing {
        (p.layer2.alpha(p.layer2.a * 0.55), p.border_muted.alpha(p.border_muted.a * 0.55), p.text.alpha(0.28))
    } else {
        (p.layer2, p.border_muted, p.text.alpha(0.84))
    };
    let mut stop_btn = el()
        .key("mic")
        .role("button")
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .fill(stop_fill)
        .border(0.5, stop_border)
        .preserve_focus_on_press(true)
        .tab_index(-1)
        .focus_inset(p)
        .child(el().key("stop-glyph").size(10.0, 10.0).radius(2.0).fill(stop_ink).motion(Spring::NONE));
    if finishing {
        stop_btn = stop_btn.label_static(opencode_i18n::t!("rune.dictation.finishing"));
    } else {
        stop_btn = stop_btn
            .label_static(opencode_i18n::t!("rune.dictation.stop"))
            .help(opencode_i18n::t!("rune.dictation.stop"))
            .help_keys(host.dictate_keycaps())
            .help_above()
            .hover(p.hover)
            .press(p.pressed)
            .on_press(|s: &mut H, tx: &mut Tx| toggle(s, tx));
    }

    // Keep Send quiet while Hex is still starting and dimmed during Finishing (while still
    // letting a click or Enter during Finishing upgrade a Stop into a Send).
    let send_live = !starting && !send_latched;
    let send_bright = send_live && !finishing;
    let send_label = opencode_i18n::t!("ui.promptInput.send");
    let mut send_btn = submit_button(p, send_bright)
        .label_static(send_label)
        .preserve_focus_on_press(true)
        .child(icon(&ic::ARROW_UP, 16.0).key("send-glyph").color(submit_ink(p, composer_fill(p), send_bright)));
    if send_live {
        send_btn = send_btn.help(send_label);
        let keys = opencode_ui::keymap::Bind::Submit.keycaps();
        if !keys.is_empty() {
            send_btn = send_btn.help_keys(keys);
        }
        send_btn = send_btn
            .help_above()
            .on_press(|s: &mut H, tx: &mut Tx| {
                submit(s, SubmitKind::Default, tx);
            });
    }

    let bar = row()
        .key("dictation-takeover-bar")
        .w_full()
        .h(TOOLBAR_H)
        .px(8.0)
        .center_y()
        .child(cancel_btn)
        .child(spacer())
        .child(
            row()
                .key("toolbar-trailing")
                .h(28.0)
                .gap(6.0)
                .center_y()
                .child(el().key("mic-slot").size(28.0, 28.0).child(stop_btn))
                .child(el().key("submit-slot").size(28.0, 28.0).child(send_btn)),
        );

    let root = col()
        .key("dictation-takeover")
        .w_full()
        .min_h(rest_h)
        .transition(if reduced {
            Transition::none()
        } else {
            Transition::opacity().springs(SpringPair::new(Spring::new(0.14, 0.0), Spring::new(0.14, 0.0)))
        })
        .child(top)
        .child(bar)
        .child(scope_stage)
        .children(preparing);

    Some(vec![root])
}