//! Playback rates shared by timeline movies and the file viewer. The player owns the
//! rate; this transient control only decides which row of buttons to show.
use rune::{Color, El, TextStyle, Tx, el, row, text_static};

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

const RATES: [(f32, &str, &str); 5] = [
    (0.25, "0.25×", "video-speed-0.25"),
    (0.5, "0.5×", "video-speed-0.5"),
    (1.0, "1×", "video-speed-1"),
    (1.5, "1.5×", "video-speed-1.5"),
    (2.0, "2×", "video-speed-2"),
];

fn button(caption: &'static str, selected: bool) -> El {
    let title = opencode_i18n::t!("rune.video.speed");
    el().role("button").label([title, ": ", caption].concat()).focusable(true)
        .focus_ring(1.0, -2.0, Color::WHITE).radius(8.0).center().h(36.0)
        .fill(if selected { Color::WHITE.alpha(0.22) } else { Color::TRANSPARENT })
        .hover(Color::WHITE.alpha(0.15)).press(Color::WHITE.alpha(0.25))
        .child(text_static(caption).font(TextStyle::new(12.0, 560.0).lh(16.0)).color(Color::WHITE))
}

/// The choices take the transport's place, so even a portrait clip can show all five.
#[inline]
pub fn control<H: 'static>(
    state: State,
    rate: f32,
    dispatch: impl Fn(&mut H, Event, &mut Tx) + Clone + 'static,
) -> El {
    if state == State::Transport {
        return transport_button(rate)
            .on_press(move |s: &mut H, tx: &mut Tx| dispatch(s, Event::Open, tx));
    }
    let choices = choices_control(rate, &|item, value| {
        let send = dispatch.clone();
        item.on_press(move |s: &mut H, tx: &mut Tx| send(s, Event::Pick(value), tx))
    });
    choices.on_escape(move |s: &mut H, tx: &mut Tx| dispatch(s, Event::Cancel, tx))
}

#[inline(never)]
fn transport_button(rate: f32) -> El {
    let title = opencode_i18n::t!("rune.video.speed");
    let caption = RATES.iter().find(|(value, _, _)| *value == rate).map_or("1×", |(_, label, _)| *label);
    button(caption, false).key("video-speed").help(title).w(46.0)
}

#[inline(never)]
fn choices_control(rate: f32, wire_pick: &dyn Fn(El, f32) -> El) -> El {
    let title = opencode_i18n::t!("rune.video.speed");
    let mut choices = row().key("video-speeds").role("group").label_static(title)
        .w_full().max_w(320.0).h(40.0).center_y();
    for (value, caption, key) in RATES {
        choices.push_child(wire_pick(
            button(caption, rate == value).key(key).w(0.0).grow(1.0).min_w(0.0),
            value,
        ));
    }
    choices
}
