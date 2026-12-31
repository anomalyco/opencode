//! One picture, one floating controller. The file viewer's visibility machine handles
//! motion over the movie; Rune's hover group keeps the controller up under the hand or
//! keyboard focus, without a timer or Tab stop for each individual button.
use std::borrow::Cow;
use std::rc::Rc;

use opencode_ui::video_overlay::{Event, sound, speed};
use rune::{Align, Color, Direction, El, Icon, SurfaceFit, TextStyle, Tx, col, el, icon, row, text};

use super::{Clip, seek, seek::Layout};
use crate::media::{PAUSE_ICON, PLAY_ICON, format_clock, toggle_player};
use crate::{TimelineHost, palette::{Pal, pal}, style::{INSTANT, UI_SMALL}};

const SKIP: f64 = 15.0;
const HUD_HEIGHT: f32 = 88.0;
/// Auto-hide fade-out for the floating video transport once pointer activity settles.
const HUD_HIDE: rune::Anim = rune::Anim::new(rune::Curve::tween(0.15, rune::Easing::EASE));
const BACK: Icon = Icon { name: "movie-back-15", view: 24.0, body: r#"<path d="M3.7 10.4a8.55 8.55 0 1 0 8.3-6.2H9.3m2.9-2.8L9.3 4.2l2.9 2.9" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"# };
const AHEAD: Icon = Icon { name: "movie-forward-15", view: 24.0, body: r#"<path d="M20.3 10.4a8.55 8.55 0 1 1-8.3-6.2h2.7m-2.9-2.8 2.9 2.8-2.9 2.9" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"# };

fn skip_glyph(p: &Pal, glyph: &'static Icon) -> El {
    el().size(26.0, 26.0).center().child(icon(glyph, 26.0).color(p.icon))
        .child(text("15").absolute(0.0, 8.5).w(26.0).align(Align::Center)
            .font(TextStyle::new(9.0, 620.0).lh(12.0)).color(p.icon).inert())
}

#[inline(never)]
fn button_face(p: &Pal, key: &'static str, label: Cow<'static, str>, content: El, width: f32, disabled: bool) -> El {
    let b = el().key(key).size(width, 36.0).center().role("button");
    let b = match label {
        Cow::Borrowed(s) => b.label_static(s).help(s),
        Cow::Owned(s) => {
            let b = b.label(s.as_str());
            b.help(s)
        }
    };
    let b = b.focusable(true).focus_ring(1.0, -3.0, p.v2.border_focus).radius(18.0)
        .hover(p.hover).press(p.pressed).press_scale(0.96)
        .child(content);
    if disabled { b.disabled(true).opacity(0.35) } else { b }
}

fn button<S: TimelineHost>(p: &Pal, key: &'static str, label: Cow<'static, str>, content: El, width: f32, c: &Rc<Clip>, delta: Option<f64>) -> El {
    let disabled = delta.is_some() && c.player.duration().is_none();
    let b = button_face(p, key, label, content, width, disabled);
    if disabled { return b; }
    let clip = c.clone();
    b.on_press(move |s: &mut S, tx: &mut Tx| {
        if let Some(by) = delta {
            clip.player.seek(clip.player.time() + by);
            clip.track.sync(&clip.player);
        } else { toggle_player(&clip.player); }
        clip.refresh(s, tx);
    })
}

#[inline(never)]
fn expand_face(p: &Pal) -> El {
    let label = opencode_i18n::t!("plugin.file.view.fullscreen");
    el().key("clip-fullscreen").size(40.0, 36.0).center()
        .role("button").label_static(label).help(label)
        .focusable(true).focus_ring(1.0, -3.0, p.v2.border_focus).radius(20.0)
        .hover(p.hover).press(p.pressed).press_scale(0.96)
        .child(icon(&rune_theme_opencode::icons::OUTLINE_EXPAND, 20.0).color(p.icon))
}

fn expand<S: TimelineHost>(p: &Pal, c: &Rc<Clip>, name: &str) -> El {
    let clip = c.clone();
    let name = name.to_owned();
    expand_face(p).on_press(move |s: &mut S, tx: &mut Tx| s.fullscreen_reply_video(&name, clip.clone(), tx))
}

fn mute<S: TimelineHost>(p: &Pal, c: &Rc<Clip>, width: f32) -> El {
    let (glyph, label) = if c.player.muted() {
        (&sound::MUTED, opencode_i18n::t!("rune.video.unmute"))
    } else {
        (&sound::SOUND, opencode_i18n::t!("rune.video.mute"))
    };
    let disabled = c.player.has_sound() == Some(false);
    let b = button_face(p, "media-mute", Cow::Borrowed(label), icon(glyph, 20.0).color(p.icon), width, disabled);
    if disabled { return b; }
    let clip = c.clone();
    b.on_press(move |s: &mut S, tx: &mut Tx| {
        clip.player.set_muted(!clip.player.muted());
        clip.control_changed(s, tx);
    })
}

fn buttons<S: TimelineHost>(p: &Pal, c: &Rc<Clip>, name: &str) -> El {
    let layout = c.track.layout(&c.player);
    let compact = layout.compact();
    let clip = c.clone();
    let wrap = !matches!(layout, Layout::Full | Layout::Volume);
    let speed = speed::control(p, c.speed.get(), c.player.rate(), wrap, move |s: &mut S, event, tx| {
        clip.speed_event(event);
        clip.control_changed(s, tx);
    });
    let buttons = row().key("buttons").dir(Direction::Ltr).pin(Some(0.0), None, Some(0.0), Some(0.0)).h(44.0).center_y();
    if c.speed.get() == speed::State::Choosing {
        return buttons.justify_center().child(speed);
    }
    let playing = c.track.continuing(&c.player);
    let action = if playing { opencode_i18n::t!("lab.pause") } else { opencode_i18n::t!("lab.play") };
    let long = c.player.duration().is_some_and(|d| d >= 3600.0);
    let time_w = if compact { 52.0 } else if long { 108.0 } else { 80.0 };
    let wide = layout == Layout::Full;
    let width = if compact { 32.0 } else { 40.0 };
    buttons.px(if compact { 2.0 } else { 6.0 })
        .child(button::<S>(p, "transport", Cow::Owned([action, ": ", name].concat()), icon(if playing { &PAUSE_ICON } else { &PLAY_ICON }, 22.0).color(p.icon), width, c, None))
        .children(wide.then(|| button::<S>(p, "back-15", Cow::Borrowed(opencode_i18n::t!("rune.video.back15")), skip_glyph(p, &BACK), 40.0, c, Some(-SKIP))))
        .children(wide.then(|| button::<S>(p, "forward-15", Cow::Borrowed(opencode_i18n::t!("rune.video.forward15")), skip_glyph(p, &AHEAD), 40.0, c, Some(SKIP))))
        .children((layout != Layout::Tiny).then(|| controls_readout(p, c, compact, time_w)))
        .child(el().grow(1.0))
        .child(mute::<S>(p, c, width))
        .children((!wrap).then(|| {
            let clip = c.clone();
            sound::slider(p, &c.player, move |s: &mut S, value, committed, tx| {
                sound::set_volume(&clip.player, &clip.volume, value, committed);
                clip.control_changed(s, tx);
            }).ml(4.0).mr(6.0)
        }))
        .child(speed)
        .children((!c.player.is_audio()).then(|| expand::<S>(p, c, name)))
}

impl Clip {
    fn control_changed<S: TimelineHost>(&self, s: &mut S, tx: &mut Tx) {
        if !self.player.is_audio() { self.observe(Event::Moved { now: tx.clock() }, tx); }
        self.refresh(s, tx);
    }

    pub(crate) fn active_audio(&self) -> bool { self.player.is_playing() || self.track.dragging() }

    pub(crate) fn poll_audio(&self, active: bool, tx: &mut Tx) -> bool {
        if active { self.track.poll(&self.player); }
        self.presentation_changed(false, tx)
    }

    pub(crate) fn audio_bar<S: TimelineHost>(self: &Rc<Self>, p: &Pal, name: &str) -> El {
        let clip = self.clone();
        el().key("audio-controls").w_full().h(68.0).radius(12.0).continuous_corners()
            .fill(p.layer2).box_shadow(Pal::ring_in(p.border_muted))
            .child(buttons::<S>(p, self, name))
            .child(seek::view::<S>(p, self, name).pin(Some(0.0), Some(0.0), Some(0.0), None))
            .on_hover_change(move |s: &mut S, inside, tx| {
                if !inside && clip.speed.get() == speed::State::Choosing {
                    clip.speed_event(speed::Event::Cancel);
                    clip.refresh(s, tx);
                } else { tx.live_only(); }
            })
    }
}

fn controls<S: TimelineHost>(c: &Rc<Clip>, name: &str) -> El {
    // Movies need a dark overlay even when the transcript uses the light palette.
    let p = pal(true);
    let shown = c.shown();
    let hud = el().key("controls").w_full().h(HUD_HEIGHT)
        .group_opacity(if shown { 1.0 } else { 0.0 }, 1.0)
        .opacity_motion(if shown { INSTANT } else { HUD_HIDE })
        .child(el().key("material").pin(Some(0.0), Some(23.0), Some(0.0), Some(0.0))
            .radius(12.0).continuous_corners().fill(p.bg_deep.alpha(0.85)).box_shadow(Pal::ring_in(p.border))
            .on_background_press(|_: &mut S, tx: &mut Tx| tx.live_only()))
        .child(buttons::<S>(&p, c, name))
        .child(seek::view::<S>(&p, c, name).pin(Some(0.0), Some(0.0), Some(0.0), None));
    el().key("hud").pin(Some(10.0), None, Some(10.0), Some(8.0)).h(HUD_HEIGHT)
        .hover_group_focus().hover_motion(INSTANT, HUD_HIDE).child(hud)
}

#[inline(never)]
fn controls_readout(p: &Pal, c: &Clip, compact: bool, time_w: f32) -> El {
    let mut readout = col().ml(4.0).w(time_w).justify_center()
        .child(text("0:00").key("time").w_full().align(Align::Start)
            .font(UI_SMALL.features("'tnum' 1")).color(p.text).live_text(&c.track.time));
    if compact && let Some(d) = c.player.duration() {
        readout.push_child(rune::el::text_fmt(format_args!("/ {}", format_clock(d as u64))).key("total").w_full().align(Align::Start)
            .font(TextStyle::new(10.0, 480.0).lh(12.0).features("'tnum' 1")).color(p.muted));
    }
    readout
}

#[inline(never)]
fn stage_shell(p: &Pal, c: &Clip) -> El {
    // Bound the stage, not the movie: ordinary clips get their exact aspect; very thin
    // clips get centered letterboxing so their controls still have room.
    let ratio = c.player.natural_size().filter(|&(w, h)| w > 0 && h > 0)
        .map_or(16.0 / 9.0, |(w, h)| w as f32 / h as f32).clamp(9.0 / 16.0, 3.0);
    el().w_full().max_w(420.0 * ratio).aspect_ratio(ratio).self_center()
        .fill(Color::BLACK).radius(10.0).clip_rounded(10.0).continuous_corners()
        .box_shadow(Pal::ring_in(p.border_muted))
}

pub(super) fn stage<S: TimelineHost>(p: &Pal, c: Rc<Clip>, name: &str) -> El {
    let press = c.clone();
    let moved = c.clone();
    let expand = c.clone();
    let title = name.to_owned();
    let leave = c.clone();
    let picture = el().key("picture").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .video(&c.player, SurfaceFit::Fit).label(name)
        .on_background_press(move |s: &mut S, tx: &mut Tx| {
            if press.speed.get() == speed::State::Choosing { press.speed_event(speed::Event::Cancel); }
            else { toggle_player(&press.player); }
            press.refresh(s, tx);
        })
        .on_double_press(move |s: &mut S, tx: &mut Tx| s.fullscreen_reply_video(&title, expand.clone(), tx));
    stage_shell(p, &c)
        .on_pointer_move_local(move |s: &mut S, _, tx| {
            if moved.observe(Event::Moved { now: tx.clock() }, tx) { moved.refresh(s, tx); }
            else { tx.live_only(); }
        })
        .on_hover_change(move |s: &mut S, inside, tx| {
            if !inside {
                leave.speed_event(speed::Event::Cancel);
                leave.observe(Event::Left, tx);
                leave.refresh(s, tx);
            } else { tx.live_only(); }
        })
        .child(picture)
        .child(controls::<S>(&c, name))
}
