/** @jsxImportSource @opentui/solid */
import { CliRenderEvents, RGBA, type TerminalColors } from "@opentui/core"
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { onCleanup } from "solid-js"
import { resolveThemeDocument } from "@opencode/theme/tui"
import { ConfigProvider, useConfig, type Info } from "../../src/config"
import { ThemeProvider, useTheme, useThemes } from "../../src/context/theme"
import { getOpenCodeTheme, getOpenCodeClassicTheme, setCustomThemes } from "../../src/theme"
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

test("mounting a second ThemeProvider does not unmount or overwrite the first", async () => {
  await using firstDir = await tmpdir()
  await using secondDir = await tmpdir()
  const firstSettings: Info = { theme: { name: "gruvbox", mode: "light" } }
  const secondSettings: Info = { theme: { name: "opencode", mode: "dark" } }
  const pending = Promise.withResolvers<Record<string, never>>()
  let firstThemes!: ReturnType<typeof useThemes>
  let cleanups = 0
  function FirstProbe() {
    firstThemes = useThemes()
    onCleanup(() => {
      cleanups++
    })
    return null
  }
  const first = await testRender(
    () => (
      <TestTuiContexts paths={{ state: firstDir.path }}>
        <ConfigProvider
          config={createTuiResolvedConfig(firstSettings)}
          service={{ get: async () => firstSettings, update: async () => firstSettings }}
        >
          <ThemeProvider mode="light" source={emptyThemeSource}>
            <FirstProbe />
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 20, height: 2 },
  )
  let second: Awaited<ReturnType<typeof testRender>> | undefined
  try {
    await first.renderOnce()
    expect(firstThemes.selected).toBe("gruvbox")
    expect(firstThemes.mode()).toBe("light")

    second = await testRender(
      () => (
        <TestTuiContexts paths={{ state: secondDir.path }}>
          <ConfigProvider
            config={createTuiResolvedConfig(secondSettings)}
            service={{ get: async () => secondSettings, update: async () => secondSettings }}
          >
            <ThemeProvider mode="dark" source={{ discover: () => pending.promise }}>
              <box />
            </ThemeProvider>
          </ConfigProvider>
        </TestTuiContexts>
      ),
      { width: 20, height: 2 },
    )
    expect(cleanups).toBe(0)
    expect(firstThemes.ready).toBeTrue()
    expect(firstThemes.selected).toBe("gruvbox")
    expect(firstThemes.mode()).toBe("light")
  } finally {
    pending.resolve({})
    second?.renderer.destroy()
    first.renderer.destroy()
  }
})

test("falls back to the built-in opencode theme when a custom opencode theme is invalid", async () => {
  await using temporary = await tmpdir()
  const settings: Info = { theme: { name: "opencode", mode: "dark" } }
  const errors: string[] = []
  let themes!: ReturnType<typeof useThemes>
  let theme!: ReturnType<typeof useTheme>
  function Probe() {
    themes = useThemes()
    theme = useTheme()
    const unsubscribe = themes.onError((event) => {
      errors.push(event.name)
    })
    onCleanup(unsubscribe)
    return null
  }
  setCustomThemes({ opencode: { base: {} } })
  let app: Awaited<ReturnType<typeof testRender>> | undefined
  try {
    app = await testRender(
      () => (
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
      ),
      { width: 20, height: 2 },
    )
    await app.renderOnce()
    const builtInDark = resolveThemeDocument(getOpenCodeTheme(), "dark").background.base
    expect(themes.selected).toBe("opencode")
    expect(theme.background.base.equals(builtInDark)).toBeTrue()
    expect(errors).toEqual(["opencode"])
  } finally {
    app?.renderer.destroy()
    setCustomThemes({})
  }
})

test("falls back to the built-in opencode theme when both the selected custom theme and custom opencode are invalid", async () => {
  await using temporary = await tmpdir()
  const settings: Info = { theme: { name: "broken-custom", mode: "dark" } }
  const errors: string[] = []
  let themes!: ReturnType<typeof useThemes>
  let theme!: ReturnType<typeof useTheme>
  function Probe() {
    themes = useThemes()
    theme = useTheme()
    const unsubscribe = themes.onError((event) => {
      errors.push(event.name)
    })
    onCleanup(unsubscribe)
    return null
  }
  setCustomThemes({ "broken-custom": { base: {} }, opencode: { base: {} } })
  let app: Awaited<ReturnType<typeof testRender>> | undefined
  try {
    app = await testRender(
      () => (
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
      ),
      { width: 20, height: 2 },
    )
    await app.renderOnce()
    const builtInDark = resolveThemeDocument(getOpenCodeTheme(), "dark").background.base
    expect(themes.selected).toBe("opencode")
    expect(theme.background.base.equals(builtInDark)).toBeTrue()
    expect(errors).toEqual(["broken-custom"])
  } finally {
    app?.renderer.destroy()
    setCustomThemes({})
  }
})
