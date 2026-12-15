//! Contract semantic color tokens and elevation shadows mapped onto `opencode-ui`'s palette.

use opencode_ui::palette::{pal, token};
use rune::Color;

/// Decodes straight-alpha 8-bit sRGB channels into a linear [`rune::Color`].
pub fn srgb_rgba8([r, g, b, a]: [u8; 4]) -> Color {
    Color {
        r: rune::color::srgb_decode(f32::from(r) / 255.0),
        g: rune::color::srgb_decode(f32::from(g) / 255.0),
        b: rune::color::srgb_decode(f32::from(b) / 255.0),
        a: f32::from(a) / 255.0,
    }
}

/// The contract's semantic tokens, as this app paints them (and `text`, `selected`, the names
/// rune-psychoscript itself asks for: the default text and a selected row's fill). The text scale is
/// Desktop's: `text-strong` .. `text-weaker` its `text-*` tokens (what plugin views such as
/// the Context tab draw with), `text-muted` and `text-faint` its chrome's `text-text-*`.
pub fn palette(name: &str, dark: bool) -> Option<Color> {
    let p = pal(dark);
    let desktop = |tok: &str, fallback: Color| token(dark, tok).unwrap_or(fallback);
    Some(match name {
        "bg-base" => p.bg_base,
        "bg-weak" => p.bg_deep,
        "bg-strong" => p.layer2,
        "surface-1" => p.layer1,
        "surface-2" => p.layer2,
        "surface-3" => p.layer3,
        "surface-4" => p.q.layer4,
        "surface-hover" => p.hover,
        "surface-press" => p.pressed,
        "surface-selected" | "selected" => p.row_active,
        "surface-inverse" => p.v2.bg_inverse,
        "text-strong" | "text" => desktop("text-strong", p.text),
        "text-base" => desktop("text-base", p.muted),
        "text-weak" => desktop("text-weak", p.faint),
        "text-weaker" => desktop("text-weaker", p.icon_faint),
        "text-chrome" => p.text,
        "text-muted" => p.muted,
        "text-faint" => p.faint,
        "text-on-accent" | "icon-on-accent" => p.on_fill,
        "text-interactive" => p.accent,
        "icon-strong" => p.text,
        "icon-base" => p.icon,
        "icon-weak" => p.icon_muted,
        "icon-weaker" => p.icon_faint,
        "border-strong" => p.q.border_strong,
        "border-base" => p.border,
        "border-weak" => p.border_muted,
        "border-focus" => p.v2.border_focus,
        "accent" => p.bg_accent,
        "accent-hover" => p.v2.icon_accent_hover,
        "accent-subtle" => p.selection,
        "status-success" => p.success,
        "status-warning" => p.warning,
        "status-danger" => p.danger,
        "status-info" => p.info,
        "status-success-bg" => p.v2.success.bg,
        "status-warning-bg" => p.v2.warning.bg,
        "status-danger-bg" => p.v2.danger.bg,
        "status-info-bg" => p.v2.info.bg,
        "status-danger-strong" => {
            if dark { p.v2.danger.fg } else { token(false, "red-900").unwrap_or(p.v2.danger.fg) }
        }
        "avatar-orange" => p.avatars[0].0,
        "avatar-yellow" => p.avatars[1].0,
        "avatar-cyan" => p.avatars[2].0,
        "avatar-green" => p.avatars[3].0,
        "avatar-red" => p.avatars[4].0,
        "avatar-pink" => p.avatars[5].0,
        "avatar-blue" => p.avatars[6].0,
        "avatar-purple" => p.avatars[7].0,
        "avatar-text" => p.avatar_fg,
        // `site-icon`'s inset ring: `alpha-dark-12` in both schemes.
        "avatar-ring" => desktop("alpha-dark-12", p.border),
        "markdown-heading" => desktop("markdown-heading", desktop("text-strong", p.text)),
        "markdown-strong" => desktop("markdown-strong", desktop("text-strong", p.text)),
        "markdown-emph" => desktop("markdown-emph", desktop("text-base", p.muted)),
        "markdown-quote" => desktop("markdown-quote", desktop("text-weak", p.faint)),
        "markdown-code" => desktop("markdown-code", p.accent),
        _ => return None,
    })
}

/// Resolves a plugin `ThemeVariant` (`seeds`, `palette`, `overrides`, `v2Overrides`) into
/// OpenCode theme tokens suitable for `opencode_ui::themes::register`.
pub fn resolve_theme_variant(
    variant: &opencode_plugin_spec::ThemeVariant,
    dark: bool,
) -> serde_json::Map<String, serde_json::Value> {
    use serde_json::{Map, Value};
    let mut out = Map::new();
    let mut put = |k: &str, v: &str| {
        if rune::color::hex(v).is_some() {
            out.insert(k.to_owned(), Value::String(v.to_owned()));
        }
    };
    let mix = |a: &str, b: &str, t: f32| -> Option<String> {
        let ca = rune::color::hex(a)?.to_oklab();
        let cb = rune::color::hex(b)?.to_oklab();
        let c = Color::from_oklab([
            ca[0] + (cb[0] - ca[0]) * t,
            ca[1] + (cb[1] - ca[1]) * t,
            ca[2] + (cb[2] - ca[2]) * t,
            ca[3] + (cb[3] - ca[3]) * t,
        ]);
        Some(c.hex())
    };

    if let Some(seeds) = &variant.seeds {
        let surface_step = if dark { "#ffffff" } else { "#000000" };
        put("background-bg-base", &seeds.neutral);
        if let Some(deep) = mix(&seeds.neutral, "#000000", if dark { 0.25 } else { 0.04 }) {
            put("background-bg-deep", &deep);
        }
        if let Some(l1) = mix(&seeds.neutral, surface_step, if dark { 0.04 } else { 0.03 }) {
            put("background-bg-layer-01", &l1);
        }
        if let Some(l2) = mix(&seeds.neutral, surface_step, if dark { 0.08 } else { 0.06 }) {
            put("background-bg-layer-02", &l2);
        }
        if let Some(l3) = mix(&seeds.neutral, surface_step, if dark { 0.12 } else { 0.10 }) {
            put("background-bg-layer-03", &l3);
        }
        put("background-bg-accent", &seeds.primary);
        put("icon-icon-accent", &seeds.primary);
        put("border-border-focus", &seeds.primary);
        put("text-text-accent", &seeds.interactive);
        put("icon-interactive-base", &seeds.interactive);
        put("state-fg-success", &seeds.success);
        put("state-border-success", &seeds.success);
        put("state-fg-warning", &seeds.warning);
        put("state-border-warning", &seeds.warning);
        put("state-fg-danger", &seeds.error);
        put("state-border-danger", &seeds.error);
        put("state-fg-info", &seeds.info);
        put("state-border-info", &seeds.info);
        put("syntax-diff-add", &seeds.diff_add);
        put("syntax-diff-delete", &seeds.diff_delete);
    }

    if let Some(pal) = &variant.palette {
        let surface_step = if dark { "#ffffff" } else { "#000000" };
        put("background-bg-base", &pal.neutral);
        if let Some(deep) = mix(&pal.neutral, "#000000", if dark { 0.25 } else { 0.04 }) {
            put("background-bg-deep", &deep);
        }
        if let Some(l1) = mix(&pal.neutral, surface_step, if dark { 0.04 } else { 0.03 }) {
            put("background-bg-layer-01", &l1);
        }
        if let Some(l2) = mix(&pal.neutral, surface_step, if dark { 0.08 } else { 0.06 }) {
            put("background-bg-layer-02", &l2);
        }
        if let Some(l3) = mix(&pal.neutral, surface_step, if dark { 0.12 } else { 0.10 }) {
            put("background-bg-layer-03", &l3);
        }
        put("text-text-base", &pal.ink);
        put("text-strong", &pal.ink);
        put("text-stronger", &pal.ink);
        put("icon-icon-base", &pal.ink);
        if let Some(muted) = mix(&pal.ink, &pal.neutral, 0.35) {
            put("text-text-muted", &muted);
            put("text-base", &muted);
            put("icon-icon-muted", &muted);
        }
        if let Some(faint) = mix(&pal.ink, &pal.neutral, 0.58) {
            put("text-text-faint", &faint);
            put("text-weak", &faint);
            put("icon-icon-faint", &faint);
        }
        let accent = pal.accent.as_deref().unwrap_or(&pal.primary);
        let interactive = pal.interactive.as_deref().unwrap_or(accent);
        put("background-bg-accent", accent);
        put("icon-icon-accent", accent);
        put("border-border-focus", accent);
        put("text-text-accent", interactive);
        put("icon-interactive-base", interactive);
        put("state-fg-success", &pal.success);
        put("state-border-success", &pal.success);
        put("state-fg-warning", &pal.warning);
        put("state-border-warning", &pal.warning);
        put("state-fg-danger", &pal.error);
        put("state-border-danger", &pal.error);
        put("state-fg-info", &pal.info);
        put("state-border-info", &pal.info);
        if let Some(add) = &pal.diff_add {
            put("syntax-diff-add", add);
        }
        if let Some(del) = &pal.diff_delete {
            put("syntax-diff-delete", del);
        }
    }

    if let Some(overrides) = &variant.overrides {
        for (k, v) in overrides {
            let key = k.strip_prefix("--").unwrap_or(k);
            put(key, v);
        }
    }
    if let Some(v2) = &variant.v2_overrides {
        for (k, v) in v2 {
            let key = k
                .strip_prefix("--v2-")
                .or_else(|| k.strip_prefix("--"))
                .unwrap_or(k);
            put(key, v);
        }
    }
    out
}

/// The contract's elevation shadow presets (`raised`, `floating`, `overlay`).
///
/// `Pal` stores elevations back-to-front (`[far, near, ring, top]`), while `rune-psychoscript`
/// expects CSS front-to-back order and reverses the slice when applying `El::box_shadow`.
pub fn shadows(name: &str, dark: bool) -> Option<Vec<rune::Shadow>> {
    let p = pal(dark);
    let preset = match name {
        "raised" => p.raised,
        "floating" => p.floating,
        "overlay" => p.overlay,
        _ => return None,
    };
    Some(preset.into_iter().rev().collect())
}
