//! Desktop's v2 controls the provider, model and MCP views share (`@opencode/ui`): `button-v2`,
//! the overlay dialog over its scrim, `Badge`, the loader's status row, provider marks and the
//! MCP status dot.

use rune::{Color, El, Icon, MotionIntent, Shadow, Spring, TextStyle, Transition, col, el, icon, row, text};
use rune_kit::{Badge, Button, ButtonVariant};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal, kit};
use crate::virtual_key::{format_u64, with_prefixed_key};

pub use crate::dialog::DialogSize;

/// Desktop's body copy in its views: 13 on 20 at 440, tracking -0.04.
pub const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
/// 13 on 20 at 530.
pub const BODY_MED: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
/// 13 on 16 at 530 (`line-height-compact`).
pub const LABEL: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);

/// `button-v2` at size normal: 28 tall, 11 in from each side, 6 pt corners. rune-kit's older
/// `Normal` size keeps exactly these metrics; its `ControlSize` ones are AppKit's. Its label sets
/// figures at one width (`button.css:21`, `font-variant-numeric: tabular-nums`), which in Inter moves
/// some letters too (`Check now` 69.375 against 69.281).
#[inline]
pub fn button(label: impl Into<String>, variant: ButtonVariant) -> Button {
    button_inner(label.into(), variant)
}

#[inline(never)]
#[allow(deprecated)]
fn button_inner(label: String, variant: ButtonVariant) -> Button {
    Button::new(label.clone())
        .variant(variant)
        .size(rune_kit::ButtonSize::Normal)
        .label_with(move |font, ink| text(label).key("label").font(font.features("\"tnum\"")).color(ink))
}

/// Desktop's `Loader` (`rune_kit::Loader`) with `essential(true)` so loading indicators keep
/// rotating under reduced motion (`opencode#67976`).
#[inline]
pub fn loader() -> rune_kit::Loader {
    rune_kit::Loader::new().essential(true)
}

/// A disabled control under the pointer: official's `cursor: not-allowed` (`button.css:112-344`,
/// `submit.css:79`, `icon-button.css:74-126`), which Desktop's cursor reset leaves alone
/// (`packages/desktop/src/renderer/styles.css:44`, `:not(:disabled)`). A `loading` button is not
/// one: it keeps the arrow (`button.css:232`). The control takes the pointer so the cursor shows.
pub fn not_allowed(control: El, disabled: bool) -> El {
    if disabled { control.hit().cursor(rune::Cursor::NotAllowed) } else { control }
}

/// Stable layout key for a file card and its lightbox's return flight.
pub fn file_diagram_key(id: u64) -> String {
    let mut buf = [0u8; 20];
    ["file-diagram-", format_u64(id, &mut buf)].concat()
}

/// Keep the drawing mounted while its lightbox is open. A wide diagram scrolls under
/// the column's edges instead of shrinking its labels below the minimum scale.
pub fn diagram_frame(card: El) -> El {
    let scroll = el().key("diagram-scroll").w_full().scroll_x().scroll_edge_fade(16.0).child(card);
    el().w_full().opacity_motion(crate::style::INSTANT).child(scroll)
}

/// Let the gesture arena reject drags and scrolls. Only keyboard and accessibility
/// activation go through `on_press`; a pointer press must not also open the lightbox.
#[inline]
pub fn zoomable<S: 'static>(p: &Pal, card: El, open: impl Fn(&mut S, &mut rune::Tx) + Clone + 'static) -> El {
    let tap = open.clone();
    zoomable_card(p, card)
        .on_gesture_arena(
            |arena| {
                arena.add(rune::TapRecognizer::new());
            },
            move |s: &mut S, out, tx| {
                if matches!(out.output, rune::RecognizerOutput::Tap { .. }) {
                    tap(s, tx);
                }
            },
        )
        .on_press(move |s: &mut S, tx: &mut rune::Tx| {
            if tx.press_point().is_none() {
                open(s, tx);
            }
        })
}

#[inline(never)]
fn zoomable_card(p: &Pal, card: El) -> El {
    card.role("button")
        .focusable(true)
        .focus_default(p)
        .cursor(rune::Cursor::ZoomIn)
}

#[inline]
pub fn badge(p: &Pal, label: impl Into<String>) -> El {
    badge_inner(p, label.into())
}

#[inline(never)]
fn badge_inner(p: &Pal, label: String) -> El {
    // `badge.css:2-13` uses CSS `border: 0.5px` which snaps to 1 device px in layout (`+2 px` width).
    Badge::new(label).build(&kit(p)).border_layout()
}

/// Desktop's `Loader` beside muted words: a sign-in or a check under way.
pub fn status_row(p: &Pal, key: &str, label: &str) -> El {
    row()
        .key(key)
        .role("status")
        .label(label)
        .gap(8.0)
        .center_y()
        .child(crate::style::busy_glyph(&kit(p), 16.0))
        .child(text(label).font(BODY).color(p.muted))
}

/// `opencode-logo.tsx`: OpenCode's mark, which Desktop draws for the `opencode` provider.
pub static OPENCODE_LOGO: Icon = Icon {
    name: "opencode-logo",
    view: 16.0,
    body: r#"<g transform="translate(1.2 1.2) scale(0.85)"><path opacity="0.2" d="M11.1999 12.8H4.79993V6.40002H11.1999V12.8Z" fill="currentColor"/><path d="M11.2 3.2H4.79998V12.8H11.2V3.2ZM14.4 16H1.59998V0H14.4V16Z" fill="currentColor"/></g>"#,
};

/// The dialog's own close cross (`overlays/dialog/dialog.tsx`): a 1 pt stroke corner to corner.
pub static DIALOG_CLOSE: Icon = Icon {
    name: "dialog-close",
    view: 16.0,
    body: r#"<path d="M12.4446 3.55469L3.55566 12.4436M3.55566 3.55469L12.4446 12.4436" stroke="currentColor" stroke-linejoin="round"/>"#,
};

/// A provider's 16 pt mark (`ProviderModelIcon`): OpenCode's logo, the provider's own icon by
/// id (less a `console-` prefix), else Desktop's custom provider mark.
pub fn provider_mark(id: &str, color: Color) -> El {
    if id == "opencode" {
        return icon(&OPENCODE_LOGO, 16.0).color(color);
    }
    if id == "google-ai-plan" {
        return icon(&crate::provider_mark::GOOGLE_AI_PLAN, 16.0).color(color);
    }
    let bare = id.strip_prefix("console-").unwrap_or(id);
    let mark = [id, bare].into_iter().filter(|i| *i != "synthetic").find_map(crate::provider_mark::named);
    match mark {
        Some(m) => icon(m, 16.0).color(color),
        None => icon(&crate::provider_mark::CUSTOM, 16.0),
    }
}

/// `--v2-elevation-overlay` on a dialog surface.
pub fn overlay(p: &Pal, e: El) -> El {
    e.elevate(p.overlay)
}

/// The window a dialog clamps its size to, in zoomed points, clear of phone safe-area insets
/// and any open on-screen keyboard.
#[inline]
pub fn dialog_window<S: 'static>(cx: &rune::Cx<S>, zoom: f32) -> [f32; 2] {
    dialog_window_inner(cx.layout_size("zoom"), zoom)
}

#[inline(never)]
fn dialog_window_inner(layout: Option<[f32; 2]>, zoom: f32) -> [f32; 2] {
    let zoom = zoom.max(0.5);
    let [win_w, win_h] = layout.unwrap_or([1280.0 / zoom, 820.0 / zoom]);
    let [top, right, bottom, left] = crate::style::safe_area();
    let top = top.max(crate::style::dialog_top_inset());
    let bottom = bottom.max(crate::style::keyboard_inset());
    [(win_w - left - right).max(0.0), (win_h - top - bottom).max(0.0)]
}

/// How a dialog's height follows its content (`<Dialog fit anchored>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// The size's height.
    Fixed,
    /// As tall as its content, up to the size's most (`fit`).
    Content,
    /// As tall as its content within the size's height, its top edge kept (`fit anchored`).
    Anchored,
}

/// `card` at preset `size` in a window `win`: its width, and its height or the most it grows to.
pub fn sized(card: El, size: DialogSize, fit: Fit, win: [f32; 2]) -> El {
    let [win_w, win_h] = win;
    let card = card.w(size.width(win_w));
    match fit {
        Fit::Fixed => card.h(size.height(win_h)),
        Fit::Content => card.max_h(size.max_height(win_h, false)),
        Fit::Anchored => card.max_h(size.max_height(win_h, true)),
    }
}

/// `card` at preset `size` in a window `win`, over its scrim (`modal`): centred, or with its top
/// edge kept where it fits its content and is large or anchored.
pub fn sized_modal(key: &str, p: &Pal, size: DialogSize, fit: Fit, win: [f32; 2], card: El) -> Vec<El> {
    let kept = fit == Fit::Anchored || (fit == Fit::Content && size != DialogSize::Normal);
    modal(key, p, sized(card, size, fit, win), kept.then(|| size.top(win[1])))
}

/// Dialog content uses one corner geometry; searchable lists keep their base surface
/// (packages/ui/src/overlays/dialog/dialog.css).
#[derive(Clone, Copy)]
pub enum DialogKind { Form, List }

pub fn dialog_card(p: &Pal, kind: DialogKind) -> El {
    let base = col().role("dialog").radius(12.0).motion(rune::Spring::NONE);
    if crate::glass::is_active() {
        return crate::glass::apply(base, crate::glass::GlassTier::Menu);
    }
    let fill = match kind { DialogKind::Form => p.layer1, DialogKind::List => p.bg_base };
    base.fill(fill).elevate(p.overlay)
}

/// Keep danger buttons quiet at rest, as in packages/ui/src/actions/button/button.css.
/// The semantic red label and neutral elevation stay; only hover adds a danger tint.
pub fn danger_surface(p: &Pal, button: El) -> El {
    let hover = if crate::glass::is_active() { p.danger_bg } else { crate::palette::flat(p.danger_bg, p.layer1) };
    button.fill(p.layer2).hover(hover)
}

/// Desktop's composer submit (`editor.tsx:1483-1497`): `icon-button-v2` in the `submit`
/// variant at `size-7 rounded-md`, as `submit.css` paints it. `bg-icon-button-contrast` under
/// the top-lit `--submit-highlight` (white at 20%, 60% on dark's light fill), ringed and
/// lifted by `--v2-elevation-button-contrast` (`theme.css:358-361,507-510`); hover and press
/// lay `--submit-hover` and `overlay-contrast-pressed` over it. Without anything to send it
/// is disabled: the same button at 40% (`submit.css:74-80`), with no hover.
pub fn submit_button(p: &Pal, live: bool) -> El {
    submit_surface(el().key("submit").role("button").size(28.0, 28.0).radius(6.0).center(), p, live)
}

/// Foreground ink for [`submit_button`] / [`submit_surface`] against `surface`: blends to 40%
/// when disabled, matching `.opacity(0.4)` without allocating an isolated GPU layer.
pub fn submit_ink(p: &Pal, surface: Color, live: bool) -> Color {
    if live {
        p.q.submit_text
    } else if surface.a < 1.0 {
        p.q.submit_text.alpha(0.62)
    } else {
        crate::palette::over(surface, p.q.submit_text, 0.4)
    }
}

/// Button-v2 submit elevation, including the disabled 40% alpha colors, for icon and labelled buttons.
pub fn submit_surface(base: El, p: &Pal, live: bool) -> El {
    let a = if live { 1.0 } else { 0.4 };
    let dim = |c: Color| c.alpha(c.a * a);
    let shadow = |y: f32, blur: f32, spread: f32, color: Color, inset: bool| Shadow { y, blur, spread, color: dim(color), inset, ..Shadow::default() };
    let (white, black) = (Color::WHITE, Color::BLACK);
    // Keep 4 shadows in `[false, false, true, true]` inset order across both modes so light↔dark
    // crossfades never snap slot 2's `inset` flag.
    let elevation = if p.dark {
        [
            shadow(1.0, 2.0, 0.0, black.alpha(0.4), false),
            shadow(0.0, 0.0, 0.5, p.q.submit_ring, false),
            shadow(1.0, 0.0, 0.0, white.alpha(0.3), true),
            shadow(0.0, 0.0, 0.0, Color::TRANSPARENT, true),
        ]
    } else {
        [
            shadow(1.0, 1.5, 0.0, black.alpha(0.2), false),
            shadow(0.0, 0.0, 0.5, p.q.submit_ring, false),
            shadow(1.0, 2.0, 0.0, white.alpha(0.14), true),
            shadow(-1.0, 2.0, 0.0, black.alpha(0.06), true),
        ]
    };
    let b = elevation
        .into_iter()
        .fold(base.fill(dim(p.q.submit)), El::box_shadow)
        .gradient(white.alpha((if p.dark { 0.6 } else { 0.2 }) * a), white.alpha(0.0))
        .motion(Spring::NONE)
        .motion_intent(MotionIntent::CUT);
    if !live {
        // Disabled, so neither clickable nor a Tab stop (`editor.tsx:1548`), under the not-allowed cursor
        // (`packages/ui/src/actions/submit.css:79`; Desktop's cursor reset leaves `:disabled` alone).
        return not_allowed(b.disabled(true).focusable(false), true);
    }
    let (hover, pressed) = if p.dark { (black.alpha(0.08), black.alpha(0.4)) } else { (white.alpha(0.12), white.alpha(0.24)) };
    b.hover(hover).press(pressed).focus_default(p)
}

/// A dialog's scrim and centring layer; the card's modal callback handles outside presses.
pub fn modal(key: &str, p: &Pal, dialog: El, top: Option<f32>) -> Vec<El> {
    let [safe_top, safe_right, safe_bottom, safe_left] = crate::style::safe_area();
    let scrim = with_prefixed_key(key, "-scrim", |k| el().key(k));
    let scrim = if safe_top + safe_right + safe_bottom + safe_left > 0.0 {
        scrim.pin(Some(-safe_left), Some(-safe_top), Some(-safe_right), Some(-safe_bottom))
    } else {
        scrim.absolute(0.0, 0.0).w_full().h_full()
    }
    .fill(p.scrim)
    .transition(crate::dialog::scrim_transition())
    .enter_in_instant();
    let layer = with_prefixed_key(key, "-modal", |k| col().key(k)).items_center().transition(crate::dialog::transition()).enter_in_instant();
    // Presence belongs to the parent: Rune's rides_parent suppresses child presence tracks.
    // Anchored layers hug the card so the scale origin stays at the dialog's centre.
    let top_above_safe = (crate::style::dialog_top_inset() - safe_top).max(0.0);
    let kb_above_safe = (crate::style::keyboard_inset() - safe_bottom).max(0.0);
    let layer = match top {
        Some(t) => layer.w_full().absolute(0.0, top_above_safe + t),
        None if top_above_safe > 0.0 || kb_above_safe > 0.0 => layer
            .pin(
                Some(0.0),
                Some(top_above_safe),
                Some(0.0),
                Some(kb_above_safe),
            )
            .center(),
        None => layer.w_full().absolute(0.0, 0.0).h_full().center(),
    };
    vec![scrim, layer.child(dialog.transition(Transition::none()).escape_band(rune::EscapeBand::MODAL)).raise()]
}

/// MCP and session service status colours, using the active theme's semantic tokens.
pub fn status_ink(p: &Pal, status: &str) -> Color {
    match status {
        "connected" | "active" => p.success,
        "failed" => p.danger,
        "needs_auth" => p.warning,
        _ => p.icon_faint,
    }
}

/// The MCP status dot (`.mcp-status-dot`): filled green, red or amber, a ring when disabled,
/// faint while connecting.
pub fn status_dot(p: &Pal, status: &str) -> El {
    let ink = status_ink(p, status);
    let dot = el().key("mcp-status-dot").size(6.0, 6.0).radius(3.0);
    let dot = if status == "disabled" { dot.border(1.0, ink) } else { dot.fill(ink) };
    el().key("mcp-status").size(16.0, 16.0).center().child(dot)
}
