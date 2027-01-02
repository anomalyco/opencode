//! Composer mic, live transcript above the editor and dictation notices above the mic.
//!
//! Element construction stays non-generic (`&dyn DictationHost`); only [`toolbar`] and [`overlay`]
//! are generic over `H: DictationHost + 'static` to bind 1-line `rune::El` press callbacks.

use hex_client::Fix;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::style::{UI_SMALL, activity_ring_sized, bubble_font};
use rune::{Align, Cx, El, Icon, MotionIntent, Side, Spring, Transition, Tx, col, el, icon, row, text};

use crate::machine::{Notice, Phase, Words};
use crate::meter::{COMPACT_SIZE, EXPANDED_W, FeedbackStyle, METER_H, METER_W, MeterColors};
use crate::{DictationHost, resolve_backend, toggle};

pub(crate) use opencode_ui::style::DICTATION_HEARD as HEARD_KEY;

const MIC: Icon = Icon {
    name: "outline-mic",
    view: 16.0,
    body: r#"<path d="M8 1.5C6.89543 1.5 6 2.39543 6 3.5V8C6 9.10457 6.89543 10 8 10C9.10457 10 10 9.10457 10 8V3.5C10 2.39543 9.10457 1.5 8 1.5Z" stroke="currentColor"/><path d="M3.5 7.5V8C3.5 10.4853 5.51472 12.5 8 12.5C10.4853 12.5 12.5 10.4853 12.5 8V7.5" stroke="currentColor" stroke-linecap="square"/><path d="M8 12.5V14.5" stroke="currentColor" stroke-linecap="square"/>"#,
};

/// The notice stays inside the window on narrow composers and wraps long messages.
const NOTICE_MAX_W: f32 = 360.0;
const NOTICE_GAP: f32 = 8.0;
const NOTICE_PAD_X: f32 = 10.0;

/// Critically damped width spring for expanding/collapsing `Wave` and `Dot scope`.
const EXPAND_SPRING: Spring = Spring::new(0.28, 0.0);

/// Whether the composer toolbar currently shows the mic/stop control, without building its tree
/// or mounting the meter's `RetainedRegion`.
pub fn has_mic(host: &dyn DictationHost) -> bool {
    let d = host.dictation();
    !matches!(d.phase, Phase::Ready { .. }) && d.shows_mic(resolve_backend(host))
}

fn ensure_watching(host: &dyn DictationHost) -> bool {
    let d = host.dictation();
    let backend = resolve_backend(host);
    // The first toolbar joins Hex presence tracking, deferring the watcher thread while Hex is
    // absent. Its waker comes with the window's first frame (`on_ready`).
    if d.watching.get().is_none()
        && let Some(wake) = host.dictation_waker()
    {
        drop(d.watching.set(backend.join(&wake)));
    }
    !matches!(d.phase, Phase::Ready { .. }) && d.shows_mic(backend)
}

fn mic_base(base: El, p: &Pal, w: f32, motion: Spring) -> El {
    base.key("mic")
        .role("button")
        .size(w, 28.0)
        .radius(6.0)
        .motion(motion)
        .preserve_focus_on_press(true)
        // Desktop's composer has no Tab stop after its variant select: Tab goes on to the
        // titlebar, so the mic keeps out of the Tab order (its shortcut still toggles it).
        .tab_index(-1)
        // Inside the composer's clip its keyboard ring sits 2 in (`editor.css:70-73`).
        .focus_inset(p)
}

fn toolbar_button(host: &dyn DictationHost, p: &Pal, style: FeedbackStyle) -> Option<(El, bool, f32)> {
    if !ensure_watching(host) {
        return None;
    }
    let d = host.dictation();
    let finishing = matches!(d.phase, Phase::Finishing { .. });
    // The mic and the stop swap at once on the press, as iOS's do.
    let still = Spring::NONE;
    let width_motion = if style != FeedbackStyle::Off && !host.reduced_motion() { EXPAND_SPRING } else { still };
    let mut b = mic_base(el().center(), p, 28.0, width_motion);
    if style == FeedbackStyle::Off {
        // The mic, stop and spinner swap in one frame; only the outer slot rides the toolbar spring.
        b = b.instant_changes().motion_intent(MotionIntent::CUT);
    }
    b = match &d.phase {
        // The finished take waits behind a cover, with no spinner to keep the window awake.
        Phase::Ready { .. } => return None,
        Phase::Idle => b
            .label_static(opencode_i18n::t!("rune.command.prompt.dictate"))
            .help(opencode_i18n::t!("rune.command.prompt.dictate"))
            .help_keys(host.dictate_keycaps())
            .child(icon(&MIC, 16.0).color(p.icon_muted).motion(still)),
        Phase::Failed { problem, notice, .. } => {
            // The mic keeps the failure visible after the notice is dismissed.
            let b = b.label(problem.says.clone()).child(icon(&MIC, 16.0).color(p.danger).motion(still));
            if matches!(notice, Notice::Hidden) {
                b.help(problem.says.clone())
            } else {
                b
            }
        }
        Phase::Finishing { .. } => {
            let b = b
                .label_static(opencode_i18n::t!("rune.dictation.finishing"))
                .fill(p.layer2)
                .child(activity_ring_sized(p, 14.0));
            if style != FeedbackStyle::Off { b.border(0.5, p.border_muted) } else { b }
        }
        // iOS's stop.fill in a tertiary fill; the same square as the run's Stop.
        Phase::Starting { .. } | Phase::Listening { .. } => b
            .label_static(opencode_i18n::t!("rune.dictation.stop"))
            .help(opencode_i18n::t!("rune.dictation.stop"))
            .help_keys(host.dictate_keycaps())
            .fill(p.layer2)
            .child(el().key("stop-glyph").size(10.0, 10.0).radius(2.0).fill(p.text).motion(still)),
    };
    Some((b, !finishing, 28.0))
}

fn stop_surface(p: &Pal, finishing: bool) -> (rune::Color, rune::Color, rune::Color) {
    if finishing {
        (p.layer2.alpha(p.layer2.a * 0.55), p.border_muted.alpha(p.border_muted.a * 0.55), p.text.alpha(0.28))
    } else {
        // Slightly softened resting ink balances the stop square against the waveform and keeps it
        // optically distinct from the adjacent full-contrast Send button.
        (p.layer2, p.border_muted, p.text.alpha(0.84))
    }
}

fn upper_stage_stop(host: &dyn DictationHost, p: &Pal, finishing: bool) -> El {
    let still = Spring::NONE;
    let motion = if host.reduced_motion() { still } else { EXPAND_SPRING };
    let (fill, border, ink) = stop_surface(p, finishing);
    let b = mic_base(el().center(), p, 28.0, motion)
        .fill(fill)
        .border(0.5, border)
        .child(el().key("stop-glyph").size(10.0, 10.0).radius(2.0).fill(ink).motion(still));
    if finishing {
        b.label_static(opencode_i18n::t!("rune.dictation.finishing"))
    } else {
        b.label_static(opencode_i18n::t!("rune.dictation.stop"))
            .help(opencode_i18n::t!("rune.dictation.stop"))
            .help_keys(host.dictate_keycaps())
    }
}

fn meter_button<H: DictationHost + 'static>(host: &H, p: &Pal, style: FeedbackStyle, finishing: bool) -> (El, f32) {
    let still = Spring::NONE;
    let motion = if host.reduced_motion() { still } else { EXPAND_SPRING };
    let colors = MeterColors::from_pal(p);
    if style == FeedbackStyle::DotScope {
        host.dictation().meter.set_scope_kind(crate::dot_scope::ScopeKind::Inline);
    }
    let region = &host.dictation().meter.region;
    let (mw, mh) = if style.is_expanded() { (METER_W, METER_H) } else { (COMPACT_SIZE, COMPACT_SIZE) };
    let meter_host = el()
        .key("mic-meter-host")
        .transition(Transition::none())
        .motion(still)
        .size(mw, mh)
        .retained(region, move |s: &H, _: &mut Cx<H>| s.dictation().meter.render(style, colors));
    let (fill, border, stop_ink) = stop_surface(p, finishing);
    let (w, base) = if style.is_expanded() {
        let stop = el().key("stop-glyph").size(10.0, 10.0).radius(2.0).fill(stop_ink).motion(still);
        let r = row().justify_end().center_y().px(9.0).gap(6.0).child(meter_host).child(stop);
        (EXPANDED_W, mic_base(r, p, EXPANDED_W, motion).clip_rounded(6.0))
    } else {
        let b = mic_base(el().center(), p, 28.0, motion)
            .on_hover_change(|s: &mut H, inside, tx: &mut Tx| s.dictation().meter.set_hovered(inside, tx))
            .on_focus_change(|s: &mut H, focused, tx: &mut Tx| s.dictation().meter.set_focused(focused, tx))
            .child(meter_host);
        (28.0, b)
    };
    let btn = base.fill(fill).border(0.5, border);
    let btn = if finishing {
        btn.label_static(opencode_i18n::t!("rune.dictation.finishing"))
    } else {
        btn.label_static(opencode_i18n::t!("rune.dictation.stop"))
            .help(opencode_i18n::t!("rune.dictation.stop"))
            .help_keys(host.dictate_keycaps())
    };
    (btn, w)
}

/// What sits before Send, as in the iOS app's composer: the mic, a quiet stop (or the experimental
/// voice-reactive meter) while it listens, and a spinner (or `Dot scope` `Flow`) while the words
/// come. Nothing while Hex isn't there. When `compact` is true, expanded styles collapse to the
/// `28×28` `Compact` meter.
pub fn toolbar<H: DictationHost + 'static>(host: &H, p: &Pal, compact: bool) -> Option<El> {
    let style = host.dictation_feedback().effective(compact);
    let phase = &host.dictation().phase;
    let recording = matches!(phase, Phase::Starting { .. } | Phase::Listening { .. });
    let finishing = matches!(phase, Phase::Finishing { .. });
    let takeover = host.dictation_takeover();
    let upper_scope = crate::takeover::shows_upper_scope(host);
    let inline_flow = finishing && style == FeedbackStyle::DotScope;
    let (mut b, clickable, w) = if upper_scope && (recording || finishing) {
        if !ensure_watching(host) {
            return None;
        }
        (upper_stage_stop(host, p, finishing), !finishing, 28.0)
    } else if (recording && style != FeedbackStyle::Off) || inline_flow {
        if !ensure_watching(host) {
            return None;
        }
        let (b, w) = meter_button(host, p, style, finishing);
        (b, !finishing, w)
    } else {
        toolbar_button(host, p, style)?
    };
    if clickable {
        b = b.hover(p.hover).press(p.pressed).on_press(|s: &mut H, tx: &mut Tx| toggle(s, tx));
    }
    // Keep `mic-slot` on the same layout spring as `toolbar-trailing` / `submit-slot` so width
    // changes expand strictly leftward without ever drifting across `Send`.
    let slot = el().key("mic-slot").size(w, 28.0).transition(Transition::none()).child(b);
    if host.dictation_feedback() == FeedbackStyle::FullComposer {
        let show_cancel = takeover && recording && !compact;
        let cancel_slot = row()
            .key("dictation-cancel-slot")
            .size(if show_cancel { 28.0 } else { 0.0 }, 28.0)
            .mr(if show_cancel { 4.0 } else { 0.0 })
            .clip_soft(0.0)
            .transition(Transition::none())
            .children(show_cancel.then(|| crate::takeover::cancel_button::<H>(p)));
        return Some(
            row()
                .key("mic-cluster")
                .h(28.0)
                .justify_end()
                .center_y()
                .transition(Transition::none())
                .child(cancel_slot)
                .child(slot),
        );
    }
    Some(slot)
}

mod overlay_ops {
    use std::marker::PhantomData;

    use hex_client::Fix;
    use rune::{El, Tx};

    use crate::{DictationHost, apply_fix, dismiss_error, dismiss_notice};

    pub(super) struct Wire<H>(PhantomData<fn(&mut H)>);

    pub(super) const fn wire<H: DictationHost + 'static>() -> Wire<H> {
        Wire(PhantomData)
    }

    pub(super) trait OverlayOps: 'static {
        fn wire_fix(&self, btn: El, fix: Fix) -> El;
        fn wire_fix_card(&self, card: El) -> El;
        fn wire_error_tip(&self, tip: El) -> El;
    }

    const _: Option<&dyn OverlayOps> = None;

    impl<H: DictationHost + 'static> OverlayOps for Wire<H> {
        fn wire_fix(&self, btn: El, fix: Fix) -> El {
            btn.on_press(move |s: &mut H, tx: &mut Tx| apply_fix(s, fix, tx))
        }

        fn wire_fix_card(&self, card: El) -> El {
            card.on_background_press(|_: &mut H| {})
                // A press outside the card hides it without consuming the click; presses
                // inside reach the fix button normally. Escape is handled by `escape_error`.
                .on_any_press(|s: &mut H, _, ev, _| {
                    if ev.x < 0.0 || ev.y < 0.0 || ev.x > ev.w || ev.y > ev.h {
                        dismiss_notice(s);
                    }
                })
        }

        fn wire_error_tip(&self, tip: El) -> El {
            tip.on_background_press(|_: &mut H| {})
                // Any press clears a transient no-fix tooltip without consuming the click.
                .on_any_press(|s: &mut H, _, _, _| {
                    dismiss_error(s);
                })
        }
    }
}

#[inline(never)]
fn overlay_inner(host: &dyn DictationHost, p: &Pal, ops: &dyn overlay_ops::OverlayOps) -> Vec<El> {
    let max_w = notice_max_w();
    let anchor = host.dictation_notice_anchor();
    match &host.dictation().phase {
        Phase::Starting { slow: true, .. } if !host.dictation_takeover() => {
            let tip = notice_surface(p, "dictation-preparing", max_w)
                .role("status")
                .label_static(opencode_i18n::t!("rune.dictation.preparing"))
                .child(activity_ring_sized(p, 12.0))
                .child(text(opencode_i18n::t!("rune.dictation.preparing")).font(UI_SMALL).color(p.muted));
            vec![anchored_notice(tip, anchor)]
        }
        Phase::Failed { problem, notice: Notice::Shown, .. } => match problem.fix {
            Some(fix) => {
                let fix_w = rune::text::measure(fix.label(), &[], UI_SMALL, None).0 + 8.0;
                // The message takes the full top width; the fix sits at the bottom center.
                let inner_w = (max_w - NOTICE_PAD_X * 2.0).max(0.0);
                let text_w = rune::text::measure(&problem.says, &[], UI_SMALL, None).0.ceil();
                let content_w = text_w.min(inner_w).max(fix_w).min(inner_w);
                let message = text(problem.says.clone())
                    .key("dictation-error-text")
                    .role("alert")
                    .font(UI_SMALL)
                    .color(p.danger)
                    .wrap_anywhere()
                    .w(content_w)
                    .align(Align::Center);
                let fix_button = ops.wire_fix(fix_button_el(p, fix), fix);
                let card = ops
                    .wire_fix_card(
                        notice_stack(p, "dictation-error", max_w)
                            .role("dialog")
                            .label(problem.says.clone())
                            .focus_return(anchor),
                    )
                    .child(message)
                    .child(row().w(content_w).justify_center().center_y().child(fix_button));
                vec![anchored_notice(card, anchor)]
            }
            None => {
                let tip = ops
                    .wire_error_tip(
                        notice_surface(p, "dictation-error", max_w)
                            .role("status")
                            .label(problem.says.clone()),
                    )
                    .child(
                        text(problem.says.clone())
                            .key("dictation-error-text")
                            .font(UI_SMALL)
                            .color(p.danger)
                            .wrap_anywhere()
                            .align(Align::Center)
                            .max_w((max_w - 20.0).max(0.0)),
                    );
                vec![anchored_notice(tip, anchor)]
            }
        },
        _ => Vec::new(),
    }
}

/// Dictation preparation and failures float above the mic without changing the composer height.
#[inline]
pub fn overlay<H: DictationHost + 'static>(host: &H, p: &Pal) -> Vec<El> {
    overlay_inner(host, p, &overlay_ops::wire::<H>())
}

/// Heard words rise out of the top of the composer. The editor and toolbar
/// stay put below them, clear of the sent bubble's path.
pub fn preview(host: &dyn DictationHost, p: &Pal) -> Option<El> {
    if host.dictation_takeover() {
        return None;
    }
    let (rec, words) = match &host.dictation().phase {
        Phase::Listening { rec, heard: Some(w), .. } | Phase::Finishing { rec, heard: Some(w), .. } => (rec, w),
        _ => return None,
    };
    let (pt, pb) = if host.dictation_feedback() != FeedbackStyle::Off { (10.0, 0.0) } else { (8.0, 4.0) };
    let line = row()
        .key("dictation-preview")
        .transition(Transition::none())
        .instant_entrances()
        .px(16.0)
        .pt(pt)
        .pb(pb)
        .center_y();
    Some(heard_line(line, p, words, &rec.preview))
}

fn notice_max_w() -> f32 {
    rune::memo::layout_size("zoom").map_or(NOTICE_MAX_W, |[w, _]| (w - 16.0).clamp(0.0, NOTICE_MAX_W))
}

fn notice_frame(el: El, p: &Pal, key: &str, max_w: f32) -> El {
    let base = el
        .key(key)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .instant_changes()
        .preserve_focus_on_press(true)
        .radius(8.0)
        .px(NOTICE_PAD_X)
        .py(8.0)
        .max_w(max_w);
    if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(base, opencode_ui::glass::GlassTier::Popover)
    } else {
        base.fill(p.layer1).elevate(p.floating)
    }
}

fn notice_surface(p: &Pal, key: &str, max_w: f32) -> El {
    notice_frame(row(), p, key, max_w).gap(NOTICE_GAP).center_y()
}

/// Gives the message the full top width and tucks the action at the bottom center.
fn notice_stack(p: &Pal, key: &str, max_w: f32) -> El {
    notice_frame(col(), p, key, max_w).gap(NOTICE_GAP).items_start()
}

fn anchored_notice(el: El, anchor: &str) -> El {
    el.anchored_fit(anchor.to_owned(), Side::Top, Align::Center, NOTICE_GAP).anchored_round()
}

/// The words so far: the settled text, cut at its start when the line is full, then the faint
/// tail Hex may still change.
fn heard_line(line: El, p: &Pal, w: &Words, preview: &rune::Live<[f32; 4]>) -> El {
    // The launch aligns line origins. Use the destination's type here too so
    // the first word keeps its size and baseline when the transcript arrives.
    let font = bubble_font(p.dark);
    let words = row()
        .key(HEARD_KEY)
        // A partial promotes words between the two labels in one paint.
        .instant_changes();
    let words = if opencode_ui::glass::is_active() {
        words
    } else {
        let surface = opencode_ui::style::composer_fill(p);
        // Take the composer's surface with the words until the bubble clears its edge.
        words.launch_fill(if surface.a >= 1.0 { surface } else { opencode_ui::palette::flat(surface, p.bg_base) })
    };
    let words = words
        .drawn_rect_into(preview)
        .shrink()
        .child(text(w.stable.clone()).font(font).color(p.muted).truncate_head())
        .child(text(w.tentative.clone()).font(font).color(p.faint));
    line.child(words)
}

/// What a problem offers: Hex's download, Hex's window, or the microphone privacy page.
fn fix_button_el(p: &Pal, fix: Fix) -> El {
    row()
        .key("dictation-fix")
        .role("button")
        .label(fix.label().to_owned())
        .h(20.0)
        .px(4.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .preserve_focus_on_press(true)
        .tab_index(-1)
        .child(text(fix.label()).font(UI_SMALL).color(p.text))
}
