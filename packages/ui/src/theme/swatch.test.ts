import { describe, expect, test } from "bun:test"
import { readdirSync } from "node:fs"
import { join } from "node:path"
import { contrastRatio } from "./color"
import { BUNDLED_THEME_SWATCHES, getBundledThemeSwatch, resolveThemeSwatch, type ThemeSwatchColors } from "./swatch"
import type { DesktopTheme, HexColor } from "./types"

const HEX_RE = /^#[0-9a-f]{6}$/

const THEMES_DIR = join(import.meta.dir, "themes")

function assertValidSwatch(swatch: ThemeSwatchColors) {
  expect(swatch.sidebar).toMatch(HEX_RE)
  expect(swatch.stage).toMatch(HEX_RE)
  expect(swatch.surface).toMatch(HEX_RE)
  expect(swatch.primary).toMatch(HEX_RE)
  expect(swatch.accent).toMatch(HEX_RE)
}

describe("BUNDLED_THEME_SWATCHES", () => {
  test("covers every bundled theme JSON file with valid, in-sync dark and light swatches", async () => {
    const files = readdirSync(THEMES_DIR)
      .filter((file) => file.endsWith(".json"))
      .sort()

    const ids = files.map((file) => file.slice(0, -".json".length)).sort()

    expect(Object.keys(BUNDLED_THEME_SWATCHES).sort()).toEqual(ids)

    for (const file of files) {
      const id = file.slice(0, -".json".length)
      // SAFETY: bundled theme JSON files conform to desktop-theme.schema.json.
      const theme = (await Bun.file(join(THEMES_DIR, file)).json()) as DesktopTheme

      for (const mode of ["dark", "light"] as const) {
        const swatch = getBundledThemeSwatch(id, mode)

        expect(swatch).toBeDefined()

        if (!swatch) continue
        assertValidSwatch(swatch)
        expect(swatch).toEqual(resolveThemeSwatch(theme, mode))

        if (id !== "oc-2") {
          const stage: HexColor = `#${swatch.stage.slice(1)}`
          const primary: HexColor = `#${swatch.primary.slice(1)}`
          const accent: HexColor = `#${swatch.accent.slice(1)}`

          expect(contrastRatio(primary, stage)).toBeGreaterThanOrEqual(3.2)
          expect(contrastRatio(accent, stage)).toBeGreaterThanOrEqual(3.2)
        }
      }
    }
  })

  test("exposes distinct expected swatch colors for signature themes", () => {
    expect(BUNDLED_THEME_SWATCHES["oc-2"]).toEqual({
      dark: {
        sidebar: "#161616",
        stage: "#242424",
        surface: "#2e2e2e",
        primary: "#e4e5e9",
        accent: "#3b5cf6",
      },
      light: {
        sidebar: "#f2f2f2",
        stage: "#ffffff",
        surface: "#eeeeee",
        primary: "#034cff",
        accent: "#171717",
      },
    })

    expect(BUNDLED_THEME_SWATCHES.poimandres.dark.primary).toBe("#5de4c7")
    expect(BUNDLED_THEME_SWATCHES.poimandres.dark.accent).toBe("#add7ff")
    expect(BUNDLED_THEME_SWATCHES.poimandres.light.primary).toBe("#1a6fb5")
    expect(BUNDLED_THEME_SWATCHES.poimandres.light.accent).toBe("#a83b72")

    expect(BUNDLED_THEME_SWATCHES.gruvbox.dark.primary).toBe("#fabd2f")
    expect(BUNDLED_THEME_SWATCHES.gruvbox.dark.accent).toBe("#fb4934")
    expect(BUNDLED_THEME_SWATCHES.gruvbox.light.primary).toBe("#b57614")
    expect(BUNDLED_THEME_SWATCHES.gruvbox.light.accent).toBe("#9d0006")

    expect(BUNDLED_THEME_SWATCHES.monokai.dark.primary).toBe("#a6e22e")
    expect(BUNDLED_THEME_SWATCHES.monokai.dark.accent).toBe("#f92672")
    expect(BUNDLED_THEME_SWATCHES.monokai.light.primary).toBe("#5e8b00")
    expect(BUNDLED_THEME_SWATCHES.monokai.light.accent).toBe("#d91c5c")

    expect(BUNDLED_THEME_SWATCHES.vesper.dark.primary).toBe("#ffc799")
    expect(BUNDLED_THEME_SWATCHES.vesper.dark.accent).toBe("#ff8080")
    expect(BUNDLED_THEME_SWATCHES.vesper.light.primary).toBe("#9c5319")
    expect(BUNDLED_THEME_SWATCHES.vesper.light.accent).toBe("#b32424")

    const darkPrimaries = new Set([
      BUNDLED_THEME_SWATCHES["oc-2"].dark.primary,
      BUNDLED_THEME_SWATCHES.poimandres.dark.primary,
      BUNDLED_THEME_SWATCHES.gruvbox.dark.primary,
      BUNDLED_THEME_SWATCHES.monokai.dark.primary,
      BUNDLED_THEME_SWATCHES.vesper.dark.primary,
    ])

    expect(darkPrimaries.size).toBe(5)
  })
})

describe("resolveThemeSwatch", () => {
  test("resolves a custom palette DesktopTheme, enforces contrast floor, and caches identical references", () => {
    const custom: DesktopTheme = {
      id: "acme:sunset",
      name: "Acme Sunset",
      dark: {
        palette: {
          neutral: "#14161f",
          ink: "#e8ecf4",
          primary: "#ffc799",
          accent: "#ffc799",
          info: "#7dd3fc",
          success: "#34d399",
          warning: "#fbbf24",
          error: "#f87171",
        },
      },
      light: {
        palette: {
          neutral: "#f5f4f2",
          ink: "#161616",
          primary: "#ffc799",
          accent: "#ffe4b5",
          info: "#38bdf8",
          success: "#10b981",
          warning: "#f59e0b",
          error: "#ef4444",
        },
      },
    }

    const darkFirst = resolveThemeSwatch(custom, "dark")
    const darkSecond = resolveThemeSwatch(custom, "dark")
    const lightFirst = resolveThemeSwatch(custom, "light")
    const lightSecond = resolveThemeSwatch(custom, "light")

    expect(darkFirst).toBe(darkSecond)
    expect(lightFirst).toBe(lightSecond)
    expect(darkFirst).not.toBe(lightFirst)

    assertValidSwatch(darkFirst)
    assertValidSwatch(lightFirst)

    // Accent equals primary in dark palette, so resolver picks the next distinct candidate (info).
    expect(darkFirst.primary).toBe("#ffc799")
    expect(darkFirst.accent).toBe("#7dd3fc")

    // Low-contrast light-mode peach primary/accent are nudged to meet WCAG >= 3.2:1 against stage.
    expect(lightFirst.primary).not.toBe("#ffc799")
    expect(lightFirst.accent).not.toBe("#ffe4b5")
    expect(contrastRatio(`#${lightFirst.primary.slice(1)}`, `#${lightFirst.stage.slice(1)}`)).toBeGreaterThanOrEqual(
      3.2,
    )
    expect(contrastRatio(`#${lightFirst.accent.slice(1)}`, `#${lightFirst.stage.slice(1)}`)).toBeGreaterThanOrEqual(
      3.2,
    )
  })

  test("resolves a custom seeds DesktopTheme", () => {
    const seeded: DesktopTheme = {
      id: "acme:seeded",
      name: "Acme Seeded",
      dark: {
        seeds: {
          neutral: "#181a20",
          primary: "#60a5fa",
          interactive: "#3b82f6",
          info: "#c084fc",
          success: "#4ade80",
          warning: "#facc15",
          error: "#f87171",
          diffAdd: "#4ade80",
          diffDelete: "#f87171",
        },
      },
      light: {
        seeds: {
          neutral: "#fafafa",
          primary: "#2563eb",
          interactive: "#1d4ed8",
          info: "#7c3aed",
          success: "#16a34a",
          warning: "#ca8a04",
          error: "#dc2626",
          diffAdd: "#16a34a",
          diffDelete: "#dc2626",
        },
      },
    }

    const dark = resolveThemeSwatch(seeded, "dark")
    const light = resolveThemeSwatch(seeded, "light")

    assertValidSwatch(dark)
    assertValidSwatch(light)
    expect(dark.primary).toBe("#60a5fa")
    expect(dark.accent).toBe("#c084fc")
    expect(light.primary).toBe("#2563eb")
    expect(light.accent).toBe("#7c3aed")
  })
})
