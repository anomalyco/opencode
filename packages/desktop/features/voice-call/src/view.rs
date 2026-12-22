//! The call button in the composer, and the card that stands over the composer while a call lasts.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::style::{UI, UI_MED, UI_SMALL, activity_ring_sized};
use opencode_ui::widgets::button;
use rune::{Align, El, Icon, MotionIntent, Side, Spring, Transition, Tx, col, el, icon, row, spacer, text};
use rune_kit::ButtonVariant;

use crate::machine::{Call, Event, Live, State};
use crate::process::LEVEL_STEPS;
use crate::protocol::{Phase, Who};
use crate::{VoiceCallHost, act, show, toggle};

/// The key of the call button.
pub const BUTTON: &str = "voice-call";
/// The key of the message box (`session-view`), which the card stands on without covering it.
const COMPOSER: &str = "composer";

/// A handset.
const PHONE: Icon = Icon {
    name: "outline-phone",
    view: 16.0,
    body: r#"<path d="M5.5 2.5H3.5C2.94772 2.5 2.5 2.94772 2.5 3.5C2.5 9.02285 6.97715 13.5 12.5 13.5C13.0523 13.5 13.5 13.0523 13.5 12.5V10.5L10.5 9.5L9.25 10.75C7.5 9.95 6.05 8.5 5.25 6.75L6.5 5.5L5.5 2.5Z" stroke="currentColor" stroke-linejoin="round"/>"#,
};

const CARD_W: f32 = 320.0;
const CARD_GAP: f32 = 8.0;
const PAD_X: f32 = 12.0;
/// Space the card keeps from the window's edge.
const EDGE: f32 = 16.0;
/// The end of a long caption is what is being said now.
const CAPTION_CHARS: usize = 220;
const MB: u64 = 1_000_000;

fn call_button(host: &dyn VoiceCallHost, p: &Pal) -> Option<El> {
    let state = host.voice_call().state();
    if !host.voice_call().active() && !(host.voice_call_enabled() && host.voice_call_possible()) {
        return None;
    }
    let still = Spring::NONE;
    let b = el()
        .key(BUTTON)
        .instant_changes()
        .role("button")
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .motion(still)
        .motion_intent(MotionIntent::CUT)
        .preserve_focus_on_press(true)
        .tab_index(-1)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed);
    Some(match state {
        State::Idle | State::Failed { .. } | State::Removing(_) => b
            .label_static(t!("rune.voiceCall.start"))
            .help(t!("rune.voiceCall.start"))
            .child(icon(&PHONE, 16.0).color(p.icon_muted).motion(still)),
        State::Opening(_) | State::Starting(_) => b
            .label_static(t!("rune.voiceCall.hangUp"))
            .help(t!("rune.voiceCall.hangUp"))
            .fill(p.layer2)
            .child(activity_ring_sized(p, 14.0)),
        State::Asking { .. } | State::Downloading { .. } | State::Live { .. } => b
            .label_static(t!("rune.voiceCall.hangUp"))
            .help(t!("rune.voiceCall.hangUp"))
            .fill(p.layer2)
            .child(icon(&PHONE, 16.0).color(p.success).motion(still)),
    })
}

/// The button that calls the session on screen, new or not, and hangs up during a call.
pub fn toolbar<H: VoiceCallHost + 'static>(host: &H, p: &Pal) -> Option<El> {
    let b = call_button(host, p)?.on_press(|s: &mut H, tx: &mut Tx| toggle(s, tx));
    Some(el().key("voice-call-slot").size(28.0, 28.0).transition(Transition::none()).child(b))
}

/// The card of the call. It stays while the call lasts, whichever session is on screen.
pub fn overlay<H: VoiceCallHost + 'static>(host: &H, p: &Pal) -> Vec<El> {
    let w = card_w();
    let inner = w - PAD_X * 2.0;
    let state = host.voice_call().state();
    let card = match state {
        State::Idle | State::Removing(_) => return Vec::new(),
        State::Opening(call) | State::Starting(call) => frame(p, w)
            .child(header(p, name(host, call), status(p, t!("rune.voiceCall.connecting"))))
            .child(footer().child(spacer()).child(hang_up::<H>(p))),
        State::Asking { call, bytes } => frame(p, w)
            .child(header(p, name(host, call), None))
            .child(line(p, t!("rune.voiceCall.models", size = bytes / MB), inner))
            .child(
                footer()
                    .child(spacer())
                    .child(press::<H>(p, "voice-call-later", t!("rune.voiceCall.notNow"), ButtonVariant::Ghost, || {
                        Event::HangUp
                    }))
                    .child(press::<H>(
                        p,
                        "voice-call-download",
                        t!("rune.voiceCall.download"),
                        ButtonVariant::Contrast,
                        || Event::Download,
                    )),
            ),
        State::Downloading { call, done, total } => {
            let percent = (done * 100).checked_div(*total).unwrap_or(0).min(100);
            frame(p, w)
                .child(header(p, name(host, call), None))
                .child(line(p, t!("rune.voiceCall.downloading", percent = percent), inner))
                .child(progress(p, percent as f32 / 100.0, inner))
                .child(footer().child(spacer()).child(press::<H>(
                    p,
                    "voice-call-cancel",
                    t!("common.cancel"),
                    ButtonVariant::Ghost,
                    || Event::HangUp,
                )))
        }
        State::Live { call, live } => {
            let mut card = frame(p, w).child(header(p, name(host, call), phase(p, live)));
            card = card.children(captions(p, live, inner));
            if live.deciding {
                card = card.child(decision::<H>(p, host.voice_call_can_show(&call.start)));
            }
            if let Some(notice) = &live.notice {
                card = card.child(problem("voice-call-notice", notice, p.warning, inner));
            }
            card.child(controls::<H>(p, live))
        }
        State::Failed { message } => frame(p, w)
            .child(problem("voice-call-error", message, p.danger, inner))
            .child(footer().child(spacer()).child(press::<H>(
                p,
                "voice-call-close",
                t!("common.close"),
                ButtonVariant::Ghost,
                || Event::Dismiss,
            ))),
    };
    vec![place(card, host.voice_call_composer_shown())]
}

fn card_w() -> f32 {
    rune::memo::layout_size("zoom").map_or(CARD_W, |[w, _]| (w - EDGE * 2.0).clamp(0.0, CARD_W))
}

/// The session's title now: a new session gets its own only after the first request.
fn name<'a>(host: &'a dyn VoiceCallHost, call: &'a Call) -> &'a str {
    [host.voice_call_title(&call.start.session).unwrap_or_default(), &call.title]
        .into_iter()
        .find(|title| !title.is_empty())
        .unwrap_or(t!("rune.voiceCall.card"))
}

/// Over the message box, or over the approval or question in its place, whose buttons stay free. In
/// the window's corner when neither is on screen.
fn place(card: El, anchored: bool) -> El {
    if anchored {
        return card.anchored_fit(COMPOSER.to_owned(), Side::Top, Align::End, CARD_GAP).anchored_round();
    }
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let (left, right) = if rtl { (Some(EDGE), None) } else { (None, Some(EDGE)) };
    card.pin(left, None, right, Some(EDGE)).unmirrored().raise()
}

fn frame(p: &Pal, w: f32) -> El {
    col()
        .key("voice-call-card")
        .role("group")
        .label_static(t!("rune.voiceCall.card"))
        .transition(Transition::none())
        .motion(Spring::NONE)
        .instant_changes()
        .preserve_focus_on_press(true)
        .hit()
        .radius(10.0)
        .fill(p.layer1)
        .elevate(p.floating)
        .w(w)
        .px(PAD_X)
        .py(12.0)
        .gap(8.0)
}

fn header(p: &Pal, title: &str, end: impl Into<Option<El>>) -> El {
    row()
        .key("voice-call-header")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(title.to_owned()).key("voice-call-title").font(UI_MED).color(p.text).truncate().grow(1.0))
        .children(end.into())
}

fn footer() -> El {
    row().key("voice-call-footer").w_full().gap(4.0).center_y()
}

fn line(p: &Pal, words: String, w: f32) -> El {
    text(words).key("voice-call-line").font(UI).color(p.muted).wrap_anywhere().w(w)
}

fn problem(key: &'static str, words: &str, color: rune::Color, w: f32) -> El {
    text(words.to_owned()).key(key).role("alert").font(UI_SMALL).color(color).wrap_anywhere().w(w)
}

fn progress(p: &Pal, part: f32, w: f32) -> El {
    row()
        .key("voice-call-progress")
        .size(w, 4.0)
        .radius(2.0)
        .fill(p.layer2)
        .child(el().key("voice-call-progress-done").size(w * part, 4.0).radius(2.0).fill(p.accent))
}

fn status(p: &Pal, words: &'static str) -> El {
    text(words).key("voice-call-phase").role("status").font(UI_SMALL).color(p.muted)
}

/// What the voice is doing, with the microphone's level while it listens.
fn phase(p: &Pal, live: &Live) -> El {
    let words = match (live.phase, live.muted) {
        (Phase::Connecting, _) => t!("rune.voiceCall.connecting"),
        (Phase::Speaking, _) => t!("rune.voiceCall.speaking"),
        (Phase::Thinking, _) => t!("rune.voiceCall.thinking"),
        (Phase::Listening, true) => t!("rune.voiceCall.muted"),
        (Phase::Listening, false) => t!("rune.voiceCall.listening"),
    };
    let lit = if live.muted { 0 } else { (live.level * LEVEL_STEPS) as usize };
    let bars = (0..LEVEL_STEPS as usize).map(|i| {
        let color = if i < lit { p.success } else { p.border };
        el().key(format!("voice-call-bar-{i}")).size(2.0, 4.0 + 2.0 * i as f32).radius(1.0).fill(color)
    });
    row()
        .key("voice-call-state")
        .gap(6.0)
        .center_y()
        .child(status(p, words))
        .child(row().key("voice-call-level").gap(2.0).items_end().children(bars))
}

/// The last words of each side, in the order they were said.
fn captions(p: &Pal, live: &Live, w: f32) -> Vec<El> {
    let mut last: Vec<_> = [Who::User, Who::Agent].into_iter().filter_map(|who| live.last(who)).collect();
    last.sort_by_key(|caption| caption.id);
    last.into_iter()
        .map(|caption| {
            let (key, who, color) = match caption.who {
                Who::User => ("voice-call-user", t!("rune.voiceCall.you"), p.muted),
                Who::Agent => ("voice-call-agent", t!("rune.voiceCall.agent"), p.text),
            };
            col()
                .key(key)
                .w_full()
                .gap(2.0)
                .child(text(who).key("who").font(UI_SMALL).color(p.faint))
                .child(text(ending(&caption.text)).key("words").font(UI).color(color).wrap_anywhere().w(w))
        })
        .collect()
}

/// The end of `words`, from a whole word on.
fn ending(words: &str) -> String {
    let Some((cut, _)) = words.char_indices().rev().nth(CAPTION_CHARS) else { return words.to_owned() };
    let tail = &words[cut..];
    let from = tail.find(char::is_whitespace).unwrap_or(0);
    format!("…{}", tail[from..].trim_start())
}

/// A command waits for approval, or a question for its answer: both happen in the session.
fn decision<H: VoiceCallHost + 'static>(p: &Pal, can_show: bool) -> El {
    let row = row().key("voice-call-decision").w_full().gap(8.0).center_y().child(
        text(t!("rune.voiceCall.decision"))
            .key("voice-call-decision-text")
            .role("status")
            .font(UI)
            .color(p.warning)
            .wrap()
            .grow(1.0),
    );
    if !can_show {
        return row;
    }
    row.child(
        button(t!("rune.voiceCall.show"), ButtonVariant::Neutral)
            .on_press(|s: &mut H, tx: &mut Tx| show(s, tx))
            .build(&kit(p))
            .key("voice-call-show"),
    )
}

fn controls<H: VoiceCallHost + 'static>(p: &Pal, live: &Live) -> El {
    let mute = if live.muted { t!("rune.voiceCall.unmute") } else { t!("rune.voiceCall.mute") };
    let mut controls =
        footer().child(press::<H>(p, "voice-call-mute", mute, ButtonVariant::Ghost, || Event::ToggleMute));
    if live.phase == Phase::Speaking {
        controls = controls.child(press::<H>(
            p,
            "voice-call-quiet",
            t!("rune.voiceCall.quiet"),
            ButtonVariant::Ghost,
            || Event::Quiet,
        ));
    }
    controls.child(spacer()).child(hang_up::<H>(p))
}

fn hang_up<H: VoiceCallHost + 'static>(p: &Pal) -> El {
    press::<H>(p, "voice-call-hang-up", t!("rune.voiceCall.hangUp"), ButtonVariant::Danger, || Event::HangUp)
}

fn press<H: VoiceCallHost + 'static>(
    p: &Pal,
    key: &'static str,
    label: &'static str,
    variant: ButtonVariant,
    event: fn() -> Event,
) -> El {
    button(label, variant)
        .on_press(move |s: &mut H, tx: &mut Tx| act(s, event(), tx))
        .build(&kit(p))
        .key(key)
        .preserve_focus_on_press(true)
}
