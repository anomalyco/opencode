//! Complete v1 token resolver matching `packages/ui/src/theme/resolve.ts` so every intermediate
//! v1 CSS variable (such as `--surface-base-hover`) is available to `var(--...)` overrides.

use std::borrow::Cow;
use std::collections::BTreeMap;

use super::color::{
    Rgb, Rgba, Shift, blend, clamp, generate_neutral_alpha_scale, generate_neutral_scale,
    generate_scale, hue_distance, parse_hex_rgb, rgb_to_oklch, shift, srgb_to_linear,
};
use super::resolve::{PaletteColors, TokenMap, TokenVal, put_rgb, put_rgb_owned, put_rgba};
use super::tokens::{V1_AVATAR_DARK, V1_AVATAR_LIGHT};

const WHITE: Rgb = [0xff, 0xff, 0xff];
const BLACK: Rgb = [0x00, 0x00, 0x00];

fn with_alpha(rgb: Rgb, alpha: f64) -> Rgba {
    [rgb[0], rgb[1], rgb[2], (clamp(alpha, 0.0, 1.0) * 255.0).round() as u8]
}

fn on_fill(fill: Rgb) -> Rgb {
    let lum = |rgb: Rgb| {
        0.2126 * srgb_to_linear(f64::from(rgb[0]) / 255.0)
            + 0.7152 * srgb_to_linear(f64::from(rgb[1]) / 255.0)
            + 0.0722 * srgb_to_linear(f64::from(rgb[2]) / 255.0)
    };
    let f = lum(fill);
    let light_ratio = (1.0 + 0.05) / (f + 0.05);
    let dark_ratio = (f + 0.05) / 0.05;
    if light_ratio > dark_ratio { WHITE } else { BLACK }
}

struct V1Scales {
    neutral: [Rgb; 12],
    neutral_alpha: [Rgb; 12],
    primary: [Rgb; 12],
    accent: [Rgb; 12],
    success: [Rgb; 12],
    warning: [Rgb; 12],
    error: [Rgb; 12],
    info: [Rgb; 12],
    interactive: [Rgb; 12],
    amber: [Rgb; 12],
    blue: [Rgb; 12],
    diff_add: [Rgb; 12],
    diff_delete: [Rgb; 12],
}

impl V1Scales {
    fn build(colors: &PaletteColors, dark: bool) -> Self {
        let neutral = generate_neutral_scale(colors.neutral, dark, colors.ink);
        let neutral_alpha = generate_neutral_alpha_scale(&neutral, dark);
        let amber_seed = shift(
            colors.warning,
            if dark { Shift::new(-0.058, 1.14, -16.0) } else { Shift::new(-0.082, 0.94, -22.0) },
        );
        let blue_seed = shift(colors.interactive, Shift::new(0.128, 1.12, -12.0));
        let add_seed = colors.diff_add.unwrap_or_else(|| {
            shift(
                colors.success,
                if dark { Shift::new(-0.18, 0.7, 0.0) } else { Shift::new(0.14, 0.55, 0.0) },
            )
        });
        let del_seed = colors.diff_delete.unwrap_or_else(|| {
            shift(
                colors.error,
                if dark { Shift::new(-0.08, 0.82, 0.0) } else { Shift::new(0.08, 0.7, 0.0) },
            )
        });
        Self {
            neutral,
            neutral_alpha,
            primary: generate_scale(colors.primary, dark),
            accent: generate_scale(colors.accent, dark),
            success: generate_scale(colors.success, dark),
            warning: generate_scale(colors.warning, dark),
            error: generate_scale(colors.error, dark),
            info: generate_scale(colors.info, dark),
            interactive: generate_scale(colors.interactive, dark),
            amber: generate_scale(amber_seed, dark),
            blue: generate_scale(blue_seed, dark),
            diff_add: generate_scale(add_seed, dark),
            diff_delete: generate_scale(del_seed, dark),
        }
    }
}

fn content_color(seed: Rgb, scale: &[Rgb; 12], dark: bool) -> Rgb {
    let value = if dark && rgb_to_oklch(seed).l > 0.84 {
        shift(seed, Shift::new(0.0, 1.18, 0.0))
    } else {
        scale[10]
    };
    shift(value, if dark { Shift::new(0.034, 1.3, 0.0) } else { Shift::new(-0.024, 1.18, 0.0) })
}

fn insert_surfaces(
    tokens: &mut TokenMap<'_>,
    s: &V1Scales,
    colors: &PaletteColors,
    dark: bool,
    alpha_tone: &dyn Fn(Rgb, f64) -> Rgba,
) {
    put_rgb(tokens, "background-base", s.neutral[0]);
    put_rgb(tokens, "background-weak", s.neutral[2]);
    put_rgb(tokens, "background-strong", s.neutral[0]);
    put_rgb(tokens, "background-stronger", if dark { s.neutral[1] } else { [0xfc, 0xfc, 0xfc] });

    for k in ["surface-base", "base", "base2", "base3", "surface-inset-base", "surface-raised-base-hover"] {
        put_rgb(tokens, k, s.neutral_alpha[1]);
    }
    for k in ["surface-base-hover", "surface-base-active", "surface-inset-base-hover", "surface-raised-base-active", "surface-weak"] {
        put_rgb(tokens, k, s.neutral_alpha[2]);
    }
    put_rgba(tokens, "surface-base-interactive-active", with_alpha(s.interactive[2], 0.3));
    let inset_strong = if dark { with_alpha(s.neutral[0], 0.5) } else { with_alpha(s.neutral[3], 0.09) };
    put_rgba(tokens, "surface-inset-strong", inset_strong);
    put_rgba(tokens, "surface-inset-strong-hover", inset_strong);
    put_rgb(tokens, "surface-raised-base", s.neutral_alpha[0]);
    put_rgb(tokens, "surface-float-base", if dark { s.neutral[1] } else { s.neutral[11] });
    put_rgb(tokens, "surface-float-base-hover", if dark { s.neutral[2] } else { s.neutral[10] });
    put_rgb(tokens, "surface-raised-strong", if dark { s.neutral_alpha[3] } else { s.neutral[0] });
    put_rgb(tokens, "surface-raised-strong-hover", if dark { s.neutral_alpha[5] } else { WHITE });
    put_rgb(tokens, "surface-raised-stronger", if dark { s.neutral_alpha[5] } else { WHITE });
    put_rgb(tokens, "surface-raised-stronger-hover", if dark { s.neutral_alpha[6] } else { WHITE });
    put_rgb(tokens, "surface-weaker", s.neutral_alpha[3]);
    put_rgb(tokens, "surface-strong", if dark { s.neutral_alpha[6] } else { WHITE });
    put_rgb(tokens, "surface-raised-stronger-non-alpha", if dark { s.neutral[2] } else { WHITE });

    let (i_base, i_weak) = if dark { (6, 5) } else { (4, 3) };
    put_rgb(tokens, "surface-brand-base", s.primary[8]);
    put_rgb(tokens, "surface-brand-hover", s.primary[9]);
    put_rgb(tokens, "surface-interactive-base", s.interactive[i_base]);
    put_rgb(tokens, "surface-interactive-hover", s.interactive[if dark { 7 } else { 5 }]);
    put_rgb(tokens, "surface-interactive-weak", s.interactive[i_weak]);
    put_rgb(tokens, "surface-interactive-weak-hover", s.interactive[i_base]);
    for (name, scale) in [
        ("success", &s.success),
        ("warning", &s.warning),
        ("critical", &s.error),
        ("info", &s.info),
    ] {
        put_rgb_owned(tokens, format!("surface-{name}-base"), scale[i_base]);
        put_rgb_owned(tokens, format!("surface-{name}-weak"), scale[i_weak]);
        put_rgb_owned(tokens, format!("surface-{name}-strong"), scale[10]);
    }

    put_rgba(
        tokens,
        "surface-diff-unchanged-base",
        if dark { [s.neutral[0][0], s.neutral[0][1], s.neutral[0][2], 255] } else { [255, 255, 255, 0] },
    );
    put_rgb(tokens, "surface-diff-skip-base", if dark { s.neutral_alpha[0] } else { s.neutral[1] });
    let hidden_seed = shift(
        colors.interactive,
        if dark { Shift::new(0.0, 0.55, 0.0) } else { Shift::new(0.08, 0.45, 0.0) },
    );
    let hidden_alphas = if dark {
        [("base", 0.14), ("weak", 0.08), ("weaker", 0.18), ("strong", 0.26), ("stronger", 0.42)]
    } else {
        [("base", 0.12), ("weak", 0.08), ("weaker", 0.16), ("strong", 0.24), ("stronger", 0.36)]
    };
    for (suffix, a) in hidden_alphas {
        tokens.insert(
            Cow::Owned(format!("surface-diff-hidden-{suffix}")),
            TokenVal::Rgba(alpha_tone(hidden_seed, a)),
        );
    }
    put_rgb(tokens, "surface-diff-add-base", s.diff_add[2]);
    put_rgb(tokens, "surface-diff-add-weak", s.diff_add[if dark { 3 } else { 1 }]);
    put_rgb(tokens, "surface-diff-add-weaker", s.diff_add[if dark { 2 } else { 0 }]);
    put_rgb(tokens, "surface-diff-add-strong", s.diff_add[4]);
    put_rgb(tokens, "surface-diff-add-stronger", s.diff_add[if dark { 10 } else { 8 }]);
    put_rgb(tokens, "surface-diff-delete-base", s.diff_delete[2]);
    put_rgb(tokens, "surface-diff-delete-weak", s.diff_delete[if dark { 3 } else { 1 }]);
    put_rgb(tokens, "surface-diff-delete-weaker", s.diff_delete[if dark { 2 } else { 0 }]);
    put_rgb(tokens, "surface-diff-delete-strong", s.diff_delete[if dark { 4 } else { 5 }]);
    put_rgb(tokens, "surface-diff-delete-stronger", s.diff_delete[if dark { 10 } else { 8 }]);

    put_rgb(tokens, "input-base", if dark { s.neutral[1] } else { s.neutral[0] });
    put_rgb(tokens, "input-hover", if dark { s.neutral[2] } else { s.neutral[1] });
    put_rgb(tokens, "input-active", if dark { s.interactive[6] } else { s.interactive[0] });
    put_rgb(tokens, "input-selected", if dark { s.interactive[7] } else { s.interactive[3] });
    put_rgb(tokens, "input-focus", if dark { s.interactive[6] } else { s.interactive[0] });
    put_rgb(tokens, "input-disabled", s.neutral[3]);

    put_rgb(tokens, "button-primary-base", s.neutral[11]);
    put_rgb(tokens, "button-secondary-base", if dark { s.neutral[2] } else { s.neutral[0] });
    put_rgb(tokens, "button-secondary-hover", if dark { s.neutral[3] } else { s.neutral[1] });
    put_rgb(tokens, "button-ghost-hover", s.neutral_alpha[1]);
    put_rgb(tokens, "button-ghost-hover2", s.neutral_alpha[2]);
}

fn insert_borders_and_icons(
    tokens: &mut TokenMap<'_>,
    s: &V1Scales,
    colors: &PaletteColors,
    dark: bool,
    text: (Rgb, Rgb, Rgb),
    border_tone: &dyn Fn(f64, f64) -> Rgba,
) {
    let (text_base, text_weak, text_strong) = text;
    let put_border = |map: &mut TokenMap<'_>, key: &'static str, l: f64, d: f64, idx: usize| {
        if colors.compact {
            put_rgba(map, key, border_tone(l, d));
        } else {
            put_rgb(map, key, s.neutral_alpha[idx]);
        }
    };
    put_border(tokens, "border-base", 0.22, 0.16, 6);
    put_border(tokens, "border-hover", 0.28, 0.2, 7);
    put_border(tokens, "border-active", 0.34, 0.24, 8);
    put_rgba(tokens, "border-selected", with_alpha(s.interactive[8], if dark { 0.9 } else { 0.99 }));
    put_border(tokens, "border-disabled", 0.18, 0.12, 7);
    put_border(tokens, "border-focus", 0.34, 0.24, 8);
    put_border(tokens, "border-weak-base", 0.1, 0.08, if dark { 5 } else { 4 });
    put_border(tokens, "border-strong-base", 0.34, 0.24, if dark { 7 } else { 6 });
    put_border(tokens, "border-strong-hover", 0.4, 0.28, 7);
    put_border(tokens, "border-strong-active", 0.46, 0.32, if dark { 7 } else { 6 });
    put_rgba(tokens, "border-strong-selected", with_alpha(s.interactive[5], 0.6));
    put_border(tokens, "border-strong-disabled", 0.14, 0.1, 5);
    put_border(tokens, "border-strong-focus", 0.46, 0.32, if dark { 7 } else { 6 });
    put_border(tokens, "border-weak-hover", 0.16, 0.12, if dark { 6 } else { 5 });
    put_border(tokens, "border-weak-active", 0.22, 0.16, if dark { 7 } else { 6 });
    put_rgba(tokens, "border-weak-selected", with_alpha(s.interactive[4], if dark { 0.6 } else { 0.5 }));
    put_border(tokens, "border-weak-disabled", 0.08, 0.06, 5);
    put_border(tokens, "border-weak-focus", 0.22, 0.16, if dark { 7 } else { 6 });
    put_border(tokens, "border-weaker-base", 0.06, 0.04, 2);

    put_rgb(tokens, "border-interactive-base", s.interactive[6]);
    put_rgb(tokens, "border-interactive-hover", s.interactive[7]);
    put_rgb(tokens, "border-interactive-active", s.interactive[8]);
    put_rgb(tokens, "border-interactive-selected", s.interactive[8]);
    put_rgb(tokens, "border-interactive-disabled", s.neutral[7]);
    put_rgb(tokens, "border-interactive-focus", s.interactive[8]);
    for (name, scale) in [
        ("success", &s.success),
        ("warning", &s.warning),
        ("critical", &s.error),
        ("info", &s.info),
    ] {
        put_rgb_owned(tokens, format!("border-{name}-base"), scale[6]);
        put_rgb_owned(tokens, format!("border-{name}-hover"), scale[7]);
        put_rgb_owned(tokens, format!("border-{name}-selected"), scale[8]);
    }
    put_rgb(tokens, "border-color", WHITE);

    let compact_light = colors.compact && !dark;
    put_rgb(tokens, "icon-base", if compact_light { text_weak } else { s.neutral[if dark { 9 } else { 8 }] });
    put_rgb(tokens, "icon-hover", if compact_light { text_base } else { s.neutral[10] });
    for k in ["icon-active", "icon-selected", "icon-focus"] {
        put_rgb(tokens, k, if compact_light { text_strong } else { s.neutral[11] });
    }
    put_rgb(tokens, "icon-disabled", s.neutral[if dark { 6 } else { 7 }]);
    put_rgb(tokens, "icon-invert-base", if dark { s.neutral[0] } else { WHITE });
    put_rgb(tokens, "icon-weak-base", s.neutral[if dark { 5 } else { 6 }]);
    put_rgb(tokens, "icon-weak-hover", s.neutral[if dark { 11 } else { 7 }]);
    put_rgb(tokens, "icon-weak-active", s.neutral[8]);
    put_rgb(tokens, "icon-weak-selected", s.neutral[if dark { 8 } else { 9 }]);
    put_rgb(tokens, "icon-weak-disabled", s.neutral[if dark { 3 } else { 5 }]);
    put_rgb(tokens, "icon-weak-focus", s.neutral[8]);
    put_rgb(tokens, "icon-strong-base", s.neutral[11]);
    put_rgb(tokens, "icon-strong-hover", if dark { [0xf6, 0xf3, 0xf3] } else { [0x15, 0x13, 0x13] });
    put_rgb(tokens, "icon-strong-active", if dark { [0xfc, 0xfc, 0xfc] } else { [0x02, 0x02, 0x02] });
    put_rgb(tokens, "icon-strong-selected", if dark { [0xfd, 0xfc, 0xfc] } else { [0x02, 0x02, 0x02] });
    put_rgb(tokens, "icon-strong-disabled", s.neutral[7]);
    put_rgb(tokens, "icon-strong-focus", if dark { [0xfd, 0xfc, 0xfc] } else { [0x02, 0x02, 0x02] });
    put_rgb(tokens, "icon-brand-base", if dark { WHITE } else { s.neutral[11] });
    put_rgb(tokens, "icon-interactive-base", s.interactive[8]);
    for (name, scale, l_base, l_hover) in [
        ("success", &s.success, 6usize, 9usize),
        ("warning", &s.amber, 6, 9),
        ("critical", &s.error, 9, 9),
        ("info", &s.info, 6, 7),
    ] {
        put_rgb_owned(tokens, format!("icon-{name}-base"), scale[if dark { 8 } else { l_base }]);
        put_rgb_owned(tokens, format!("icon-{name}-hover"), scale[if dark { 9 } else { l_hover }]);
        put_rgb_owned(tokens, format!("icon-{name}-active"), scale[10]);
    }
    let i_base = if dark { 6 } else { 4 };
    let (brand_b, brand_h) = (on_fill(s.primary[8]), on_fill(s.primary[9]));
    put_rgb(tokens, "icon-on-brand-base", brand_b);
    put_rgb(tokens, "icon-on-brand-hover", brand_h);
    put_rgb(tokens, "icon-on-brand-selected", brand_h);
    put_rgb(tokens, "icon-on-interactive-base", on_fill(s.interactive[i_base]));
    put_rgb(tokens, "icon-agent-plan-base", s.info[8]);
    put_rgb(tokens, "icon-agent-docs-base", s.amber[8]);
    put_rgb(tokens, "icon-agent-ask-base", s.blue[8]);
    put_rgb(tokens, "icon-agent-build-base", s.interactive[if dark { 10 } else { 8 }]);
    for (name, scale) in [
        ("success", &s.success),
        ("warning", &s.warning),
        ("critical", &s.error),
        ("info", &s.info),
    ] {
        put_rgb_owned(tokens, format!("icon-on-{name}-base"), on_fill(scale[i_base]));
        let on_s = on_fill(scale[10]);
        put_rgb_owned(tokens, format!("icon-on-{name}-hover"), on_s);
        put_rgb_owned(tokens, format!("icon-on-{name}-selected"), on_s);
    }
    put_rgb(tokens, "icon-diff-add-base", s.diff_add[10]);
    put_rgb(tokens, "icon-diff-add-hover", s.diff_add[if dark { 9 } else { 11 }]);
    put_rgb(tokens, "icon-diff-add-active", s.diff_add[if dark { 10 } else { 11 }]);
    put_rgb(tokens, "icon-diff-delete-base", s.diff_delete[9]);
    put_rgb(tokens, "icon-diff-delete-hover", s.diff_delete[10]);
    let modified = if colors.compact
        && hue_distance(rgb_to_oklch(colors.warning).h, rgb_to_oklch(colors.diff_delete.unwrap_or(colors.error)).h) >= 48.0
    {
        content_color(colors.warning, &s.warning, dark)
    } else if dark {
        [0xff, 0xba, 0x92]
    } else {
        [0xff, 0x8c, 0x00]
    };
    put_rgb(tokens, "icon-diff-modified-base", modified);
}

fn insert_syntax_and_markdown(
    tokens: &mut TokenMap<'_>,
    s: &V1Scales,
    colors: &PaletteColors,
    dark: bool,
    text_base: Rgb,
    border_base: Rgba,
) {
    put_rgb(tokens, "syntax-success", s.success[10]);
    put_rgb(tokens, "syntax-warning", s.amber[10]);
    put_rgb(tokens, "syntax-critical", s.error[10]);
    put_rgb(tokens, "syntax-diff-add", s.diff_add[10]);
    put_rgb(tokens, "syntax-diff-delete", s.diff_delete[10]);
    put_rgb(tokens, "syntax-diff-unknown", [0xff, 0x00, 0x00]);
    put_rgba(tokens, "markdown-horizontal-rule", border_base);
    let mut put_str = |k: &'static str, v: &'static str| {
        tokens.insert(Cow::Borrowed(k), TokenVal::Css(Cow::Borrowed(v)));
    };
    put_str("syntax-comment", "var(--text-weak)");
    put_str("syntax-regexp", "var(--text-base)");
    put_str("syntax-operator", if dark { "var(--text-weak)" } else { "var(--text-base)" });
    put_str("syntax-punctuation", if dark { "var(--text-weak)" } else { "var(--text-base)" });
    put_str("syntax-variable", "var(--text-strong)");
    put_str("syntax-object", "var(--text-strong)");
    if colors.compact {
        let c_pri = content_color(colors.primary, &s.primary, dark);
        let c_acc = content_color(colors.accent, &s.accent, dark);
        let c_suc = content_color(colors.success, &s.success, dark);
        let c_wrn = content_color(colors.warning, &s.warning, dark);
        let c_inf = content_color(colors.info, &s.info, dark);
        let c_int = content_color(colors.interactive, &s.interactive, dark);
        put_rgb(tokens, "syntax-string", c_suc);
        put_rgb(tokens, "syntax-keyword", c_acc);
        put_rgb(tokens, "syntax-primitive", c_pri);
        put_rgb(tokens, "syntax-property", c_inf);
        put_rgb(tokens, "syntax-type", c_wrn);
        put_rgb(tokens, "syntax-constant", c_acc);
        put_rgb(tokens, "syntax-info", c_inf);
        put_rgb(tokens, "markdown-heading", c_pri);
        put_rgb(tokens, "markdown-text", text_base);
        put_rgb(tokens, "markdown-link", c_int);
        put_rgb(tokens, "markdown-link-text", c_inf);
        put_rgb(tokens, "markdown-code", c_suc);
        put_rgb(tokens, "markdown-block-quote", c_wrn);
        put_rgb(tokens, "markdown-emph", c_wrn);
        put_rgb(tokens, "markdown-strong", c_acc);
        put_rgb(tokens, "markdown-list-item", c_int);
        put_rgb(tokens, "markdown-list-enumeration", c_inf);
        put_rgb(tokens, "markdown-image", c_int);
        put_rgb(tokens, "markdown-image-text", c_inf);
        put_rgb(tokens, "markdown-code-block", text_base);
    } else {
        put_str("syntax-string", if dark { "#00ceb9" } else { "#006656" });
        put_str("syntax-keyword", "var(--text-weak)");
        put_str("syntax-primitive", if dark { "#ffba92" } else { "#fb4804" });
        put_str("syntax-property", if dark { "#ff9ae2" } else { "#ed6dc8" });
        put_str("syntax-type", if dark { "#ecf58c" } else { "#596600" });
        put_str("syntax-constant", if dark { "#93e9f6" } else { "#007b80" });
        put_str("syntax-info", if dark { "#93e9f6" } else { "#0092a8" });
        put_str("markdown-heading", if dark { "#9d7cd8" } else { "#d68c27" });
        put_str("markdown-text", if dark { "#eeeeee" } else { "#1a1a1a" });
        put_str("markdown-link", if dark { "#fab283" } else { "#3b7dd8" });
        put_str("markdown-link-text", if dark { "#56b6c2" } else { "#318795" });
        put_str("markdown-code", if dark { "#7fd88f" } else { "#3d9a57" });
        put_str("markdown-block-quote", if dark { "#e5c07b" } else { "#b0851f" });
        put_str("markdown-emph", if dark { "#e5c07b" } else { "#b0851f" });
        put_str("markdown-strong", if dark { "#f5a742" } else { "#d68c27" });
        put_str("markdown-horizontal-rule", if dark { "#808080" } else { "#8a8a8a" });
        put_str("markdown-list-item", if dark { "#fab283" } else { "#3b7dd8" });
        put_str("markdown-list-enumeration", if dark { "#56b6c2" } else { "#318795" });
        put_str("markdown-image", if dark { "#fab283" } else { "#3b7dd8" });
        put_str("markdown-image-text", if dark { "#56b6c2" } else { "#318795" });
        put_str("markdown-code-block", if dark { "#eeeeee" } else { "#1a1a1a" });
    }
}

pub(super) fn insert_v1<'a>(
    tokens: &mut TokenMap<'a>,
    colors: &PaletteColors,
    overrides: &'a BTreeMap<String, String>,
    dark: bool,
) {
    let s = V1Scales::build(colors, dark);
    let ink = colors.ink.unwrap_or(colors.neutral);
    let bg_override = overrides.get("background-base").map(String::as_str);
    let bg_hex = bg_override.filter(|v| v.starts_with('#')).and_then(parse_hex_rgb);
    let overlay = bg_override.is_some_and(|v| !v.is_empty()) && bg_hex.is_none();
    let background = bg_hex.unwrap_or(s.neutral[0]);
    let alpha_tone = |color: Rgb, alpha: f64| -> Rgba {
        if overlay {
            with_alpha(color, alpha)
        } else {
            let b = blend(color, background, alpha);
            [b[0], b[1], b[2], 255]
        }
    };
    let border_tone = |light_a: f64, dark_a: f64| -> Rgba {
        let a = if dark {
            (dark_a + 0.024 + if colors.compact { 0.08 } else { 0.0 }).min(1.0)
        } else {
            (light_a + 0.024).min(1.0)
        };
        alpha_tone(ink, a)
    };

    insert_surfaces(tokens, &s, colors, dark, &alpha_tone);

    let (text_base, text_weak, text_weaker, text_strong) = if colors.compact {
        let tint = rgb_to_oklch(ink);
        let body = shift(
            ink,
            Shift::new(
                if dark { (0.88 - tint.l).max(0.0) * 0.4 } else { -(tint.l - 0.18).max(0.0) * 0.24 },
                if dark { 1.04 } else { 1.02 },
                0.0,
            ),
        );
        let weak = shift(body, Shift::new(if dark { -0.11 } else { 0.11 }, 0.9, 0.0));
        let weaker = shift(
            body,
            Shift::new(if dark { -0.2 } else { 0.21 }, if dark { 0.78 } else { 0.72 }, 0.0),
        );
        let strong = if dark { blend(WHITE, body, 0.9) } else { shift(body, Shift::new(-0.07, 1.04, 0.0)) };
        (body, weak, weaker, strong)
    } else {
        (s.neutral[10], s.neutral[8], s.neutral[7], s.neutral[11])
    };
    put_rgb(tokens, "text-base", text_base);
    put_rgb(tokens, "text-weak", text_weak);
    put_rgb(tokens, "text-weaker", text_weaker);
    put_rgb(tokens, "text-strong", text_strong);
    put_rgb(tokens, "text-invert-base", if dark { s.neutral[10] } else { s.neutral[1] });
    put_rgb(tokens, "text-invert-weak", if dark { s.neutral[8] } else { s.neutral[2] });
    put_rgb(tokens, "text-invert-weaker", if dark { s.neutral[7] } else { s.neutral[3] });
    put_rgb(tokens, "text-invert-strong", if dark { s.neutral[11] } else { s.neutral[0] });
    put_rgb(tokens, "text-interactive-base", s.interactive[if dark { 10 } else { 9 }]);
    let i_base = if dark { 6 } else { 4 };
    let on_brand = on_fill(s.primary[8]);
    let on_inter = on_fill(s.interactive[i_base]);
    for k in ["text-on-brand-base", "text-on-brand-weak", "text-on-brand-weaker"] {
        put_rgb(tokens, k, on_brand);
    }
    put_rgb(tokens, "text-on-brand-strong", on_fill(s.primary[9]));
    put_rgb(tokens, "text-on-interactive-base", on_inter);
    put_rgb(tokens, "text-on-interactive-weak", on_inter);
    for (name, scale) in [
        ("success", &s.success),
        ("warning", &s.warning),
        ("critical", &s.error),
        ("info", &s.info),
    ] {
        let on_b = on_fill(scale[i_base]);
        put_rgb_owned(tokens, format!("text-on-{name}-base"), on_b);
        put_rgb_owned(tokens, format!("text-on-{name}-weak"), on_b);
        put_rgb_owned(tokens, format!("text-on-{name}-strong"), on_fill(scale[10]));
    }
    put_rgb(tokens, "text-diff-add-base", s.diff_add[10]);
    put_rgb(tokens, "text-diff-delete-base", s.diff_delete[9]);
    put_rgb(tokens, "text-diff-delete-strong", s.diff_delete[11]);
    put_rgb(tokens, "text-diff-add-strong", s.diff_add[if dark { 7 } else { 11 }]);

    insert_borders_and_icons(tokens, &s, colors, dark, (text_base, text_weak, text_strong), &border_tone);
    let border_base = if colors.compact {
        border_tone(0.22, 0.16)
    } else {
        [s.neutral_alpha[6][0], s.neutral_alpha[6][1], s.neutral_alpha[6][2], 255]
    };
    insert_syntax_and_markdown(tokens, &s, colors, dark, text_base, border_base);
    for &(k, v) in if dark { V1_AVATAR_DARK } else { V1_AVATAR_LIGHT } {
        tokens.insert(Cow::Borrowed(k), TokenVal::Css(Cow::Borrowed(v)));
    }

    for (k, v) in overrides {
        tokens.insert(Cow::Borrowed(k.as_str()), TokenVal::Css(Cow::Borrowed(v.as_str())));
    }
    if colors.compact && let Some(weak) = overrides.get("text-weak") && !overrides.contains_key("text-weaker") {
        if let Some(rgb) = weak.starts_with('#').then(|| parse_hex_rgb(weak)).flatten() {
            put_rgb(tokens, "text-weaker", shift(rgb, Shift::new(if dark { -0.12 } else { 0.12 }, 0.75, 0.0)));
        } else {
            tokens.insert(Cow::Borrowed("text-weaker"), TokenVal::Css(Cow::Borrowed(weak.as_str())));
        }
    }
    if colors.compact && let Some(base) = tokens.get("text-base").cloned() {
        if !overrides.contains_key("markdown-text") {
            tokens.insert(Cow::Borrowed("markdown-text"), base.clone());
        }
        if !overrides.contains_key("markdown-code-block") {
            tokens.insert(Cow::Borrowed("markdown-code-block"), base);
        }
    }
    if !overrides.contains_key("text-stronger") && let Some(strong) = tokens.get("text-strong").cloned() {
        tokens.insert(Cow::Borrowed("text-stronger"), strong);
    }
}