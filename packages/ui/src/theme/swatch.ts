import { contrastRatio, hexToOklch, oklchToHex } from "./color"
import type { ResolvedMode } from "./machine"
import type { DesktopTheme, HexColor, ResolvedV2Theme } from "./types"
import { resolveThemeVariantV2 } from "./v2/resolve"

export type ThemeSwatchColors = {
  readonly sidebar: string
  readonly stage: string
  readonly surface: string
  readonly primary: string
  readonly accent: string
}

const MIN_SWATCH_CONTRAST = 3.2

const SIGNATURE_OVERRIDES = new Map<string, Readonly<Record<ResolvedMode, readonly [HexColor, HexColor]>>>([
  ["oc-2", { dark: ["#e4e5e9", "#3b5cf6"], light: ["#034cff", "#171717"] }],
  ["gruvbox", { dark: ["#fabd2f", "#fb4934"], light: ["#b57614", "#9d0006"] }],
  ["monokai", { dark: ["#a6e22e", "#f92672"], light: ["#5e8b00", "#d91c5c"] }],
  ["zenburn", { dark: ["#cc9393", "#7f9f7f"], light: ["#9c4f4f", "#476b47"] }],
  ["rosepine", { dark: ["#ebbcba", "#9ccfd8"], light: ["#b4637a", "#286983"] }],
])

const swatchCache = new WeakMap<DesktopTheme, Partial<Record<ResolvedMode, ThemeSwatchColors>>>()

function normalizeHex(value: string | undefined): HexColor | undefined {
  if (!value) return undefined

  const trimmed = value.trim()

  if (/^#[0-9a-fA-F]{6,8}$/.test(trimmed)) return `#${trimmed.slice(1, 7).toLowerCase()}`

  if (/^#[0-9a-fA-F]{3,4}$/.test(trimmed)) {
    const r = trimmed[1].toLowerCase()
    const g = trimmed[2].toLowerCase()
    const b = trimmed[3].toLowerCase()

    return `#${r}${r}${g}${g}${b}${b}`
  }

  return undefined
}

function resolveTokenHex(tokens: ResolvedV2Theme, key: string, fallback: HexColor): HexColor {
  let current = tokens[key]

  for (let i = 0; i < 6 && current?.startsWith("var(--"); i++) {
    current = tokens[current.slice(6, -1)]
  }

  return normalizeHex(current) ?? fallback
}

function ensureSwatchContrast(color: HexColor, background: HexColor): HexColor {
  if (contrastRatio(color, background) >= MIN_SWATCH_CONTRAST) return color

  const base = hexToOklch(color)
  const goLighter = hexToOklch(background).l < 0.55

  let lo = goLighter ? base.l : 0
  let hi = goLighter ? 1 : base.l

  for (let i = 0; i < 18; i++) {
    const mid = (lo + hi) / 2
    const passes = contrastRatio(oklchToHex({ l: mid, c: base.c, h: base.h }), background) >= MIN_SWATCH_CONTRAST

    if (goLighter) {
      hi = passes ? mid : hi
      lo = passes ? lo : mid

      continue
    }

    lo = passes ? mid : lo
    hi = passes ? hi : mid
  }

  const nudged = oklchToHex({ l: goLighter ? hi : lo, c: base.c, h: base.h })

  if (contrastRatio(nudged, background) >= MIN_SWATCH_CONTRAST) return nudged

  return goLighter ? "#ffffff" : "#000000"
}

function computeThemeSwatch(theme: DesktopTheme, mode: ResolvedMode): ThemeSwatchColors {
  const isDark = mode === "dark"
  const variant = isDark ? theme.dark : theme.light
  const tokens = resolveThemeVariantV2(variant, isDark)

  const sidebar = resolveTokenHex(
    tokens,
    isDark ? "v2-background-bg-base" : "v2-grey-200",
    isDark ? "#161616" : "#f2f2f2",
  )

  const stage = resolveTokenHex(
    tokens,
    isDark ? "v2-background-bg-layer-01" : "v2-background-bg-base",
    isDark ? "#242424" : "#ffffff",
  )

  const surface = resolveTokenHex(
    tokens,
    isDark ? "v2-background-bg-layer-02" : "v2-grey-300",
    isDark ? "#2e2e2e" : "#eeeeee",
  )

  const bgAccent = resolveTokenHex(tokens, "v2-background-bg-accent", isDark ? "#3b5cf6" : "#034cff")
  const override = SIGNATURE_OVERRIDES.get(theme.id)?.[mode]
  const palette = variant.palette ?? variant.seeds
  const paletteAccent = "accent" in palette ? palette.accent : undefined

  const rawPrimary = override
    ? override[0]
    : (normalizeHex(palette.primary) ?? normalizeHex(palette.interactive) ?? bgAccent)

  const rawAccent = override
    ? override[1]
    : ([paletteAccent, palette.info, palette.error, palette.warning, palette.success]
        .map((candidate) => normalizeHex(candidate))
        .find((candidate): candidate is HexColor => candidate !== undefined && candidate !== rawPrimary) ?? rawPrimary)

  const primary = theme.id === "oc-2" ? rawPrimary : ensureSwatchContrast(rawPrimary, stage)
  const accent = theme.id === "oc-2" ? rawAccent : ensureSwatchContrast(rawAccent, stage)

  return { sidebar, stage, surface, primary, accent }
}

export function resolveThemeSwatch(theme: DesktopTheme, mode: ResolvedMode): ThemeSwatchColors {
  const cached = swatchCache.get(theme)
  const existing = cached?.[mode]

  if (existing) return existing

  const swatch = computeThemeSwatch(theme, mode)
  const entry = cached ?? {}
  entry[mode] = swatch
  swatchCache.set(theme, entry)

  return swatch
}

export const BUNDLED_THEME_SWATCHES = {
  alabaster: {
    dark: { sidebar: "#0e1415", stage: "#1b2122", surface: "#262d2e", primary: "#71ade7", accent: "#cc8bc9" },
    light: { sidebar: "#e7e7e7", stage: "#f7f7f7", surface: "#dfdfdf", primary: "#325cc0", accent: "#7a3e9d" },
  },
  amoled: {
    dark: { sidebar: "#000000", stage: "#0e0e0e", surface: "#191919", primary: "#b388ff", accent: "#ff4081" },
    light: { sidebar: "#e0e0e0", stage: "#f0f0f0", surface: "#d8d8d8", primary: "#6200ff", accent: "#ff0080" },
  },
  aura: {
    dark: { sidebar: "#15141b", stage: "#222129", surface: "#2e2d35", primary: "#a277ff", accent: "#ff6767" },
    light: { sidebar: "#e6dff2", stage: "#f5f0ff", surface: "#ded8ea", primary: "#996df5", accent: "#d94f4f" },
  },
  ayu: {
    dark: { sidebar: "#0f1419", stage: "#1c2127", surface: "#272d32", primary: "#3fb7e3", accent: "#f2856f" },
    light: { sidebar: "#eeeae3", stage: "#fdfaf4", surface: "#e6e2da", primary: "#3797b7", accent: "#db6b60" },
  },
  carbonfox: {
    dark: { sidebar: "#39393a", stage: "#404041", surface: "#464647", primary: "#33b1ff", accent: "#ff8389" },
    light: { sidebar: "#e4e4e4", stage: "#f4f4f4", surface: "#dcdcdc", primary: "#0072c3", accent: "#da1e28" },
  },
  catppuccin: {
    dark: { sidebar: "#1e1e2e", stage: "#2a2a3b", surface: "#333445", primary: "#b4befe", accent: "#f38ba8" },
    light: { sidebar: "#dfe1e6", stage: "#eff1f5", surface: "#d7d9de", primary: "#697cf1", accent: "#d20f39" },
  },
  "catppuccin-frappe": {
    dark: { sidebar: "#303446", stage: "#383c4e", surface: "#3e4255", primary: "#8caaee", accent: "#f4b8e4" },
    light: { sidebar: "#dfe1e6", stage: "#eff1f5", surface: "#d7d9de", primary: "#697cf1", accent: "#d20f39" },
  },
  "catppuccin-macchiato": {
    dark: { sidebar: "#24273a", stage: "#2e3145", surface: "#363a4e", primary: "#8aadf4", accent: "#f5bde6" },
    light: { sidebar: "#dfe1e6", stage: "#eff1f5", surface: "#d7d9de", primary: "#697cf1", accent: "#d20f39" },
  },
  cobalt2: {
    dark: { sidebar: "#193549", stage: "#223e52", surface: "#29455a", primary: "#268af4", accent: "#2affdf" },
    light: { sidebar: "#eaf0f5", stage: "#ffffff", surface: "#e1e8ee", primary: "#0066cc", accent: "#1a9eb0" },
  },
  cursor: {
    dark: { sidebar: "#181818", stage: "#252525", surface: "#303030", primary: "#88c0d0", accent: "#81a1c1" },
    light: { sidebar: "#ececec", stage: "#fcfcfc", surface: "#e4e4e4", primary: "#69949f", accent: "#3c7cab" },
  },
  cyberdream: {
    dark: { sidebar: "#16181a", stage: "#232527", surface: "#2e3033", primary: "#5ea1ff", accent: "#bd5eff" },
    light: { sidebar: "#eeeff0", stage: "#ffffff", surface: "#e6e7e8", primary: "#0057d1", accent: "#a018ff" },
  },
  dracula: {
    dark: { sidebar: "#1d1e28", stage: "#292a34", surface: "#33343f", primary: "#bd93f9", accent: "#ff79c6" },
    light: { sidebar: "#e8e8e1", stage: "#f8f8f2", surface: "#e0e0d9", primary: "#7c6bf5", accent: "#d16090" },
  },
  dune: {
    dark: { sidebar: "#1b1811", stage: "#28251e", surface: "#333029", primary: "#e6b450", accent: "#e8835c" },
    light: { sidebar: "#e8dbbc", stage: "#f6ebd2", surface: "#e1d3b3", primary: "#825600", accent: "#963919" },
  },
  eink: {
    dark: { sidebar: "#171716", stage: "#242423", surface: "#30302f", primary: "#a8a8ad", accent: "#c2c2c7" },
    light: { sidebar: "#dcd9d1", stage: "#ebe9e2", surface: "#d4d1c9", primary: "#3b3b3e", accent: "#4d4d52" },
  },
  espresso: {
    dark: { sidebar: "#1e1612", stage: "#2c231f", surface: "#372e2a", primary: "#e09052", accent: "#d98ca3" },
    light: { sidebar: "#e4d4bf", stage: "#f1e4d3", surface: "#dcccb7", primary: "#964b18", accent: "#7a354e" },
  },
  everforest: {
    dark: { sidebar: "#2d353b", stage: "#353d43", surface: "#3c444a", primary: "#a7c080", accent: "#d699b6" },
    light: { sidebar: "#efe6cf", stage: "#fdf6e3", surface: "#e7dec6", primary: "#819214", accent: "#d45fb0" },
  },
  flexoki: {
    dark: { sidebar: "#100f0e", stage: "#1d1c1b", surface: "#282726", primary: "#da702c", accent: "#8b7ec8" },
    light: { sidebar: "#f0ecdd", stage: "#fffcf0", surface: "#e8e4d5", primary: "#205ea6", accent: "#bc5215" },
  },
  github: {
    dark: { sidebar: "#0d1117", stage: "#1a1e25", surface: "#252930", primary: "#58a6ff", accent: "#39c5cf" },
    light: { sidebar: "#edeff2", stage: "#ffffff", surface: "#e5e7ea", primary: "#0969da", accent: "#1b7c83" },
  },
  gruvbox: {
    dark: { sidebar: "#2a2824", stage: "#34322e", surface: "#3d3b36", primary: "#fabd2f", accent: "#fb4934" },
    light: { sidebar: "#eee1ad", stage: "#fbf1c7", surface: "#e6d9a4", primary: "#b57614", accent: "#9d0006" },
  },
  kanagawa: {
    dark: { sidebar: "#1f1f28", stage: "#2b2b34", surface: "#35353e", primary: "#7e9cd8", accent: "#d27e99" },
    light: { sidebar: "#e4d9cb", stage: "#f2e9de", surface: "#dcd1c3", primary: "#2d4f67", accent: "#ba6984" },
  },
  "lucent-orng": {
    dark: { sidebar: "#2a1a15", stage: "#372621", surface: "#41302b", primary: "#ec5b2b", accent: "#fff7f1" },
    light: { sidebar: "#f1e5de", stage: "#fff5f0", surface: "#e9ddd6", primary: "#ec5b2b", accent: "#c94d24" },
  },
  material: {
    dark: { sidebar: "#263238", stage: "#2f3b41", surface: "#364249", primary: "#82aaff", accent: "#89ddff" },
    light: { sidebar: "#e6ebed", stage: "#f7fbfd", surface: "#dee3e6", primary: "#6182b8", accent: "#1f9ba4" },
  },
  matrix: {
    dark: { sidebar: "#0a0e0a", stage: "#171b17", surface: "#212621", primary: "#2eff6a", accent: "#c770ff" },
    light: { sidebar: "#dde4d9", stage: "#eef3ea", surface: "#d6dcd0", primary: "#229a3f", accent: "#b65eec" },
  },
  mercury: {
    dark: { sidebar: "#171721", stage: "#24242f", surface: "#2f2f3a", primary: "#8da4f5", accent: "#77becf" },
    light: { sidebar: "#eeeef4", stage: "#ffffff", surface: "#e6e6ec", primary: "#5266eb", accent: "#778cdb" },
  },
  modus: {
    dark: { sidebar: "#000000", stage: "#0e0e0e", surface: "#191919", primary: "#2fafff", accent: "#b6a0ff" },
    light: { sidebar: "#efefef", stage: "#ffffff", surface: "#e7e7e7", primary: "#0031a9", accent: "#531ab6" },
  },
  monokai: {
    dark: { sidebar: "#272822", stage: "#31332c", surface: "#3a3b35", primary: "#a6e22e", accent: "#f92672" },
    light: { sidebar: "#eee8d9", stage: "#fdf8ec", surface: "#e6e0d1", primary: "#5e8b00", accent: "#d91c5c" },
  },
  nightowl: {
    dark: { sidebar: "#011627", stage: "#0c2436", surface: "#183042", primary: "#82aaff", accent: "#f78c6c" },
    light: { sidebar: "#e0dfe7", stage: "#efeff5", surface: "#d8d8df", primary: "#4876d6", accent: "#aa0982" },
  },
  nord: {
    dark: { sidebar: "#2e3440", stage: "#363c48", surface: "#3d434f", primary: "#88c0d0", accent: "#d57780" },
    light: { sidebar: "#dcdfe5", stage: "#eceff4", surface: "#d4d7de", primary: "#5e81ac", accent: "#bf616a" },
  },
  "oc-2": {
    dark: { sidebar: "#161616", stage: "#242424", surface: "#2e2e2e", primary: "#e4e5e9", accent: "#3b5cf6" },
    light: { sidebar: "#f2f2f2", stage: "#ffffff", surface: "#eeeeee", primary: "#034cff", accent: "#171717" },
  },
  "one-dark": {
    dark: { sidebar: "#282c34", stage: "#32363e", surface: "#393e46", primary: "#61afef", accent: "#56b6c2" },
    light: { sidebar: "#e9eaed", stage: "#f9fafd", surface: "#e1e2e5", primary: "#4078f2", accent: "#0184bc" },
  },
  onedarkpro: {
    dark: { sidebar: "#1e222a", stage: "#292d36", surface: "#333740", primary: "#61afef", accent: "#e06c75" },
    light: { sidebar: "#e4e6eb", stage: "#f4f6fa", surface: "#dcdee3", primary: "#4d85f9", accent: "#d85462" },
  },
  orng: {
    dark: { sidebar: "#0a0a0a", stage: "#171717", surface: "#212121", primary: "#ec5b2b", accent: "#fff7f1" },
    light: { sidebar: "#efefef", stage: "#ffffff", surface: "#e7e7e7", primary: "#ec5b2b", accent: "#c94d24" },
  },
  "osaka-jade": {
    dark: { sidebar: "#111c18", stage: "#1e2925", surface: "#283430", primary: "#2dd5b7", accent: "#549e6a" },
    light: { sidebar: "#e7e5c8", stage: "#f6f5dd", surface: "#dfdebf", primary: "#239881", accent: "#3d7a52" },
  },
  oxocarbon: {
    dark: { sidebar: "#161617", stage: "#232324", surface: "#2f2f30", primary: "#33b1ff", accent: "#be95ff" },
    light: { sidebar: "#efefef", stage: "#ffffff", surface: "#e7e7e7", primary: "#0f62fe", accent: "#673ab7" },
  },
  palenight: {
    dark: { sidebar: "#292d3e", stage: "#323648", surface: "#3a3e50", primary: "#82aaff", accent: "#89ddff" },
    light: { sidebar: "#e8eaf1", stage: "#f8faff", surface: "#e0e2e9", primary: "#4976eb", accent: "#139aad" },
  },
  poimandres: {
    dark: { sidebar: "#1b1e28", stage: "#272a35", surface: "#31343f", primary: "#5de4c7", accent: "#add7ff" },
    light: { sidebar: "#d7e0ed", stage: "#e8f0fa", surface: "#cfd9e5", primary: "#1a6fb5", accent: "#a83b72" },
  },
  rosepine: {
    dark: { sidebar: "#191724", stage: "#262432", surface: "#312f3d", primary: "#ebbcba", accent: "#9ccfd8" },
    light: { sidebar: "#ebe4db", stage: "#faf4ed", surface: "#e3dcd3", primary: "#b4637a", accent: "#286983" },
  },
  sakura: {
    dark: { sidebar: "#24141f", stage: "#32212c", surface: "#3d2b37", primary: "#f26cb2", accent: "#d58cff" },
    light: { sidebar: "#f0d7e1", stage: "#fde8f0", surface: "#e9cfd9", primary: "#c22575", accent: "#8f2d8c" },
  },
  shadesofpurple: {
    dark: { sidebar: "#1a102b", stage: "#271e3a", surface: "#332946", primary: "#c792ff", accent: "#ff7ac6" },
    light: { sidebar: "#e9daf2", stage: "#f7ebff", surface: "#e1d2eb", primary: "#7a5af8", accent: "#dc4ab5" },
  },
  solarized: {
    dark: { sidebar: "#002b36", stage: "#0d3641", surface: "#173f4b", primary: "#7177ca", accent: "#dd418a" },
    light: { sidebar: "#efe6cf", stage: "#fdf6e3", surface: "#e7dec6", primary: "#268bd2", accent: "#d33682" },
  },
  synthwave84: {
    dark: { sidebar: "#262335", stage: "#312e40", surface: "#3a374a", primary: "#36f9f6", accent: "#b084eb" },
    light: { sidebar: "#eae9f0", stage: "#faf9ff", surface: "#e2e1e9", primary: "#2099ac", accent: "#9c27b0" },
  },
  tokyonight: {
    dark: { sidebar: "#1a1b26", stage: "#262733", surface: "#31323e", primary: "#7aa2f7", accent: "#ff9e64" },
    light: { sidebar: "#d1d2d8", stage: "#e1e2e7", surface: "#c9cbd1", primary: "#2b7ae6", accent: "#b15c00" },
  },
  vercel: {
    dark: { sidebar: "#000000", stage: "#0e0e0e", surface: "#191919", primary: "#0070f3", accent: "#8e4ec6" },
    light: { sidebar: "#efefef", stage: "#ffffff", surface: "#e7e7e7", primary: "#0070f3", accent: "#8e4ec6" },
  },
  vesper: {
    dark: { sidebar: "#101010", stage: "#1d1d1d", surface: "#282828", primary: "#ffc799", accent: "#ff8080" },
    light: { sidebar: "#e4e4e4", stage: "#f4f4f4", surface: "#dcdcdc", primary: "#9c5319", accent: "#b32424" },
  },
  vscode: {
    dark: { sidebar: "#1f1f1f", stage: "#2b2b2b", surface: "#353535", primary: "#047ad6", accent: "#c586c0" },
    light: { sidebar: "#efefef", stage: "#ffffff", surface: "#e7e7e7", primary: "#005fb8", accent: "#af00db" },
  },
  witchhazel: {
    dark: { sidebar: "#282236", stage: "#332d41", surface: "#3c364b", primary: "#ceb1ff", accent: "#ffb8d1" },
    light: { sidebar: "#e3d5ef", stage: "#f1e6fb", surface: "#dbcde7", primary: "#732bc4", accent: "#ad1f73" },
  },
  zenburn: {
    dark: { sidebar: "#3d3d3a", stage: "#444441", surface: "#4a4a47", primary: "#cc9393", accent: "#7f9f7f" },
    light: { sidebar: "#efefdc", stage: "#ffffef", surface: "#e7e7d3", primary: "#9c4f4f", accent: "#476b47" },
  },
} as const satisfies Readonly<Record<string, { readonly dark: ThemeSwatchColors; readonly light: ThemeSwatchColors }>>

const bundledSwatchMap = new Map<string, { readonly dark: ThemeSwatchColors; readonly light: ThemeSwatchColors }>(
  Object.entries(BUNDLED_THEME_SWATCHES),
)

export function getBundledThemeSwatch(id: string, mode: ResolvedMode): ThemeSwatchColors | undefined {
  return bundledSwatchMap.get(id)?.[mode]
}
