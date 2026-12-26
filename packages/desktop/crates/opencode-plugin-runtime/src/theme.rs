#![forbid(unsafe_code)]
//! Contract semantic color tokens and elevation shadows mapped onto `opencode-ui`'s palette.

mod color;
mod resolve;
mod tokens;
mod v1;

#[cfg(target_arch = "wasm32")]
use std::cell::Cell;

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

#[cfg(target_arch = "wasm32")]
type ResolveVariantFn =
    fn(&opencode_plugin_spec::ThemeVariant, bool) -> serde_json::Map<String, serde_json::Value>;

#[cfg(target_arch = "wasm32")]
thread_local! {
    static RESOLVE_HOOK: Cell<Option<ResolveVariantFn>> = const { Cell::new(None) };
}

/// Installs the deferred `theme::{resolve, v1, color, tokens}` hook on `wasm32` (idempotent).
///
/// Gated strictly on `target_arch = "wasm32"` because this crate has no `build.rs` check-cfg for
/// split web builds. `opencode-desktop` calls this inside the lazy `theme_catalog` split chunk on
/// split web builds, and synchronously before first variant resolution on unsplit web builds.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
#[inline(never)]
pub fn install_resolve_hook() {
    if RESOLVE_HOOK.get().is_none() {
        RESOLVE_HOOK.set(Some(resolve_theme_variant_impl));
    }
}

/// Returns `true` once [`install_resolve_hook`] has installed the `wasm32` variant resolver.
#[cfg(target_arch = "wasm32")]
pub fn is_resolve_ready() -> bool {
    RESOLVE_HOOK.get().is_some()
}

/// Resolves a custom or plugin `ThemeVariant` (`seeds`, `palette`, `overrides`, `v2Overrides`)
/// into OpenCode theme tokens suitable for `opencode_ui::themes::register`, matching
/// `packages/ui/src/theme/{resolve,v2/resolve}.ts` and `apps/desktop/tools/themes.ts`.
///
/// On `wasm32`, returns an empty map until `install_resolve_hook` has run; split web callers
/// should check `is_resolve_ready` first and defer resolution until `theme_catalog` loads.
pub fn resolve_theme_variant(
    variant: &opencode_plugin_spec::ThemeVariant,
    dark: bool,
) -> serde_json::Map<String, serde_json::Value> {
    #[cfg(target_arch = "wasm32")]
    {
        RESOLVE_HOOK.get().map_or_else(serde_json::Map::new, |hook| hook(variant, dark))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        resolve_theme_variant_impl(variant, dark)
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn resolve_theme_variant_impl(
    variant: &opencode_plugin_spec::ThemeVariant,
    dark: bool,
) -> serde_json::Map<String, serde_json::Value> {
    let colors = if let Some(p) = &variant.palette {
        resolve::parse_colors(&resolve::RawColors {
            compact: true,
            neutral: &p.neutral,
            ink: Some(&p.ink),
            primary: &p.primary,
            accent: p.accent.as_deref(),
            success: &p.success,
            warning: &p.warning,
            error: &p.error,
            info: &p.info,
            interactive: p.interactive.as_deref(),
            diff_add: p.diff_add.as_deref(),
            diff_delete: p.diff_delete.as_deref(),
        })
    } else if let Some(s) = &variant.seeds {
        resolve::parse_colors(&resolve::RawColors {
            compact: false,
            neutral: &s.neutral,
            ink: None,
            primary: &s.primary,
            accent: None,
            success: &s.success,
            warning: &s.warning,
            error: &s.error,
            info: &s.info,
            interactive: Some(&s.interactive),
            diff_add: Some(&s.diff_add),
            diff_delete: Some(&s.diff_delete),
        })
    } else {
        None
    };
    let pairs = resolve::resolve_pairs(
        colors,
        variant.overrides.as_ref(),
        variant.v2_overrides.as_ref(),
        dark,
    );
    let mut out = serde_json::Map::with_capacity(pairs.len());
    for (k, v) in pairs {
        out.insert(k, serde_json::Value::String(v));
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
