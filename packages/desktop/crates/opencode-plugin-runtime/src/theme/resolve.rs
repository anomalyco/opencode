//! Full v1 + v2 theme variant resolver matching `packages/ui/src/theme/{resolve,v2/resolve}.ts`
//! and the token list emitted by `packages/desktop/apps/desktop/tools/themes.ts`.

use std::collections::{BTreeMap, HashMap};

use super::color::{
    ContrastDir, Oklch, Rgb, Rgba, Shift, alpha_ramp_rgba, blend, clamp, contrast_ratio,
    ensure_contrast, format_rgba_hex, generate_neutral_alpha_scale, generate_neutral_scale,
    generate_scale, hue_distance, oklch_to_rgb_exact, parse_css_color, parse_hex_rgb,
    parse_opaque_hex_rgb, rgb_to_oklch, shift,
};

use super::tokens::{V1_BRIDGE_REFS, V1_KEYS, V2_KEYS, V2_PREFIXES, V2_SEMANTICS_DARK, V2_SEMANTICS_LIGHT};

const GREY_STEPS: [u16; 13] = [50, 100, 200, 300, 400, 500, 600, 700, 800, 900, 1000, 1100, 1200];
const HUE_STEPS: [u16; 12] = [100, 200, 300, 400, 500, 600, 700, 800, 900, 1000, 1100, 1200];
const WHITE: Rgb = [0xff, 0xff, 0xff];


#[derive(Clone, Copy)]
pub(super) struct PaletteColors {
    pub(super) compact: bool,
    pub(super) neutral: Rgb,
    pub(super) ink: Option<Rgb>,
    pub(super) primary: Rgb,
    pub(super) accent: Rgb,
    pub(super) success: Rgb,
    pub(super) warning: Rgb,
    pub(super) error: Rgb,
    pub(super) info: Rgb,
    pub(super) interactive: Rgb,
    pub(super) diff_add: Option<Rgb>,
    pub(super) diff_delete: Option<Rgb>,
}

#[derive(Clone, Copy)]
struct HueAnchors {
    bg_base: Rgb,
    text_contrast: Rgb,
    monochrome: bool,
}

fn generate_v2_neutral_scale(neutral: Rgb, ink: Rgb, dark: bool) -> [Rgb; 13] {
    let n = rgb_to_oklch(neutral);
    let k = rgb_to_oklch(ink);
    let h = if n.c >= 0.004 {
        n.h
    } else if k.c >= 0.004 {
        k.h
    } else {
        0.0
    };
    let base_c = if n.c >= 0.004 { n.c.min(0.062) } else { (k.c * 0.25).min(0.008) };

    if dark {
        let l1100 = clamp(n.l, 0.0, 0.36);
        let pure_black = l1100 < 0.06;
        let l1200 = if pure_black { 0.0 } else { (l1100 - 0.052).max(0.08) };
        let span = clamp(0.475 - l1100, 0.13, 0.275);
        let l1000 = if pure_black { 0.165 } else { l1100 + span * 0.21 };
        let l900 = if pure_black { 0.215 } else { l1100 + span * 0.38 };
        let l800 = if pure_black { 0.275 } else { l1100 + span * 0.56 };
        let l700 = if pure_black { 0.375 } else { l1100 + span };
        let l100 = clamp(k.l, 0.86, 0.985);
        let l50 = (l100 + 0.015).max(0.985);
        let hi_span = l100 - l700;
        let steps = [
            l50,
            l100,
            l700 + hi_span * 0.95,
            l700 + hi_span * 0.9,
            l700 + hi_span * 0.8,
            l700 + hi_span * 0.54,
            l700 + hi_span * 0.26,
            l700,
            l800,
            l900,
            l1000,
            l1100,
            l1200,
        ];
        return std::array::from_fn(|i| {
            let cs = if i == 0 {
                0.12
            } else if i <= 2 {
                0.25
            } else if i <= 6 {
                0.55
            } else if i == 12 {
                0.88
            } else {
                1.0
            };
            oklch_to_rgb_exact(Oklch { l: steps[i], c: base_c * cs, h })
        });
    }

    let l50 = clamp(n.l, 0.87, 1.0);
    let l100 = l50 - 0.022;
    let l200 = l50 - 0.048;
    let l300 = l50 - 0.072;
    let l400 = l50 - 0.118;
    let l1100 = clamp(k.l, 0.16, 0.28);
    let l1200 = (l1100 - 0.06).max(0.11);
    let l1000 = l1100 + 0.055;
    let l900 = l1100 + 0.1;
    let l800 = l1100 + 0.15;
    let mid_span = l400 - l800;
    let dark_h = if k.c >= 0.01 { k.h } else { h };
    let dark_c = base_c.max(k.c.min(0.055));
    let steps = [
        l50,
        l100,
        l200,
        l300,
        l400,
        l400 - mid_span * 0.2,
        l400 - mid_span * 0.46,
        l400 - mid_span * 0.72,
        l800,
        l900,
        l1000,
        l1100,
        l1200,
    ];
    std::array::from_fn(|i| {
        if i >= 8 {
            let ds = if i == 10 { 1.1 } else { 0.9 };
            oklch_to_rgb_exact(Oklch { l: steps[i], c: (dark_c * ds).min(0.062), h: dark_h })
        } else {
            let cs = match i {
                0 => 1.0,
                1 => 1.14,
                2 => 1.24,
                3 | 4 => 1.28,
                _ => 0.85,
            };
            oklch_to_rgb_exact(Oklch { l: steps[i], c: (base_c * cs).min(0.072), h })
        }
    })
}

fn generate_v2_hue_scale(seed: Rgb, dark: bool, anchors: HueAnchors) -> [Rgb; 12] {
    let base = rgb_to_oklch(seed);
    let bg_l = rgb_to_oklch(anchors.bg_base).l;
    let mono = anchors.monochrome && base.c < 0.025;
    let chroma = if mono { base.c } else { clamp(base.c, 0.075, 0.22) };
    let h = base.h;

    let step100 = oklch_to_rgb_exact(Oklch {
        l: if dark { 0.965 } else { clamp(bg_l - 0.006, 0.935, 0.972) },
        c: (chroma * 0.18).min(0.028),
        h,
    });
    let step200 = oklch_to_rgb_exact(Oklch {
        l: if dark { 0.925 } else { clamp(bg_l - 0.032, 0.9, 0.945) },
        c: (chroma * 0.34).min(0.052),
        h,
    });
    let step300 = oklch_to_rgb_exact(Oklch { l: 0.855, c: (chroma * 0.56).min(0.09), h });

    let raw400 =
        oklch_to_rgb_exact(Oklch { l: clamp(base.l, 0.73, 0.82), c: (chroma * 0.88).min(0.185), h });
    let step400 =
        if dark { ensure_contrast(raw400, anchors.bg_base, 6.2, ContrastDir::Lighter) } else { raw400 };

    let step1200 = oklch_to_rgb_exact(Oklch {
        l: if dark { clamp(bg_l + 0.035, 0.2, 0.31) } else { 0.23 },
        c: if mono { chroma * 0.42 } else { clamp(chroma * 0.42, 0.035, 0.072) },
        h,
    });

    let raw500 = oklch_to_rgb_exact(Oklch { l: 0.67, c: (chroma * 1.02).min(0.2), h });
    let step500 = if dark {
        ensure_contrast(
            ensure_contrast(raw500, step1200, 5.2, ContrastDir::Lighter),
            anchors.bg_base,
            5.0,
            ContrastDir::Lighter,
        )
    } else {
        ensure_contrast(raw500, anchors.bg_base, 3.1, ContrastDir::Darker)
    };

    let raw600 =
        oklch_to_rgb_exact(Oklch { l: clamp(base.l, 0.48, 0.55), c: (chroma * 1.12).min(0.235), h });
    let checked600 = ensure_contrast(raw600, anchors.text_contrast, 4.6, ContrastDir::Darker);
    let step600 =
        if dark { checked600 } else { ensure_contrast(checked600, anchors.bg_base, 4.6, ContrastDir::Darker) };
    let l600 = rgb_to_oklch(step600).l;

    let raw700 = oklch_to_rgb_exact(Oklch {
        l: (l600 - 0.055).max(0.36),
        c: (chroma * 1.14).min(0.24),
        h,
    });
    let step700 =
        if dark { raw700 } else { ensure_contrast(raw700, anchors.bg_base, 5.5, ContrastDir::Darker) };

    let raw800 = oklch_to_rgb_exact(Oklch {
        l: (l600 - 0.03).min(0.49),
        c: (chroma * 1.06).min(0.21),
        h,
    });
    let step800 = if dark {
        raw800
    } else {
        let s = ensure_contrast(raw800, step100, 4.8, ContrastDir::Darker);
        let s = ensure_contrast(s, step200, 4.6, ContrastDir::Darker);
        ensure_contrast(s, anchors.bg_base, 4.6, ContrastDir::Darker)
    };

    let step900 = oklch_to_rgb_exact(Oklch {
        l: clamp(rgb_to_oklch(step800).l - 0.05, 0.36, 0.45),
        c: (chroma * 0.94).min(0.19),
        h,
    });
    let step1000 = oklch_to_rgb_exact(Oklch { l: 0.35, c: (chroma * 0.82).min(0.16), h });
    let step1100 = oklch_to_rgb_exact(Oklch { l: 0.28, c: (chroma * 0.68).min(0.13), h });

    [
        step100, step200, step300, step400, step500, step600, step700, step800, step900, step1000,
        step1100, step1200,
    ]
}

fn distinct_plan_seed(info: Rgb, accent: Rgb, interactive: Rgb) -> Rgb {
    let ih = rgb_to_oklch(interactive).h;
    if hue_distance(rgb_to_oklch(info).h, ih) >= 28.0 {
        return info;
    }
    if hue_distance(rgb_to_oklch(accent).h, ih) >= 28.0 {
        return accent;
    }
    shift(info, Shift::new(0.0, 1.0, 48.0))
}

fn pick_grey(grey: &[Rgb; 13], bg: Rgb, min_c: f64, max_c: f64, target_idx: usize) -> usize {
    let target = i32::from(GREY_STEPS[target_idx]);
    let mut best: Option<(usize, i32)> = None;
    for (i, &rgb) in grey.iter().enumerate() {
        let ratio = contrast_ratio(rgb, bg);
        if ratio >= min_c && ratio < max_c {
            let dist = (i32::from(GREY_STEPS[i]) - target).abs();
            if best.is_none_or(|(_, bd)| dist < bd) {
                best = Some((i, dist));
            }
        }
    }
    best.map_or(target_idx, |(i, _)| i)
}

fn resolve_muted_text(text_base: Rgb, bg_base: Rgb, dark: bool, override_weak: Option<Rgb>) -> Rgb {
    let base_l = rgb_to_oklch(text_base).l;
    let bg_l = rgb_to_oklch(bg_base).l;
    let dir = if dark { ContrastDir::Lighter } else { ContrastDir::Darker };
    let source = rgb_to_oklch(override_weak.unwrap_or(text_base));
    let c = source.c.min(0.055);
    let target_l = match (override_weak.is_some(), dark) {
        (true, true) => clamp(source.l, bg_l + 0.28, base_l - 0.14),
        (true, false) => clamp(source.l, base_l + 0.16, bg_l - 0.26),
        (false, true) => clamp(base_l - 0.2, bg_l + 0.34, 0.77),
        (false, false) => clamp(base_l + 0.26, 0.4, bg_l - 0.32),
    };
    ensure_contrast(oklch_to_rgb_exact(Oklch { l: target_l, c, h: source.h }), bg_base, 4.6, dir)
}

fn resolve_faint_text(text_muted: Rgb, bg_base: Rgb, dark: bool) -> Rgb {
    let muted = rgb_to_oklch(text_muted);
    let bg_l = rgb_to_oklch(bg_base).l;
    let dir = if dark { ContrastDir::Lighter } else { ContrastDir::Darker };
    let muted_c = contrast_ratio(text_muted, bg_base);
    let target_l = if dark {
        clamp(muted.l - 0.12, bg_l + 0.22, muted.l - 0.08)
    } else {
        clamp(muted.l + 0.12, muted.l + 0.08, bg_l - 0.2)
    };
    let candidate = ensure_contrast(
        oklch_to_rgb_exact(Oklch { l: target_l, c: muted.c * 0.8, h: muted.h }),
        bg_base,
        3.1,
        dir,
    );
    if contrast_ratio(candidate, bg_base) < muted_c - 0.3 {
        return candidate;
    }
    let fallback_l = if dark { (bg_l + 0.16).max(muted.l - 0.09) } else { (bg_l - 0.16).min(muted.l + 0.09) };
    oklch_to_rgb_exact(Oklch { l: fallback_l, c: muted.c * 0.75, h: muted.h })
}

fn put_rgb(map: &mut HashMap<String, String>, key: impl Into<String>, rgb: Rgb) {
    map.insert(key.into(), format_rgba_hex([rgb[0], rgb[1], rgb[2], 255]));
}

fn insert_v1(
    tokens: &mut HashMap<String, String>,
    colors: &PaletteColors,
    overrides: &BTreeMap<String, String>,
    dark: bool,
) {
    let neutral = generate_neutral_scale(colors.neutral, dark, colors.ink);
    let primary = generate_scale(colors.primary, dark);
    let accent = generate_scale(colors.accent, dark);
    let success = generate_scale(colors.success, dark);
    let warning = generate_scale(colors.warning, dark);
    let error = generate_scale(colors.error, dark);
    let info = generate_scale(colors.info, dark);
    let interactive = generate_scale(colors.interactive, dark);
    let amber = generate_scale(
        shift(
            colors.warning,
            if dark { Shift::new(-0.058, 1.14, -16.0) } else { Shift::new(-0.082, 0.94, -22.0) },
        ),
        dark,
    );
    let diff_add = generate_scale(
        colors.diff_add.unwrap_or_else(|| {
            shift(
                colors.success,
                if dark { Shift::new(-0.18, 0.7, 0.0) } else { Shift::new(0.14, 0.55, 0.0) },
            )
        }),
        dark,
    );
    let diff_delete = generate_scale(
        colors.diff_delete.unwrap_or_else(|| {
            shift(
                colors.error,
                if dark { Shift::new(-0.08, 0.82, 0.0) } else { Shift::new(0.08, 0.7, 0.0) },
            )
        }),
        dark,
    );
    let neutral_alpha = generate_neutral_alpha_scale(&neutral, dark);
    let content = |seed: Rgb, scale: &[Rgb; 12]| {
        let value = if dark && rgb_to_oklch(seed).l > 0.84 {
            shift(seed, Shift::new(0.0, 1.18, 0.0))
        } else {
            scale[10]
        };
        shift(value, if dark { Shift::new(0.034, 1.3, 0.0) } else { Shift::new(-0.024, 1.18, 0.0) })
    };

    put_rgb(tokens, "background-base", neutral[0]);
    put_rgb(tokens, "background-weak", neutral[2]);
    put_rgb(tokens, "background-strong", neutral[0]);
    put_rgb(tokens, "background-stronger", if dark { neutral[1] } else { [0xfc, 0xfc, 0xfc] });
    put_rgb(tokens, "surface-base", neutral_alpha[1]);
    put_rgb(tokens, "surface-raised-base", neutral_alpha[0]);
    put_rgb(tokens, "surface-raised-base-hover", neutral_alpha[1]);
    put_rgb(tokens, "surface-raised-stronger-non-alpha", if dark { neutral[2] } else { WHITE });

    let (text_base, text_weak, text_weaker, text_strong) = if colors.compact {
        let ink = colors.ink.unwrap_or(colors.neutral);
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
        (neutral[10], neutral[8], neutral[7], neutral[11])
    };
    put_rgb(tokens, "text-base", text_base);
    put_rgb(tokens, "text-weak", text_weak);
    put_rgb(tokens, "text-weaker", text_weaker);
    put_rgb(tokens, "text-strong", text_strong);
    put_rgb(tokens, "text-diff-add-base", diff_add[10]);
    put_rgb(tokens, "text-diff-delete-base", diff_delete[9]);
    put_rgb(
        tokens,
        "icon-base",
        if colors.compact && !dark { text_weak } else { neutral[if dark { 9 } else { 8 }] },
    );
    put_rgb(tokens, "icon-weak-base", neutral[if dark { 5 } else { 6 }]);
    put_rgb(tokens, "icon-strong-base", neutral[11]);
    put_rgb(tokens, "icon-interactive-base", interactive[8]);
    put_rgb(tokens, "icon-warning-base", amber[if dark { 8 } else { 6 }]);

    let mut put_str = |k: &str, v: &str| {
        tokens.insert(k.to_owned(), v.to_owned());
    };
    put_str("syntax-comment", "var(--text-weak)");
    put_str("syntax-regexp", "var(--text-base)");
    put_str("syntax-operator", if dark { "var(--text-weak)" } else { "var(--text-base)" });
    put_str("syntax-punctuation", if dark { "var(--text-weak)" } else { "var(--text-base)" });
    put_str("syntax-variable", "var(--text-strong)");
    put_str("syntax-object", "var(--text-strong)");
    if colors.compact {
        put_rgb(tokens, "syntax-string", content(colors.success, &success));
        put_rgb(tokens, "syntax-keyword", content(colors.accent, &accent));
        put_rgb(tokens, "syntax-primitive", content(colors.primary, &primary));
        put_rgb(tokens, "syntax-property", content(colors.info, &info));
        put_rgb(tokens, "syntax-type", content(colors.warning, &warning));
        put_rgb(tokens, "syntax-constant", content(colors.accent, &accent));
        put_rgb(tokens, "syntax-info", content(colors.info, &info));
    } else {
        put_str("syntax-string", if dark { "#00ceb9" } else { "#006656" });
        put_str("syntax-keyword", "var(--text-weak)");
        put_str("syntax-primitive", if dark { "#ffba92" } else { "#fb4804" });
        put_str("syntax-property", if dark { "#ff9ae2" } else { "#ed6dc8" });
        put_str("syntax-type", if dark { "#ecf58c" } else { "#596600" });
        put_str("syntax-constant", if dark { "#93e9f6" } else { "#007b80" });
        put_str("syntax-info", if dark { "#93e9f6" } else { "#0092a8" });
    }
    put_rgb(tokens, "syntax-success", success[10]);
    put_rgb(tokens, "syntax-warning", amber[10]);
    put_rgb(tokens, "syntax-critical", error[10]);
    put_rgb(tokens, "syntax-diff-add", diff_add[10]);
    put_rgb(tokens, "syntax-diff-delete", diff_delete[10]);

    for (k, v) in overrides {
        tokens.insert(k.clone(), v.clone());
    }
    if colors.compact && let Some(weak) = overrides.get("text-weak") && !overrides.contains_key("text-weaker") {
        if let Some(rgb) = weak.starts_with('#').then(|| parse_hex_rgb(weak)).flatten() {
            put_rgb(
                tokens,
                "text-weaker",
                shift(rgb, Shift::new(if dark { -0.12 } else { 0.12 }, 0.75, 0.0)),
            );
        } else {
            tokens.insert("text-weaker".to_owned(), weak.clone());
        }
    }
    if !overrides.contains_key("text-stronger") && let Some(strong) = tokens.get("text-strong").cloned() {
        tokens.insert("text-stronger".to_owned(), strong);
    }
}

fn insert_v2(
    tokens: &mut HashMap<String, String>,
    colors: &PaletteColors,
    overrides: &BTreeMap<String, String>,
    v2_overrides: &BTreeMap<String, String>,
    dark: bool,
) {
    let ink = colors.ink.unwrap_or(colors.neutral);
    let grey = generate_v2_neutral_scale(colors.neutral, ink, dark);
    let anchors = HueAnchors {
        bg_base: if dark { grey[11] } else { grey[0] },
        text_contrast: grey[0],
        monochrome: rgb_to_oklch(colors.primary).c < 0.025 && rgb_to_oklch(colors.interactive).c < 0.025,
    };
    for (step, rgb) in GREY_STEPS.into_iter().zip(grey) {
        put_rgb(tokens, format!("v2-grey-{step}"), rgb);
    }
    let ramps = [
        ("blue", colors.interactive),
        ("green", colors.success),
        ("yellow", colors.warning),
        ("red", colors.error),
        ("purple", colors.accent),
        ("pink", distinct_plan_seed(colors.info, colors.accent, colors.interactive)),
        ("orange", shift(colors.warning, Shift::new(-0.082, 0.94, -22.0))),
        ("cyan", shift(colors.info, Shift::new(0.128, 1.12, -12.0))),
    ];
    for (name, seed) in ramps {
        let scale = generate_v2_hue_scale(seed, dark, anchors);
        for (step, rgb) in HUE_STEPS.into_iter().zip(scale) {
            put_rgb(tokens, format!("v2-{name}-{step}"), rgb);
        }
    }
    for &(k, v) in if dark { V2_SEMANTICS_DARK } else { V2_SEMANTICS_LIGHT } {
        tokens.insert(k.to_owned(), v.to_owned());
    }

    // Foreground (`v2/foreground.ts`).
    let (bg_base, bg_layer02, bg_contrast, bg_inverse) = if dark {
        (grey[11], grey[9], grey[7], grey[0])
    } else {
        (grey[0], grey[2], grey[10], grey[11])
    };
    let dir = if dark { ContrastDir::Lighter } else { ContrastDir::Darker };
    let raw_ink = rgb_to_oklch(ink);
    let prose_ink = oklch_to_rgb_exact(Oklch { c: raw_ink.c.min(0.085), ..raw_ink });
    let text_base = ensure_contrast(ensure_contrast(prose_ink, bg_base, 7.0, dir), bg_layer02, 4.5, dir);
    let override_weak = overrides.get("text-weak").map(String::as_str).and_then(parse_opaque_hex_rgb);
    let text_muted = resolve_muted_text(text_base, bg_base, dark, override_weak);
    let text_faint = resolve_faint_text(text_muted, bg_base, dark);

    let icon_base_i = pick_grey(&grey, bg_base, 6.5, f64::INFINITY, if dark { 4 } else { 8 });
    let icon_base_c = contrast_ratio(grey[icon_base_i], bg_base);
    let icon_muted_i = pick_grey(&grey, bg_base, 3.2, icon_base_c - 0.5, 6);
    let icon_muted_c = contrast_ratio(grey[icon_muted_i], bg_base);
    let icon_faint_i = pick_grey(&grey, bg_base, 1.8, icon_muted_c - 0.4, if dark { 7 } else { 5 });
    let inv_target = if rgb_to_oklch(bg_inverse).l > 0.55 { 11 } else { 0 };
    let icon_inv_i = pick_grey(&grey, bg_inverse, 7.0, f64::INFINITY, inv_target);
    let icon_con_i = pick_grey(&grey, bg_contrast, 5.5, f64::INFINITY, 0);

    put_rgb(tokens, "v2-text-text-base", text_base);
    put_rgb(tokens, "v2-text-text-muted", text_muted);
    put_rgb(tokens, "v2-text-text-faint", text_faint);
    tokens.insert("v2-icon-icon-base".to_owned(), format!("var(--v2-grey-{})", GREY_STEPS[icon_base_i]));
    tokens.insert("v2-icon-icon-muted".to_owned(), format!("var(--v2-grey-{})", GREY_STEPS[icon_muted_i]));
    tokens.insert("v2-icon-icon-faint".to_owned(), format!("var(--v2-grey-{})", GREY_STEPS[icon_faint_i]));
    tokens.insert("v2-icon-icon-inverse".to_owned(), format!("var(--v2-grey-{})", GREY_STEPS[icon_inv_i]));
    tokens.insert("v2-icon-icon-contrast".to_owned(), format!("var(--v2-grey-{})", GREY_STEPS[icon_con_i]));
    tokens.insert(
        "v2-icon-icon-accent".to_owned(),
        if dark { "var(--v2-blue-400)" } else { "var(--v2-blue-600)" }.to_owned(),
    );
    tokens.insert(
        "v2-icon-icon-accent-hover".to_owned(),
        if dark { "var(--v2-blue-300)" } else { "var(--v2-blue-700)" }.to_owned(),
    );

    // Legacy v1 code/diff/surface bridge (`v1CodeAndDiffBridge`).
    if v2_overrides.get("v2-background-bg-base").is_none_or(String::is_empty) {
        let code_bg = if dark { grey[10] } else { grey[1] };
        let syntax = |seed: Rgb| ensure_contrast(seed, code_bg, 4.55, dir);
        for &(k, v) in V1_BRIDGE_REFS {
            if !overrides.contains_key(k) {
                tokens.insert(k.to_owned(), v.to_owned());
            }
        }
        let syntax_colors = [
            ("syntax-string", syntax(colors.success)),
            ("syntax-keyword", syntax(colors.accent)),
            ("syntax-primitive", syntax(colors.primary)),
            ("syntax-property", syntax(colors.info)),
            ("syntax-type", syntax(colors.warning)),
            ("syntax-constant", syntax(colors.accent)),
            ("syntax-info", syntax(colors.info)),
        ];
        for (k, rgb) in syntax_colors {
            if !overrides.contains_key(k) {
                put_rgb(tokens, k, rgb);
            }
        }
    }

    for (k, v) in v2_overrides {
        tokens.insert(k.clone(), v.clone());
    }
}

fn resolve_token(tokens: &HashMap<String, String>, start: &str) -> Option<Rgba> {
    let mut seen = [""; 32];
    let mut depth = 0usize;
    let mut cur = start;
    while depth < seen.len() {
        if seen[..depth].contains(&cur) {
            return None;
        }
        let Some(raw) = tokens.get(cur) else {
            return alpha_ramp_rgba(cur.strip_prefix("v2-").unwrap_or(cur));
        };
        let trimmed = raw.trim();
        let Some(target) = trimmed.strip_prefix("var(--").and_then(|s| s.strip_suffix(')')) else {
            return parse_css_color(trimmed)
                .or_else(|| alpha_ramp_rgba(trimmed.strip_prefix("v2-").unwrap_or(trimmed)));
        };
        seen[depth] = cur;
        depth += 1;
        cur = target;
    }
    None
}

fn is_v2_base_key(key: &str) -> bool {
    V2_KEYS.contains(&key) || V2_PREFIXES.iter().any(|p| key.starts_with(p))
}

fn normalize_v2_key(raw: &str) -> String {
    let stripped = raw.strip_prefix("--").unwrap_or(raw);
    if stripped.starts_with("v2-") {
        return stripped.to_owned();
    }
    if is_v2_base_key(stripped) { format!("v2-{stripped}") } else { stripped.to_owned() }
}

/// Resolves normalized `palette` / `seeds`, `overrides`, and `v2Overrides` into `(token, "#rrggbbaa")` pairs.
pub(super) fn resolve_pairs(
    colors: Option<PaletteColors>,
    overrides_raw: Option<&BTreeMap<String, String>>,
    v2_overrides_raw: Option<&BTreeMap<String, String>>,
    dark: bool,
) -> Vec<(String, String)> {
    let mut overrides = BTreeMap::new();
    if let Some(map) = overrides_raw {
        for (k, v) in map {
            overrides.insert(k.strip_prefix("--").unwrap_or(k).to_owned(), v.clone());
        }
    }
    let mut tokens: HashMap<String, String> = HashMap::new();
    let mut v2_overrides = BTreeMap::new();
    if let Some(colors) = colors {
        insert_v1(&mut tokens, &colors, &overrides, dark);
        if let Some(map) = v2_overrides_raw {
            for (k, v) in map {
                v2_overrides.insert(normalize_v2_key(k), v.clone());
            }
        }
        insert_v2(&mut tokens, &colors, &overrides, &v2_overrides, dark);
        // Preserve legacy plugin `overrides` that wrote v2 keys (with or without `v2-`) directly.
        for (k, v) in &overrides {
            let key = k.as_str();
            let target = if key.starts_with("v2-") {
                Some(key.to_owned())
            } else if is_v2_base_key(key) {
                Some(format!("v2-{key}"))
            } else {
                None
            };
            if let Some(target) = target && !v2_overrides.contains_key(&target) {
                tokens.insert(target, v.clone());
            }
        }
        let mut out = Vec::with_capacity(V2_KEYS.len() + V1_KEYS.len());
        for &k in V2_KEYS {
            let lookup = format!("v2-{k}");
            if let Some(rgba) = resolve_token(&tokens, &lookup) {
                out.push((k.to_owned(), format_rgba_hex(rgba)));
            }
        }
        for &k in V1_KEYS {
            if let Some(rgba) = resolve_token(&tokens, k) {
                out.push((k.to_owned(), format_rgba_hex(rgba)));
            }
        }
        return out;
    }

    // Overrides-only variant (no `palette` or `seeds`).
    let mut merged = BTreeMap::new();
    for (k, v) in overrides {
        tokens.insert(k.clone(), v.clone());
        merged.insert(k, v);
    }
    if let Some(map) = v2_overrides_raw {
        for (k, v) in map {
            let raw = k.strip_prefix("--").unwrap_or(k);
            let out_key = raw.strip_prefix("v2-").unwrap_or(raw).to_owned();
            tokens.insert(raw.to_owned(), v.clone());
            merged.insert(out_key, v.clone());
        }
    }
    let mut out = Vec::with_capacity(merged.len());
    for (k, _) in merged {
        let v2_k = format!("v2-{k}");
        let rgba = resolve_token(&tokens, &v2_k).or_else(|| resolve_token(&tokens, &k));
        if let Some(rgba) = rgba {
            out.push((k, format_rgba_hex(rgba)));
        }
    }
    out
}

pub(super) struct RawColors<'a> {
    pub(super) compact: bool,
    pub(super) neutral: &'a str,
    pub(super) ink: Option<&'a str>,
    pub(super) primary: &'a str,
    pub(super) accent: Option<&'a str>,
    pub(super) success: &'a str,
    pub(super) warning: &'a str,
    pub(super) error: &'a str,
    pub(super) info: &'a str,
    pub(super) interactive: Option<&'a str>,
    pub(super) diff_add: Option<&'a str>,
    pub(super) diff_delete: Option<&'a str>,
}

pub(super) fn parse_colors(raw: &RawColors<'_>) -> Option<PaletteColors> {
    let primary = parse_hex_rgb(raw.primary)?;
    let info = parse_hex_rgb(raw.info)?;
    Some(PaletteColors {
        compact: raw.compact,
        neutral: parse_hex_rgb(raw.neutral)?,
        ink: match raw.ink {
            Some(s) => Some(parse_hex_rgb(s)?),
            None => None,
        },
        primary,
        accent: match raw.accent {
            Some(s) => parse_hex_rgb(s)?,
            None => info,
        },
        success: parse_hex_rgb(raw.success)?,
        warning: parse_hex_rgb(raw.warning)?,
        error: parse_hex_rgb(raw.error)?,
        info,
        interactive: match raw.interactive {
            Some(s) => parse_hex_rgb(s)?,
            None => primary,
        },
        diff_add: raw.diff_add.and_then(parse_hex_rgb),
        diff_delete: raw.diff_delete.and_then(parse_hex_rgb),
    })
}