//! A titlebar item's pill (Desktop's `TitlebarItemButton`, `titlebar-items.tsx`,
//! `titlebar-items.css`): a round blue-tinted pill over `bg-deep` holding its icon, which springs
//! open and shut on hover or focus (Desktop snaps) to show its label (11/16 at 530). In the
//! titlebar it is 20 across with the label before the icon; in the sidebar's footer (`vertical`)
//! 28 across with the label after it.
//!
//! The label slides out 4 pt from beside the icon (staying clear of the arrow) as the pill widens
//! and fades before the closing edge reaches it; the hover fill changes immediately. Reduce Motion
//! lands all of it at once.
//!
//! While shut it asks for attention calmly (in [`attention`]): a faint ring leaves the circle
//! three times and rests, and the arrow itself never moves. Reduce Motion and a busy pill show
//! none of it.
//!
//! The open pill's insets are optical: the arrow's ink and the label's sit about as far from
//! their ends, with a ~6 pt gap between them, so the glyph's cell is trimmed on its inner side.

use opencode_ui::focus::FocusExt;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Curve, Easing, El, MotionIntent, Spring, Tx, el, row, text};

#[path = "titlebar_pill_attention.rs"]
mod attention;
pub(crate) use attention::{PILL_ATTENTION, attention_version};
pub use attention::{on_window_focus, poll};
#[cfg(feature = "stories")]
pub use attention::reset as reset_attention;

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::{Overlay, PluginHost};

/// Desktop's default titlebar item icon: a download arrow (`titlebar-items.tsx`).
pub static DOWNLOAD: rune::Icon = rune::Icon { name: "titlebar-download", view: 14.0, body: r#"<path d="M7 11V3M3.5 7.63128L7 11L10.5 7.63128" stroke="currentColor" fill="none"/>"# };

/// Spring seconds to grow out.
pub const OPEN: f32 = 0.3;
/// Overshoot as the pill grows out.
pub const BOUNCE: f32 = 0.12;
/// Spring seconds to shrink back.
pub const CLOSE: f32 = 0.22;

/// What a pill shows: its plugin's `show()` answer and popover state.
pub struct Pill {
    pub key: &'static str,
    pub label: String,
    pub title: Option<String>,
    pub icon: rune::IconSource,
    pub busy: bool,
    /// The loader in place of the icon, still pressable: the updater's progress pill, which a
    /// press opens the check's toast from.
    pub working: bool,
    pub pressed: bool,
    pub popover_backed: bool,
    pub popover_open: bool,
}

/// Strips a titlebar pill's button (`plugin-titlebar-{key}`) or wrapper
/// (`plugin-titlebar-wrap-{key}`) prefix, returning its contribution `key`.
fn key_from_element(element_key: &str) -> Option<&str> {
    if element_key == "plugin-titlebar-items" {
        return None;
    }
    element_key
        .strip_prefix("plugin-titlebar-wrap-")
        .or_else(|| element_key.strip_prefix("plugin-titlebar-"))
}

pub(super) fn key_owned_by(key: &str, plugin: &str) -> bool {
    key.strip_prefix(plugin).is_some_and(|rest| rest.starts_with('.'))
}

/// Contribution `key` of the titlebar pill that owns `plugins.overlay`, when an open plugin
/// popover is anchored to or returns focus to that pill (or targets the bar container for a
/// plugin with a single titlebar item).
pub(crate) fn overlay_owner(plugins: &PluginHost) -> Option<&'static str> {
    let Overlay::Popover { plugin, anchor, back, .. } = &plugins.overlay else {
        return None;
    };
    let explicit = key_from_element(anchor)
        .filter(|k| key_owned_by(k, plugin))
        .or_else(|| back.as_deref().and_then(key_from_element).filter(|k| key_owned_by(k, plugin)));
    let container = matches!(anchor.as_str(), "plugin-titlebar-items" | "vertical-tabs-footer");
    if explicit.is_none() && !container {
        return None;
    }
    for (_, pl) in plugins.listed() {
        if pl.half.id != *plugin {
            continue;
        }
        let c = pl.half.contribs.borrow();
        if let Some(target) = explicit {
            return c.titlebar_items.iter().find(|t| t.key == target).map(|t| t.key);
        }
        if container && c.titlebar_items.len() == 1 {
            return Some(c.titlebar_items[0].key);
        }
    }
    None
}

/// Drops remembered popover-backed titlebar keys and attention state for `plugin` on stop or reload.
pub(crate) fn clear_plugin(app: &mut App, plugin: &str) {
    app.plugins.titlebar_popovers.retain(|k| !key_owned_by(k, plugin));
    attention::clear_plugin(app, plugin);
}

/// `color-mix(in srgb, a n%, b)` for opaque `a` and `b`.
fn mix_srgb(a: rune::Color, b: rune::Color, n: f32) -> rune::Color {
    use rune::color::{srgb_decode, srgb_encode};
    let m = |x: f32, y: f32| srgb_decode(srgb_encode(x) * n + srgb_encode(y) * (1.0 - n));
    rune::Color { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b), a: a.a * n + b.a * (1.0 - n) }
}

/// The pointer entered (`inside`) or left pill `key`: springs open or shut (keeping the hover
/// fill crisp; Reduce Motion lands at once), and entering dismisses the attention cue for the
/// current update.
pub fn hover(s: &mut App, key: &'static str, inside: bool, tx: &mut Tx) {
    let interacted = inside && attention::interact(s, key);
    let now = inside.then_some(key);
    if s.plugins.titlebar_hover == now || !(inside || s.plugins.titlebar_hover == Some(key)) {
        if interacted {
            tx.instant();
        } else {
            tx.live_only();
        }
        return;
    }
    s.plugins.titlebar_hover = now;
    if *s.appearance_state.reduced_motion {
        tx.instant();
    } else {
        tx.animated();
        tx.color_motion(Spring::NONE);
    }
}

fn identity_for(app: &App, key: &'static str, label: &str, title: Option<&str>) -> attention::Identity {
    if key == "updater.update"
        && let Some(version) = crate::updater::pending_version_untracked(app)
    {
        return attention::Identity::Version(version);
    }
    attention::Identity::Text {
        label: label.to_owned(),
        title: title.map(str::to_owned),
    }
}

struct PillWrap {
    key: &'static str,
    side: f32,
    vertical: bool,
    open: bool,
    ride_trailing: bool,
    icon_color: rune::Color,
    cue: attention::Cue,
    spring: Spring,
}

#[inline(never)]
fn build_button(app: &App, p: &Pal, vertical: bool, pill: Pill) -> (El, PillWrap) {
    let light_blue = (!p.dark).then(|| session_view::palette::token(false, "blue-700").unwrap_or(p.accent));
    let icon_color = light_blue.unwrap_or(p.v2.icon_accent);
    let label_color = light_blue.unwrap_or_else(|| session_view::palette::token(true, "text-text-accent").unwrap_or(p.accent));
    let tint = if p.dark { p.v2.icon_accent } else { p.bg_accent };
    let rest_fill = mix_srgb(tint, p.bg_deep, if p.dark { 0.20 } else { 0.10 });
    let hover_fill = mix_srgb(tint, p.bg_deep, if p.dark { 0.25 } else { 0.14 });
    // `El::offset` and `El::ride_trailing` are physical (not mirrored by `Flow::Rtl`).
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let ride_trailing = !vertical && !rtl;
    let closed_x = if vertical == rtl { 4.0 } else { -4.0 };
    let key = pill.key;
    // Read untracked so unrelated `app.plugins` mutations never subscribe the enclosing titlebar
    // or sidebar region; `titlebar_surfaces_version` / `sidebar_surfaces_version` already hash
    // `titlebar_hover`, `titlebar_focus`, `titlebar_popovers`, `attention_version`, and the open
    // popover owner for the active bar.
    let plugins = rune::Tracked::untracked(&app.plugins);
    let hovered = plugins.titlebar_hover == Some(key);
    let active = pill.popover_open || pill.pressed;
    // Popover-backed pills follow hover and open state so returning focus on dismissal keeps the
    // keyboard focus ring (`focus_inset`) without expanding the closed pill.
    let focused = !pill.popover_backed && plugins.titlebar_focus.as_deref() == Some(key);
    let open = hovered || active || focused;
    let side = if vertical { 28.0 } else { 20.0 };
    let busy = pill.busy;
    let reduced = *app.appearance_state.reduced_motion;
    // Opening overshoots a touch past the label's optical room; closing never dips under the
    // circle.
    let spring = if reduced {
        Spring::NONE
    } else if open {
        Spring::new(OPEN, BOUNCE)
    } else {
        Spring::new(CLOSE, 0.0)
    };
    let identity = identity_for(app, key, &pill.label, pill.title.as_deref());
    let cue = attention::Cue::for_pill(app, key, identity, open, busy || pill.working);
    let glyph = if busy || pill.working {
        opencode_ui::widgets::loader().size(12.0).color(p.v2.icon_accent).build(&crate::palette::kit(p))
    } else {
        rune::icon(pill.icon, 14.0).color(icon_color)
    };
    // The cell keeps the glyph (14 pt icon or 12 pt Loader) centred on the shut circle and is
    // trimmed on the label's side so the open pill's gap measures ink to ink. Branching only on
    // `vertical` lets Rune's `Flow::Rtl` mirror `row()`, `pl`/`pr`, and `ml`/`mr` once.
    let trim = if vertical { 7.0 } else { 3.0 };
    let glyph_w = if busy || pill.working { 12.0 } else { 14.0 };
    let pad = (side - glyph_w) / 2.0;
    let cell = row().key("glyph").w(side - trim).h(side).center_y();
    let cell = if vertical { cell.pl(pad) } else { cell.justify_end().pr(pad) };
    let glyph = cell.child(glyph);
    let (gap, end) = if vertical { (2.0, 10.0) } else { (2.0, 5.5) };
    let (opacity_anim, offset_anim) = if reduced {
        (rune::Anim::INSTANT, rune::Anim::INSTANT)
    } else {
        let fade = if open {
            Curve::tween(0.2, Easing::cubic(0.0, 0.0, 0.58, 1.0))
        } else {
            Curve::tween(0.08, Easing::cubic(0.42, 0.0, 1.0, 1.0))
        };
        (fade.into(), Spring::new(if open { OPEN } else { CLOSE }, 0.0).into())
    };
    let label_font = rune::TextStyle::new(11.0, 530.0).lh(16.0);
    let label_font = if pill.working { label_font.features("\"tnum\"") } else { label_font };
    let label = text(pill.label.clone())
        .key("label")
        .font(label_font)
        .color(label_color)
        .opacity(if open { 1.0 } else { 0.0 })
        .opacity_motion(opacity_anim)
        .offset(if open { 0.0 } else { closed_x }, 0.0)
        .offset_motion(offset_anim);
    let label = if vertical { label.ml(gap).mr(end) } else { label.ml(end).mr(gap) };
    let inner = row();
    let inner = if vertical {
        inner.child(glyph).child(label)
    } else {
        inner.justify_end().child(label).child(glyph)
    };
    let mut button = with_prefixed_key("plugin-titlebar-", key, |k| inner.key(k))
        .role("button")
        .label(pill.title.unwrap_or(pill.label))
        .h(side)
        .min_w(side)
        .center_y()
        .radius(side / 2.0)
        .focus_inset(p)
        .fill(if hovered || active { hover_fill } else { rest_fill })
        .clip_rounded(side / 2.0)
        .no_window_drag();
    if pill.popover_backed {
        button = button.expanded(pill.popover_open);
    }
    if !open {
        button = button.w(side);
    }
    if busy {
        button = button.layer_opacity(0.6).disabled(true);
    }
    (button, PillWrap { key, side, vertical, open, ride_trailing, icon_color, cue, spring })
}

#[inline(never)]
fn wrap_pill(p: &Pal, frame: PillWrap, button: El) -> El {
    let PillWrap { key, side, vertical, open, ride_trailing, icon_color, cue, spring } = frame;
    let mut group = with_prefixed_key("plugin-titlebar-wrap-", key, |k| el().key(k))
        .h(side)
        .min_w(side)
        .radius(side / 2.0)
        .fill(p.bg_deep)
        .clip_rounded(side / 2.0)
        .no_window_drag()
        .on_hover_change(move |s: &mut App, inside: bool, tx: &mut Tx| hover(s, key, inside, tx))
        .child(button);
    if !open {
        group = group.w(side);
    }
    let mut wrap = attention::halo(key, side, vertical, cue.ring(side, icon_color), group)
        .motion(spring)
        .motion_intent(MotionIntent::OVERSHOOT);
    if ride_trailing {
        wrap = wrap.ride_trailing();
    }
    if !open {
        wrap = wrap.w(side);
    }
    wrap
}

/// `pill` as a titlebar (`vertical` false) or sidebar footer item; a press runs `press`.
#[inline]
pub fn view(app: &App, p: &Pal, vertical: bool, pill: Pill, press: Option<impl Fn(&mut App, &mut Tx) + 'static>) -> El {
    let key = pill.key;
    let busy = pill.busy;
    let (mut button, frame) = build_button(app, p, vertical, pill);
    if !busy
        && let Some(press) = press
    {
        button = button.on_press(move |s: &mut App, tx: &mut Tx| {
            attention::interact(s, key);
            press(s, tx);
        });
    }
    wrap_pill(p, frame, button)
}
