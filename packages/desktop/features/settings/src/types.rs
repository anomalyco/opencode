//! Core preference value types owned by Settings: color scheme, interface layout, terminal
//! dock placement, notification kinds, reduce motion, text rendering, bundled font tables,
//! zoom levels, and Windows shell prompt-mark targets.

use std::borrow::Cow;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

use rune::{FontSmoothing, SmoothingSupport};

pub use opencode_runtime::{DockPlacement, NotifyKind, NotifyKinds, ZOOM_LEVELS, ZOOM_MAX, ZOOM_MIN, step_zoom};

use crate::prefs::named_enum;

named_enum! {
    /// Desktop's colour scheme preference (`appearance`).
    Scheme {
        System => "system", "theme.scheme.system",
        Light => "light", "theme.scheme.light",
        Dark => "dark", "theme.scheme.dark",
    } default_str System
}

impl Scheme {
    /// Maps this preference to Rune's native window color scheme (`App::color_scheme`,
    /// `Tx::set_color_scheme`).
    pub const fn color_scheme(self) -> rune::ColorScheme {
        match self {
            Self::System => rune::ColorScheme::System,
            Self::Light => rune::ColorScheme::Light,
            Self::Dark => rune::ColorScheme::Dark,
        }
    }
}

named_enum! {
    /// Where the navigation lives, derived from it ([`crate::Settings::effective_tab_layout`]).
    TabLayout {
        /// "Top tabs": a strip in the titlebar. Desktop's default.
        Horizontal => "horizontal", "settings.general.row.interfaceMode.top",
        /// "Side tabs": a list in the sidebar.
        Vertical => "vertical", "settings.general.row.interfaceMode.side",
    } default Horizontal
}

impl TabLayout {
    /// The side column has a sidebar; top tabs have none, so ⇧⌘B does nothing there.
    pub fn has_sidebar(self) -> bool {
        self == Self::Vertical
    }
}

named_enum! {
    /// Settings › Appearance › Reduce motion.
    ReduceMotion {
        System => "system", "settings.appearance.row.reduceMotion.system",
        On => "on", "settings.appearance.row.reduceMotion.on",
        Off => "off", "settings.appearance.row.reduceMotion.off",
    } default System
}

named_enum! {
    /// Settings › Appearance › Screen reader (`rune.settings`'s `"screenReader"`).
    ScreenReaderMode {
        Auto => "auto", "rune.rename.auto",
        On => "on", "settings.appearance.row.reduceMotion.on",
        Off => "off", "settings.appearance.row.reduceMotion.off",
    } default Auto
}

impl ScreenReaderMode {
    /// Parses an `OPENCODE_ACCESSIBILITY` environment override.
    #[cfg(not(target_arch = "wasm32"))]
    fn from_env(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed == "1"
            || trimmed.eq_ignore_ascii_case("on")
            || trimmed.eq_ignore_ascii_case("true")
            || trimmed.eq_ignore_ascii_case("reader")
        {
            Some(Self::On)
        } else if trimmed == "0"
            || trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("false")
            || trimmed.eq_ignore_ascii_case("visual")
        {
            Some(Self::Off)
        } else {
            None
        }
    }

    /// Cached `OPENCODE_ACCESSIBILITY` override (native only; `None` on `wasm32`).
    #[inline]
    pub fn env_override() -> Option<Self> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            static OVERRIDE: OnceLock<Option<ScreenReaderMode>> = OnceLock::new();
            *OVERRIDE.get_or_init(|| {
                std::env::var_os("OPENCODE_ACCESSIBILITY")
                    .and_then(|v| v.into_string().ok())
                    .as_deref()
                    .and_then(Self::from_env)
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }

    /// Resolves whether assistive/screen-reader behavior is active given a runtime probe.
    #[inline]
    pub const fn resolve(self, detected: bool) -> bool {
        match self {
            Self::Auto => detected,
            Self::On => true,
            Self::Off => false,
        }
    }

    /// Like [`Self::resolve`], invoking `detected` only when this mode is [`Self::Auto`].
    #[inline]
    pub fn resolve_with(self, detected: impl FnOnce() -> bool) -> bool {
        match self {
            Self::Auto => detected(),
            Self::On => true,
            Self::Off => false,
        }
    }
}

named_enum! {
    /// Settings › Appearance › Renderer (`rune.settings`'s `"renderer"`).
    Renderer {
        Auto => "auto", "rune.renderer.auto",
        Gpu => "gpu", "rune.renderer.gpu",
        Cpu => "cpu", "rune.renderer.cpu",
    } default Auto
}

impl Renderer {
    /// Maps this preference to Rune's CPU-first startup and handover policy (`App::cpu_first`).
    ///
    /// `Self::Gpu` maps to [`rune::CpuFirst::Gpu`] so startup still opens on the CPU renderer
    /// (`CpuPainter` on desktop, 2D canvas on web) instead of blocking on synchronous GPU
    /// initialization, then hands over to the GPU in the background once ready—including
    /// software/fallback adapters (WARP, lavapipe/llvmpipe, software WebGPU/WebGL2).
    pub const fn cpu_first(self) -> rune::CpuFirst {
        match self {
            Self::Auto => rune::CpuFirst::Auto,
            Self::Gpu => rune::CpuFirst::Gpu,
            Self::Cpu => rune::CpuFirst::Only,
        }
    }

    /// Parses a `--renderer auto|gpu|cpu` CLI flag value (case-insensitive).
    pub fn parse_flag(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("auto") {
            Some(Self::Auto)
        } else if trimmed.eq_ignore_ascii_case("gpu") {
            Some(Self::Gpu)
        } else if trimmed.eq_ignore_ascii_case("cpu") {
            Some(Self::Cpu)
        } else {
            None
        }
    }

    /// Parses a `RUNE_CPU_FIRST` environment override (`"auto"`, `"gpu"`/`"prefer-gpu"`,
    /// `"0"`/`"off"`, `"only"`), matching Rune's `CpuFirst::parse_env`.
    pub fn from_cpu_first_env(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed == "0"
            || trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("gpu")
            || trimmed.eq_ignore_ascii_case("prefer-gpu")
        {
            Some(Self::Gpu)
        } else if trimmed.eq_ignore_ascii_case("only") {
            Some(Self::Cpu)
        } else if trimmed.eq_ignore_ascii_case("auto") {
            Some(Self::Auto)
        } else {
            None
        }
    }
}

/// External session override forcing a renderer mode independent of saved settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RendererOverride {
    /// Forced by `RUNE_CPU_FIRST` (process env on desktop, `globalThis.RUNE_CPU_FIRST` on web).
    Env(Renderer),
    /// Forced by the `--renderer` command-line flag.
    Flag(Renderer),
}

impl RendererOverride {
    /// The renderer mode active under this override.
    pub const fn renderer(self) -> Renderer {
        match self {
            Self::Env(r) | Self::Flag(r) => r,
        }
    }
}

/// Whether a window has settled on a hardware GPU capable of GPU-only text renderers such as
/// [`TextRenderer::Slug`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HardwareGpu {
    /// Probing, awaiting CPU-first handover, or recovering from GPU loss.
    #[default]
    Pending,
    /// Actively presenting on a settled hardware GPU (`RendererKind::Gpu` + `RenderTier::HardwareGpu`).
    Ready,
    /// Pinned to CPU-only launch, permanent web `CpuCanvas`, or settled on a software tier.
    Unavailable,
}

impl HardwareGpu {
    /// Classifies a window's renderer state into hardware-GPU readiness.
    pub fn classify(
        active_renderer: rune::RendererKind,
        render_tier: Option<rune::RenderTier>,
        launch_cpu_only: bool,
    ) -> Self {
        if launch_cpu_only || opencode_ui::style::permanent_cpu_canvas() {
            return Self::Unavailable;
        }
        match (active_renderer, render_tier) {
            (rune::RendererKind::Gpu, Some(tier)) if tier.is_hardware() => Self::Ready,
            (_, Some(tier)) if tier.is_software() => Self::Unavailable,
            _ => Self::Pending,
        }
    }

    /// Returns `true` only once the window is actively presenting on a settled hardware GPU.
    #[inline]
    pub const fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// A Text rendering choice, as saved (`textRenderer`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextRenderer {
    /// Rune's default here: Windfoil with Chromium's weight; on a Mac (and in a Mac's browser)
    /// CoreText's text without font smoothing, as official draws it ([`Self::default_mode`]).
    #[default]
    Default,
    WindfoilMac,
    WindfoilChromium,
    Slug,
    WindfoilRgb,
    /// DirectWrite grayscale with Skia's gamma on Windows, hinted grayscale elsewhere.
    ChromiumLike,
    ClearType,
    RetinaLike,
    HintedGpu,
    /// For measuring launch and frame cost only, by `--text-renderer first`, and never listed.
    First,
}

impl TextRenderer {
    pub const ALL: [TextRenderer; 9] = [
        TextRenderer::Default,
        TextRenderer::WindfoilMac,
        TextRenderer::WindfoilChromium,
        TextRenderer::Slug,
        TextRenderer::WindfoilRgb,
        TextRenderer::ChromiumLike,
        TextRenderer::ClearType,
        TextRenderer::RetinaLike,
        TextRenderer::HintedGpu,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::WindfoilMac => "windfoil",
            Self::WindfoilChromium => "windfoil-chromium",
            Self::Slug => "slug",
            Self::WindfoilRgb => "windfoil-rgb",
            Self::ChromiumLike => "chromium",
            Self::ClearType => "cleartype",
            Self::RetinaLike => "retina",
            Self::HintedGpu => "hinted-gpu",
            Self::First => "first",
        }
    }

    /// A saved name; `classic`, the first build's Off position, is the system's own text.
    pub fn parse(s: Option<&str>) -> TextRenderer {
        match s {
            Some("classic") if cfg!(target_os = "macos") => Self::RetinaLike,
            Some("classic") => Self::ChromiumLike,
            Some("first") => Self::First,
            _ => Self::ALL.into_iter().find(|r| Some(r.name()) == s).unwrap_or_default(),
        }
    }

    pub fn label(self) -> &'static str {
        use opencode_i18n::t;
        match self {
            Self::Default if Self::mac_default() => t!("rune.textRendering.default.mac"),
            Self::Default => t!("rune.textRendering.default"),
            Self::WindfoilMac => t!("rune.textRendering.windfoil"),
            Self::WindfoilChromium => t!("rune.textRendering.windfoilChromium"),
            Self::Slug => t!("rune.textRendering.slug"),
            Self::WindfoilRgb => t!("rune.textRendering.windfoilRgb"),
            Self::ChromiumLike if cfg!(target_os = "windows") => t!("rune.textRendering.chromium.windows"),
            Self::ChromiumLike => t!("rune.textRendering.chromium"),
            Self::ClearType => t!("rune.textRendering.cleartype"),
            Self::RetinaLike => t!("rune.textRendering.retina"),
            Self::HintedGpu => t!("rune.textRendering.hintedGpu"),
            Self::First => t!("rune.textRendering.first"),
        }
    }

    /// What Default draws: CoreText without font smoothing on macOS, Rune's default elsewhere.
    pub fn default_mode() -> FontSmoothing {
        if Self::mac_default() { FontSmoothing::Off } else { FontSmoothing::default() }
    }

    fn mac_default() -> bool {
        FontSmoothing::default() == FontSmoothing::On
    }

    /// The mode it draws with, when Rune has one for it.
    pub fn mode(self) -> Option<FontSmoothing> {
        Some(match self {
            Self::Default => Self::default_mode(),
            Self::WindfoilMac => FontSmoothing::Windfoil,
            Self::WindfoilChromium => FontSmoothing::WindfoilChromium,
            Self::Slug => FontSmoothing::Slug,
            Self::ChromiumLike if cfg!(target_os = "windows") => FontSmoothing::DirectWrite,
            Self::ChromiumLike => FontSmoothing::Hinted,
            Self::RetinaLike => FontSmoothing::On,
            Self::HintedGpu => FontSmoothing::HintedGpu,
            Self::WindfoilRgb => FontSmoothing::WindfoilRgb,
            Self::ClearType => FontSmoothing::ClearType,
            Self::First => FontSmoothing::Off,
        })
    }

    /// Whether this window draws it as named, and why not in a line.
    pub fn support(self, hardware_gpu: HardwareGpu) -> SmoothingSupport {
        match self.mode() {
            Some(FontSmoothing::ClearType) if !cfg!(target_os = "windows") => {
                SmoothingSupport::No(opencode_i18n::t!("rune.textRendering.reason.windowsOnly"))
            }
            // `CpuPainter` leaves Rune's global outline-shader status untried (`MasksOnly`), so
            // `FontSmoothing::Slug::support()` still reports `Yes` without a GPU. Gate Slug on a
            // settled hardware GPU so it never emits non-degradable `NeedsGpu::SlugText` on
            // `CpuPainter` or escalates `SoftwareDeferred` into a software GPU such as WARP.
            Some(FontSmoothing::Slug) if !hardware_gpu.is_ready() => {
                SmoothingSupport::No(opencode_i18n::t!("rune.textRendering.reason.hardwareGpu"))
            }
            Some(mode) => mode.support(),
            None => SmoothingSupport::No(""),
        }
    }

    /// The next choice after this one that draws here, for the palette.
    pub fn cycle(self, hardware_gpu: HardwareGpu) -> TextRenderer {
        let at = Self::ALL.iter().position(|r| *r == self).unwrap_or(0);
        (1..Self::ALL.len())
            .map(|i| Self::ALL[(at + i) % Self::ALL.len()])
            .find(|r| !matches!(r.support(hardware_gpu), SmoothingSupport::No(_)))
            .unwrap_or(self)
    }
}

/// The Terminal font knob's choices, which the setting picks (Desktop's default OpenMono at index 3, `opencode#64797`).
pub const TERMINAL_FONTS: [&str; 4] = ["Commit Mono", "IBM Plex Mono", "SF Mono", "OpenMono"];

/// Default built-in terminal font size in points/px.
pub const DEFAULT_TERMINAL_FONT_SIZE: u8 = 14;
pub const TERMINAL_FONT_SIZE_MIN: u8 = 10;
pub const TERMINAL_FONT_SIZE_MAX: u8 = 22;

/// Selectable built-in terminal font sizes: `(value, option_id, label)`.
pub const TERMINAL_FONT_SIZES: &[(u8, &str, &str)] = &[
    (10, "10", "10 px"),
    (11, "11", "11 px"),
    (12, "12", "12 px"),
    (13, "13", "13 px"),
    (14, "14", "14 px"),
    (15, "15", "15 px"),
    (16, "16", "16 px"),
    (17, "17", "17 px"),
    (18, "18", "18 px"),
    (19, "19", "19 px"),
    (20, "20", "20 px"),
    (21, "21", "21 px"),
    (22, "22", "22 px"),
];

/// Default built-in terminal line height as a percentage of the face's base cell height.
pub const DEFAULT_TERMINAL_LINE_HEIGHT: u16 = 100;
pub const TERMINAL_LINE_HEIGHT_MIN: u16 = 100;
pub const TERMINAL_LINE_HEIGHT_MAX: u16 = 200;

/// Selectable built-in terminal line height multipliers: `(percent, option_id, label)`.
pub const TERMINAL_LINE_HEIGHTS: &[(u16, &str, &str)] = &[
    (100, "100", "1.0×"),
    (110, "110", "1.1×"),
    (120, "120", "1.2×"),
    (125, "125", "1.25×"),
    (130, "130", "1.3×"),
    (140, "140", "1.4×"),
    (150, "150", "1.5×"),
    (160, "160", "1.6×"),
    (175, "175", "1.75×"),
    (200, "200", "2.0×"),
];

/// Parses a stored `terminal.fontSize` JSON number, clamping to [`TERMINAL_FONT_SIZE_MIN`]..=[`TERMINAL_FONT_SIZE_MAX`].
pub fn parse_terminal_font_size(value: Option<f64>) -> u8 {
    value
        .filter(|n| n.is_finite())
        .map_or(DEFAULT_TERMINAL_FONT_SIZE, |n| {
            n.round().clamp(f64::from(TERMINAL_FONT_SIZE_MIN), f64::from(TERMINAL_FONT_SIZE_MAX)) as u8
        })
}

/// Parses a stored `terminal.lineHeight` multiplier (e.g. `1.5` -> `150`), clamping to `1.0..=2.0`.
pub fn parse_terminal_line_height(value: Option<f64>) -> u16 {
    value
        .filter(|n| n.is_finite())
        .map_or(DEFAULT_TERMINAL_LINE_HEIGHT, |n| {
            (n * 100.0)
                .round()
                .clamp(f64::from(TERMINAL_LINE_HEIGHT_MIN), f64::from(TERMINAL_LINE_HEIGHT_MAX)) as u16
        })
}

/// Option ID in [`TERMINAL_FONT_SIZES`] for `size`.
pub fn terminal_font_size_id(size: u8) -> &'static str {
    TERMINAL_FONT_SIZES
        .iter()
        .find(|(v, _, _)| *v == size)
        .map_or("14", |(_, id, _)| *id)
}

/// Nearest option ID in [`TERMINAL_LINE_HEIGHTS`] for `pct`.
pub fn terminal_line_height_id(pct: u16) -> &'static str {
    TERMINAL_LINE_HEIGHTS
        .iter()
        .min_by_key(|(v, _, _)| v.abs_diff(pct))
        .map_or("100", |(_, id, _)| *id)
}

/// A font a row offers: its name, and the family list behind Rune's sans or mono slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Font {
    pub name: &'static str,
    pub family: &'static str,
}

const fn font(name: &'static str, family: &'static str) -> Font {
    Font { name, family }
}

/// The UI font row's choices, Desktop's default (Inter) first.
pub const UI_FONTS: [Font; 4] = [
    font("Inter", "Inter"),
    font("SF Pro", "System Font, Inter"),
    font("OpenMono", "OpenMono, Inter"),
    font("Commit Mono", "CommitMono, Inter"),
];

/// The code font row's choices, Desktop's default (OpenMono, `opencode#64797`) first.
pub const CODE_FONTS: [Font; 3] = [
    font("OpenMono", "OpenMono, OpenMono Icons"),
    font("Commit Mono", "CommitMono, OpenMono, OpenMono Icons"),
    font("SF Mono", "ui-monospace, OpenMono, OpenMono Icons"),
];

/// Internal synthetic family name Rune registers on `wasm32` for browser-drawn fallback runs.
pub(crate) const PLATFORM_FONT_FAMILY: &str = "Rune Platform";

/// Returns `true` when `a` and `b` match ignoring ASCII case and whitespace.
pub fn matches_font_name(a: &str, b: &str) -> bool {
    a.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .eq(b.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_ascii_lowercase()))
}

/// Strips control characters and surrounding whitespace from a font family name, returning an
/// empty string when nothing remains or when it matches Rune's internal platform-face sentinel.
pub(crate) fn sanitize_font_name(name: &str) -> Cow<'_, str> {
    let trimmed = name.trim();
    let cleaned = if trimmed.chars().any(char::is_control) {
        let filtered: String = trimmed.chars().filter(|c| !c.is_control()).collect();
        Cow::Owned(filtered.trim().to_owned())
    } else {
        Cow::Borrowed(trimmed)
    };
    if cleaned.is_empty()
        || cleaned.trim_matches(['"', '\'']).trim().eq_ignore_ascii_case(PLATFORM_FONT_FAMILY)
    {
        Cow::Borrowed("")
    } else {
        cleaned
    }
}

/// The index of the font named `name` in `fonts`, the default when there's none.
pub fn font_index(fonts: &[Font], name: Option<&str>) -> usize {
    let Some(name) = name else { return 0 };
    let clean = sanitize_font_name(name);
    if clean.is_empty() {
        return 0;
    }
    fonts.iter().position(|f| matches_font_name(f.name, &clean)).unwrap_or(0)
}

/// The name typed for a font row when it isn't one of `fonts` (an installed family); empty
/// for one of them or none.
pub fn custom_name(fonts: &[Font], name: Option<&str>) -> String {
    let Some(name) = name else { return String::new() };
    let clean = sanitize_font_name(name);
    if clean.is_empty() || fonts.iter().any(|f| matches_font_name(f.name, &clean)) {
        String::new()
    } else {
        clean.into_owned()
    }
}

/// `name` in a CSS family list (Desktop's settings `family`): bare when it is one word,
/// quoted otherwise. Strips control characters and returns an empty string for Rune's internal
/// platform-face sentinel.
pub fn css_family(name: &str) -> String {
    let name = sanitize_font_name(name);
    if name.is_empty() {
        return String::new();
    }
    if name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_') {
        return name.into_owned();
    }
    format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A Windows shell the user can turn OSC 133 prompt marks on for (Settings › Preferences).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TerminalMarkShell {
    Pwsh,
    PowerShell,
    Cmd,
    GitBash,
    Wsl,
}

impl TerminalMarkShell {
    pub const ALL: [Self; 5] = [Self::Pwsh, Self::PowerShell, Self::Cmd, Self::GitBash, Self::Wsl];

    /// Its id in the settings (`terminal.marks`).
    pub fn id(self) -> &'static str {
        match self {
            Self::Pwsh => "pwsh",
            Self::PowerShell => "powershell",
            Self::Cmd => "cmd",
            Self::GitBash => "gitbash",
            Self::Wsl => "wsl",
        }
    }

    /// Its row's key in Settings.
    pub fn setting_key(self) -> &'static str {
        match self {
            Self::Pwsh => "terminal-marks-pwsh",
            Self::PowerShell => "terminal-marks-powershell",
            Self::Cmd => "terminal-marks-cmd",
            Self::GitBash => "terminal-marks-gitbash",
            Self::Wsl => "terminal-marks-wsl",
        }
    }

    /// Its product name, the same in every language.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pwsh => "PowerShell 7",
            Self::PowerShell => "Windows PowerShell",
            Self::Cmd => "cmd",
            Self::GitBash => "Git Bash",
            Self::Wsl => "WSL",
        }
    }
}
