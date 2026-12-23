/** @jsxImportSource @opentui/solid */
import { mkdir, rm } from "node:fs/promises"
import path from "node:path"
import { CliRenderEvents, RGBA, type TerminalColors } from "@opentui/core"
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { resolveThemeDocument } from "@opencode/theme/tui"
import { ConfigProvider, useConfig, type Info } from "../../src/config"
import { createThemeSource, ThemeProvider, useTheme, useThemes, type ThemeError } from "../../src/context/theme"
import { getOpenCodeTheme, getOpenCodeClassicTheme } from "../../src/theme"
import opencodeSource from "../../src/theme/assets/opencode.json" with { type: "json" }
import { emptyThemeSource, tmpdir } from "../fixture/fixture"
import { TestTuiContexts } from "../fixture/tui-environment"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"

// OpenTUI emits palette again when an OSC reply arrives after its query ended at DA1.
test("the system theme follows a palette reply that arrives after the query", async () => {
  await using temporary = await tmpdir()
  const settings: Info = { theme: { name: "system" } }
  let theme!: ReturnType<typeof useTheme>
  let themes!: ReturnType<typeof useThemes>
  function Probe() {
    theme = useTheme()
    themes = useThemes()
    return null
  }
  const app = await testRender(() => (
    <TestTuiContexts paths={{ state: temporary.path }}>
      <ConfigProvider
        config={createTuiResolvedConfig(settings)}
        service={{ get: async () => settings, update: async () => settings }}
      >
        <ThemeProvider mode="dark" source={emptyThemeSource}>
          <Probe />
        </ThemeProvider>
      </ConfigProvider>
    </TestTuiContexts>
  ))
  const colors = (fg: string): TerminalColors => ({
    palette: [],
    defaultForeground: fg,
    defaultBackground: "#000000",
    cursorColor: null,
    mouseForeground: null,
    mouseBackground: null,
    tekForeground: null,
    tekBackground: null,
    highlightBackground: null,
    highlightForeground: null,
  })
  try {
    app.renderer.getPalette = async () => colors("#aaaaaa")
    app.renderer.start()
    await app.waitFor(() => themes !== undefined)
    themes.afterPaint()
    await app.waitFor(() => theme.text.base.equals(RGBA.fromHex("#aaaaaa")))
    app.renderer.emit(CliRenderEvents.PALETTE, colors("#123456"))
    expect(theme.text.base.equals(RGBA.fromHex("#123456"))).toBeTrue()
  } finally {
    app.renderer.destroy()
  }
})

test("names the new theme opencode and the previous one opencode-classic", async () => {
  await using temporary = await tmpdir()
  const settings: Info = { theme: { name: "opencode" } }
  let config!: ReturnType<typeof useConfig>
  let themes!: ReturnType<typeof useThemes>
  let theme!: ReturnType<typeof useTheme>
  function Probe() {
    config = useConfig()
    themes = useThemes()
    theme = useTheme()
    return null
  }
  const app = await testRender(() => (
    <TestTuiContexts paths={{ state: temporary.path }}>
      <ConfigProvider
        config={createTuiResolvedConfig(settings)}
        service={{
          get: async () => settings,
          update: async (update) => {
            update(settings)
            return settings
          },
        }}
      >
        <ThemeProvider mode="dark" source={emptyThemeSource}>
          <Probe />
        </ThemeProvider>
      </ConfigProvider>
    </TestTuiContexts>
  ))

  try {
    app.renderer.start()
    await app.waitForFrame(() => themes !== undefined)
    const newTheme = resolveThemeDocument(getOpenCodeTheme(), "dark").background.base
    const classic = resolveThemeDocument(getOpenCodeClassicTheme(), "dark").background.base
    expect(theme.background.base.equals(newTheme)).toBeTrue()
    expect(themes.set("opencode-classic")).toBeTrue()
    expect(theme.background.base.equals(classic)).toBeTrue()
    expect(themes.set("opencode2")).toBeTrue()
    expect(theme.background.base.equals(newTheme)).toBeTrue()

    // The names do not depend on the new designs experiment.
    await config.update((draft) => {
      draft.experimental = { "new-designs": false }
    })
    expect(theme.background.base.equals(newTheme)).toBeTrue()
    expect(themes.has("opencode-classic")).toBeTrue()
  } finally {
    app.renderer.destroy()
  }
})

test("removing theme or theme.name from config reverts to opencode", async () => {
  await using temporary = await tmpdir()
  let settings: Info = { theme: { name: "gruvbox", mode: "light" } }
  let config!: ReturnType<typeof useConfig>
  let themes!: ReturnType<typeof useThemes>
  let theme!: ReturnType<typeof useTheme>
  function Probe() {
    config = useConfig()
    themes = useThemes()
    theme = useTheme()
    return null
  }
  const app = await testRender(
    () => (
      <TestTuiContexts paths={{ state: temporary.path }}>
        <ConfigProvider
          config={createTuiResolvedConfig(settings)}
          service={{
            get: async () => structuredClone(settings),
            update: async (update) => {
              const next = structuredClone(settings)
              update(next)
              settings = next
              return structuredClone(settings)
            },
          }}
        >
          <ThemeProvider mode="dark" source={emptyThemeSource}>
            <Probe />
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 20, height: 2 },
  )

  try {
    await app.renderOnce()
    const opencodeLight = resolveThemeDocument(getOpenCodeTheme(), "light").background.base
    expect(themes.selected).toBe("gruvbox")
    expect(themes.mode()).toBe("light")
    expect(theme.background.base.equals(opencodeLight)).toBeFalse()

    // Removing theme.name reverts to opencode while preserving pinned mode.
    await config.update((draft) => {
      delete draft.theme?.name
    })
    await app.renderOnce()
    expect(themes.selected).toBe("opencode")
    expect(themes.mode()).toBe("light")
    expect(theme.background.base.equals(opencodeLight)).toBeTrue()

    // Re-applying a theme and removing the entire theme block also reverts to opencode.
    await config.update((draft) => {
      draft.theme = { name: "gruvbox", mode: "light" }
    })
    await app.renderOnce()
    expect(themes.selected).toBe("gruvbox")
    expect(theme.background.base.equals(opencodeLight)).toBeFalse()

    await config.update((draft) => {
      delete draft.theme
    })
    await app.renderOnce()
    expect(themes.selected).toBe("opencode")
    expect(theme.background.base.equals(opencodeLight)).toBeTrue()
  } finally {
    app.renderer.destroy()
  }
})

function customTheme(background: string) {
  const source = structuredClone(opencodeSource) as { theme: Record<string, unknown> }
  source.theme.background = background
  return source
}

async function waitUntil(check: () => boolean, timeout = 5_000) {
  const deadline = Date.now() + timeout
  while (!check() && Date.now() < deadline) {
    await Bun.sleep(25)
  }
  return check()
}

test("hot reloads added, changed, invalid, recovered, and removed custom theme files", async () => {
  await using temporary = await tmpdir()
  const configDir = path.join(temporary.path, "config")
  const themesDir = path.join(configDir, "themes")
  const themeFile = path.join(themesDir, "live-hot-reload.json")
  await mkdir(themesDir, { recursive: true })

  const settings: Info = { theme: { name: "live-hot-reload", mode: "dark" } }
  const errors: ThemeError[] = []
  let theme!: ReturnType<typeof useTheme>
  let themes!: ReturnType<typeof useThemes>
  function Probe() {
    theme = useTheme()
    themes = useThemes()
    return null
  }
  const app = await testRender(
    () => (
      <TestTuiContexts paths={{ state: temporary.path }}>
        <ConfigProvider
          config={createTuiResolvedConfig(settings)}
          service={{ get: async () => settings, update: async () => settings }}
        >
          <ThemeProvider mode="dark" source={createThemeSource(configDir)}>
            <Probe />
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 20, height: 2 },
  )

  let unsubscribeErrors: (() => void) | undefined
  try {
    app.renderer.start()
    expect(await waitUntil(() => themes !== undefined && themes.ready)).toBeTrue()
    unsubscribeErrors = themes.onError((event) => errors.push(event))
    expect(themes.has("live-hot-reload")).toBeFalse()

    // Adding a custom theme file registers it live.
    await Bun.write(themeFile, JSON.stringify(customTheme("#111111")))
    expect(await waitUntil(() => themes.has("live-hot-reload"))).toBeTrue()
    await app.renderOnce()
    expect(theme.background.base.equals(RGBA.fromHex("#111111"))).toBeTrue()

    // Modifying the file updates the rendered theme color.
    await Bun.write(themeFile, JSON.stringify(customTheme("#222222")))
    expect(await waitUntil(() => theme.background.base.equals(RGBA.fromHex("#222222")))).toBeTrue()

    // Invalid JSON retains the last valid theme and reports an error.
    const previousErrorCount = errors.length
    await Bun.write(themeFile, "{ invalid json")
    expect(await waitUntil(() => errors.length > previousErrorCount)).toBeTrue()
    await app.renderOnce()
    expect(themes.has("live-hot-reload")).toBeTrue()
    expect(themes.selected).toBe("live-hot-reload")
    expect(theme.background.base.equals(RGBA.fromHex("#222222"))).toBeTrue()

    // Recovery after the next valid save updates the theme again.
    await Bun.write(themeFile, JSON.stringify(customTheme("#333333")))
    expect(await waitUntil(() => theme.background.base.equals(RGBA.fromHex("#333333")))).toBeTrue()

    // Removing the file removes it from the live catalog.
    await rm(themeFile)
    expect(await waitUntil(() => !themes.has("live-hot-reload"))).toBeTrue()
  } finally {
    unsubscribeErrors?.()
    app.renderer.destroy()
  }
})

test("themes.refresh rescans custom themes added after mount", async () => {
  await using temporary = await tmpdir()
  const configDir = path.join(temporary.path, "config")
  const themesDir = path.join(configDir, "themes")
  const themeFile = path.join(themesDir, "manual-refresh.json")
  await mkdir(themesDir, { recursive: true })

  const settings: Info = { theme: { name: "opencode", mode: "dark" } }
  let themes!: ReturnType<typeof useThemes>
  function Probe() {
    themes = useThemes()
    return null
  }
  const app = await testRender(
    () => (
      <TestTuiContexts paths={{ state: temporary.path }}>
        <ConfigProvider
          config={createTuiResolvedConfig(settings)}
          service={{ get: async () => settings, update: async () => settings }}
        >
          <ThemeProvider mode="dark" source={createThemeSource(configDir)}>
            <Probe />
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 20, height: 2 },
  )

  try {
    app.renderer.start()
    expect(await waitUntil(() => themes !== undefined && themes.ready)).toBeTrue()
    expect(themes.has("manual-refresh")).toBeFalse()

    await Bun.write(themeFile, JSON.stringify(customTheme("#445566")))
    await themes.refresh()
    expect(themes.has("manual-refresh")).toBeTrue()

    await rm(themeFile)
    await themes.refresh()
    expect(themes.has("manual-refresh")).toBeFalse()
  } finally {
    app.renderer.destroy()
  }
})

test("watches a themes directory created after startup and retains active theme on invalid schema", async () => {
  await using temporary = await tmpdir()
  const configDir = path.join(temporary.path, "config")
  const themesDir = path.join(configDir, "themes")
  const themeFile = path.join(themesDir, "late-dir-theme.json")
  await mkdir(configDir, { recursive: true })

  const settings: Info = { theme: { name: "late-dir-theme", mode: "dark" } }
  const errors: ThemeError[] = []
  let theme!: ReturnType<typeof useTheme>
  let themes!: ReturnType<typeof useThemes>
  function Probe() {
    theme = useTheme()
    themes = useThemes()
    return null
  }
  const app = await testRender(
    () => (
      <TestTuiContexts paths={{ state: temporary.path }}>
        <ConfigProvider
          config={createTuiResolvedConfig(settings)}
          service={{ get: async () => settings, update: async () => settings }}
        >
          <ThemeProvider mode="dark" source={createThemeSource(configDir)}>
            <Probe />
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 20, height: 2 },
  )

  let unsubscribeErrors: (() => void) | undefined
  try {
    app.renderer.start()
    expect(await waitUntil(() => themes !== undefined && themes.ready)).toBeTrue()
    unsubscribeErrors = themes.onError((event) => errors.push(event))
    expect(themes.has("late-dir-theme")).toBeFalse()

    // Create themes/ after startup and write a valid custom theme.
    await mkdir(themesDir, { recursive: true })
    await Bun.write(themeFile, JSON.stringify(customTheme("#1a2b3c")))
    expect(await waitUntil(() => themes.has("late-dir-theme"))).toBeTrue()
    await app.renderOnce()
    expect(theme.background.base.equals(RGBA.fromHex("#1a2b3c"))).toBeTrue()

    // Valid JSON that fails theme schema parsing retains the last valid active theme.
    const previousErrors = errors.length
    await Bun.write(themeFile, JSON.stringify({ theme: {} }))
    expect(await waitUntil(() => errors.length > previousErrors)).toBeTrue()
    await app.renderOnce()
    expect(themes.selected).toBe("late-dir-theme")
    expect(theme.background.base.equals(RGBA.fromHex("#1a2b3c"))).toBeTrue()

    // Next valid save recovers and updates the rendered background.
    await Bun.write(themeFile, JSON.stringify(customTheme("#3c2b1a")))
    expect(await waitUntil(() => theme.background.base.equals(RGBA.fromHex("#3c2b1a")))).toBeTrue()
  } finally {
    unsubscribeErrors?.()
    app.renderer.destroy()
  }
})
