//! Squint-true 5-band proportional theme swatches (`packages/ui/src/theme/swatch.ts`,
//! `packages/app/src/settings/appearance/theme-picker.css`, `opencode#67752`).
//!
//! Every bundled theme carries precomputed light and dark swatch bands matching official's
//! `BUNDLED_THEME_SWATCHES`; plugin-registered themes resolve their swatch dynamically from
//! their registered tokens.

use rune::{Color, El, el, row};

use crate::palette::Pal;
use crate::themes;

/// Five proportional bands of a theme swatch (`ThemeSwatchColors`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemeSwatch {
    pub sidebar: Color,
    pub stage: Color,
    pub surface: Color,
    pub primary: Color,
    pub accent: Color,
}

fn rgb(hex: u32) -> Color {
    Color {
        r: rune::color::srgb_decode(((hex >> 16) & 0xff) as f32 / 255.0),
        g: rune::color::srgb_decode(((hex >> 8) & 0xff) as f32 / 255.0),
        b: rune::color::srgb_decode((hex & 0xff) as f32 / 255.0),
        a: 1.0,
    }
}

const fn band(sidebar: u32, stage: u32, surface: u32, primary: u32, accent: u32) -> [u32; 5] {
    [sidebar, stage, surface, primary, accent]
}

fn swatch_from_hex(b: [u32; 5]) -> ThemeSwatch {
    ThemeSwatch {
        sidebar: rgb(b[0]),
        stage: rgb(b[1]),
        surface: rgb(b[2]),
        primary: rgb(b[3]),
        accent: rgb(b[4]),
    }
}

/// Packed ASCII theme ids for [`BUNDLED_SWATCHES`] (zero pointer relocations).
const BUNDLED_IDS_INIT: &str = concat!(
    "alabaster", "amoled", "aura", "ayu", "carbonfox", "catppuccin",
    "catppuccin-frappe", "catppuccin-macchiato", "cobalt2", "cursor", "cyberdream", "dracula",
    "dune", "eink", "espresso", "everforest", "flexoki", "github",
    "gruvbox", "kanagawa", "lucent-orng", "material", "matrix", "mercury",
    "modus", "monokai", "nightowl", "nord", "oc-2", "one-dark",
    "onedarkpro", "orng", "osaka-jade", "oxocarbon", "palenight", "poimandres",
    "rosepine", "sakura", "shadesofpurple", "solarized", "synthwave84", "tokyonight",
    "vercel", "vesper", "vscode", "warm", "witchhazel", "zenburn",
);
static BUNDLED_IDS: &str = BUNDLED_IDS_INIT;

#[derive(Clone, Copy)]
struct BundledSwatch {
    id_off: u16,
    id_len: u8,
    dark: [u32; 5],
    light: [u32; 5],
}

impl BundledSwatch {
    #[inline]
    fn id_str(&self) -> &'static str {
        let start = usize::from(self.id_off);
        let end = start + usize::from(self.id_len);
        BUNDLED_IDS.get(start..end).unwrap_or("")
    }
}

const fn swatch(id_off: u16, id_len: u8, dark: [u32; 5], light: [u32; 5]) -> BundledSwatch {
    BundledSwatch { id_off, id_len, dark, light }
}

/// Bundled theme swatches sorted strictly by ASCII `id` byte order, matching
/// `packages/ui/src/theme/swatch.ts` (offset-indexed into [`BUNDLED_IDS`], zero relocations).
const BUNDLED_SWATCHES_INIT: [BundledSwatch; 48] = [
    swatch(0, 9, band(0x0e1415, 0x1b2122, 0x262d2e, 0x71ade7, 0xcc8bc9), band(0xe7e7e7, 0xf7f7f7, 0xdfdfdf, 0x325cc0, 0x7a3e9d)), // alabaster
    swatch(9, 6, band(0x000000, 0x0e0e0e, 0x191919, 0xb388ff, 0xff4081), band(0xe0e0e0, 0xf0f0f0, 0xd8d8d8, 0x6200ff, 0xff0080)), // amoled
    swatch(15, 4, band(0x15141b, 0x222129, 0x2e2d35, 0xa277ff, 0xff6767), band(0xe6dff2, 0xf5f0ff, 0xded8ea, 0x996df5, 0xd94f4f)), // aura
    swatch(19, 3, band(0x0f1419, 0x1c2127, 0x272d32, 0x3fb7e3, 0xf2856f), band(0xeeeae3, 0xfdfaf4, 0xe6e2da, 0x3797b7, 0xdb6b60)), // ayu
    swatch(22, 9, band(0x39393a, 0x404041, 0x464647, 0x33b1ff, 0xff8389), band(0xe4e4e4, 0xf4f4f4, 0xdcdcdc, 0x0072c3, 0xda1e28)), // carbonfox
    swatch(31, 10, band(0x1e1e2e, 0x2a2a3b, 0x333445, 0xb4befe, 0xf38ba8), band(0xdfe1e6, 0xeff1f5, 0xd7d9de, 0x697cf1, 0xd20f39)), // catppuccin
    swatch(41, 17, band(0x303446, 0x383c4e, 0x3e4255, 0x8caaee, 0xf4b8e4), band(0xdfe1e6, 0xeff1f5, 0xd7d9de, 0x697cf1, 0xd20f39)), // catppuccin-frappe
    swatch(58, 20, band(0x24273a, 0x2e3145, 0x363a4e, 0x8aadf4, 0xf5bde6), band(0xdfe1e6, 0xeff1f5, 0xd7d9de, 0x697cf1, 0xd20f39)), // catppuccin-macchiato
    swatch(78, 7, band(0x193549, 0x223e52, 0x29455a, 0x268af4, 0x2affdf), band(0xeaf0f5, 0xffffff, 0xe1e8ee, 0x0066cc, 0x1a9eb0)), // cobalt2
    swatch(85, 6, band(0x181818, 0x252525, 0x303030, 0x88c0d0, 0x81a1c1), band(0xececec, 0xfcfcfc, 0xe4e4e4, 0x69949f, 0x3c7cab)), // cursor
    swatch(91, 10, band(0x16181a, 0x232527, 0x2e3033, 0x5ea1ff, 0xbd5eff), band(0xeeeff0, 0xffffff, 0xe6e7e8, 0x0057d1, 0xa018ff)), // cyberdream
    swatch(101, 7, band(0x1d1e28, 0x292a34, 0x33343f, 0xbd93f9, 0xff79c6), band(0xe8e8e1, 0xf8f8f2, 0xe0e0d9, 0x7c6bf5, 0xd16090)), // dracula
    swatch(108, 4, band(0x1b1811, 0x28251e, 0x333029, 0xe6b450, 0xe8835c), band(0xe8dbbc, 0xf6ebd2, 0xe1d3b3, 0x825600, 0x963919)), // dune
    swatch(112, 4, band(0x171716, 0x242423, 0x30302f, 0xa8a8ad, 0xc2c2c7), band(0xdcd9d1, 0xebe9e2, 0xd4d1c9, 0x3b3b3e, 0x4d4d52)), // eink
    swatch(116, 8, band(0x1e1612, 0x2c231f, 0x372e2a, 0xe09052, 0xd98ca3), band(0xe4d4bf, 0xf1e4d3, 0xdcccb7, 0x964b18, 0x7a354e)), // espresso
    swatch(124, 10, band(0x2d353b, 0x353d43, 0x3c444a, 0xa7c080, 0xd699b6), band(0xefe6cf, 0xfdf6e3, 0xe7dec6, 0x819214, 0xd45fb0)), // everforest
    swatch(134, 7, band(0x100f0e, 0x1d1c1b, 0x282726, 0xda702c, 0x8b7ec8), band(0xf0ecdd, 0xfffcf0, 0xe8e4d5, 0x205ea6, 0xbc5215)), // flexoki
    swatch(141, 6, band(0x0d1117, 0x1a1e25, 0x252930, 0x58a6ff, 0x39c5cf), band(0xedeff2, 0xffffff, 0xe5e7ea, 0x0969da, 0x1b7c83)), // github
    swatch(147, 7, band(0x2a2824, 0x34322e, 0x3d3b36, 0xfabd2f, 0xfb4934), band(0xeee1ad, 0xfbf1c7, 0xe6d9a4, 0xb57614, 0x9d0006)), // gruvbox
    swatch(154, 8, band(0x1f1f28, 0x2b2b34, 0x35353e, 0x7e9cd8, 0xd27e99), band(0xe4d9cb, 0xf2e9de, 0xdcd1c3, 0x2d4f67, 0xba6984)), // kanagawa
    swatch(162, 11, band(0x2a1a15, 0x372621, 0x41302b, 0xec5b2b, 0xfff7f1), band(0xf1e5de, 0xfff5f0, 0xe9ddd6, 0xec5b2b, 0xc94d24)), // lucent-orng
    swatch(173, 8, band(0x263238, 0x2f3b41, 0x364249, 0x82aaff, 0x89ddff), band(0xe6ebed, 0xf7fbfd, 0xdee3e6, 0x6182b8, 0x1f9ba4)), // material
    swatch(181, 6, band(0x0a0e0a, 0x171b17, 0x212621, 0x2eff6a, 0xc770ff), band(0xdde4d9, 0xeef3ea, 0xd6dcd0, 0x229a3f, 0xb65eec)), // matrix
    swatch(187, 7, band(0x171721, 0x24242f, 0x2f2f3a, 0x8da4f5, 0x77becf), band(0xeeeef4, 0xffffff, 0xe6e6ec, 0x5266eb, 0x778cdb)), // mercury
    swatch(194, 5, band(0x000000, 0x0e0e0e, 0x191919, 0x2fafff, 0xb6a0ff), band(0xefefef, 0xffffff, 0xe7e7e7, 0x0031a9, 0x531ab6)), // modus
    swatch(199, 7, band(0x272822, 0x31332c, 0x3a3b35, 0xa6e22e, 0xf92672), band(0xeee8d9, 0xfdf8ec, 0xe6e0d1, 0x5e8b00, 0xd91c5c)), // monokai
    swatch(206, 8, band(0x011627, 0x0c2436, 0x183042, 0x82aaff, 0xf78c6c), band(0xe0dfe7, 0xefeff5, 0xd8d8df, 0x4876d6, 0xaa0982)), // nightowl
    swatch(214, 4, band(0x2e3440, 0x363c48, 0x3d434f, 0x88c0d0, 0xd57780), band(0xdcdfe5, 0xeceff4, 0xd4d7de, 0x5e81ac, 0xbf616a)), // nord
    swatch(218, 4, band(0x161616, 0x242424, 0x2e2e2e, 0xe4e5e9, 0x3b5cf6), band(0xf2f2f2, 0xffffff, 0xeeeeee, 0x034cff, 0x171717)), // oc-2
    swatch(222, 8, band(0x282c34, 0x32363e, 0x393e46, 0x61afef, 0x56b6c2), band(0xe9eaed, 0xf9fafd, 0xe1e2e5, 0x4078f2, 0x0184bc)), // one-dark
    swatch(230, 10, band(0x1e222a, 0x292d36, 0x333740, 0x61afef, 0xe06c75), band(0xe4e6eb, 0xf4f6fa, 0xdcdee3, 0x4d85f9, 0xd85462)), // onedarkpro
    swatch(240, 4, band(0x0a0a0a, 0x171717, 0x212121, 0xec5b2b, 0xfff7f1), band(0xefefef, 0xffffff, 0xe7e7e7, 0xec5b2b, 0xc94d24)), // orng
    swatch(244, 10, band(0x111c18, 0x1e2925, 0x283430, 0x2dd5b7, 0x549e6a), band(0xe7e5c8, 0xf6f5dd, 0xdfdebf, 0x239881, 0x3d7a52)), // osaka-jade
    swatch(254, 9, band(0x161617, 0x232324, 0x2f2f30, 0x33b1ff, 0xbe95ff), band(0xefefef, 0xffffff, 0xe7e7e7, 0x0f62fe, 0x673ab7)), // oxocarbon
    swatch(263, 9, band(0x292d3e, 0x323648, 0x3a3e50, 0x82aaff, 0x89ddff), band(0xe8eaf1, 0xf8faff, 0xe0e2e9, 0x4976eb, 0x139aad)), // palenight
    swatch(272, 10, band(0x1b1e28, 0x272a35, 0x31343f, 0x5de4c7, 0xadd7ff), band(0xd7e0ed, 0xe8f0fa, 0xcfd9e5, 0x1a6fb5, 0xa83b72)), // poimandres
    swatch(282, 8, band(0x191724, 0x262432, 0x312f3d, 0xebbcba, 0x9ccfd8), band(0xebe4db, 0xfaf4ed, 0xe3dcd3, 0xb4637a, 0x286983)), // rosepine
    swatch(290, 6, band(0x24141f, 0x32212c, 0x3d2b37, 0xf26cb2, 0xd58cff), band(0xf0d7e1, 0xfde8f0, 0xe9cfd9, 0xc22575, 0x8f2d8c)), // sakura
    swatch(296, 14, band(0x1a102b, 0x271e3a, 0x332946, 0xc792ff, 0xff7ac6), band(0xe9daf2, 0xf7ebff, 0xe1d2eb, 0x7a5af8, 0xdc4ab5)), // shadesofpurple
    swatch(310, 9, band(0x002b36, 0x0d3641, 0x173f4b, 0x7177ca, 0xdd418a), band(0xefe6cf, 0xfdf6e3, 0xe7dec6, 0x268bd2, 0xd33682)), // solarized
    swatch(319, 11, band(0x262335, 0x312e40, 0x3a374a, 0x36f9f6, 0xb084eb), band(0xeae9f0, 0xfaf9ff, 0xe2e1e9, 0x2099ac, 0x9c27b0)), // synthwave84
    swatch(330, 10, band(0x1a1b26, 0x262733, 0x31323e, 0x7aa2f7, 0xff9e64), band(0xd1d2d8, 0xe1e2e7, 0xc9cbd1, 0x2b7ae6, 0xb15c00)), // tokyonight
    swatch(340, 6, band(0x000000, 0x0e0e0e, 0x191919, 0x0070f3, 0x8e4ec6), band(0xefefef, 0xffffff, 0xe7e7e7, 0x0070f3, 0x8e4ec6)), // vercel
    swatch(346, 6, band(0x101010, 0x1d1d1d, 0x282828, 0xffc799, 0xff8080), band(0xe4e4e4, 0xf4f4f4, 0xdcdcdc, 0x9c5319, 0xb32424)), // vesper
    swatch(352, 6, band(0x1f1f1f, 0x2b2b2b, 0x353535, 0x047ad6, 0xc586c0), band(0xefefef, 0xffffff, 0xe7e7e7, 0x005fb8, 0xaf00db)), // vscode
    swatch(358, 4, band(0x1f1e1d, 0x262624, 0x30302e, 0xd97757, 0x8fbcdc), band(0xf5f4ee, 0xfaf9f5, 0xe8e6dc, 0xb9552f, 0x2f6286)), // warm
    swatch(362, 10, band(0x282236, 0x332d41, 0x3c364b, 0xceb1ff, 0xffb8d1), band(0xe3d5ef, 0xf1e6fb, 0xdbcde7, 0x732bc4, 0xad1f73)), // witchhazel
    swatch(372, 7, band(0x3d3d3a, 0x444441, 0x4a4a47, 0xcc9393, 0x7f9f7f), band(0xefefdc, 0xffffef, 0xe7e7d3, 0x9c4f4f, 0x476b47)), // zenburn
];
static BUNDLED_SWATCHES: [BundledSwatch; 48] = BUNDLED_SWATCHES_INIT;

const fn bytes_lt(bytes: &[u8], a_start: usize, a_len: usize, b_start: usize, b_len: usize) -> bool {
    let min_len = if a_len < b_len { a_len } else { b_len };
    let mut k = 0;
    while k < min_len {
        let a = bytes[a_start + k];
        let b = bytes[b_start + k];
        if a != b {
            return a < b;
        }
        k += 1;
    }
    a_len < b_len
}

const _: () = {
    let ids = BUNDLED_IDS_INIT.as_bytes();
    let mut i = 0;
    let mut cursor = 0;
    while i < BUNDLED_SWATCHES_INIT.len() {
        let cur = BUNDLED_SWATCHES_INIT[i];
        let start = cur.id_off as usize;
        let len = cur.id_len as usize;
        assert!(start == cursor);
        assert!(len > 0);
        assert!(start + len <= ids.len());
        let mut j = 0;
        while j < len {
            assert!(ids[start + j] < 0x80);
            j += 1;
        }
        if i > 0 {
            let prev = BUNDLED_SWATCHES_INIT[i - 1];
            assert!(bytes_lt(ids, prev.id_off as usize, prev.id_len as usize, start, len));
        }
        cursor = start + len;
        i += 1;
    }
    assert!(cursor == ids.len());
};

/// Resolves the 5-band swatch for theme `id` in `dark` mode: precomputed for bundled themes,
/// token-derived for plugin-registered themes, else palette fallback.
pub fn resolve(id: &str, dark: bool, fallback: &Pal) -> ThemeSwatch {
    let table = &BUNDLED_SWATCHES;
    if let Some(entry) = table
        .binary_search_by(|s| s.id_str().cmp(id))
        .ok()
        .and_then(|idx| table.get(idx))
    {
        return swatch_from_hex(if dark { entry.dark } else { entry.light });
    }
    let list = themes::all();
    if let Some(info) = list.iter().find(|t| t.id == id) {
        let tok = |k: &str| info.token(dark, k).filter(|s| s.is_ascii()).and_then(rune::color::hex);
        let sidebar = tok(if dark { "background-bg-base" } else { "grey-200" })
            .or_else(|| (!dark).then(|| tok("background-bg-deep").or_else(|| tok("background-bg-base"))).flatten())
            .unwrap_or(fallback.bg_base);
        let stage = tok(if dark { "background-bg-layer-01" } else { "background-bg-base" }).unwrap_or(fallback.layer1);
        let surface = tok(if dark { "background-bg-layer-02" } else { "grey-300" })
            .or_else(|| (!dark).then(|| tok("background-bg-layer-02")).flatten())
            .unwrap_or(fallback.layer2);
        let accent = tok("background-bg-accent").unwrap_or(fallback.accent);
        let primary = tok("text-text-base").unwrap_or(accent);
        return ThemeSwatch { sidebar, stage, surface, primary, accent };
    }
    ThemeSwatch {
        sidebar: fallback.bg_base,
        stage: fallback.layer1,
        surface: fallback.layer2,
        primary: fallback.text,
        accent: fallback.accent,
    }
}

/// Renders the 60 x 12 proportional 5-band swatch (`[data-component="theme-swatch"]`).
pub fn view(p: &Pal, s: ThemeSwatch) -> El {
    row()
        .size(60.0, 12.0)
        .radius(3.0)
        .border(1.0, p.border)
        .border_layout()
        .clip_rounded(3.0)
        .child(el().w(13.0).h_full().fill(s.sidebar).border_sides([0.0, 1.0, 0.0, 0.0], p.border_muted))
        .child(el().grow(1.0).h_full().fill(s.stage))
        .child(el().w(6.0).h_full().fill(s.surface))
        .child(el().w(3.0).h_full().fill(s.primary))
        .child(el().w(2.0).h_full().fill(s.accent))
}
