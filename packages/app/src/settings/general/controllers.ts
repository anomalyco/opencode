import { createEffect, createMemo, createSignal, onMount, untrack, type Accessor } from "solid-js"
import type { ConfigEntry, ConfigShellOption } from "@opencode/client/promise"
import type { ColorScheme } from "@opencode/ui/theme/context"
import { useTheme } from "@opencode/ui/theme/context"
import {
  monoDefault,
  monoFontFamily,
  sansDefault,
  sansFontFamily,
  type ReduceMotion,
  terminalDefault,
  terminalFontFamily,
  useSettings,
} from "@/settings/model"
import { usePlatform } from "@/runtime/platform/platform"
import { desktopZoomLevels, type DesktopZoomLevel } from "@/shell/commands/desktop-menu"
import { playSoundById, SOUND_OPTIONS } from "@/shell/notifications/sound"
import { createSoundPreviewController } from "./behavior"
import { ServerConnection } from "@/runtime/server/registry"
import { useServerCtx } from "@/runtime/server/runtime"
import { useLanguage } from "@/runtime/i18n/language"
import { showToast } from "@/shell/notifications/toast"
import { errorMessage } from "@/shell/layout/helpers"
import {
  createOptimisticSettingState,
  selectSettingMeta,
  selectSettingValue,
  transitionOptimisticSetting,
  type OptimisticSettingEffect,
  type OptimisticSettingEvent,
  type SettingWriteFailure,
} from "./machine"

/**
 * Drives one optimistically written setting. Writes outlive the owner on purpose: a queued choice still reaches the
 * source after Settings closes, and a failure still reports.
 */
export function createOptimisticSetting<T, M, S>(options: {
  /** `undefined` while no source can take the setting; another value reads it again. */
  source: Accessor<S | undefined>
  initial: T
  initialMeta: M
  load: (source: S) => Promise<{ value: T; meta: M }>
  write: (value: T, source: S) => Promise<void> | void
  onError?: (failure: SettingWriteFailure) => void
}) {
  const [state, setState] = createSignal(createOptimisticSettingState<T, M, S>(options.initial, options.initialMeta))
  const timers = new Map<number, ReturnType<typeof setTimeout>>()

  const dispatch = (event: OptimisticSettingEvent<T, M, S>) =>
    untrack(() => {
      const previous = state()
      const next = transitionOptimisticSetting(previous, event)

      if (next.state !== previous) setState(next.state)
      next.effects.forEach(run)
    })

  const settle = (attempt: number, event: OptimisticSettingEvent<T, M, S>) => {
    clearTimeout(timers.get(attempt))
    timers.delete(attempt)
    dispatch(event)
  }

  function run(effect: OptimisticSettingEffect<T, S>) {
    if (effect.type === "notify.error") return options.onError?.(effect.failure)

    const attempt = effect.attempt

    if (effect.type === "load") {
      void Promise.try(() => options.load(effect.source)).then(
        (result) => dispatch({ type: "load.succeeded", attempt, value: result.value, meta: result.meta }),
        () => dispatch({ type: "load.failed", attempt }),
      )

      return
    }

    timers.set(
      attempt,
      setTimeout(() => settle(attempt, { type: "write.timed-out", attempt }), effect.timeoutMs),
    )
    void Promise.try(() => options.write(effect.value, effect.source)).then(
      () => settle(attempt, { type: "write.succeeded", attempt }),
      (cause) => settle(attempt, { type: "write.failed", attempt, message: errorMessage(cause, "") }),
    )
  }

  createEffect(() => dispatch({ type: "source.synced", source: options.source() }))

  return {
    value: () => selectSettingValue(state()),
    meta: () => selectSettingMeta(state()),
    select: (value: T) => dispatch({ type: "write.requested", value }),
  }
}

export function globalConfigDocuments(entries: readonly ConfigEntry[]) {
  const boundary = entries.findIndex((entry) => entry.type === "directory")
  const global = boundary === -1 ? entries : entries.slice(0, boundary)

  return global.filter((entry): entry is Extract<ConfigEntry, { type: "document" }> => entry.type === "document")
}

export function notifyServerSettingError(language: ReturnType<typeof useLanguage>, failure: SettingWriteFailure) {
  showToast({
    variant: "error",
    title: language.t("common.requestFailed"),
    description:
      failure.kind === "timeout"
        ? language.t("home.sessions.load.timeout")
        : failure.message || language.t("common.requestFailed"),
  })
}

export function createServerShellController(server: Accessor<ServerConnection.Any>) {
  const language = useLanguage()

  // Reads again for the controller a server's new credentials start; a server without one keeps the last value.
  const setting = createOptimisticSetting({
    source: useServerCtx(server),
    initial: "",
    initialMeta: Array.of<ConfigShellOption>(),
    load: async (context) => {
      const [entries, shells] = await Promise.all([
        context.sdk.api.config.get().catch(() => []),
        context.sdk.api.config.shells().catch(() => []),
      ])

      return {
        meta: shells,
        value:
          globalConfigDocuments(entries)
            .flatMap((entry) => (entry.info.shell !== undefined ? [entry.info.shell] : []))
            .at(-1) ?? "",
      }
    },
    write: async (value, context) => {
      await context.sdk.api.experimental.config.update({ shell: value || null })
    },
    onError: (failure) => notifyServerSettingError(language, failure),
  })

  return {
    shells: setting.meta,
    current: setting.value,
    select: setting.select,
  }
}

/** One selectable font family: the platform default, or a concrete installed family name. */
export type FontOption = { readonly kind: "default" } | { readonly kind: "font"; readonly name: string }

// A selection key no font family can carry, so the default entry never collides with a real family name.
const DEFAULT_FONT_KEY = "\u0000default"

export function fontOptionKey(option: FontOption) {
  return option.kind === "default" ? DEFAULT_FONT_KEY : option.name
}

/** The installed families plus the current value (kept when no longer installed), Default leading. */
export function fontOptions(installed: readonly string[], current: string): FontOption[] {
  const names = new Set(installed)

  if (current) names.add(current)

  return [
    { kind: "default" },
    ...[...names].sort((a, b) => a.localeCompare(b)).map((name): FontOption => ({ kind: "font", name })),
  ]
}

export function currentFontOption(current: string): FontOption {
  return current ? { kind: "font", name: current } : { kind: "default" }
}

export function createAppearanceSettingsController() {
  const settings = useSettings()
  const platform = usePlatform()
  const language = useLanguage()
  const theme = useTheme()
  const themes = createMemo(() => theme.ids().map((id) => ({ id, name: theme.name(id) })))

  onMount(() => void theme.loadThemes())

  // Installed fonts feed the desktop appearance pickers; the list stays empty on web, which keeps the text input.
  const [installedFonts, setInstalledFonts] = createSignal<readonly string[]>([])
  onMount(() => {
    if (platform.platform !== "desktop") return

    void platform.listFonts?.().then(setInstalledFonts, () => setInstalledFonts([]))
  })

  return {
    scheme: {
      current: theme.colorScheme,
      select: (value: ColorScheme) => theme.setColorScheme(value),
    },
    theme: {
      options: themes,
      ids: theme.ids,
      name: theme.name,
      current: createMemo(() => themes().find((option) => option.id === theme.committedThemeId())),
      committedId: theme.committedThemeId,
      mode: theme.mode,
      swatch: theme.swatch,
      select: (option: { id: string } | null) => option && theme.setTheme(option.id),
      selectId: (id: string) => theme.setTheme(id),
      preview: (id: string) => theme.previewTheme(id),
      cancelPreview: () => theme.cancelPreview(),
    },
    zoom: {
      available: () => platform.zoomLevel !== undefined,
      options: [...desktopZoomLevels],
      current: () => platform.zoomLevel?.() ?? 1,
      label: (level: DesktopZoomLevel) => new Intl.NumberFormat(language.intl(), { style: "percent" }).format(level),
      select: (level: DesktopZoomLevel) => void platform.setZoomLevel?.(level),
    },
    reduceMotion: {
      current: settings.appearance.reduceMotion,
      select: (value: ReduceMotion) => settings.appearance.setReduceMotion(value),
    },
    fonts: {
      ui: createFontSetting(
        () => settings.appearance.uiFont(),
        sansDefault,
        (font) => sansFontFamily(font),
        installedFonts,
        language,
      ),
      code: createFontSetting(
        () => settings.appearance.font(),
        monoDefault,
        (font) => monoFontFamily(font),
        installedFonts,
        language,
      ),
      terminal: createFontSetting(
        () => settings.appearance.terminalFont(),
        terminalDefault,
        (font) => terminalFontFamily(font),
        installedFonts,
        language,
      ),
      setUI: (value: string) => settings.appearance.setUIFont(value),
      setCode: (value: string) => settings.appearance.setFont(value),
      setTerminal: (value: string) => settings.appearance.setTerminalFont(value),
    },
  }
}

/** One font role's value and its picker options, for the desktop combobox and the web text input alike. */
function createFontSetting(
  current: () => string,
  placeholder: string,
  family: (font: string | undefined) => string,
  installed: () => readonly string[],
  language: ReturnType<typeof useLanguage>,
) {
  return createMemo(() => {
    const value = current()

    return {
      value,
      family: family(value || undefined),
      placeholder,
      options: fontOptions(installed(), value),
      current: currentFontOption(value),
      key: (option: FontOption) => fontOptionKey(option),
      label: (option: FontOption) =>
        option.kind === "default" ? language.t("settings.appearance.font.default", { font: placeholder }) : option.name,
    }
  })
}

const noneSound = { id: "none", label: "sound.option.none" } as const

export const soundOptions = [noneSound, ...SOUND_OPTIONS]

export type SoundSelectOption = (typeof soundOptions)[number]

export function createSoundSettingsController() {
  const settings = useSettings()
  const preview = createSoundPreviewController(playSoundById)

  const channel = (
    enabled: Accessor<boolean>,
    current: Accessor<string>,
    setEnabled: (value: boolean) => void,
    set: (id: string) => void,
  ) => ({
    current: createMemo(() =>
      enabled() ? (soundOptions.find((option) => option.id === current()) ?? noneSound) : noneSound,
    ),
    highlight: (option: SoundSelectOption | undefined) => {
      if (!option) return
      preview.play(option.id === "none" ? undefined : option.id)
    },
    select: (option: SoundSelectOption | null) => {
      if (!option) return

      if (option.id === "none") {
        setEnabled(false)
        preview.stop()

        return
      }

      setEnabled(true)
      set(option.id)
      preview.play(option.id)
    },
  })

  return {
    agent: channel(
      settings.sounds.agentEnabled,
      settings.sounds.agent,
      (value) => settings.sounds.setAgentEnabled(value),
      (id) => settings.sounds.setAgent(id),
    ),
    permissions: channel(
      settings.sounds.permissionsEnabled,
      settings.sounds.permissions,
      (value) => settings.sounds.setPermissionsEnabled(value),
      (id) => settings.sounds.setPermissions(id),
    ),
    questions: channel(
      settings.sounds.questionsEnabled,
      settings.sounds.questions,
      (value) => settings.sounds.setQuestionsEnabled(value),
      (id) => settings.sounds.setQuestions(id),
    ),
    errors: channel(
      settings.sounds.errorsEnabled,
      settings.sounds.errors,
      (value) => settings.sounds.setErrorsEnabled(value),
      (id) => settings.sounds.setErrors(id),
    ),
  }
}

export type ShellSettingsController = ReturnType<typeof createServerShellController>

export type AppearanceSettingsController = ReturnType<typeof createAppearanceSettingsController>

export type SoundSettingsController = ReturnType<typeof createSoundSettingsController>
