//! Playback rates shared by timeline movies and the file viewer. The player owns the
//! rate; this transient control only decides which row of buttons to show.
use crate::palette::Pal;
use rune::{Color, El, TextStyle, Tx, col, el, row, text_static};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum State {
    #[default]
    Transport,
    Choosing,
}

#[derive(Clone, Copy)]
pub enum Event {
    Open,
    Cancel,
    Pick(f32),
}

pub fn step(state: &mut State, event: Event) -> Option<f32> {
    match (*state, event) {
        (State::Transport, Event::Open) => *state = State::Choosing,
        (State::Choosing, Event::Cancel) => *state = State::Transport,
        (State::Choosing, Event::Pick(rate)) => {
            *state = State::Transport;
            return Some(rate);
        }
        _ => {}
    }
    None
}

const RATES: [(f32, &str, &str); 8] = [
    (0.25, "0.25×", "video-speed-0.25"),
    (0.5, "0.5×", "video-speed-0.5"),
    (0.75, "0.75×", "video-speed-0.75"),
    (1.0, "1×", "video-speed-1"),
    (1.25, "1.25×", "video-speed-1.25"),
    (1.5, "1.5×", "video-speed-1.5"),
    (1.75, "1.75×", "video-speed-1.75"),
    (2.0, "2×", "video-speed-2"),
];

fn button(p: &Pal, caption: &'static str, selected: bool) -> El {
    let title = opencode_i18n::t!("rune.video.speed");
    el().role("button").label([title, ": ", caption].concat()).focusable(true)
        .focus_ring(1.0, -2.0, p.v2.border_focus).radius(8.0).center().h(36.0)
        .fill(if selected { p.row_active } else { Color::TRANSPARENT })
        .hover(p.hover).press(p.pressed)
        .child(text_static(caption).font(TextStyle::new(12.0, 560.0).lh(16.0)).color(if selected { p.accent } else { p.text }))
}

/// The choices take the transport's place, wrapping onto two rows on portrait clips.
#[inline]
pub fn control<H: 'static>(
    p: &Pal,
    state: State,
    rate: f32,
    compact: bool,
    dispatch: impl Fn(&mut H, Event, &mut Tx) + Clone + 'static,
) -> El {
    if state == State::Transport {
        return transport_button(p, rate)
            .on_press(move |s: &mut H, tx: &mut Tx| dispatch(s, Event::Open, tx));
    }
    let choices = choices_control(p, rate, compact, &|item, value| {
        let send = dispatch.clone();
        item.on_press(move |s: &mut H, tx: &mut Tx| send(s, Event::Pick(value), tx))
    });
    choices.on_escape(move |s: &mut H, tx: &mut Tx| dispatch(s, Event::Cancel, tx))
}

#[inline(never)]
fn transport_button(p: &Pal, rate: f32) -> El {
    let title = opencode_i18n::t!("rune.video.speed");
    let caption = RATES.iter().find(|(value, _, _)| *value == rate).map_or("1×", |(_, label, _)| *label);
    button(p, caption, false).key("video-speed").help(title).w(46.0)
}

#[inline(never)]
fn choices_control(p: &Pal, rate: f32, compact: bool, wire_pick: &dyn Fn(El, f32) -> El) -> El {
    let title = opencode_i18n::t!("rune.video.speed");
    let columns = if compact { 4 } else { 8 };
    let mut choices = col().key("video-speeds").role("group").label_static(title)
        .w_full().max_w(if compact { 256.0 } else { 400.0 }).justify_center();
    for rates in RATES.chunks(columns) {
        let mut line = row().w_full().center_y();
        for &(value, caption, key) in rates {
            let item = button(p, caption, rate == value).key(key).w(0.0).grow(1.0).min_w(0.0);
            line.push_child(wire_pick(if compact { item.h(22.0) } else { item }, value));
        }
        choices.push_child(line);
    }
    choices
}
