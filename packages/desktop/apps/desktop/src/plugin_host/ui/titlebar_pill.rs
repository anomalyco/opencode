//! A titlebar item's pill (Desktop's `TitlebarItemButton`, `titlebar-items.tsx`,
//! `titlebar-items.css`): a round blue-tinted pill over `bg-deep` holding its icon, which snaps open
//! and shut on hover or focus to show its label (11/16 at 530). In the titlebar it is 20 across with
//! the label before the icon; in the sidebar's footer (`vertical`) 28 across with the label after it.

use opencode_ui::focus::FocusExt;
use rune::{El, Spring, Tx, el, row, text};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::{Overlay, PluginHost};

/// Desktop's default titlebar item icon: a download arrow (`titlebar-items.tsx`).
pub static DOWNLOAD: rune::Icon = rune::Icon { name: "titlebar-download", view: 14.0, body: r#"<path d="M7 11V3M3.5 7.63128L7 11L10.5 7.63128" stroke="currentColor" fill="none"/>"# };

/// What a pill shows: its plugin's `show()` answer and popover state.
pub struct Pill {
    pub key: &'static str,
    pub label: String,
    pub title: Option<String>,
    pub icon: &'static rune::Icon,
    pub busy: bool,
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

fn key_owned_by(key: &str, plugin: &str) -> bool {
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

/// Drops remembered popover-backed titlebar keys for `plugin` on stop or reload.
pub(crate) fn clear_plugin(app: &mut App, plugin: &str) {
    app.plugins.titlebar_popovers.retain(|k| !key_owned_by(k, plugin));
}

/// `color-mix(in srgb, a n%, b)` for opaque `a` and `b`.
fn mix_srgb(a: rune::Color, b: rune::Color, n: f32) -> rune::Color {
    use rune::color::{srgb_decode, srgb_encode};
    let m = |x: f32, y: f32| srgb_decode(srgb_encode(x) * n + srgb_encode(y) * (1.0 - n));
    rune::Color { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b), a: a.a * n + b.a * (1.0 - n) }
}

/// The pointer entered (`inside`) or left pill `key`: snaps open or shut at once.
pub fn hover(s: &mut App, key: &'static str, inside: bool, tx: &mut Tx) {
    let now = inside.then_some(key);
    if s.plugins.titlebar_hover == now || !(inside || s.plugins.titlebar_hover == Some(key)) {
        return tx.live_only();
    }
    s.plugins.titlebar_hover = now;
    tx.instant();
}

/// `pill` as a titlebar (`vertical` false) or sidebar footer item; a press runs `press`.
pub fn view(app: &App, p: &Pal, vertical: bool, pill: Pill, press: Option<impl Fn(&mut App, &mut Tx) + 'static>) -> El {
    let light_blue = (!p.dark).then(|| session_view::palette::token(false, "blue-700").unwrap_or(p.accent));
    let icon_color = light_blue.unwrap_or(p.v2.icon_accent);
    let label_color = light_blue.unwrap_or_else(|| session_view::palette::token(true, "text-text-accent").unwrap_or(p.accent));
    let tint = if p.dark { p.v2.icon_accent } else { p.bg_accent };
    let rest_fill = mix_srgb(tint, p.bg_deep, if p.dark { 0.20 } else { 0.10 });
    let hover_fill = mix_srgb(tint, p.bg_deep, if p.dark { 0.25 } else { 0.14 });
    let key = pill.key;
    // Read untracked so unrelated `app.plugins` mutations never subscribe the enclosing titlebar
    // or sidebar region; `titlebar_surfaces_version` / `sidebar_surfaces_version` already hash
    // `titlebar_hover`, `titlebar_focus`, `titlebar_popovers`, and the open popover owner for the
    // active bar.
    let plugins = rune::Tracked::untracked(&app.plugins);
    let hovered = plugins.titlebar_hover == Some(key);
    let active = pill.popover_open || pill.pressed;
    // Popover-backed pills follow hover and open state so returning focus on dismissal keeps the
    // keyboard focus ring (`focus_inset`) without expanding the closed pill.
    let focused = !pill.popover_backed && plugins.titlebar_focus.as_deref() == Some(key);
    let open = hovered || active || focused;
    let side = if vertical { 28.0 } else { 20.0 };
    let busy = pill.busy;
    let glyph = if busy {
        rune_kit::Loader::new().size(12.0).color(p.v2.icon_accent).build(crate::palette::kit(p))
    } else {
        rune::icon(pill.icon, 14.0).color(icon_color)
    };
    let glyph = row().size(side, side).center().child(glyph);
    let label = open.then(|| {
        let l = text(pill.label.clone())
            .font(rune::TextStyle::new(11.0, 530.0).lh(16.0))
            .color(label_color)
            .transition(rune::Transition::none());
        if vertical { l.ml(1.0).mr(16.0) } else { l.ml(8.0).mr(1.0) }
    });
    let inner = if vertical { row().child(glyph).children(label) } else { row().justify_end().children(label).child(glyph) };
    let mut button = inner
        .key(format!("plugin-titlebar-{key}"))
        .role("button")
        .label(pill.title.unwrap_or(pill.label))
        .h(side)
        .min_w(side)
        .center_y()
        .radius(side / 2.0)
        .focus_inset(p)
        .fill(if hovered || active { hover_fill } else { rest_fill })
        .motion(Spring::NONE)
        .clip_rounded(side / 2.0)
        .no_window_drag();
    if pill.popover_backed {
        button = button.expanded(pill.popover_open);
    }
    if busy {
        button = button.layer_opacity(0.6).disabled(true);
    } else if let Some(press) = press {
        button = button.on_press_tx(press);
    }
    el()
        .key(format!("plugin-titlebar-wrap-{key}"))
        .h(side)
        .min_w(side)
        .radius(side / 2.0)
        .fill(p.bg_deep)
        .clip_rounded(side / 2.0)
        .no_window_drag()
        .motion(Spring::NONE)
        .on_hover_change(move |s: &mut App, inside: bool, tx: &mut Tx| hover(s, key, inside, tx))
        .child(button)
}
