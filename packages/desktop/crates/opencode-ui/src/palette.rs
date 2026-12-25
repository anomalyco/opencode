//! OpenCode's v2 tokens, resolved once per appearance from `assets/theme.json`
//! (generated from `@opencode/ui` by `tools/theme.py`).

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use rune::{Color, El, Shadow, Theme};
use rune_kit::{Kit, ScrollBarStyle};
use rune_kit::syntax::SyntaxTheme;

#[derive(Clone, Copy, Debug)]
pub struct Pal {
    pub dark: bool,
    /// The theme painted, as an index into `themes::all` (0 is OpenCode's default).
    pub theme: usize,
    /// The system's contrast theme paints the window (`themes::contrast`): where official's look
    /// shows a highlight only as a faint wash, the app adds an edge in the text colour so it
    /// stands out at least 3:1.
    pub forced: bool,
    /// High-readability timeline calibration active for this palette.
    pub readable: bool,
    /// `themes::generation` when it was built: a plugin theme reloaded under the same index
    /// builds a new palette, and what memoizes on the theme keys on both.
    pub generation: u64,
    pub bg_base: Color,
    pub bg_deep: Color,
    pub layer1: Color,
    pub layer2: Color,
    pub layer3: Color,
    pub contrast: Color,
    pub text: Color,
    pub muted: Color,
    pub faint: Color,
    pub accent: Color,
    pub icon: Color,
    pub icon_muted: Color,
    pub icon_faint: Color,
    pub icon_contrast: Color,
    pub border: Color,
    pub border_muted: Color,
    pub hover: Color,
    pub pressed: Color,
    /// `overlay-simple-overlay-scrim`: behind dialogs and the image viewer.
    pub scrim: Color,
    /// A highlighted list row: the hover overlay, lifted to alpha-light-10 in dark.
    pub row_active: Color,
    /// `state-fg-info`.
    pub info: Color,
    pub ring: Color,
    pub shadow: Color,
    /// --v2-elevation-floating's far drop.
    pub shadow_far: Color,
    /// `--v2-elevation-raised`: two drops, a 0.5px ring outside the box and, in dark, the 0.5px
    /// lit top edge (`0 -0.5px alpha-light-6`). Put them on a surface with [`Elevate::elevate`].
    pub raised: [Shadow; 4],
    /// `--v2-elevation-floating`: menus, popovers, toasts and the composer lane's cards.
    pub floating: [Shadow; 4],
    /// `--v2-elevation-overlay`: dialogs.
    pub overlay: [Shadow; 4],
    /// `color-mix(in srgb, bg-base 92%, transparent)`: the tint over a frosted surface.
    pub frost: Color,
    pub success: Color,
    pub danger: Color,
    pub warning: Color,
    pub bg_accent: Color,
    /// `--icon-interactive-base`: the code views' gutter `+`.
    pub interactive: Color,
    pub search_bg: Color,
    pub inline_code_bg: Color,
    pub selection: Color,
    /// A text field's selection: pastel OS accent wash with un-inverted text (neutral wash when
    /// unfocused); `bg_accent` + `text-text-contrast` in the contrast theme or raised contrast.
    pub field_selection: rune::SelectionStyle,
    /// The timeline's selection (`quote-highlight.css`): `blue-1100` at 10% in light, `blue-400`
    /// at 25% in dark, the text keeping its colour.
    pub timeline_selection: Color,
    /// A cancelled background shell or subagent's notice: `yellow-900`, `state-fg-warning` in dark.
    pub cancelled: Color,
    pub avatar_fg: Color,
    pub avatars: [(Color, Color); 9],
    /// The question dock's tokens (`question-prompt.css`, `button.css`).
    pub q: Question,
    /// Desktop's v1 tokens the permission dock still paints with (`theme.css`): `--text-base`
    /// for its patterns, `--text-weak` for a tool's arguments, `--icon-warning-base` for its
    /// warning. A chosen theme, which carries only v2 tokens here, gets its nearest v2 ones.
    pub v1_text_base: Color,
    pub v1_text_weak: Color,
    pub v1_icon_warning: Color,
    /// `--icon-strong-base` and `--icon-weak-base`: OpenCode's mark (`logo.tsx` `Mark`), as an
    /// empty side pane draws it.
    pub v1_icon_strong: Color,
    pub v1_icon_weak: Color,
    /// The terminal's text: Desktop's `text-stronger` (`terminal.tsx:232`).
    pub term_fg: Color,
    /// A diff's added and removed colour: `syntax-diff-add`/`-delete`; the default keeps
    /// `success` and `danger`.
    pub diff_add: Color,
    pub diff_del: Color,
    /// Text and icons on a filled accent or danger button, and a lit menu item.
    pub on_fill: Color,
    /// The scrim behind the delete confirmation; a chosen theme's `overlay-simple-overlay-scrim`.
    pub dim: Color,
    /// The settings switch's thumb (Desktop's `grey-200`, a little darker in dark).
    pub switch_thumb: Color,
    /// The surface lift under a just-arrived prompt.
    pub lift: Color,
    /// A chosen theme's code colours (Desktop's `syntax-*`); None for the default, whose code
    /// keeps rune-kit's colours.
    pub code: Option<Code>,
    /// Every theme's code colours, the default's included: replies' code blocks, as
    /// Desktop's `markdown.worker.ts` colours them.
    pub syntax: Code,
    /// `text-text-accent-hover`: a link under the pointer.
    pub accent_hover: Color,
    /// Desktop's code block fill: the v1 `background-stronger` (`.highlights`).
    pub code_bg: Color,
    /// Desktop's v1 raised surface, as `menu-v2`'s standard look draws it (the Windows app menu).
    pub standard: Standard,
    /// `state-bg-danger` and `state-border-danger`: a file's diagnostics.
    pub danger_bg: Color,
    pub danger_border: Color,
    /// A diff's colours, as Desktop's Pierre theme and file rows draw them.
    pub diff: DiffInk,
    /// The rest of Desktop's v2 semantic tokens, each theme's own.
    pub v2: V2,
    /// Optional `markdown-*` overrides resolved once from a custom or plugin theme.
    pub markdown: Option<crate::markdown_tokens::MarkdownTokens>,
}

impl Pal {
    /// `box-shadow: 0 0 0 0.5px c`, the hairline of Desktop's elevations: just outside the box,
    /// at its fractional width, as Chromium draws a box-shadow. A `border` snaps to whole device
    /// pixels instead, as a CSS border does.
    pub fn ring_out(c: Color) -> Shadow {
        Shadow { spread: 0.5, color: c, ..Shadow::default() }
    }

    /// `box-shadow: inset 0 0 0 0.5px c`: just inside the box, at its fractional width.
    pub fn ring_in(c: Color) -> Shadow {
        Shadow { spread: 0.5, color: c, inset: true, ..Shadow::default() }
    }
}

/// Desktop's v2 semantic tokens (`theme.css`, `mapping.ts`) that `Pal` doesn't carry above:
/// what rune-kit's controls paint with, so in a chosen theme they follow it.
#[derive(Clone, Copy, Debug)]
pub struct V2 {
    pub bg_inverse: Color,
    pub bg_code_path: Color,
    pub text_inverse: Color,
    pub text_code_accent: Color,
    pub text_code_path: Color,
    pub icon_inverse: Color,
    pub icon_accent: Color,
    pub icon_accent_hover: Color,
    pub border_inverse: Color,
    /// `border-border-focus`: focus rings.
    pub border_focus: Color,
    pub contrast_hover: Color,
    pub contrast_pressed: Color,
    /// `state-{bg,fg,border}-*`, the fg the icon too.
    pub success: rune_kit::StateColors,
    pub warning: rune_kit::StateColors,
    pub danger: rune_kit::StateColors,
    pub info: rune_kit::StateColors,
}

/// A diff's colours (`session-ui/src/pierre/index.ts`, `diff-changes.css`).
#[derive(Clone, Copy, Debug)]
pub struct DiffInk {
    /// `--text-diff-add-base` and `-delete-base`: a count's `+N -M` and a file's status letter.
    /// At run time they resolve to `state-fg-success` and `state-fg-danger`.
    pub add_text: Color,
    pub del_text: Color,
    /// `--icon-diff-add-base` and `-delete-base`: a file row's Created and Deleted
    /// (`message-part.css`, `[data-slot="apply-patch-change"]`), as they resolve at run time.
    pub add_icon: Color,
    pub del_icon: Color,
    /// A changed line's fill, its number cell's too.
    pub add_line: Color,
    pub del_line: Color,
    /// [`Self::add_line`] and [`Self::del_line`] laid over the diff's background, opaque, for a
    /// row drawn on a surface of another colour.
    pub add_row: Color,
    pub del_row: Color,
    /// A changed word's fill, over its line's.
    pub add_word: Color,
    pub del_word: Color,
    /// A changed word's text.
    pub add_word_text: Color,
    pub del_word_text: Color,
    /// A changed line's 2 pt bar and number.
    pub add_bar: Color,
    pub del_bar: Color,
    /// The quiet row between hunks.
    pub separator: Color,
    /// An unchanged line under the pointer (Pierre's `lineHoverHighlight`: the diff's
    /// background mixed 3% toward black, 9% toward white in dark, in Lab). A changed line keeps
    /// its fill, which Pierre mixes toward itself.
    pub hover: Color,
    /// A selected line and its number (`--diffs-bg-selection`: `bg-accent` at 20%, over the
    /// diff's background), its number in `text-accent` (`--diffs-selection-number-fg`).
    pub selected: Color,
    /// The empty side of a split row (`--diffs-bg-context-gutter`, which session-ui puts on
    /// `[data-content-buffer]` in place of Pierre's hatching).
    pub empty: Color,
}

/// `menu-v2`'s standard look: Desktop's v1 tokens, as each theme resolves them.
#[derive(Clone, Copy, Debug)]
pub struct Standard {
    /// `surface-raised-stronger-non-alpha`: the surface.
    pub surface: Color,
    /// `text-strong`: an item's label.
    pub text: Color,
    /// `text-weak`: a group's label and a disabled item's.
    pub weak: Color,
    /// `surface-raised-base-hover`: the lit item.
    pub hover: Color,
    /// `icon-base`: a submenu's chevron.
    pub icon: Color,
}

/// Desktop's `syntax-*` tokens, as `highlight-theme.tsx` assigns them to token kinds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Code {
    pub comment: Color,
    pub string: Color,
    pub keyword: Color,
    pub primitive: Color,
    pub property: Color,
    pub ty: Color,
    pub constant: Color,
    pub punctuation: Color,
    pub variable: Color,
    /// `variable.parameter`: the v1 `text-base`.
    pub parameter: Color,
    /// `link_text` in Markdown.
    pub info: Color,
    pub operator: Color,
    pub regexp: Color,
}

/// Built-in `rune-highlights` names/aliases (`@pierre/highlights` 0.7.0, pinned Rune `974a6c17c2`)
/// whose lexers can emit `title` (`Syntax::Heading`), plus disabled `asciidoc`/`rst` if re-enabled.
static HEADING_LANGS: &[&str] = &[
    "adoc", "asciidoc", "beancount", "cucumber", "feature", "gherkin", "latex", "markdown", "md", "mdc",
    "mdx", "mediawiki", "org", "restructuredtext", "rst", "tex", "typ", "typst", "wiki", "wikitext",
];

/// Whether `lang` (ASCII case- and whitespace-insensitive) can emit `Syntax::Heading` (`title`).
/// `None`, `plain`, and `Lang::AUTO` cannot.
pub fn lang_can_emit_heading(lang: Option<&str>) -> bool {
    let Some(lang) = lang.map(str::trim_ascii) else { return false };
    HEADING_LANGS.iter().any(|&k| k.eq_ignore_ascii_case(lang))
}

impl Code {
    /// Desktop's highlight theme (`highlight-theme.tsx`) on rune-kit's token kinds: functions
    /// `syntax-primitive`, numbers and constants `syntax-constant`, properties and variables
    /// `syntax-variable`, attributes `syntax-property`, headings bold `syntax-keyword`.
    pub fn syntax(&self, base: SyntaxTheme, add: Color, del: Color) -> SyntaxTheme {
        self.syntax_for_lang(base, add, del, Some("markdown"))
    }

    /// Like [`Self::syntax`], omitting the bold `Heading` weight when `lang` cannot emit
    /// `Syntax::Heading` so `SyntaxTheme::has_weights()` stays `false` with identical output.
    pub fn syntax_for_lang(&self, base: SyntaxTheme, add: Color, del: Color, lang: Option<&str>) -> SyntaxTheme {
        use rune_kit::syntax::Syntax as K;
        // `Heading`/`Link` cover `title` and `link_text`.
        let theme = [
            (K::Keyword, self.keyword), (K::String, self.string), (K::Number, self.constant),
            (K::Comment, self.comment), (K::Type, self.ty), (K::Function, self.primitive),
            (K::Property, self.variable), (K::Punctuation, self.punctuation), (K::Inserted, add),
            (K::Deleted, del), (K::Parameter, self.parameter), (K::Heading, self.keyword),
            (K::Link, self.info), (K::Operator, self.operator), (K::Regex, self.regexp),
            (K::Attribute, self.property), (K::Variable, self.variable),
        ].into_iter().fold(base, |t, (k, c)| t.with(k, c));
        if lang_can_emit_heading(lang) { theme.with_weight(K::Heading, 700.0) } else { theme }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Question {
    pub layer4: Color,
    pub border_strong: Color,
    /// `--v2-question-answer-bg-selected`: the highlighted answer.
    pub selected: Color,
    pub neutral: Color,
    pub neutral_ring: Color,
    pub neutral_shadow: Color,
    pub submit: Color,
    pub submit_ring: Color,
    pub submit_text: Color,
    pub contrast_text: Color,
    /// `border-border-focus` (`blue-500`): Classic's picked wash and keyboard ring.
    pub focus: Color,
    /// `grey-300`: the dot in a picked Classic radio.
    pub dot: Color,
}

/// Pre-parsed base and default `oc-2` RGBA tokens emitted by `build.rs` (zero Frame-0 JSON parse).
pub(crate) mod default_oc2 { include!(concat!(env!("OUT_DIR"), "/default_oc2.rs")); }

/// Upper bound on cached non-default [`Pal`] and [`Kit`] entries within a single theme generation.
const MAX_PALETTE_CACHE: usize = 64;
/// Upper bound on thread-local parsed [`Theme`] entries within a single theme generation.
const MAX_THEME_CACHE: usize = 16;

pub(crate) type ThemeKey = (usize, bool, bool);
pub(crate) type PalKey = (usize, u64, bool, bool, bool, bool, crate::field_selection::SelectionKey);
pub(crate) type KitKey = (usize, u64, bool, bool, bool, u8);
pub(crate) type GenMap<K, V> = RefCell<(u64, HashMap<K, V>)>;

// Thread-local L1 caches avoid locking `THEMED`/`KITS` on steady-state hits; `THEMED`/`KITS` stay
// shared L2 caches for `warm_launch_theme` cross-thread warming and `themes::estimated_bytes`.
thread_local! {
    pub(crate) static THEMES: RefCell<(u64, HashMap<ThemeKey, Theme>)> = RefCell::new((0, HashMap::new()));
    pub(crate) static LOCAL_THEMED: GenMap<PalKey, Arc<Pal>> = RefCell::new((0, HashMap::new()));
    pub(crate) static LOCAL_KITS: GenMap<KitKey, Arc<Kit>> = RefCell::new((0, HashMap::new()));
}

pub(crate) static PALS: [[[[crate::field_selection::PalSlot; 2]; 2]; 2]; 2] = [const { [const { [const { [const { crate::field_selection::PalSlot::new() }; 2] }; 2] }; 2] }; 2];
pub(crate) static DEFAULT_KITS: [[[OnceLock<Arc<Kit>>; 2]; 2]; 2] = [const { [const { [const { OnceLock::new() }; 2] }; 2] }; 2];
pub(crate) static THEMED: OnceLock<Mutex<HashMap<PalKey, Arc<Pal>>>> = OnceLock::new();
pub(crate) static KITS: OnceLock<Mutex<HashMap<KitKey, Arc<Kit>>>> = OnceLock::new();

fn lock_map<K, V>(m: &Mutex<HashMap<K, V>>) -> std::sync::MutexGuard<'_, HashMap<K, V>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_contrast(theme: usize) -> bool {
    if theme == 0 && crate::themes::generation() == 0 { return false; }
    crate::themes::all().get(theme).is_some_and(|i| i.id == crate::themes::CONTRAST)
}

fn hex_or(h: &str, fallback: Color) -> Color {
    if !h.is_ascii() { return fallback; }
    rune::color::hex(h).unwrap_or(fallback)
}

fn prune_local<K: Eq + std::hash::Hash + 'static, V: 'static>(
    local: &'static std::thread::LocalKey<GenMap<K, V>>, current: u64, shrink: bool, keep: impl Fn(&K) -> bool,
) {
    local.try_with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return };
        if cache.0 != current { cache.0 = current; cache.1.clear(); } else { cache.1.retain(|k, _| keep(k)); }
        if shrink { shrink_map_slack(&mut cache.1); }
    }).ok();
}

/// Drops shared and current-thread non-default [`Pal`], [`Kit`], and [`Theme`] entries from
/// superseded theme generations and releases inactive bundled theme JSON maps.
pub(crate) fn prune_stale() {
    let current = crate::themes::generation();
    if let Some(lock) = THEMED.get() { lock_map(lock).retain(|k, _| k.1 == current); }
    if let Some(lock) = KITS.get() { lock_map(lock).retain(|k, _| k.1 == current); }
    prune_local(&LOCAL_THEMED, current, false, |_| true);
    prune_local(&LOCAL_KITS, current, false, |_| true);
    prune_local(&THEMES, current, false, |_| true);
    crate::themes::prune_except_active();
}

fn shrink_map_slack<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>) {
    if map.is_empty() {
        map.shrink_to_fit();
    } else if map.capacity() > map.len().max(4) * 2 {
        let len = map.len();
        map.shrink_to(len);
    }
}

fn prune_shared<K: Eq + std::hash::Hash, V>(slot: &OnceLock<Mutex<HashMap<K, V>>>, keep: impl Fn(&K) -> bool) {
    if let Some(lock) = slot.get() { let mut map = lock_map(lock); map.retain(|k, _| keep(k)); shrink_map_slack(&mut map); }
}

/// Drops shared and current-thread non-active [`Pal`], [`Kit`], and [`Theme`] entries at rest so
/// previewing themes in Settings does not pin stale palette/theme tables indefinitely.
pub(crate) fn prune_inactive_on_rest() {
    let active = crate::themes::active();
    let current = crate::themes::generation();
    let keep_pal = |k: &PalKey| k.0 == active && k.1 == current && crate::field_selection::is_current_selection(k.6, k.2);
    let keep_kit = |k: &KitKey| k.0 == active && k.1 == current;
    prune_shared(&THEMED, keep_pal);
    prune_shared(&KITS, keep_kit);
    prune_local(&LOCAL_THEMED, current, true, keep_pal);
    prune_local(&LOCAL_KITS, current, true, keep_kit);
    prune_local(&THEMES, current, true, |k| k.0 == active);
}

/// Token `name` of the active theme in this appearance (a Desktop CSS variable without its
/// `--`: `text-strong`, `background-bg-layer-04`), for what draws by name rather than through
/// [`Pal`]. Each theme is read once per theme generation.
pub fn token(dark: bool, name: &str) -> Option<Color> {
    let theme = crate::themes::active();
    let generation = crate::themes::generation();
    if theme == 0 && generation == 0 { return default_oc2::color(dark, name); }
    let key = (theme, dark, rune::theme::blends_srgb());
    THEMES.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.0 != generation { cache.0 = generation; cache.1.clear(); }
        if let Some(read) = cache.1.get(&key) { return read.try_color(name); }
        let (parsed, _) = load_theme(theme, dark)?;
        let color = parsed.try_color(name);
        if crate::themes::generation() == generation {
            crate::themes::ensure_rest_hook();
            if cache.1.len() >= MAX_THEME_CACHE { cache.1.clear(); }
            cache.1.insert(key, parsed);
        }
        color
    })
}

/// Parses a theme [`serde_json::Value`] via [`Theme::from_json`], rejecting non-ASCII `#...`
/// tokens so older `rune-core::color::hex` slices on 3-byte UTF-8 sequences can never panic on
/// corrupt themes.
pub(crate) fn parse_theme_value(v: &serde_json::Value, dark: bool) -> Result<Theme, String> {
    for section in ["palette", if dark { "dark" } else { "light" }] {
        if let Some(obj) = v.get(section).and_then(serde_json::Value::as_object)
            && let Some((k, _)) = obj.iter().find(|(_, val)| val.as_str().is_some_and(|s| s.starts_with('#') && !s.is_ascii()))
        {
            return Err(format!("theme: non-ASCII hex value for {section}.{k}"));
        }
    }
    Theme::from_json(&v.to_string(), dark)
}

fn default_theme(dark: bool) -> Option<Theme> {
    crate::themes::value_for_mode(0, dark).and_then(|v| parse_theme_value(&v, dark).ok())
        .or_else(|| crate::themes::base_theme_value().and_then(|v| parse_theme_value(v, dark).ok()))
}

fn load_theme(theme: usize, dark: bool) -> Option<(Theme, bool)> {
    use std::io::Write as _;
    if theme == 0 && crate::themes::generation() == 0 { return default_theme(dark).map(|t| (t, false)); }
    if let Some(v) = crate::themes::value_for_mode(theme, dark) {
        match parse_theme_value(&v, dark) {
            Ok(t) => return Some((t, false)),
            Err(err) => { writeln!(std::io::stderr(), "opencode-ui: warning=malformed_theme_json theme={theme} dark={dark} error={err:?} fallback=default").ok(); }
        }
    } else if theme > 0 {
        writeln!(std::io::stderr(), "opencode-ui: warning=missing_theme_json theme={theme} dark={dark} fallback=default").ok();
    }
    default_theme(dark).map(|t| (t, true))
}

fn fallback_theme(dark: bool) -> Theme {
    default_theme(dark).unwrap_or_else(|| {
        let empty = if dark { serde_json::json!({ "name": "fallback", "dark": {} }) } else { serde_json::json!({ "name": "fallback", "light": {} }) };
        match parse_theme_value(&empty, dark) { Ok(t) => t, Err(err) => unreachable!("empty theme JSON always parses: {err}") }
    })
}

fn resolve_color(t: &Theme, fallback: &OnceCell<Option<Theme>>, dark: bool, name: &str) -> Color {
    if let Some(c) = t.try_color(name) { return c; }
    let def = if crate::themes::generation() == 0 { default_oc2::color(dark, name) } else { fallback.get_or_init(|| default_theme(dark)).as_ref().and_then(|d| d.try_color(name)) };
    if let Some(c) = def { return c; }
    { use std::io::Write as _; writeln!(std::io::stderr(), "opencode-ui: warning=missing_theme_token token={name:?} dark={dark} fallback=neutral").ok(); }
    if dark { Color::WHITE } else { Color::BLACK }
}

#[derive(Clone, Copy)]
struct Tok(u16, &'static str);
const fn tok(name: &'static str) -> Tok { Tok(default_oc2::slot(name), name) }
macro_rules! k { ($n:literal) => { const { crate::palette::tok($n) } }; }

static AVATAR_TOKENS: [(Tok, Tok); 9] = [
    (tok("avatar-bg-orange"), tok("avatar-border-orange")), (tok("avatar-bg-yellow"), tok("avatar-border-yellow")), (tok("avatar-bg-cyan"), tok("avatar-border-cyan")),
    (tok("avatar-bg-green"), tok("avatar-border-green")), (tok("avatar-bg-red"), tok("avatar-border-red")), (tok("avatar-bg-pink"), tok("avatar-border-pink")),
    (tok("avatar-bg-blue"), tok("avatar-border-blue")), (tok("avatar-bg-purple"), tok("avatar-border-purple")), (tok("avatar-bg-gray"), tok("avatar-border-gray")),
];
static STATE_TOKENS: [(Tok, Tok, Tok); 4] = [
    (tok("state-fg-success"), tok("state-bg-success"), tok("state-border-success")), (tok("state-fg-warning"), tok("state-bg-warning"), tok("state-border-warning")),
    (tok("state-fg-danger"), tok("state-bg-danger"), tok("state-border-danger")), (tok("state-fg-info"), tok("state-bg-info"), tok("state-border-info")),
];

#[derive(Clone, Copy)]
enum ThemeSrc<'a> { Default { mode: usize, blend_bg: Color }, Loaded { theme: &'a Theme, fallback: &'a OnceCell<Option<Theme>>, dark: bool } }
impl ThemeSrc<'_> {
    fn color(&self, id: Tok) -> Color { match *self { Self::Default { mode, blend_bg } => rune::theme::for_blend(default_oc2::color_at(mode, id.0), blend_bg), Self::Loaded { theme, fallback, dark } => resolve_color(theme, fallback, dark, id.1) } }
    fn try_color(&self, id: Tok) -> Option<Color> { match *self { Self::Default { mode, blend_bg } => Some(rune::theme::for_blend(default_oc2::color_at(mode, id.0), blend_bg)), Self::Loaded { theme, .. } => theme.try_color(id.1) } }
    fn alpha(&self, c: Color, a: f32) -> Color { match *self { Self::Default { blend_bg, .. } => rune::theme::for_blend(c.alpha(a), blend_bg), Self::Loaded { theme, .. } => theme.alpha(c, a) } }
}

fn build(theme: usize, generation: u64, dark: bool, raised: bool, readable: bool, active_sel: crate::field_selection::ActiveSelection) -> Pal {
    let fallback = OnceCell::new();
    let (loaded, fell_back) = if theme == 0 && generation == 0 {
        (None, false)
    } else {
        let (parsed, fb) = load_theme(theme, dark).unwrap_or_else(|| (fallback_theme(dark), true));
        (Some(parsed), fb)
    };
    let t = match loaded.as_ref() {
        Some(theme) => ThemeSrc::Loaded { theme, fallback: &fallback, dark },
        None => { let mode = usize::from(dark); ThemeSrc::Default { mode, blend_bg: default_oc2::color_at(mode, default_oc2::BLEND_BG_SLOT) } }
    };
    let c = |id: Tok| t.color(id);
    let (text, layer2, bg_accent) = (c(k!("text-text-base")), c(k!("background-bg-layer-02")), c(k!("background-bg-accent")));
    let (themed, success, danger, code_bg) = (theme > 0 && !fell_back, c(k!("state-fg-success")), c(k!("state-fg-danger")), c(k!("background-stronger")));
    let (diff_add, diff_del) = if themed { (c(k!("syntax-diff-add")), c(k!("syntax-diff-delete"))) } else { (success, danger) };
    let pick = |d: Tok, l: Tok| c(if dark { d } else { l });
    let hex = |h: &str| hex_or(h, text);
    // `highlight-theme.tsx:13,27,31,56,61` and `resolve.ts:368,405` resolve plain code, diff base
    // ink, `variable.parameter`, and `syntax-regexp` from each theme's resolved `--text-base`
    // rather than `v1_text_base`'s `text-text-muted` fallback on non-default themes.
    let code_text_base = t.try_color(k!("text-base")).unwrap_or_else(|| if themed { text } else { hex(if dark { "#a0a0a0" } else { "#6f6f6f" }) });
    let oc2 = |id: Tok, d: &str, l: &str| if themed { c(id) } else { hex(if dark { d } else { l }) };
    let [st_ok, st_warn, st_danger, st_info] = STATE_TOKENS.map(|(fg, bg, border)| { let fg = c(fg); rune_kit::StateColors { bg: c(bg), fg, border: c(border), icon: fg } });
    let syntax = Code {
        comment: c(k!("syntax-comment")), string: c(k!("syntax-string")), keyword: c(k!("syntax-keyword")),
        primitive: c(k!("syntax-primitive")), property: c(k!("syntax-property")), ty: c(k!("syntax-type")),
        constant: c(k!("syntax-constant")), punctuation: c(k!("syntax-punctuation")), variable: c(k!("syntax-variable")),
        parameter: code_text_base,
        info: t.try_color(k!("syntax-info")).unwrap_or_else(|| hex(if dark { "#facffe" } else { "#8c1896" })),
        operator: c(k!("syntax-operator")),
        regexp: t.try_color(k!("syntax-regexp")).unwrap_or(code_text_base),
    };
    let forced = raised || is_contrast(theme);
    Pal {
        dark, theme, readable, generation, on_fill: Color::WHITE,
        // The contrast theme's highlights, also over any theme when the system asks for more contrast.
        forced,
        markdown: if forced || fell_back { None } else { loaded.as_ref().and_then(crate::markdown_tokens::MarkdownTokens::from_theme) },
        dim: if themed { c(k!("overlay-simple-overlay-scrim")) } else { Color::BLACK.alpha(if dark { 0.5 } else { 0.25 }) },
        switch_thumb: if dark { hex_or("#d9d9d9", Color::WHITE) } else { Color::WHITE },
        lift: if dark { text } else { Color::WHITE },
        // Resolved `oc-2` `--text-stronger` (`terminal.tsx:232`, `themes.json:6,31`): `#171717` light / `#ededed` dark.
        term_fg: oc2(k!("text-stronger"), "#ededed", "#171717"),
        diff_add, diff_del, accent_hover: c(k!("text-text-accent-hover")), code_bg,
        danger_bg: c(k!("state-bg-danger")), danger_border: c(k!("state-border-danger")),
        diff: diff_ink(&t, themed, dark, diff_add, diff_del, text, code_bg, bg_accent),
        v2: V2 {
            bg_inverse: c(k!("background-bg-inverse")), bg_code_path: c(k!("background-bg-code-path")),
            text_inverse: c(k!("text-text-inverse")), text_code_accent: c(k!("text-text-code-accent")),
            text_code_path: c(k!("text-text-code-path")), icon_inverse: c(k!("icon-icon-inverse")),
            icon_accent: c(k!("icon-icon-accent")), icon_accent_hover: c(k!("icon-icon-accent-hover")),
            border_inverse: c(k!("border-border-inverse")), border_focus: c(k!("border-border-focus")),
            contrast_hover: c(k!("overlay-simple-overlay-contrast-hover")),
            contrast_pressed: c(k!("overlay-simple-overlay-contrast-pressed")),
            success: st_ok, warning: st_warn, danger: st_danger, info: st_info,
        },
        standard: Standard {
            surface: c(k!("surface-raised-stronger-non-alpha")), text: c(k!("text-strong")),
            weak: c(k!("text-weak")), hover: c(k!("surface-raised-base-hover")), icon: c(k!("icon-base")),
        },
        code: themed.then_some(syntax), syntax,
        // Resolved `oc-2` `--text-base` / `--text-weak` / `--icon-warning-base` (`oc-2.json:20-21,273-274`, `theme/resolve.ts:17,327`).
        v1_text_base: oc2(k!("text-text-muted"), "#a0a0a0", "#6f6f6f"), v1_text_weak: oc2(k!("text-text-faint"), "#707070", "#8f8f8f"),
        v1_icon_warning: oc2(k!("state-fg-warning"), "#c78b05", "#f9b13f"),
        v1_icon_strong: if themed { loaded.as_ref().and_then(|th| th.try_color("icon-strong-base")).unwrap_or_else(|| c(k!("icon-icon-base"))) } else { hex(if dark { "#ededed" } else { "#171717" }) },
        v1_icon_weak: oc2(k!("icon-icon-faint"), "#343434", "#dbdbdb"),
        bg_base: c(k!("background-bg-base")), bg_deep: c(k!("background-bg-deep")),
        layer1: c(k!("background-bg-layer-01")), layer2, layer3: c(k!("background-bg-layer-03")),
        contrast: c(k!("background-bg-contrast")), text, muted: c(k!("text-text-muted")),
        faint: c(k!("text-text-faint")), accent: c(k!("text-text-accent")),
        icon: c(k!("icon-icon-base")), icon_muted: c(k!("icon-icon-muted")),
        icon_faint: c(k!("icon-icon-faint")), icon_contrast: c(k!("icon-icon-contrast")),
        border: c(k!("border-border-base")), border_muted: c(k!("border-border-muted")),
        hover: c(k!("overlay-simple-overlay-hover")), pressed: c(k!("overlay-simple-overlay-pressed")),
        scrim: c(k!("overlay-simple-overlay-scrim")), row_active: pick(k!("alpha-light-10"), k!("overlay-simple-overlay-hover")),
        info: c(k!("state-fg-info")),
        ring: pick(k!("alpha-light-16"), k!("alpha-dark-12")), shadow: pick(k!("alpha-dark-30"), k!("alpha-dark-8")), shadow_far: pick(k!("alpha-dark-30"), k!("alpha-dark-4")),
        raised: elevation(&c, dark, 2.0), floating: elevation(&c, dark, 8.0), overlay: elevation(&c, dark, 16.0),
        frost: t.alpha(c(k!("background-bg-base")), 0.92), success, danger, warning: c(k!("state-fg-warning")), bg_accent,
        interactive: c(k!("icon-interactive-base")), search_bg: t.alpha(layer2, 0.6),
        inline_code_bg: t.alpha(text, 0.08), selection: t.alpha(c(k!("text-text-accent")), 0.3),
        field_selection: crate::field_selection::field_selection(dark, active_sel, (is_contrast(theme) || (raised && !cfg!(target_os = "macos"))).then(|| (bg_accent, c(k!("text-text-contrast")))), |c, a| t.alpha(c, a)),
        timeline_selection: if dark { t.alpha(c(k!("blue-400")), 0.25) } else { t.alpha(c(k!("blue-1100")), 0.1) },
        cancelled: pick(k!("state-fg-warning"), k!("yellow-900")), avatar_fg: c(k!("avatar-fg")),
        avatars: AVATAR_TOKENS.map(|(bg, border)| (c(bg), c(border))),
        q: Question {
            layer4: c(k!("background-bg-layer-04")), border_strong: c(k!("border-border-strong")),
            selected: if dark { t.alpha(c(k!("blue-500")), 0x26 as f32 / 255.0) } else if themed { t.alpha(c(k!("blue-500")), 0x14 as f32 / 255.0) } else { hex_or("#f5f8ff", Color::WHITE) },
            neutral: c(k!("background-bg-button-neutral")), neutral_ring: pick(k!("alpha-light-20"), k!("alpha-dark-14")),
            neutral_shadow: pick(k!("alpha-dark-40"), k!("alpha-dark-10")), submit: c(k!("background-bg-icon-button-contrast")),
            submit_ring: pick(k!("alpha-light-40"), k!("grey-800")), submit_text: pick(k!("text-text-inverse"), k!("text-text-contrast")),
            contrast_text: c(k!("text-text-contrast")), focus: c(k!("border-border-focus")), dot: c(k!("grey-300")),
        },
    }
}

pub trait Elevate {
    /// Lifts a surface by a back-to-front elevation (`[far, near, ring, top]`, e.g. `p.raised`,
    /// `p.floating`, `p.overlay`), skipping blurred drops on settled software renderers.
    fn elevate(self, elevation: [Shadow; 4]) -> Self;
}

impl Elevate for El {
    fn elevate(self, elevation: [Shadow; 4]) -> El {
        let soft = crate::style::settled_software();
        elevation.into_iter().filter(|s| !soft || s.blur <= 0.0).fold(self, El::box_shadow)
    }
}

/// Desktop's `--v2-elevation-raised` (`far` 2), `-floating` (8) and `-overlay` (16), stored
/// back-to-front (`[far, near, ring, top]`, matching CSS paint order when folded forward): a far
/// and near drop, the 0.5px outer ring, and dark's 0.5px lit top edge (`theme.css`, `mapping.ts`).
fn elevation(c: &impl Fn(Tok) -> Color, dark: bool, far: f32) -> [Shadow; 4] {
    let drop = |y: f32, blur: f32, spread: f32, color| Shadow { y, blur, spread, color, ..Shadow::default() };
    let near = far / 2.0;
    if dark {
        return [drop(far, far * 2.0, 0.0, c(k!("alpha-dark-30"))), drop(near, near * 2.0, 0.0, c(k!("alpha-dark-30"))), drop(0.0, 0.0, 0.5, c(k!("alpha-light-16"))), drop(-0.5, 0.0, 0.0, c(k!("alpha-light-6")))];
    }
    // Only raised pulls its near drop in by 1px.
    [drop(far, far * 2.0, 0.0, c(k!("alpha-dark-4"))), drop(near, near * 2.0, if far == 2.0 { -1.0 } else { 0.0 }, c(k!("alpha-dark-8"))), drop(0.0, 0.0, 0.5, c(k!("alpha-dark-12"))), Shadow::default()]
}

/// Pierre's diff colours over Desktop's v2 green and red ramps; a theme without those ramps
/// tints with its own diff colours instead.
#[allow(clippy::too_many_arguments)]
fn diff_ink(t: &ThemeSrc<'_>, themed: bool, dark: bool, add: Color, del: Color, text: Color, bg: Color, bg_accent: Color) -> DiffInk {
    let ramp = |id: Tok, or: Color| if themed { or } else { t.try_color(id).unwrap_or(or) };
    let hex = |s: &str, or: Color| if themed { or } else { hex_or(s, or) };
    let (green, red) = (ramp(k!("green-600"), add), ramp(k!("red-600"), del));
    let (fill, word) = if dark { (0.1, 0.4) } else { (0.05, 0.2) };
    let mixer = if dark { Color::WHITE } else { Color::BLACK };
    let add_fill = if dark { ramp(k!("green-800"), add) } else { green };
    DiffInk {
        add_text: add, del_text: del,
        add_icon: if dark { hex("#c4ffc0", add) } else { hex("#167517", add) },
        del_icon: if dark { hex("#ec2f14", del) } else { hex("#fa3012", del) },
        add_line: t.alpha(add_fill, fill), del_line: t.alpha(red, fill),
        add_row: over(bg, add_fill, fill), del_row: over(bg, red, fill),
        add_word: t.alpha(green, word), del_word: t.alpha(red, word),
        add_word_text: if dark { text } else { ramp(k!("green-1200"), text) },
        del_word_text: if dark { text } else { ramp(k!("red-1200"), text) },
        add_bar: if dark { ramp(k!("green-400"), add) } else { ramp(k!("green-900"), add) },
        del_bar: if dark { ramp(k!("red-500"), del) } else { ramp(k!("red-800"), del) },
        separator: mix_lab(bg, mixer, if dark { 0.05 } else { 0.02 }),
        hover: mix_lab(bg, mixer, if dark { 0.09 } else { 0.03 }),
        selected: over(bg, bg_accent, 0.2),
        empty: mix_lab(bg, mixer, if dark { 0.075 * 0.45 } else { 0.015 * 0.9 }),
    }
}

/// `c` at opacity `a` laid over the opaque `bg` as Chromium paints it, in sRGB: Skia
/// premultiplies the colour into 8 bits, adds the backdrop's share and rounds, so 6% accent
/// over `#151515` comes out `#181a23` where exact arithmetic gives `#171922`. Opaque, so it
/// paints alike in either blend mode.
pub fn over(bg: Color, c: Color, a: f32) -> Color {
    use rune::color::{srgb_decode, srgb_encode};
    let m = |b: f32, f: f32| srgb_decode(((a * srgb_encode(f) * 255.0).round() + (1.0 - a) * srgb_encode(b) * 255.0).round() / 255.0);
    Color { r: m(bg.r, c.r), g: m(bg.g, c.g), b: m(bg.b, c.b), a: 1.0 }
}

/// `top` over the opaque `bottom`, blended in sRGB as a browser does, as one opaque colour.
pub fn flat(top: Color, bottom: Color) -> Color {
    let srgb = |c: Color| {
        let h = c.hex();
        [1, 3, 5].map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0) as f32)
    };
    let (t, b) = (srgb(top), srgb(bottom));
    let m = |i: usize| (t[i] * top.a + b[i] * (1.0 - top.a)).round() as u8;
    rune::color::hex(&format!("#{:02x}{:02x}{:02x}", m(0), m(1), m(2))).unwrap_or(bottom)
}

/// `t` of the way from `a` to `b` in CIE Lab, as CSS `color-mix(in lab, a, b t)` mixes:
/// session-ui's `--diffs-bg-separator-override`.
pub(crate) fn mix_lab(a: Color, b: Color, t: f32) -> Color {
    const M: [[f32; 3]; 3] = [[0.4124, 0.3576, 0.1805], [0.2126, 0.7152, 0.0722], [0.0193, 0.1192, 0.9505]];
    const INV: [[f32; 3]; 3] = [[3.2406, -1.5372, -0.4986], [-0.9689, 1.8758, 0.0415], [0.0557, -0.2040, 1.0570]];
    const WHITE: [f32; 3] = [0.9505, 1.0, 1.089];
    let f = |v: f32| if v > 0.008856 { v.cbrt() } else { 7.787 * v + 16.0 / 116.0 };
    let finv = |v: f32| {
        let v3 = v * v * v;
        if v3 > 0.008856 { v3 } else { (v - 16.0 / 116.0) / 7.787 }
    };
    let lab = |c: Color| {
        let xyz = M.map(|r| r[0] * c.r + r[1] * c.g + r[2] * c.b);
        let [x, y, z] = [0, 1, 2].map(|i| f(xyz[i] / WHITE[i]));
        [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
    };
    let (la, lb) = (lab(a), lab(b));
    let [l, aa, bb] = [0, 1, 2].map(|i| la[i] + (lb[i] - la[i]) * t);
    let y = (l + 16.0) / 116.0;
    let xyz = [finv(y + aa / 500.0) * WHITE[0], finv(y) * WHITE[1], finv(y - bb / 200.0) * WHITE[2]];
    let [r, g, b2] = INV.map(|r| (r[0] * xyz[0] + r[1] * xyz[1] + r[2] * xyz[2]).clamp(0.0, 1.0));
    Color { r, g, b: b2, a: a.a + (b.a - a.a) * t }
}
fn insert_bounded<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, Arc<V>>, key: K, value: &Arc<V>) {
    if map.len() >= MAX_PALETTE_CACHE && !map.contains_key(&key) { map.clear(); }
    map.insert(key, Arc::clone(value));
}
fn cached_by_generation<K: Copy + Eq + std::hash::Hash + 'static, V: 'static>(
    local: &'static std::thread::LocalKey<GenMap<K, Arc<V>>>, slot: &'static OnceLock<Mutex<HashMap<K, Arc<V>>>>,
    key: K, generation: u64, key_gen: impl Fn(&K) -> u64, build: impl FnOnce() -> V,
) -> Arc<V> {
    if let Some(hit) = local.try_with(|cell| {
        let Ok(mut c) = cell.try_borrow_mut() else { return None };
        if c.0 == generation { return c.1.get(&key).map(Arc::clone); }
        if c.0 < generation { c.0 = generation; c.1.clear(); }
        None
    }).ok().flatten() { return hit; }
    let shared = slot.get_or_init(|| Mutex::new(HashMap::new()));
    let found = {
        let mut map = lock_map(shared);
        let hit = map.get(&key).map(Arc::clone);
        if hit.is_none() { map.retain(|k, _| key_gen(k) == generation); }
        hit
    };
    let value = if let Some(v) = found {
        if crate::themes::generation() != generation { return v; }
        v
    } else {
        let built = Arc::new(build());
        if crate::themes::generation() != generation { return built; }
        let mut map = lock_map(shared);
        map.retain(|k, _| key_gen(k) == generation);
        if let Some(existing) = map.get(&key) { Arc::clone(existing) } else { insert_bounded(&mut map, key, &built); built }
    };
    crate::themes::ensure_rest_hook();
    local.try_with(|cell| {
        let Ok(mut c) = cell.try_borrow_mut() else { return };
        if c.0 < generation { c.0 = generation; c.1.clear(); }
        if c.0 == generation { insert_bounded(&mut c.1, key, &value); }
    }).ok();
    value
}

pub use crate::field_selection::{PalGuard, enter_scoped as enter};
/// The tokens for an appearance in this thread's theme (`themes::active`), cached per theme
/// generation and released when themes reload or unload.
pub fn pal(dark: bool) -> Arc<Pal> {
    let (srgb, theme) = (rune::theme::blends_srgb(), crate::themes::active());
    let (raised, readable) = (crate::themes::raised_contrast(), crate::readability::active());
    let generation = if theme == 0 { 0 } else { crate::themes::generation() };
    if let Some(hit) = crate::field_selection::get_scoped((theme, generation, dark, srgb, raised, readable, crate::glass::stamp())) { return hit; }
    let active_sel = crate::field_selection::capture(dark);
    if theme == 0 {
        return PALS[dark as usize][srgb as usize][raised as usize][readable as usize].get_or_build(dark, active_sel, |sel| {
            rune::theme::with_blend(srgb, || build(0, crate::themes::generation(), dark, raised, readable, sel))
        });
    }
    let key = (theme, generation, dark, srgb, raised, readable, active_sel.key());
    cached_by_generation(&LOCAL_THEMED, &THEMED, key, generation, |k| k.1, || {
        rune::theme::with_blend(srgb, || build(theme, generation, dark, raised, readable, active_sel))
    })
}

/// The one rune-kit Kit, for markdown, code, diffs and the odometer: OpenCode's kit, its
/// colours taken from `p` in a chosen theme so it follows the theme (the default keeps it as is).
/// Cached per theme generation and released when themes reload or unload.
pub fn kit(p: &Pal) -> Arc<Kit> {
    let srgb = rune::theme::blends_srgb();
    let glass = crate::glass::stamp();
    if p.theme == 0 && glass == 0 {
        return Arc::clone(DEFAULT_KITS[p.dark as usize][srgb as usize][p.readable as usize].get_or_init(|| Arc::new(kit_from(p))));
    }
    if p.generation != crate::themes::generation() { return Arc::new(kit_from(p)); }
    let key = (p.theme, p.generation, p.dark, srgb, p.readable, glass);
    cached_by_generation(&LOCAL_KITS, &KITS, key, p.generation, |k| k.1, || kit_from(p))
}

/// The timeline's and Settings' scroll bar thumb, as OpenCode Desktop's ScrollView draws it
/// (scroll-view.css): an overlay hidden at rest and shown while the pointer is over the area or it
/// scrolls, a 4 point `border_muted` pill that turns `border_strong` under the pointer.
pub fn scroll_bar(p: &Pal) -> ScrollBarStyle {
    ScrollBarStyle::scroll_view(&kit(p)).thumb(p.border_muted).thumb_hover(p.q.border_strong)
}

fn kit_from(p: &Pal) -> Kit {
    let mut k = rune_theme_opencode::kit(p.dark).clone();
    // The kit's controls ring in the app's `border-focus` (`assets/theme.json`), the same as
    // `crate::focus`, in the default theme too.
    k.c.border_focus = p.v2.border_focus;
    if p.theme == 0 && !crate::glass::is_active() {
        return k;
    }
    let c = &mut k.c;
    (c.page, c.bg_base, c.bg_deep, c.layer_01, c.layer_02, c.layer_03, c.layer_04) = (p.bg_deep, p.bg_base, p.bg_deep, p.layer1, p.layer2, p.layer3, p.q.layer4);
    (c.bg_contrast, c.bg_accent, c.bg_button_neutral, c.bg_icon_button_contrast) = (p.contrast, p.bg_accent, p.q.neutral, p.q.submit);
    (c.text_base, c.text_muted, c.text_faint, c.text_accent, c.text_contrast) = (p.text, p.muted, p.faint, p.accent, p.q.contrast_text);
    (c.icon_base, c.icon_muted, c.icon_faint, c.icon_contrast) = (p.icon, p.icon_muted, p.icon_faint, p.icon_contrast);
    (c.border_base, c.border_muted, c.border_strong) = (p.border, p.border_muted, p.q.border_strong);
    (c.hover, c.pressed, c.scrim) = (p.hover, p.pressed, p.scrim);
    let v = &p.v2;
    (c.bg_inverse, c.text_inverse, c.icon_inverse, c.icon_accent) = (v.bg_inverse, v.text_inverse, v.icon_inverse, v.icon_accent);
    (c.std_icon, c.std_icon_strong, c.std_icon_invert, c.icon_weaker) = (p.standard.icon, p.v1_icon_strong, v.icon_inverse, p.icon_faint);
    (c.submit_fg, c.submit_icon) = (p.q.submit_text, if p.dark { v.icon_inverse } else { p.q.contrast_text });
    for (state, theirs, fg) in [(&mut c.success, v.success, p.diff_add), (&mut c.danger, v.danger, p.diff_del), (&mut c.warning, v.warning, p.warning), (&mut c.info, v.info, p.info)] {
        *state = rune_kit::StateColors { fg, icon: fg, ..theirs };
    }
    // The system contrast theme (`forced-colors: active`): fields draw a text-colour edge and
    // focus as a ring in its highlight, the accent there (opencode#65100).
    k.forced = is_contrast(p.theme).then_some(p.bg_accent);
    k
}

