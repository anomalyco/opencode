//! Full v1 + v2 theme variant resolver matching `packages/ui/src/theme/{resolve,v2/resolve}.ts`
//! and the token list emitted by `packages/desktop/apps/desktop/tools/themes.ts`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::color::{
    ContrastDir, Oklch, Rgb, Rgba, Shift, alpha_ramp_rgba, clamp, contrast_ratio, ensure_contrast,
    format_rgba_hex, hue_distance, oklch_to_rgb_exact, parse_css_color, parse_hex_rgb,
    parse_opaque_hex_rgb, rgb_to_oklch, shift,
};
use super::tokens::{
    V1_BRIDGE_REFS, V1_KEYS, V2_AVATAR_DARK, V2_AVATAR_LIGHT, V2_KEYS, V2_PREFIXES,
    V2_SEMANTICS_DARK, V2_SEMANTICS_LIGHT,
};
use super::v1::insert_v1;

const GREY_STEPS: [u16; 13] = [50, 100, 200, 300, 400, 500, 600, 700, 800, 900, 1000, 1100, 1200];
const GREY_TOKEN_KEYS: [&str; 13] = [
    "v2-grey-50", "v2-grey-100", "v2-grey-200", "v2-grey-300", "v2-grey-400", "v2-grey-500",
    "v2-grey-600", "v2-grey-700", "v2-grey-800", "v2-grey-900", "v2-grey-1000", "v2-grey-1100",
    "v2-grey-1200",
];
const GREY_VAR_REFS: [&str; 13] = [
    "var(--v2-grey-50)", "var(--v2-grey-100)", "var(--v2-grey-200)", "var(--v2-grey-300)",
    "var(--v2-grey-400)", "var(--v2-grey-500)", "var(--v2-grey-600)", "var(--v2-grey-700)",
    "var(--v2-grey-800)", "var(--v2-grey-900)", "var(--v2-grey-1000)", "var(--v2-grey-1100)",
    "var(--v2-grey-1200)",
];
const HUE_STEPS: [u16; 12] = [100, 200, 300, 400, 500, 600, 700, 800, 900, 1000, 1100, 1200];

#[derive(Clone)]
pub(super) enum TokenVal<'a> {
    Rgba(Rgba),
    Css(Cow<'a, str>),
}

pub(super) type TokenMap<'a> = HashMap<Cow<'a, str>, TokenVal<'a>>;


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

pub(super) fn put_rgb(map: &mut TokenMap<'_>, key: &'static str, rgb: Rgb) {
    map.insert(Cow::Borrowed(key), TokenVal::Rgba([rgb[0], rgb[1], rgb[2], 255]));
}

pub(super) fn put_rgb_owned(map: &mut TokenMap<'_>, key: String, rgb: Rgb) {
    map.insert(Cow::Owned(key), TokenVal::Rgba([rgb[0], rgb[1], rgb[2], 255]));
}

pub(super) fn put_rgba(map: &mut TokenMap<'_>, key: &'static str, rgba: Rgba) {
    map.insert(Cow::Borrowed(key), TokenVal::Rgba(rgba));
}

fn insert_v2<'a>(
    tokens: &mut TokenMap<'a>,
    colors: &PaletteColors,
    overrides: &BTreeMap<String, String>,
    v2_overrides: &'a BTreeMap<String, String>,
    dark: bool,
) {
    let ink = colors.ink.unwrap_or(colors.neutral);
    let grey = generate_v2_neutral_scale(colors.neutral, ink, dark);
    let anchors = HueAnchors {
        bg_base: if dark { grey[11] } else { grey[0] },
        text_contrast: grey[0],
        monochrome: rgb_to_oklch(colors.primary).c < 0.025 && rgb_to_oklch(colors.interactive).c < 0.025,
    };
    for (key, rgb) in GREY_TOKEN_KEYS.into_iter().zip(grey) {
        put_rgb(tokens, key, rgb);
    }
    let blue = generate_v2_hue_scale(colors.interactive, dark, anchors);
    let yellow = generate_v2_hue_scale(colors.warning, dark, anchors);
    let pink = generate_v2_hue_scale(
        distinct_plan_seed(colors.info, colors.accent, colors.interactive),
        dark,
        anchors,
    );
    let ramps = [
        ("blue", blue),
        ("green", generate_v2_hue_scale(colors.success, dark, anchors)),
        ("yellow", yellow),
        ("red", generate_v2_hue_scale(colors.error, dark, anchors)),
        ("purple", generate_v2_hue_scale(colors.accent, dark, anchors)),
        ("pink", pink),
        ("orange", generate_v2_hue_scale(shift(colors.warning, Shift::new(-0.082, 0.94, -22.0)), dark, anchors)),
        ("cyan", generate_v2_hue_scale(shift(colors.info, Shift::new(0.128, 1.12, -12.0)), dark, anchors)),
    ];
    for (name, scale) in ramps {
        for (step, rgb) in HUE_STEPS.into_iter().zip(scale) {
            put_rgb_owned(tokens, format!("v2-{name}-{step}"), rgb);
        }
    }
    for &(k, v) in if dark { V2_SEMANTICS_DARK } else { V2_SEMANTICS_LIGHT } {
        tokens.insert(Cow::Borrowed(k), TokenVal::Css(Cow::Borrowed(v)));
    }
    for &(k, v) in if dark { V2_AVATAR_DARK } else { V2_AVATAR_LIGHT } {
        tokens.insert(Cow::Borrowed(k), TokenVal::Css(Cow::Borrowed(v)));
    }
    // Dynamic v2 semantics (`themeDynamicSemantics` in `v2/resolve.ts`).
    let mut put_alpha = |k: &'static str, rgb: Rgb, alpha: f64| {
        let a = (clamp(alpha, 0.0, 1.0) * 255.0).round() as u8;
        put_rgba(tokens, k, [rgb[0], rgb[1], rgb[2], a]);
    };
    put_alpha("v2-overlay-simple-tab-active-scrim", grey[if dark { 10 } else { 1 }], 0.0);
    put_alpha("v2-overlay-simple-tab-hover-scrim", grey[if dark { 8 } else { 3 }], 0.0);
    put_alpha("v2-overlay-simple-tab-scrim", grey[if dark { 12 } else { 1 }], 0.0);
    put_alpha("v2-agent-plan-border", pink[if dark { 3 } else { 7 }], 0.2);
    put_alpha("v2-agent-plan-background", pink[5], if dark { 0.1 } else { 0.08 });
    put_alpha("v2-agent-build-border", blue[if dark { 2 } else { 7 }], if dark { 0.2 } else { 0.14 });
    put_alpha("v2-agent-build-background", blue[5], if dark { 0.1 } else { 0.08 });
    put_alpha("v2-agent-explore-border", yellow[if dark { 2 } else { 7 }], 0.2);
    put_alpha("v2-agent-explore-background", yellow[5], if dark { 0.1 } else { 0.08 });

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
    tokens.insert(Cow::Borrowed("v2-icon-icon-base"), TokenVal::Css(Cow::Borrowed(GREY_VAR_REFS[icon_base_i])));
    tokens.insert(Cow::Borrowed("v2-icon-icon-muted"), TokenVal::Css(Cow::Borrowed(GREY_VAR_REFS[icon_muted_i])));
    tokens.insert(Cow::Borrowed("v2-icon-icon-faint"), TokenVal::Css(Cow::Borrowed(GREY_VAR_REFS[icon_faint_i])));
    tokens.insert(Cow::Borrowed("v2-icon-icon-inverse"), TokenVal::Css(Cow::Borrowed(GREY_VAR_REFS[icon_inv_i])));
    tokens.insert(Cow::Borrowed("v2-icon-icon-contrast"), TokenVal::Css(Cow::Borrowed(GREY_VAR_REFS[icon_con_i])));
    tokens.insert(
        Cow::Borrowed("v2-icon-icon-accent"),
        TokenVal::Css(Cow::Borrowed(if dark { "var(--v2-blue-400)" } else { "var(--v2-blue-600)" })),
    );
    tokens.insert(
        Cow::Borrowed("v2-icon-icon-accent-hover"),
        TokenVal::Css(Cow::Borrowed(if dark { "var(--v2-blue-300)" } else { "var(--v2-blue-700)" })),
    );

    // Legacy v1 code/diff/surface bridge (`v1CodeAndDiffBridge`).
    if v2_overrides.get("v2-background-bg-base").is_none_or(String::is_empty) {
        let code_bg = if dark { grey[10] } else { grey[1] };
        let syntax = |seed: Rgb| ensure_contrast(seed, code_bg, 4.55, dir);
        for &(k, v) in V1_BRIDGE_REFS {
            if !overrides.contains_key(k) {
                tokens.insert(Cow::Borrowed(k), TokenVal::Css(Cow::Borrowed(v)));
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
        tokens.insert(Cow::Borrowed(k.as_str()), TokenVal::Css(Cow::Borrowed(v.as_str())));
    }
}

fn resolve_token(tokens: &TokenMap<'_>, start: &str) -> Option<Rgba> {
    let mut seen = [""; 32];
    let mut depth = 0usize;
    let mut cur = start;
    while depth < seen.len() {
        if seen[..depth].contains(&cur) {
            return None;
        }
        let Some(val) = tokens.get(cur) else {
            return alpha_ramp_rgba(cur.strip_prefix("v2-").unwrap_or(cur));
        };
        let trimmed = match val {
            TokenVal::Rgba(rgba) => return Some(*rgba),
            TokenVal::Css(css) => css.trim(),
        };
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
    key == "avatar-fg" || V2_KEYS.contains(&key) || V2_PREFIXES.iter().any(|p| key.starts_with(p))
}

fn normalize_v2_key(raw: &str) -> String {
    let stripped = raw.strip_prefix("--").unwrap_or(raw);
    if stripped.starts_with("v2-") {
        return stripped.to_owned();
    }
    if is_v2_base_key(stripped) { format!("v2-{stripped}") } else { stripped.to_owned() }
}

fn with_v2_prefix<R>(k: &str, f: impl FnOnce(&str) -> R) -> R {
    let mut buf = [0u8; 96];
    let len = 3 + k.len();
    if len <= buf.len() {
        buf[..3].copy_from_slice(b"v2-");
        buf[3..len].copy_from_slice(k.as_bytes());
        if let Ok(s) = core::str::from_utf8(&buf[..len]) {
            return f(s);
        }
    }
    let owned = format!("v2-{k}");
    f(&owned)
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
    if let Some(colors) = colors {
        let mut v2_overrides = BTreeMap::new();
        if let Some(map) = v2_overrides_raw {
            for (k, v) in map {
                v2_overrides.insert(normalize_v2_key(k), v.clone());
            }
        }
        let mut tokens: TokenMap<'_> = HashMap::new();
        insert_v1(&mut tokens, &colors, &overrides, dark);
        insert_v2(&mut tokens, &colors, &overrides, &v2_overrides, dark);
        // Preserve legacy plugin `overrides` that wrote v2 keys (with or without `v2-`) directly.
        for (k, v) in &overrides {
            let key = k.as_str();
            let target = if key.starts_with("v2-") {
                Some(Cow::Borrowed(key))
            } else if is_v2_base_key(key) {
                Some(Cow::Owned(format!("v2-{key}")))
            } else {
                None
            };
            if let Some(target) = target && !v2_overrides.contains_key::<str>(&target) {
                tokens.insert(target, TokenVal::Css(Cow::Borrowed(v.as_str())));
            }
        }
        let mut extras = BTreeSet::new();
        for k in overrides.keys().chain(v2_overrides.keys()) {
            let out_key = k.strip_prefix("v2-").unwrap_or(k.as_str());
            if !V2_KEYS.contains(&out_key) && !V1_KEYS.contains(&out_key) {
                extras.insert(out_key.to_owned());
            }
        }
        let mut out = Vec::with_capacity(V2_KEYS.len() + V1_KEYS.len() + extras.len());
        for &k in V2_KEYS {
            if let Some(rgba) = with_v2_prefix(k, |lookup| resolve_token(&tokens, lookup)) {
                out.push((k.to_owned(), format_rgba_hex(rgba)));
            }
        }
        for &k in V1_KEYS {
            if let Some(rgba) = resolve_token(&tokens, k) {
                out.push((k.to_owned(), format_rgba_hex(rgba)));
            }
        }
        for k in extras {
            let rgba = with_v2_prefix(&k, |v2_k| {
                let prefer_v2 = is_v2_base_key(&k)
                    || v2_overrides.contains_key(v2_k)
                    || overrides.contains_key(v2_k);
                if prefer_v2 {
                    resolve_token(&tokens, v2_k).or_else(|| resolve_token(&tokens, &k))
                } else {
                    resolve_token(&tokens, &k).or_else(|| resolve_token(&tokens, v2_k))
                }
            });
            if let Some(rgba) = rgba {
                out.push((k, format_rgba_hex(rgba)));
            }
        }
        return out;
    }

    // Overrides-only variant (no `palette` or `seeds`).
    let mut tokens: TokenMap<'_> = HashMap::new();
    let mut keys = BTreeSet::new();
    for (k, v) in &overrides {
        let out_key = k.strip_prefix("v2-").unwrap_or(k.as_str()).to_owned();
        if is_v2_base_key(k.as_str()) {
            let v2_k = format!("v2-{k}");
            if v.trim() != format!("var(--{v2_k})") {
                tokens
                    .entry(Cow::Owned(v2_k))
                    .or_insert_with(|| TokenVal::Css(Cow::Borrowed(v.as_str())));
            }
        }
        tokens.insert(Cow::Borrowed(k.as_str()), TokenVal::Css(Cow::Borrowed(v.as_str())));
        keys.insert(out_key);
    }
    if let Some(map) = v2_overrides_raw {
        for (k, v) in map {
            let raw = k.strip_prefix("--").unwrap_or(k);
            let out_key = raw.strip_prefix("v2-").unwrap_or(raw).to_owned();
            let canonical = format!("v2-{out_key}");
            if !raw.starts_with("v2-") && v.trim() != format!("var(--{raw})") {
                tokens.insert(Cow::Borrowed(raw), TokenVal::Css(Cow::Borrowed(v.as_str())));
            }
            tokens.insert(Cow::Owned(canonical), TokenVal::Css(Cow::Borrowed(v.as_str())));
            keys.insert(out_key);
        }
    }
    let mut out = Vec::with_capacity(keys.len());
    for k in keys {
        let rgba = with_v2_prefix(&k, |v2_k| {
            resolve_token(&tokens, v2_k).or_else(|| resolve_token(&tokens, &k))
        });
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
