import { existsSync, type FSWatcher } from "node:fs"
import path from "node:path"
import { CliRenderEvents, SyntaxStyle, type TerminalColors } from "@opentui/core"
import { useRenderer } from "@opentui/solid"
import {
  generateSyntax,
  resolveThemeDocument,
  themeModes,
  type ResolvedTheme,
  type SurfaceName,
} from "@opencode/theme/tui"
import {
  allThemes,
  hasTheme,
  isThemeSource,
  parseTheme,
  setCustomThemes,
  setSystemTheme,
  subscribeThemes,
  type ThemeDocumentSource,
} from "../theme"
import { generateSystem, terminalMode } from "../theme/system"
import { discoverThemes } from "../theme/discovery"
import { createComponentTheme, type ComponentTheme } from "../theme/component"
import {
  createEffect,
  createMemo,
  createSignal,
  on,
  onCleanup,
  onMount,
  type Accessor,
  type ParentProps,
} from "solid-js"
import { createStore, produce } from "solid-js/store"
import { createSimpleContext } from "./helper"
import { useConfig, useNewDesigns } from "../config"
import { useStorageOptional } from "./storage"
import { DevTools } from "../devtools"
import { configDirectories } from "../util/config-directories"
import { safeWatch } from "../util/watch"

const themePerformance = DevTools.register({ id: "theme-performance", title: "Theme performance" })
export type ThemeError = { name: string; error: Error }
type ThemeErrorHandler = (event: ThemeError) => void

function createThemeErrors() {
  let handler: ThemeErrorHandler | undefined
  let pending: ThemeError | undefined

  return {
    emit(name: string, cause: unknown) {
      const event = { name, error: cause instanceof Error ? cause : new Error(String(cause)) }
      if (handler) {
        handler(event)
        return
      }
      pending = event
    },
    onError(next: ThemeErrorHandler) {
      handler = next
      if (pending) {
        next(pending)
        pending = undefined
      }
      return () => {
        if (handler === next) handler = undefined
      }
    },
  }
}

const themeErrors = createThemeErrors()

export type ThemeSource = Readonly<{
  discover(previous?: Record<string, unknown>): Promise<Record<string, unknown>>
  subscribeRefresh?(refresh: () => void): () => void
  subscribeFiles?(refresh: () => void): () => void
}>

const THEME_WATCH_DEBOUNCE_MS = 50

export const createThemeSource = (config: string): ThemeSource => ({
  async discover(previous) {
    return discoverThemes(configDirectories(config, process.cwd()), {
      previous,
      onError: (name, error) => themeErrors.emit(name, error),
    })
  },
  subscribeRefresh(refresh) {
    process.on("SIGUSR2", refresh)
    return () => process.off("SIGUSR2", refresh)
  },
  subscribeFiles(refresh) {
    const directories = configDirectories(config, process.cwd())
    const watchers = new Map<string, FSWatcher>()
    let timer: ReturnType<typeof setTimeout> | undefined
    let closed = false

    const schedule = () => {
      if (closed) return
      if (timer) clearTimeout(timer)
      timer = setTimeout(() => {
        timer = undefined
        if (closed) return
        syncWatchers()
        refresh()
      }, THEME_WATCH_DEBOUNCE_MS)
    }

    const syncWatchers = () => {
      const desired = new Set<string>()
      for (const directory of directories) {
        if (existsSync(directory)) desired.add(directory)
        const themeDirectory = path.join(directory, "themes")
        if (existsSync(themeDirectory)) desired.add(themeDirectory)
      }
      for (const [target, watcher] of watchers) {
        if (desired.has(target)) continue
        watcher.close()
        watchers.delete(target)
      }
      for (const target of desired) {
        if (watchers.has(target)) continue
        const isThemeDirectory = path.basename(target) === "themes"
        const watcher = safeWatch(target, (_event, filename) => {
          if (filename === null) {
            schedule()
            return
          }
          if (isThemeDirectory) {
            if (path.extname(filename) === ".json") schedule()
            return
          }
          if (filename === "themes") schedule()
        })
        if (watcher) watchers.set(target, watcher)
      }
    }

    syncWatchers()
    return () => {
      closed = true
      if (timer) clearTimeout(timer)
      for (const watcher of watchers.values()) watcher.close()
      watchers.clear()
    }
  },
})

const THEME_REFRESH_DELAYS = [250, 1000] as const

type State = {
  mode: "dark" | "light"
  lock: "dark" | "light" | undefined
  active: string
  ready: boolean
}

type Themes = {
  current: ComponentTheme
  currentTokens: Accessor<ResolvedTheme>
  readonly selected: string
  all: typeof allThemes
  has: typeof hasTheme
  currentSyntax: Accessor<SyntaxStyle>
  mode: Accessor<"dark" | "light">
  modes: Accessor<readonly ("dark" | "light")[]>
  supports(mode: "dark" | "light"): boolean
  locked: Accessor<boolean>
  lock(): void
  unlock(): void
  setMode(mode?: "dark" | "light", persist?: boolean): boolean
  set(theme: string): boolean
  refresh(): Promise<void>
  afterPaint(): void
  onError(handler: ThemeErrorHandler): () => void
  readonly ready: boolean
}

type ThemeContextValue = {
  current: ComponentTheme
  themes: Themes
  readonly ready: boolean
}

const [store, setStore] = createStore<State>({
  mode: "dark",
  lock: undefined,
  active: "opencode",
  ready: false,
})
const [themeSources, setThemeSources] = createSignal(allThemes())

subscribeThemes(setThemeSources)

const themeContext = createSimpleContext({
  name: "Theme",
  init: (props: { mode: "dark" | "light"; source: ThemeSource }): ThemeContextValue => {
    const renderer = useRenderer()
    const configState = useConfig()
    const newDesigns = useNewDesigns()
    const config = configState.data
    const themes = props.source
    const cache = useStorageOptional()?.store<{ colors?: TerminalColors }>("system-theme", { initial: {} })

    setStore(
      produce((draft) => {
        const lock = config.theme?.mode === "dark" || config.theme?.mode === "light" ? config.theme.mode : undefined
        const mode = lock ?? renderer.themeMode ?? props.mode
        draft.mode = mode
        draft.lock = lock
        draft.active = config.theme?.name || "opencode"
        draft.ready = false
      }),
    )

    createEffect(
      on(
        () => config.theme?.name,
        (name) => {
          const theme = name || "opencode"
          if (store.active === theme) return
          setStore("active", theme)
          if (theme === "system") refreshPalette()
        },
        { defer: true },
      ),
    )

    createEffect(() => {
      const mode = config.theme?.mode
      if (mode === "dark" || mode === "light") {
        pin(mode, false)
        return
      }
      if (mode === "system" && store.lock !== undefined) free(false)
    })

    let lastCustomThemes: Record<string, unknown> = {}
    let syncVersion = 0

    function reconcileCustomThemes(next: Record<string, unknown>) {
      const reconciled: Record<string, unknown> = {}
      for (const [name, source] of Object.entries(next)) {
        const previous = Object.hasOwn(lastCustomThemes, name) ? lastCustomThemes[name] : undefined
        if (source === previous) {
          reconciled[name] = source
          continue
        }
        if (!isThemeSource(source)) {
          themeErrors.emit(name, new Error(`Invalid theme "${name}"`))
          if (previous !== undefined) {
            reconciled[name] = previous
            continue
          }
          if (alias(store.active) === name) setStore("active", "opencode")
          continue
        }
        try {
          parseTheme(source, name, { newDesigns: newDesigns() })
          reconciled[name] = source
        } catch (error) {
          themeErrors.emit(name, error)
          if (previous !== undefined) {
            reconciled[name] = previous
            continue
          }
          if (alias(store.active) === name) setStore("active", "opencode")
        }
      }
      lastCustomThemes = reconciled
      setCustomThemes(reconciled)
    }

    function syncCustomThemes() {
      const version = ++syncVersion
      return themes
        .discover(lastCustomThemes)
        .then((discovered) => {
          if (disposed || version !== syncVersion) return
          reconcileCustomThemes(discovered)
        })
        .catch((error) => {
          if (disposed || version !== syncVersion) return
          themeErrors.emit("themes", error)
        })
    }

    onMount(() => {
      // Terminal palette queries serialize with frame output. First paint uses the cached palette or built-in fallback.
      void syncCustomThemes().finally(() => {
        tokens()
        setStore("ready", true)
      })
    })

    const cachedPalette = cache?.[0].colors
    let palette = usablePalette(cachedPalette) ? cachedPalette : undefined
    const applyPalette = () => {
      if (palette) setSystemTheme(generateSystem(palette, store.mode))
    }
    if (palette) {
      const mode = store.lock ?? renderer.themeMode ?? terminalMode(palette) ?? store.mode
      if (store.mode !== mode) setStore("mode", mode)
      applyPalette()
    } else setSystemTheme(undefined)

    let canProbe = false
    let probing = false
    let queued = false
    let disposed = false
    // OpenTUI emits palette for each query result and again for a reply that arrives after its query ended.
    const handlePalette = (colors: TerminalColors) => {
      if (disposed || !usablePalette(colors)) return
      palette = colors
      const mode = store.lock ?? terminalMode(colors) ?? store.mode
      if (store.mode !== mode) setStore("mode", mode)
      applyPalette()
      void cache?.[1]((draft) => {
        draft.colors = colors
      }).catch(() => {})
    }
    renderer.on(CliRenderEvents.PALETTE, handlePalette)
    function refreshPalette() {
      if (store.active !== "system") return
      queued = true
      if (!canProbe || probing || disposed) return

      queued = false
      probing = true
      // Clearing does not cancel a query already owned by the renderer. Share it, then run one fresh query.
      const retry = renderer.paletteDetectionStatus === "detecting"
      renderer.clearPaletteCache()
      void renderer
        .getPalette({ size: 16 })
        .then(handlePalette)
        .catch(() => {})
        .finally(() => {
          probing = false
          if (disposed || (!retry && !queued)) return
          refreshPalette()
        })
    }

    function afterPaint() {
      canProbe = true
      refreshPalette()
    }

    function apply(mode: "dark" | "light") {
      if (store.mode !== mode) {
        setStore("mode", mode)
        applyPalette()
      }
      refreshPalette()
    }

    function pin(mode: "dark" | "light" = store.mode, persist = true) {
      setStore("lock", mode)
      apply(mode)
      if (!persist) return
      void configState
        .update((draft) => {
          draft.theme = { ...draft.theme, mode }
        })
        .catch(() => {})
    }

    function free(persist = true) {
      setStore("lock", undefined)
      apply(renderer.themeMode ?? store.mode)
      if (!persist) return
      void configState
        .update((draft) => {
          draft.theme = { ...draft.theme, mode: "system" }
        })
        .catch(() => {})
    }

    const handleMode = (mode: "dark" | "light") => {
      if (store.lock) return
      apply(mode)
    }
    renderer.on(CliRenderEvents.THEME_MODE, handleMode)

    const handleThemeNotification = (sequence: string) => {
      if (sequence !== "\x1b[?997;1n" && sequence !== "\x1b[?997;2n") return false
      queueMicrotask(refreshPalette)
      return false
    }
    renderer.prependInputHandler(handleThemeNotification)

    let themeRefreshTimeouts: ReturnType<typeof setTimeout>[] = []
    const refreshThemes = () => {
      for (const timeout of themeRefreshTimeouts) clearTimeout(timeout)
      themeRefreshTimeouts = THEME_REFRESH_DELAYS.map((delay) =>
        setTimeout(() => {
          refreshPalette()
          if (delay === THEME_REFRESH_DELAYS[THEME_REFRESH_DELAYS.length - 1]) void syncCustomThemes()
        }, delay),
      )
    }
    const unsubscribeRefresh = themes.subscribeRefresh?.(refreshThemes)
    const unsubscribeFiles = themes.subscribeFiles?.(() => {
      void syncCustomThemes()
    })

    onCleanup(() => {
      disposed = true
      renderer.off(CliRenderEvents.THEME_MODE, handleMode)
      renderer.off(CliRenderEvents.PALETTE, handlePalette)
      renderer.removeInputHandler(handleThemeNotification)
      unsubscribeRefresh?.()
      unsubscribeFiles?.()
      for (const timeout of themeRefreshTimeouts) clearTimeout(timeout)
      themeRefreshTimeouts.length = 0
    })

    const available = themeSources
    // "opencode2" was the new theme's name before it became "opencode".
    const alias = (name: string) => (name === "opencode2" && !available().opencode2 ? "opencode" : name)
    const has = (name: string) => Boolean(name) && available()[alias(name)] !== undefined

    const initStarted = performance.now()
    const selected = createMemo(() => {
      const sources = available()
      const active = alias(store.active)
      const name = sources[active] ? active : "opencode"
      try {
        return loadTheme(sources[name], name, store.mode, newDesigns())
      } catch (error) {
        if (name === "opencode") throw error
        themeErrors.emit(name, error)
        setStore("active", "opencode")
        return loadTheme(sources.opencode, "opencode", store.mode, newDesigns())
      }
    })
    const modes = () => selected().modes
    const mode = () => selected().mode
    const tokens = () => selected().theme
    tokens()
    themePerformance.set("Init", `${(performance.now() - initStarted).toFixed(2)} ms`)
    const current = createComponentTheme(tokens)

    createEffect(() => renderer.setBackgroundColor(tokens().background.base))
    createEffect(() => renderer.setSelectionColors(tokens().background.selection, tokens().text.selection))

    const currentSyntax = createSyntaxStyleMemo(() => generateSyntax(tokens(), renderer.nativeScene))
    const service: Themes = {
      current,
      currentTokens: tokens,
      currentSyntax,
      get selected() {
        return alias(store.active)
      },
      all: available,
      has,
      mode,
      modes,
      supports: (requested) => modes().includes(requested),
      locked: () => store.lock !== undefined,
      lock: () => pin(mode()),
      unlock: free,
      setMode(requested = mode(), persist = true) {
        if (!modes().includes(requested)) return false
        pin(requested, persist)
        return true
      },
      set(requested: string) {
        if (!has(requested)) return false
        const theme = alias(requested)
        setStore("active", theme)
        if (theme === "system") refreshPalette()
        void configState
          .update((draft) => {
            draft.theme = { ...draft.theme, name: theme }
          })
          .catch(() => {})
        return true
      },
      refresh: syncCustomThemes,
      afterPaint,
      onError: themeErrors.onError,
      get ready() {
        return store.ready
      },
    }
    return {
      current,
      themes: service,
      get ready() {
        return service.ready
      },
    }
  },
})

export function useThemes() {
  return themeContext.use().themes
}
export function useTheme(): ComponentTheme {
  return themeContext.use().current
}
export const ThemeProvider = themeContext.provider

/** Switches the ambient theme surface without remounting children; undefined inherits the enclosing view. */
export function ThemeContextProvider(props: ParentProps<{ context: SurfaceName | undefined }>) {
  const value = themeContext.use()
  const current = createComponentTheme(() => {
    const name = props.context
    return name ? value.themes.currentTokens().surface(name) : value.current
  })
  return (
    <themeContext.context.Provider value={{ current, themes: value.themes, ready: value.ready }}>
      {props.children}
    </themeContext.context.Provider>
  )
}

function usablePalette(colors: TerminalColors | undefined): colors is TerminalColors {
  return Boolean(
    colors && (colors.defaultBackground ?? colors.palette[0]) && (colors.defaultForeground ?? colors.palette[7]),
  )
}

function loadTheme(source: ThemeDocumentSource, name: string, requested: "dark" | "light", newDesigns: boolean) {
  const document = parseTheme(source, name, { newDesigns })
  const modes = themeModes(document)
  const mode = modes.includes(requested) ? requested : (modes[0] ?? requested)
  return { modes, mode, theme: resolveThemeDocument(document, mode) }
}

export function createSyntaxStyleMemo(factory: () => SyntaxStyle) {
  const renderer = useRenderer()
  const retained = new Set<SyntaxStyle>()
  let current: SyntaxStyle | undefined

  const release = (style: SyntaxStyle) => {
    retained.add(style)
    void renderer
      .idle()
      .catch(() => {})
      .finally(() => {
        if (!retained.delete(style)) return
        style.destroy()
      })
  }

  onCleanup(() => {
    if (current) release(current)
  })

  return createMemo(() => {
    const previous = current
    current = factory()
    if (previous) release(previous)
    return current
  })
}
