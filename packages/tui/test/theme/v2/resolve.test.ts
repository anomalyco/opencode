import { expect, test } from "bun:test"
import { ResourceContext, RGBA } from "@opentui/core"
import {
  generateSyntax,
  resolveTheme,
  resolveThemeDocument,
  selectTheme,
  themeModes,
  type HueScale,
  type Mode,
  type ResolvedTheme,
  type ThemeDefinition,
} from "@opencode/theme/tui"
import {
  allThemes,
  getOpenCodeTheme,
  getOpenCodeClassicTheme,
  parseTheme,
  type ThemeDocumentSource,
} from "../../../src/theme"
import { generateSystem } from "../../../src/theme/system"

const opencodeLight = selectTheme(getOpenCodeClassicTheme(), "light")
const opencodeDark = selectTheme(getOpenCodeClassicTheme(), "dark")
const chromaticHues = ["gray", "red", "orange", "green", "cyan", "blue", "purple"] as const
const light: ThemeDefinition = {
  ...opencodeLight,
  categorical: ["blue", "purple"],
  hue: { ...opencodeLight.hue, accent: "$hue.blue", interactive: "$hue.blue", neutral: "$hue.gray" },
}
const dark: ThemeDefinition = {
  ...opencodeDark,
  categorical: ["blue", "purple"],
  hue: { ...opencodeDark.hue, accent: "$hue.blue", interactive: "$hue.blue", neutral: "$hue.gray" },
}

test("orders light hues dark-to-light and dark hues light-to-dark", () => {
  const lightTheme = resolveTheme(light)
  const darkTheme = resolveTheme(dark)
  const lightHues = allHues(lightTheme)
  const darkHues = allHues(darkTheme)
  const luminance = (color: RGBA) => 0.299 * color.r + 0.587 * color.g + 0.114 * color.b

  chromaticHues.forEach((name) => {
    expect(luminance(lightHues[name][100])).toBeLessThan(luminance(lightHues[name][900]))
    expect(luminance(darkHues[name][100])).toBeGreaterThan(luminance(darkHues[name][900]))
  })
})

function resolveSource(source: ThemeDocumentSource, mode?: Mode, name?: string) {
  return resolveThemeDocument(parseTheme(source, name), mode)
}

function complete(mode: Mode, value: unknown = {}): ThemeDocumentSource {
  const definition = override(mode === "light" ? light : dark, value)
  const { hue, ...base } = definition
  return { base, [mode]: { hue } }
}

test("resolves complete one-mode documents in the available mode", () => {
  const resolvedLight = resolveSource(complete("light"), "dark")
  const resolvedDark = resolveSource(complete("dark"), "light")

  expect(resolvedLight.background.base.equals(resolveTheme(light).background.base)).toBeTrue()
  expect(resolvedDark.background.base.equals(resolveTheme(dark).background.base)).toBeTrue()
  expect(resolvedLight.categorical.length).toBeGreaterThan(0)
  expect(resolvedDark.categorical.length).toBeGreaterThan(0)
})

test("rejects theme documents without a mode", () => {
  expect(() => resolveSource({})).toThrow("Invalid theme")
})

test("validates and resolves categorical hues in configured order", () => {
  const theme = resolveSource(complete("light", { categorical: ["accent", "red", "interactive"] }), "light")
  const hues = allHues(theme)

  expect(theme.categorical[0]).toBe(theme.hue.accent)
  expect(theme.categorical[1]).toBe(hues.red)
  expect(theme.categorical[2]).toBe(theme.hue.interactive)
  expect(theme.surface("dialog").categorical).toBe(theme.categorical)
  expect(() => resolveSource(complete("light", { categorical: [] }), "light")).toThrow("Invalid theme")
  expect(() =>
    resolveSource(complete("light", { categorical: ["magenta"] as never }), "light"),
  ).toThrow("Invalid theme")
})

test("resolves arbitrary hue names across aliases, categorical colors, and token references", () => {
  const ocean = light.hue.blue
  if (typeof ocean !== "object") throw new Error("Expected a concrete blue scale")
  const theme = resolveTheme({
    ...light,
    hue: { ...light.hue, "brand.ocean": ocean, accent: "$hue.brand.ocean" },
    categorical: ["brand.ocean"],
    syntax: { ...light.syntax, keyword: "$hue.brand.ocean.200" },
  })
  const hues = allHues(theme)

  expect(theme.hue.accent[200].equals(hues["brand.ocean"][200])).toBeTrue()
  expect(theme.categorical[0]).toBe(hues["brand.ocean"])
  expect(theme.syntax.keyword).toBe(hues["brand.ocean"][200])
  expect(theme.source(theme.syntax.keyword)).toEqual({ hue: "brand.ocean", step: 200 })
})

test("validates hue relationships in every provided mode while parsing", () => {
  const source = structuredClone(getOpenCodeClassicTheme()) as ThemeDocumentSource
  const darkMode = source.dark as Record<string, unknown>
  darkMode.hue = { ...(darkMode.hue as Record<string, unknown>), accent: "$hue.missing" }
  const missingSemantic = structuredClone(getOpenCodeClassicTheme()) as ThemeDocumentSource
  const lightMode = missingSemantic.light as Record<string, unknown>
  const lightHues = lightMode.hue as Record<string, unknown>
  delete lightHues.neutral

  expect(() => parseTheme(source, "broken-dark")).toThrow("Invalid theme: broken-dark")
  expect(() => parseTheme(missingSemantic, "missing-semantic")).toThrow("Invalid theme: missing-semantic")
})

test("generates syntax with one categorical hue", () => {
  const theme = resolveSource(complete("light", { categorical: ["red"] }), "light")
  const owner = new ResourceContext({ objectCapacity: 1, renderCellsMax: 1 })
  const syntax = generateSyntax(theme, owner)

  try {
    expect(syntax.getStyleId("extmark.skill")).not.toBeNull()
  } finally {
    syntax.destroy()
    owner.destroy()
  }
})

test("draws paste chip text dark in dark mode and light in light mode", () => {
  for (const mode of ["dark", "light"] as const) {
    const theme = resolveThemeDocument(getOpenCodeTheme(), mode)
    const owner = new ResourceContext({ objectCapacity: 1, renderCellsMax: 1 })
    const syntax = generateSyntax(theme, owner)
    try {
      const style = syntax.getStyle("extmark.paste")!
      expect(style.bg!.equals(theme.text.feedback.warning.base)).toBeTrue()
      const luminance = (color: RGBA) => 0.299 * color.r + 0.587 * color.g + 0.114 * color.b
      if (mode === "dark") expect(luminance(style.fg!)).toBeLessThan(luminance(style.bg!))
      else expect(luminance(style.fg!)).toBeGreaterThan(luminance(style.bg!))
    } finally {
      syntax.destroy()
      owner.destroy()
    }
  }
})

test("draws system theme paste chip text in the more readable of the terminal background and foreground", () => {
  const cases = [
    {
      // Catppuccin Mocha: a light foreground and a bright yellow on a dark background.
      mode: "dark" as const,
      palette: [
        "#45475a",
        "#f38ba8",
        "#a6e3a1",
        "#f9e2af",
        "#89b4fa",
        "#f5c2e7",
        "#94e2d5",
        "#bac2de",
        "#585b70",
        "#f38ba8",
        "#a6e3a1",
        "#f9e2af",
        "#89b4fa",
        "#f5c2e7",
        "#94e2d5",
        "#a6adc8",
      ],
      defaultForeground: "#cdd6f4",
      defaultBackground: "#1e1e2e",
      expected: "#1e1e2e",
    },
    {
      // xterm light: a bright yellow on a white background, so the dark foreground reads better.
      mode: "light" as const,
      palette: [
        "#000000",
        "#cd0000",
        "#00cd00",
        "#cdcd00",
        "#0000ee",
        "#cd00cd",
        "#00cdcd",
        "#e5e5e5",
        "#7f7f7f",
        "#ff0000",
        "#00ff00",
        "#ffff00",
        "#5c5cff",
        "#ff00ff",
        "#00ffff",
        "#ffffff",
      ],
      defaultForeground: "#000000",
      defaultBackground: "#ffffff",
      expected: "#000000",
    },
  ]
  for (const item of cases) {
    const colors = {
      palette: item.palette,
      defaultForeground: item.defaultForeground,
      defaultBackground: item.defaultBackground,
    } as Parameters<typeof generateSystem>[0]
    for (const newDesigns of [false, true]) {
      const theme = resolveThemeDocument(
        parseTheme(generateSystem(colors, item.mode), "system", { newDesigns }),
        item.mode,
      )
      const owner = new ResourceContext({ objectCapacity: 1, renderCellsMax: 1 })
      const syntax = generateSyntax(theme, owner)
      try {
        const style = syntax.getStyle("extmark.paste")!
        expect(style.bg!.equals(theme.text.feedback.warning.base)).toBeTrue()
        expect(style.fg!.equals(RGBA.fromHex(item.expected))).toBeTrue()
      } finally {
        syntax.destroy()
        owner.destroy()
      }
    }
  }
})

test("rejects incomplete themes instead of merging defaults", () => {
  expect(() => resolveSource({ light: { hue: light.hue } }, "light")).toThrow("Invalid theme")
  expect(() => resolveSource({ light: { ...light, categorical: undefined } }, "light")).toThrow(
    "Invalid theme",
  )
})

test("resolves independent definitions and hue aliases", () => {
  const lightTheme = resolveTheme(light)
  const darkTheme = resolveTheme(dark)
  const lightHues = allHues(lightTheme)
  const darkHues = allHues(darkTheme)

  expect(lightTheme.hue.accent).not.toBe(lightHues.blue)
  expect(lightTheme.hue.accent[500].equals(lightHues.blue[500])).toBeTrue()
  expect(lightTheme.hue.interactive).not.toBe(lightHues.blue)
  expect(lightTheme.hue.interactive[500].equals(lightHues.blue[500])).toBeTrue()
  expect(lightTheme.hue.neutral).not.toBe(lightHues.gray)
  expect(lightTheme.hue.neutral[500].equals(lightHues.gray[500])).toBeTrue()
  expect(lightTheme.categorical[0]).toBe(lightHues.blue)
  expect(lightTheme.source(lightHues.blue[500])).toEqual({ hue: "blue", step: 500 })
  expect(lightTheme.source(lightTheme.hue.neutral[200])).toEqual({ hue: "neutral", step: 200 })
  expect(lightTheme.source(lightTheme.background.raised.base)).toEqual({ hue: "neutral", step: 700 })
  expect(lightTheme.increase(lightHues.red[100])).toBe(lightHues.red[200])
  expect(lightTheme.decrease(lightHues.red[200])).toBe(lightHues.red[100])
  expect(lightTheme.surface("dialog").increase(lightHues.red[100])).toBe(lightHues.red[200])
  expect(lightTheme.decrease(lightHues.red[200])).toBe(lightHues.red[100])
  expect(darkTheme.decrease(darkHues.red[200])).toBe(darkHues.red[100])
  expect(lightTheme.text.base).toBeInstanceOf(RGBA)
  expect(darkTheme.background.base).toBeInstanceOf(RGBA)
  expect(lightTheme.background.raised.base).toBe(lightTheme.hue.neutral[700])
  expect(lightTheme.background.raised.high).toBe(lightTheme.hue.neutral[600])
  expect(lightTheme.syntax.keyword).toBeInstanceOf(RGBA)
  expect(lightTheme.text.action.primary.base).toBe(lightTheme.text.base)
  // Surfaces re-resolve the palette after applying their theme-provided overrides.
  const dialog = lightTheme.surface("dialog")
  expect(dialog.background.base).toBe(lightTheme.background.raised.base)
  expect(dialog.background.formfield.base).toBe(lightTheme.background.raised.base)
  expect(dialog.background.feedback.error.base).toBe(lightTheme.background.raised.base)
  expect(dialog.background.action.primary.hovered).toBe(lightTheme.background.raised.high)
  expect(dialog.background.action.primary.base.equals(lightTheme.background.action.primary.base)).toBeTrue()
  expect(dialog.background.action.primary.focused.equals(lightTheme.background.action.primary.focused)).toBeTrue()
  expect(dialog.text.action.primary.base.equals(lightTheme.text.action.primary.base)).toBeTrue()
  expect(dialog.surface("dialog")).toBe(dialog)
  expect(darkTheme.surface("dialog").background.base).toBe(darkTheme.background.raised.base)
})

test("resolves base hue aliases and rejects circular hue aliases", () => {
  const aliased = resolveTheme(
    {
      ...light,
      hue: { ...light.hue, blue: "$hue.red", purple: "$hue.blue" },
    },
  )
  const overridden = resolveSource(
    complete("light", { hue: { ...light.hue, blue: "$hue.red" } }),
    "light",
  )
  const aliasedHues = allHues(aliased)
  const overriddenHues = allHues(overridden)

  expect(aliasedHues.blue).not.toBe(aliasedHues.red)
  expect(aliasedHues.blue[500].equals(aliasedHues.red[500])).toBeTrue()
  expect(aliasedHues.purple).not.toBe(aliasedHues.blue)
  expect(aliasedHues.purple[500].equals(aliasedHues.red[500])).toBeTrue()
  expect(overriddenHues.blue).not.toBe(overriddenHues.red)
  expect(overriddenHues.blue[500].equals(overriddenHues.red[500])).toBeTrue()
  expect(aliased.source(aliasedHues.red[500])).toEqual({ hue: "red", step: 500 })
  expect(aliased.source(aliasedHues.blue[500])).toEqual({ hue: "blue", step: 500 })
  expect(aliased.source(aliasedHues.purple[500])).toEqual({ hue: "purple", step: 500 })
  expect(() =>
    resolveTheme(
      {
        ...light,
        hue: { ...light.hue, red: "$hue.blue", blue: "$hue.red" },
      },
    ),
  ).toThrow("Circular hue reference: red -> blue -> red")
})

test("steps by hue source when adjacent colors have equal values", () => {
  if (typeof light.hue.gray !== "object") throw new Error("Expected a concrete gray scale")
  const theme = resolveTheme(
    {
      ...light,
      hue: {
        ...light.hue,
        gray: { ...light.hue.gray, 200: "#eee8d5", 300: "#eee8d5", 400: "#d3d7c6" },
        neutral: "$hue.gray",
      },
    },
  )

  expect(theme.hue.neutral[200]).not.toBe(theme.hue.neutral[300])
  expect(theme.hue.neutral[200].equals(theme.hue.neutral[300])).toBeTrue()
  expect(theme.source(theme.hue.neutral[200])).toEqual({ hue: "neutral", step: 200 })
  expect(theme.source(theme.hue.neutral[300])).toEqual({ hue: "neutral", step: 300 })
  expect(theme.increase(theme.hue.neutral[200])).toBe(theme.hue.neutral[300])
  expect(theme.increase(theme.hue.neutral[300])).toBe(theme.hue.neutral[400])
})

test("resolves complete light and dark definitions independently", () => {
  const lightDefinition = override(light, {
    text: {
      ...light.text,
      action: { ...light.text.action, secondary: { base: "#123456", $hovered: "#234567" } },
    },
  })
  const { hue, ...base } = lightDefinition
  const document = {
    base,
    light: { hue },
    dark,
  } as const
  const lightTheme = resolveSource(document, "light")
  const darkTheme = resolveSource(document, "dark")

  expect(lightTheme.text.action.secondary.base.toInts()).toEqual([18, 52, 86, 255])
  expect(lightTheme.text.action.secondary.hovered.toInts()).toEqual([35, 69, 103, 255])
  expect(darkTheme.text.action.secondary.base).toBe(darkTheme.text.muted)
  expect(darkTheme.text.action.secondary.hovered).toBe(darkTheme.text.base)
})

test("expands structural state fallbacks within a complete theme", () => {
  const expanded = resolveTheme({
    ...light,
    background: {
      ...light.background,
      action: {
        ...light.background.action,
        primary: { base: "#123456" },
      },
    },
  })

  expect(expanded.background.action.primary.pressed.toInts()).toEqual([18, 52, 86, 255])
})

test("resolves matched action variants and states", () => {
  const theme = resolveTheme(light)

  expect(theme.text.action.primary.pressed).toBeInstanceOf(RGBA)
  expect(theme.text.action.primary.hovered).toBeInstanceOf(RGBA)
  expect(theme.text.action.primary.selected).toBeInstanceOf(RGBA)
  expect(theme.text.action.secondary.base).toBe(theme.text.muted)
  expect(theme.text.action.secondary.hovered).toBe(theme.text.base)
  expect(theme.background.action.primary.pressed).toBeInstanceOf(RGBA)
  expect(theme.background.action.primary.hovered).toBeInstanceOf(RGBA)
  expect(theme.background.action.primary.selected).toBeInstanceOf(RGBA)
  expect(theme.background.action.destructive.disabled).toBeInstanceOf(RGBA)
  expect(theme.background.formfield.hovered).toBeInstanceOf(RGBA)
})

test("defaults faint text to muted unless a theme sets it", () => {
  const fallback = resolveTheme(light)
  const explicit = resolveTheme({ ...light, text: { ...light.text, faint: "#123456" } })

  expect(fallback.text.faint).toBe(fallback.text.muted)
  expect(fallback.surface("dialog").text.faint).toBe(fallback.surface("dialog").text.muted)
  expect(explicit.text.faint.toInts()).toEqual([18, 52, 86, 255])
})

test("defaults the text selection to the focused primary action unless a theme sets it", () => {
  const fallback = resolveTheme(light)
  const explicit = resolveTheme({
    ...light,
    text: { ...light.text, selection: "#123456" },
    background: { ...light.background, selection: "#abcdef" },
  })

  expect(fallback.text.selection).toBe(fallback.text.action.primary.focused)
  expect(fallback.background.selection).toBe(fallback.background.action.primary.focused)
  expect(fallback.background.selection.equals(fallback.text.selection)).toBeFalse()
  expect(explicit.text.selection.toInts()).toEqual([18, 52, 86, 255])
  expect(explicit.background.selection.toInts()).toEqual([171, 205, 239, 255])
})

test("resolves an opaque text selection in every built-in theme, readable in the default ones", () => {
  const contrast = (a: RGBA, b: RGBA) => {
    const luminance = (color: RGBA) =>
      [color.r, color.g, color.b]
        .map((value) => (value <= 0.03928 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4))
        .reduce((sum, value, index) => sum + value * [0.2126, 0.7152, 0.0722][index]!, 0)
    const [high, low] = [luminance(a), luminance(b)].sort((x, y) => y - x)
    return (high! + 0.05) / (low! + 0.05)
  }
  const failures = Object.entries(allThemes()).flatMap(([name, source]) => {
    const document = parseTheme(source, name)
    return themeModes(document).flatMap((mode) => {
      const theme = resolveThemeDocument(document, mode)
      const ratio = contrast(theme.text.selection, theme.background.selection)
      const readable = !["opencode", "system"].includes(name) || ratio >= 4.5
      return theme.background.selection.a === 1 && readable ? [] : [`${name} ${mode}: ${ratio.toFixed(2)}`]
    })
  })

  expect(failures).toEqual([])
})

test("resolves dialog surfaces from direct colors", () => {
  const theme = resolveSource(
    {
      ...complete("light", {
        background: {
          ...light.background,
          raised: { ...light.background.raised, base: "#123456", high: "#234567" },
        },
      }),
    },
    "light",
  )

  expect(theme.surface("dialog").background.base.toInts()).toEqual([18, 52, 86, 255])
  expect(theme.surface("dialog").background.action.primary.hovered.toInts()).toEqual([35, 69, 103, 255])
})

test("resolves transparent colors", () => {
  const theme = resolveSource(complete("light", {
    background: { ...light.background, formfield: { base: "transparent" } },
  }))
  expect(theme.background.formfield.base.toInts()).toEqual([0, 0, 0, 0])
})

test("reports theme decoding failures as native errors", () => {
  expect(() =>
    resolveSource(
      complete("light", { text: { ...light.text, base: "opaque" } }) as never,
      "light",
      "custom",
    ),
  ).toThrow('Invalid theme: custom "opaque" is an invalid value')
})

test("surface overrides rewire references and reset action states from their base", () => {
  const theme = resolveTheme(
    override(light, {
      text: {
        base: "#111111",
        action: { primary: { base: "$text.base", $pressed: "#222222" } },
      },
      "@dialog": {
        text: {
          base: "#333333",
          action: { primary: { base: "#444444", $focused: "#555555" } },
        },
      },
    }),
  )
  const raised = theme.surface("dialog")
  expect(raised.text.base.toInts()).toEqual([51, 51, 51, 255])
  expect(raised.text.action.primary.pressed.toInts()).toEqual([68, 68, 68, 255])
  expect(raised.text.action.primary.focused.toInts()).toEqual([85, 85, 85, 255])
})

test("dialog footer overrides layer on the dialog surface", () => {
  const theme = resolveTheme(
    override(light, {
      "@dialog": {
        text: { base: "#333333" },
        "@footer": { text: { muted: "#666666" } },
      },
    }),
  )
  const footer = theme.surface("dialog.footer")
  expect(footer.text.muted.toInts()).toEqual([102, 102, 102, 255])
  expect(footer.text.base.toInts()).toEqual([51, 51, 51, 255])
  expect(theme.surface("dialog").text.muted.toInts()).not.toEqual([102, 102, 102, 255])
  const plain = resolveTheme(light)
  expect(plain.surface("dialog.footer")).toBe(plain.surface("dialog"))
})

test("rejects missing and circular references", () => {
  expect(() => resolveTheme(override(light, { text: { base: "$missing" } }))).toThrow(
    'Theme reference "$missing" was not found',
  )
  expect(() =>
    resolveTheme(
      override(light, {
        text: { base: "$text.muted", muted: "$text.base" },
      }),
    ),
  ).toThrow("Circular theme reference")
})

test("validates complete hues, resolved groups, and hue-only syntax", () => {
  expect(() =>
    resolveTheme(
      {
        ...light,
        hue: { ...light.hue, accent: "$hue.missing" },
      } as unknown as ThemeDefinition,
    ),
  ).toThrow("$hue.missing")
  expect(() =>
    resolveTheme(
      {
        ...light,
        syntax: { ...light.syntax, keyword: "$text.base" },
      } as unknown as ThemeDefinition,
    ),
  ).toThrow("$text.base")
})

function override(base: ThemeDefinition, value: unknown) {
  return merge(base, value) as ThemeDefinition
}

function allHues(theme: ResolvedTheme) {
  return theme.hue as typeof theme.hue & Readonly<Record<string, HueScale>>
}

function merge(...values: unknown[]): Record<string, unknown> {
  return values.reduce<Record<string, unknown>>((result, value) => {
    if (!value || typeof value !== "object" || Array.isArray(value)) return result
    for (const [key, item] of Object.entries(value)) {
      if (item === undefined) continue
      result[key] = item && typeof item === "object" && !Array.isArray(item) ? merge(result[key], item) : item
    }
    return result
  }, {})
}
