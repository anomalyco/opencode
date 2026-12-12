import { Component, createMemo } from "solid-js"
import type { ThemeSwatchColors } from "@opencode/ui/theme"
import { useLanguage } from "@/runtime/i18n/language"
import type { AppearanceSettingsController } from "@/settings/general/controllers"
import { FilterablePicker } from "./filterable-picker"
import {
  createThemePickerState,
  selectActiveKey,
  selectNavSource,
  selectPopoverOpen,
  selectQuery,
  transitionThemePicker,
  type ThemePickerEffect,
  type ThemePickerEvent,
} from "./theme-picker-machine"
import "./picker-popover.css"
import "./theme-picker.css"

const FALLBACK_SWATCH: ThemeSwatchColors = {
  sidebar: "var(--v2-background-bg-base)",
  stage: "var(--v2-background-bg-layer-01)",
  surface: "var(--v2-background-bg-layer-02)",
  primary: "var(--v2-text-text-base)",
  accent: "var(--v2-background-bg-accent)",
}

const ThemeSwatch: Component<{ colors?: ThemeSwatchColors }> = (props) => {
  const c = () => props.colors ?? FALLBACK_SWATCH

  return (
    <span data-component="theme-swatch" aria-hidden="true">
      <span data-slot="theme-swatch-sidebar" style={{ "background-color": c().sidebar }} />
      <span data-slot="theme-swatch-stage" style={{ "background-color": c().stage }} />
      <span data-slot="theme-swatch-surface" style={{ "background-color": c().surface }} />
      <span data-slot="theme-swatch-primary" style={{ "background-color": c().primary }} />
      <span data-slot="theme-swatch-accent" style={{ "background-color": c().accent }} />
    </span>
  )
}

export const ThemePicker: Component<{ theme: AppearanceSettingsController["theme"] }> = (props) => {
  const language = useLanguage()

  let timer: ReturnType<typeof setTimeout> | undefined

  const clearTimer = () => {
    if (timer === undefined) return
    clearTimeout(timer)
    timer = undefined
  }

  const allIds = createMemo(() => props.theme.ids())
  const mode = () => props.theme.mode()

  const onEffect = (effect: ThemePickerEffect, dispatch: (event: ThemePickerEvent) => void) => {
    if (effect.type === "timer.cancel") return clearTimer()

    if (effect.type === "timer.start") {
      clearTimer()
      const { attempt, delayMs } = effect

      timer = setTimeout(() => {
        timer = undefined
        dispatch({ type: "warmup.elapsed", attempt })
      }, delayMs)

      return
    }

    if (effect.type === "preview.apply") return props.theme.preview(effect.key)

    if (effect.type === "preview.cancel") return props.theme.cancelPreview()

    if (effect.type === "theme.select") return props.theme.selectId(effect.key)
  }

  return (
    <FilterablePicker
      action="settings-theme"
      title={language.t("settings.general.row.theme.title")}
      searchPlaceholder={language.t("settings.appearance.theme.search")}
      clearLabel={language.t("settings.appearance.theme.clear")}
      emptyLabel={language.t("palette.empty")}
      options={allIds()}
      current={props.theme.committedId()}
      optionKey={(id) => id}
      optionLabel={(id) => props.theme.name(id)}
      match={(id, query) => {
        const q = query.toLowerCase()

        return props.theme.name(id).toLowerCase().includes(q) || id.toLowerCase().includes(q)
      }}
      triggerSlot="theme-picker-trigger"
      triggerComponent="settings-theme-picker"
      popoverComponent="theme-picker-popover"
      optionLeadSlot="theme-picker-option-lead"
      renderTriggerLead={(id) => <ThemeSwatch colors={props.theme.swatch(id, mode())} />}
      renderOptionLead={(id) => <ThemeSwatch colors={props.theme.swatch(id, mode())} />}
      createState={createThemePickerState}
      transition={transitionThemePicker}
      onEffect={onEffect}
      selectOpen={selectPopoverOpen}
      selectQuery={selectQuery}
      selectActiveKey={selectActiveKey}
      selectNavSource={selectNavSource}
    />
  )
}
