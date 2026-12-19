//! Stage layout and Chromium-style playback controls for a video open in the Files panel.

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit, pal};
use opencode_ui::style::{UI_MED, UI_SMALL};
use opencode_ui::video_overlay::{sound, speed};
use opencode_ui::widgets::button as ui_button;
use rune::{
    Anim, Color, Curve, Cx, Direction, Easing, El, Family, Icon, Key, Shadow, SurfaceFit, TextStyle, Tx, col,
    el, icon, row, text,
};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use super::{
    FileVideo, Scrub, TRACK_INSET, active_fullscreen, enter_fullscreen, exit_fullscreen,
    is_fullscreen_video, on_audio_timeline_drag, on_button_press, on_stage_hover_change,
    on_stage_pointer_move, on_stage_press, on_timeline_drag, toggle_play,
};
use crate::FilesHost;

/// A 24 pt seek bar above the 48 pt buttons, with a 112 pt scrim underneath.
const BUTTON: f32 = 48.0;
const TIMELINE: f32 = 24.0;
const SCRIM: f32 = 112.0;
/// The timeline's track: 4 pt thick.
const TRACK: f32 = 4.0;
/// `--internal-media-controls-button-hover-background`: a 36 pt disc.
const HOVER_DISC: f32 = 36.0;
/// The time: Roboto at 14 px, white, on the buttons' 48 pt line.
const TIME: TextStyle = TextStyle::new(14.0, 400.0)
    .family(Family::Named("Roboto-Regular, Roboto, Arial"))
    .lh(48.0);

/// Fallback stage when the native player cannot decode `path` (for example WebM/Ogg on macOS
/// AVFoundation, missing HEVC codec on Windows, or platforms without a native video backend).
fn failed_stage<H: FilesHost + 'static>(s: &H, p: &Pal, session_id: &str, path: &str, audio: bool) -> El {
    let can_browser = !crate::data::is_outside(path)
        && super::is_open_web_video(path)
        && s.can_preview_in_browser(session_id);
    let primary = can_browser.then(|| {
        let (sid, at) = (session_id.to_owned(), path.to_owned());
        ui_button(opencode_i18n::t!("plugin.file.view.openInBrowser"), ButtonVariant::Neutral)
            .build(&kit(p))
            .key("artifact-video-open-browser")
            .on_press(move |h: &mut H, tx: &mut Tx| {
                tx.instant();
                h.open_workspace_preview(&sid, &at, tx);
            })
    });
    let title = if audio { opencode_i18n::t!("rune.files.audio.unsupported") } else { opencode_i18n::t!("rune.files.video.unsupported") };
    crate::pdf::unavailable_media_stage(
        s,
        p,
        path,
        "artifact-stage",
        if audio { "artifact-audio-unsupported" } else { "artifact-video-unsupported" },
        "artifact-video-reveal",
        title,
        opencode_i18n::t!("rune.files.video.unsupportedHint"),
        primary,
    )
}

/// The stage for an audio file: a centered compact player with play/pause, a drag-to-seek
/// timeline, and elapsed/total time. Audio never enters full screen.
fn audio_stage<H: FilesHost + 'static>(p: &Pal, session_id: &str, path: &str, v: &FileVideo) -> El {
    let player = &v.player;
    let duration = player.duration().unwrap_or(0.0);
    let time = match v.scrub() {
        Scrub::Dragging { preview, .. } => preview.at(),
        Scrub::Idle => player.time(),
    };
    let playing = player.is_playing();
    let frac = if duration > 0.0 { (time / duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
    let name = opencode_kit::path::basename(path).to_owned();
    let label = if playing { opencode_i18n::t!("lab.pause") } else { opencode_i18n::t!("lab.play") };
    let (press_sid, press_path) = (session_id.to_owned(), path.to_owned());
    let play_btn = el()
        .key("audio-play")
        .size(40.0, 40.0)
        .radius(20.0)
        .center()
        .fill(p.text)
        .role("button")
        .focusable(true)
        .focus_default(p)
        .label(format!("{label}: {name}"))
        .child(icon(if playing { &PAUSE } else { &PLAY }, 18.0).color(p.bg_base))
        .on_press(move |h: &mut H, tx: &mut Tx| {
            toggle_play(h, &press_sid, &press_path, tx);
        });
    let (drag_sid, drag_path) = (session_id.to_owned(), path.to_owned());
    let timeline = el()
        .key("audio-timeline")
        .grow(1.0)
        .min_w(48.0)
        .h(20.0)
        .center_y()
        .role("slider")
        .label("Audio time scrubber")
        .focusable(true)
        .on_drag(move |h: &mut H, d, tx: &mut Tx| on_audio_timeline_drag(h, &drag_sid, &drag_path, d, tx))
        .child(
            el().key("audio-timeline-track")
                .w_full()
                .h(4.0)
                .radius(2.0)
                .fill(p.border_muted)
                .child(el().key("audio-timeline-fill").h(4.0).w_frac(frac).radius(2.0).fill(p.text)),
        );
    let card = row()
        .key("artifact-audio")
        .w_full()
        .max_w(520.0) // dialog-size: ok
        .gap(12.0)
        .padding(16.0)
        .radius(12.0)
        .fill(p.layer2)
        .box_shadow(Pal::ring_out(p.border))
        .center_y()
        .child(play_btn)
        .child(
            col().grow(1.0).min_w(0.0).gap(8.0)
                .child(text(name).font(UI_MED).color(p.text).shrink().min_w(0.0).truncate_fade())
                .child(
                    row().gap(10.0).center_y().child(timeline)
                        .child(text(format!("{} / {}", clock(time), clock(duration))).font(UI_SMALL).color(p.muted)),
                ),
        );
    el().key("artifact-stage").grow(1.0).min_h(0.0).w_full().fill(p.layer1).padding(24.0).center().child(card)
}

#[inline(never)]
fn stage_box_size(s: &dyn FilesHost, v: &FileVideo) -> (f32, f32) {
    let [w, h] = s.files().stage_size.get();
    let (nw, nh) = v.player.natural_size().unwrap_or((16, 9));
    // `w-full` in the `p-6` frame, its height from the clip's shape, at most the frame's
    // (`max-height: 100%` with `object-fit: contain`).
    let box_w = (w - 48.0).max(0.0);
    let box_h = (box_w * nh as f32 / nw.max(1) as f32).min((h - 48.0).max(0.0)).round();
    (box_w, box_h)
}

#[inline(never)]
fn loading_overlay(p: &Pal) -> El {
    // `MediaLoading`: Desktop's Loader at 16 pt in `text-weak`, over the stage.
    el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().inert().child(opencode_ui::widgets::loader().size(16.0).build(&kit(p)))
}

#[inline(never)]
fn fullscreen_placeholder_stage(p: &Pal, box_w: f32, box_h: f32) -> El {
    el().key("artifact-stage").grow(1.0).min_h(0.0).w_full().fill(p.layer1).center()
        .child(el().key("artifact-video-frame").w(box_w).h(box_h).radius(4.0).fill(Color::BLACK))
}

#[inline(never)]
fn stage_picture_face(v: &FileVideo, box_w: f32, box_h: f32, controls: Option<El>) -> El {
    el().key("artifact-media").w(box_w).h(box_h).radius(4.0).clip_rounded(4.0).fill(Color::BLACK)
        .video(&v.player, SurfaceFit::Fit).children(controls)
}

#[inline(never)]
fn stage_shell(p: &Pal, box_w: f32, box_h: f32, picture: El, expand: El, loading: bool) -> El {
    // Keep outer ring and drop shadow off the clipped video element so `clip_rounded` does not clip them.
    let frame = el().key("artifact-video-frame").w(box_w).h(box_h).radius(4.0).fill(Color::BLACK)
        .box_shadow(Shadow { y: 12.0, blur: 32.0, spread: -12.0, color: Color::BLACK.alpha(if p.dark { 0.45 } else { 0.25 }), ..Shadow::default() })
        .box_shadow(Pal::ring_out(p.border))
        .child(picture)
        .child(expand);
    el().key("artifact-stage").grow(1.0).min_h(0.0).w_full().fill(p.layer1).center()
        .child(frame)
        .children(loading.then(|| loading_overlay(p)))
}

/// The stage for `v`, filling the panel under the toolbar.
pub fn stage<H: FilesHost + 'static>(s: &H, p: &Pal, session_id: &str, path: &str, v: &FileVideo) -> El {
    if v.failed() {
        return failed_stage(s, p, session_id, path, v.player.is_audio());
    }
    if v.player.is_audio() {
        return audio_stage::<H>(p, session_id, path, v);
    }
    let (box_w, box_h) = stage_box_size(s, v);
    if is_fullscreen_video(s, session_id, path) {
        return fullscreen_placeholder_stage(p, box_w, box_h);
    }
    let (shown, loading) = (v.controls_shown(), v.is_loading());
    let (press_sid, press_path) = (session_id.to_owned(), path.to_owned());
    let controls_el = (!loading).then(|| controls::<H>(session_id, path, v, box_w, box_h, shown, false));
    let picture = stage_picture_face(v, box_w, box_h, controls_el)
        .on_press(move |s: &mut H, tx: &mut Tx| on_stage_press(s, &press_sid, &press_path, tx));
    let expand_shown = !loading && shown && v.speed.get() == speed::State::Transport;
    let mut expand = expand_button::<H>(session_id, path, expand_shown).absolute(box_w - BUTTON, box_h - BUTTON);
    if !expand_shown {
        expand = expand.inert();
    }
    let sizer = s.files().stage_size.clone();
    let (move_sid, move_path) = (session_id.to_owned(), path.to_owned());
    let (hover_sid, hover_path) = (session_id.to_owned(), path.to_owned());
    stage_shell(p, box_w, box_h, picture, expand, loading)
        .on_layout_tx(move |s: &mut H, [_, _, w, h], tx| {
            let prev = sizer.get();
            if (prev[0] - w).abs() > 0.5 || (prev[1] - h).abs() > 0.5 {
                sizer.set([w, h]);
                s.touch_files();
                tx.instant();
            } else {
                tx.live_only();
            }
        })
        .on_pointer_move_local(move |s: &mut H, _, tx| on_stage_pointer_move(s, &move_sid, &move_path, tx))
        .on_hover_change(move |s: &mut H, inside, tx| on_stage_hover_change(s, &hover_sid, &hover_path, inside, tx))
}

#[inline(never)]
fn fullscreen_picture_face(v: &FileVideo, controls: Option<El>) -> El {
    el().key("artifact-video-fullscreen-media").w_full().h_full().fill(Color::BLACK)
        .video(&v.player, SurfaceFit::Fit).children(controls)
}

#[inline(never)]
fn fullscreen_stage_shell(p: &Pal, path: &str, picture: El, loading: bool) -> El {
    el().key("artifact-video-fullscreen-stage").role("dialog").label(opencode_kit::path::basename(path).to_owned())
        .absolute(0.0, 0.0).w_full().h_full().fill(Color::BLACK)
        .child(picture)
        .children(loading.then(|| loading_overlay(p)))
}

/// Full-screen presentation of the active file or reply video, filling the host window over solid
/// black with playback controls and an exit-fullscreen button in the player's control bar.
pub fn fullscreen_overlay<H: FilesHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Some((sid, path, v)) = active_fullscreen(s) else {
        return Vec::new();
    };
    let [win_w, win_h] = cx
        .layout_size("artifact-video-fullscreen-stage")
        .or_else(|| cx.layout_size("zoomed"))
        .or_else(|| cx.layout_size("window"))
        .unwrap_or([1280.0, 820.0]);
    let (shown, loading) = (v.controls_shown(), v.is_loading());
    let (press_sid, press_path) = (sid.to_owned(), path.to_owned());
    let (move_sid, move_path) = (sid.to_owned(), path.to_owned());
    let (hover_sid, hover_path) = (sid.to_owned(), path.to_owned());
    let controls_el = (!loading).then(|| controls::<H>(sid, path, v, win_w, win_h, shown, true));
    let picture = fullscreen_picture_face(v, controls_el)
        .on_press(move |s: &mut H, tx: &mut Tx| on_stage_press(s, &press_sid, &press_path, tx))
        .on_double_press(|s: &mut H, tx: &mut Tx| { exit_fullscreen(s, tx); });
    let stage = fullscreen_stage_shell(p, path, picture, loading)
        .modal_tx(false, |s: &mut H, tx: &mut Tx| { exit_fullscreen(s, tx); })
        .on_pointer_move_local(move |s: &mut H, _, tx| on_stage_pointer_move(s, &move_sid, &move_path, tx))
        .on_hover_change(move |s: &mut H, inside, tx| on_stage_hover_change(s, &hover_sid, &hover_path, inside, tx));
    vec![stage]
}

struct ControlsFrame {
    h: f32,
    shown: bool,
    time: f64,
    duration: f64,
    play_btn: El,
    mute_btn: El,
    volume: Option<El>,
    fullscreen_slot: El,
    speed: El,
    mode: speed::State,
    timeline_el: El,
}

#[inline(never)]
fn controls_shell(c: ControlsFrame) -> El {
    let fade = if c.shown { Curve::tween(0.25, Easing::EASE) } else { Curve::tween(1.0, Easing::EASE) };
    let scrim = el().pin(Some(0.0), None, Some(0.0), Some(0.0)).h(SCRIM.min(c.h)).inert()
        .linear_gradient(std::f32::consts::PI, SCRIM_STOPS.map(|(at, a)| (at, Color::BLACK.alpha(a))));
    let buttons = row().key("media-buttons").dir(Direction::Ltr).instant_changes().pin(Some(0.0), None, Some(0.0), Some(0.0)).h(BUTTON).center_y();
    let buttons = if c.mode == speed::State::Choosing {
        buttons.justify_center().child(c.speed)
    } else {
        buttons.child(c.play_btn)
        .child(text(clock(c.time)).font(TIME).color(Color::WHITE))
        .child(rune::el::text_fmt(format_args!("/ {}", clock(c.duration))).font(TIME).color(Color::WHITE).ml(4.0))
        .child(el().grow(1.0))
        .child(c.mute_btn)
        .children(c.volume)
        .child(c.speed)
        .child(c.fullscreen_slot)
    };
    let bar = el().key("media-controls").w_full().h(SCRIM.min(c.h))
        .group_opacity(if c.shown { 1.0 } else { 0.0 }, 1.0).opacity_motion(Anim::new(fade))
        .child(scrim).child(buttons).child(c.timeline_el);
    el().key("media-controls-group").pin(Some(0.0), None, Some(0.0), Some(0.0)).h(SCRIM.min(c.h))
        .hover_group_focus()
        .hover_motion(Anim::new(Curve::tween(0.25, Easing::EASE)), Anim::new(Curve::tween(1.0, Easing::EASE)))
        .child(bar)
}

/// Chromium's controls over a `w` x `h` clip: the scrim, the button row and the timeline. They
/// fade out over 1 s when the clip plays on with the pointer resting, and back in at once.
fn controls<H: FilesHost + 'static>(sid: &str, path: &str, v: &FileVideo, w: f32, h: f32, shown: bool, fullscreen: bool) -> El {
    let player = &v.player;
    let duration = player.duration().unwrap_or(0.0);
    let time = match v.scrub() { Scrub::Dragging { preview, .. } => preview.at(), Scrub::Idle => player.time() };
    let playing = player.is_playing();
    let play_btn = button::<H>(
        sid, path, "media-play", if playing { &PAUSE } else { &PLAY }, if playing { opencode_i18n::t!("lab.pause") } else { opencode_i18n::t!("lab.play") },
        |v| if v.player.is_playing() { v.player.pause() } else { v.player.play() },
    );
    // A clip with no sound track greys its mute button, as Chromium disables it.
    let mute_btn = match player.has_sound() {
        Some(false) => disabled_button("media-mute", &sound::SOUND, opencode_i18n::t!("rune.video.mute")),
        _ => button::<H>(
            sid, path, "media-mute", if player.muted() { &sound::MUTED } else { &sound::SOUND }, if player.muted() { opencode_i18n::t!("rune.video.unmute") } else { opencode_i18n::t!("rune.video.mute") },
            |v| v.player.set_muted(!v.player.muted()),
        ),
    };
    let overlay = pal(true);
    let volume = (w >= 420.0).then(|| {
        let (owner, key) = (sid.to_owned(), path.to_owned());
        sound::slider(&overlay, player, move |s: &mut H, value, committed, tx| {
            on_button_press(s, &owner, &key, |v| sound::set_volume(&v.player, &v.volume, value, committed), tx);
        }).ml(4.0).mr(6.0)
    });
    // In the side panel, Desktop's expand button lies over this slot; in full screen, the
    // exit-fullscreen button sits directly in the bar so it fades and scales with the controls.
    let fullscreen_slot = if fullscreen { exit_fullscreen_button::<H>() } else { el().w(BUTTON).h(BUTTON) };
    let mode = v.speed.get();
    let (owner, key) = (sid.to_owned(), path.to_owned());
    let speed = speed::control(&overlay, mode, player.rate(), w < 342.0, move |s: &mut H, event, tx| {
        super::speed_event(s, &owner, &key, event, tx);
    }).mr(2.0);
    let timeline_el = timeline::<H>(sid, path, v, w, time, duration);
    controls_shell(ControlsFrame { h, shown, time, duration, play_btn, mute_btn, volume, fullscreen_slot, speed, mode, timeline_el })
}

/// The scrim's stops, bottom (1) to top (0): Chromium's eased black.
const SCRIM_STOPS: [(f32, f32); 16] = [
    (0.0, 0.0),
    (0.081, 0.01),
    (0.155, 0.047),
    (0.225, 0.106),
    (0.29, 0.176),
    (0.353, 0.26),
    (0.412, 0.353),
    (0.471, 0.45),
    (0.529, 0.55),
    (0.588, 0.647),
    (0.647, 0.74),
    (0.71, 0.824),
    (0.775, 0.894),
    (0.845, 0.953),
    (0.919, 0.99),
    (1.0, 1.0),
];

/// The hover disc's `rgba(32, 33, 36, 0.71)`.
fn hover() -> Color {
    rune::color::hex("#202124").unwrap_or(Color::BLACK).alpha(0.71)
}

/// `m:ss`, or `h:mm:ss` from an hour, as Chromium writes media times.
fn clock(seconds: f64) -> String {
    let t = if seconds.is_finite() { seconds.max(0.0) as u64 } else { 0 };
    let (h, m, s) = (t / 3600, t / 60 % 60, t % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

#[inline(never)]
fn button_shell(key: &'static str, glyph: &'static Icon, label: &'static str) -> El {
    el().key(key)
        .size(BUTTON, BUTTON)
        .center()
        .role("button")
        .label(label)
        .child(
            el().size(HOVER_DISC, HOVER_DISC)
                .radius(HOVER_DISC / 2.0)
                .hover(hover())
                .hover_motion(
                    Anim::new(Curve::tween(0.25, Easing::EASE)),
                    Anim::new(Curve::tween(0.25, Easing::EASE)),
                )
                .center()
                .child(icon(glyph, 20.0).color(Color::WHITE)),
        )
}

/// A 48 pt control with its 20 pt glyph, white, and the hover disc behind it.
fn button<H: FilesHost + 'static>(
    sid: &str,
    path: &str,
    key: &'static str,
    glyph: &'static Icon,
    label: &'static str,
    press: fn(&FileVideo),
) -> El {
    let (sid, path) = (sid.to_owned(), path.to_owned());
    button_shell(key, glyph, label)
        .on_press(move |s: &mut H, tx: &mut Tx| on_button_press(s, &sid, &path, press, tx))
}

/// A control Chromium disables (`:disabled`): its glyph at 40 % opacity, no hover disc, no press.
/// Rune composites a light glyph on dark brighter than Chromium's opacity does, so 0.32 here lands
/// on Chromium's pixels (158 against 161 on the scrim at 1.5x).
fn disabled_button(key: &'static str, glyph: &'static Icon, label: &'static str) -> El {
    el().key(key)
        .size(BUTTON, BUTTON)
        .center()
        .role("button")
        .label(label)
        .child(icon(glyph, 20.0).color(Color::WHITE).opacity(0.32))
}

#[inline(never)]
fn timeline_shell(track: f32, played: f32, scrubbing: bool) -> El {
    el().key("media-timeline")
        .instant_changes()
        .pin(Some(0.0), None, Some(0.0), Some(BUTTON))
        .h(TIMELINE)
        .role("slider").dir(Direction::Ltr)
        .label_static(opencode_i18n::t!("rune.video.seek"))
        .child(
            el().absolute(TRACK_INSET, (TIMELINE - TRACK) * 0.5)
                .w(track)
                .h(TRACK)
                .fill(Color::WHITE.alpha(0.3))
                .child(el().absolute(0.0, 0.0).w(track).h(TRACK).fill(Color::WHITE.alpha(0.54)))
                .child(el().absolute(0.0, 0.0).w(played).h(TRACK).fill(Color::WHITE))
                .child(
                    el().absolute(played - 6.0, -4.0)
                        .size(12.0, 12.0)
                        .radius(6.0)
                        .fill(Color::WHITE)
                        .opacity(if scrubbing { 1.0 } else { 0.8 }),
                ),
        )
}

/// The timeline: the track 16 pt in from each side above the button row, white
/// where it played, 54 % white what's loaded (all of it, from a file), 30 % white the rest.
/// A drag scrubs, and the clip plays on from where it's let go if it was playing.
fn timeline<H: FilesHost + 'static>(sid: &str, path: &str, v: &FileVideo, w: f32, time: f64, duration: f64) -> El {
    let track = (w - 2.0 * TRACK_INSET).max(0.0);
    let played = if duration > 0.0 {
        (time / duration).clamp(0.0, 1.0) as f32 * track
    } else {
        0.0
    };
    let scrubbing = v.scrub() != Scrub::Idle;
    let (drag_sid, drag_path) = (sid.to_owned(), path.to_owned());
    let (key_sid, key_path) = (sid.to_owned(), path.to_owned());
    let (step_sid, step_path) = (sid.to_owned(), path.to_owned());
    let (limit_sid, limit_path) = (sid.to_owned(), path.to_owned());
    timeline_shell(track, played, scrubbing)
        .range_value(time, 0.0, duration).range_step(1.0)
        .focusable(true).focus_ring(1.0, -2.0, Color::WHITE).touch_drags_at_once()
        .on_drag(move |s: &mut H, d, tx: &mut Tx| on_timeline_drag(s, &drag_sid, &drag_path, d, tx))
        .on_step(move |s: &mut H, dir, tx| {
            super::seek_by(s, &step_sid, &step_path, f64::from(dir), tx);
        })
        .on_step_limit(move |s: &mut H, end, tx| {
            super::seek_by(s, &limit_sid, &limit_path, if end { duration } else { -duration }, tx);
        })
        .on_key(move |s: &mut H, key, tx: &mut Tx| {
            key.mods == rune::Mods::default()
                && matches!(&key.key, Key::Text(t) if t == " ")
                && toggle_play(s, &key_sid, &key_path, tx)
        })
}

#[inline(never)]
fn expand_button_face(shown: bool) -> El {
    el().key("artifact-video-fullscreen").size(BUTTON, BUTTON).center().opacity(if shown { 1.0 } else { 0.0 })
        .role("button").label_static(opencode_i18n::t!("plugin.file.view.fullscreen"))
        .help(opencode_i18n::t!("plugin.file.view.fullscreen").to_owned())
        .child(el().size(HOVER_DISC, HOVER_DISC).radius(HOVER_DISC / 2.0).hover(Color::BLACK.alpha(0.55)).center().child(icon(&ic::OUTLINE_EXPAND, 20.0).color(Color::WHITE)))
}

/// Expand sits in the last button slot so it lines up with Exit full screen.
fn expand_button<H: FilesHost + 'static>(sid: &str, path: &str, shown: bool) -> El {
    let (sid, path) = (sid.to_owned(), path.to_owned());
    expand_button_face(shown).on_press(move |s: &mut H, tx: &mut Tx| { enter_fullscreen(s, &sid, &path, tx); })
}

#[inline(never)]
fn exit_fullscreen_button_face() -> El {
    el().key("artifact-video-exit-fullscreen").size(BUTTON, BUTTON).center()
        .role("button").label_static(opencode_i18n::t!("rune.files.video.exitFullscreen"))
        .help(opencode_i18n::t!("rune.files.video.exitFullscreen").to_owned())
        .child(
            el().size(HOVER_DISC, HOVER_DISC).radius(HOVER_DISC / 2.0).hover(hover())
                .hover_motion(Anim::new(Curve::tween(0.25, Easing::EASE)), Anim::new(Curve::tween(0.25, Easing::EASE)))
                .center().child(icon(&EXIT_FULLSCREEN, 20.0).color(Color::WHITE)),
        )
}

/// Exit full-screen control at the end of the button row.
fn exit_fullscreen_button<H: FilesHost + 'static>() -> El {
    exit_fullscreen_button_face().on_press(|s: &mut H, tx: &mut Tx| { exit_fullscreen(s, tx); })
}

static EXIT_FULLSCREEN: Icon = Icon {
    name: "media-exit-fullscreen",
    view: 16.0,
    body: r#"<path d="M7.5 13V8.75C7.5 8.61193 7.38807 8.5 7.25 8.5H3" stroke-linecap="round" stroke="currentColor"/><path d="M8.5 3V7.25C8.5 7.38807 8.61193 7.5 8.75 7.5H13" stroke-linecap="round" stroke="currentColor"/>"#,
};

static PLAY: Icon = Icon {
    name: "media-play",
    view: 24.0,
    body: r#"<path d="M8 5v14l11-7z" fill="currentColor"/>"#,
};
static PAUSE: Icon = Icon {
    name: "media-pause",
    view: 24.0,
    body: r#"<path d="M6 19h4V5H6v14zm8-14v14h4V5h-4z" fill="currentColor"/>"#,
};

