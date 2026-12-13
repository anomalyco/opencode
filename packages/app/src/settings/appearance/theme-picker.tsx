import { Popover } from "@kobalte/core/popover"
import { Component, For, Show, createEffect, createMemo, createSignal, createUniqueId, onCleanup, untrack } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { MenuScroll } from "@opencode/ui/menu-scroll"
import type { ThemeSwatchColors } from "@opencode/ui/theme"
import { useLanguage } from "@/runtime/i18n/language"
import type { AppearanceSettingsController } from "@/settings/general/controllers"
import {
  createThemePickerState,
  filterThemeIds,
  selectActiveThemeId,
  selectNavSource,
  selectPopoverOpen,
  selectQuery,
  transitionThemePicker,
  type ThemePickerEffect,
  type ThemePickerEvent,
  type ThemePickerState,
} from "./theme-picker-machine"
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
  const listId = createUniqueId()

  const [machine, setMachine] = createSignal<ThemePickerState>(createThemePickerState())

  let timer: ReturnType<typeof setTimeout> | undefined
  let triggerEl: HTMLButtonElement | undefined
  let inputEl: HTMLInputElement | undefined
  let viewportEl: HTMLDivElement | undefined
  let lastPointer: { x: number; y: number } | undefined

  const clearTimer = () => {
    if (timer === undefined) return
    clearTimeout(timer)
    timer = undefined
  }

  const run = (effect: ThemePickerEffect) => {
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

    if (effect.type === "preview.apply") return props.theme.preview(effect.id)

    if (effect.type === "preview.cancel") return props.theme.cancelPreview()

    if (effect.type === "theme.select") return props.theme.selectId(effect.id)

    if (effect.type === "focus.input") {
      requestAnimationFrame(() => inputEl?.focus())

      return
    }

    if (effect.type === "focus.trigger") requestAnimationFrame(() => triggerEl?.focus())
  }

  const dispatch = (event: ThemePickerEvent) => {
    const prev = untrack(machine)
    const next = transitionThemePicker(prev, event)

    if (next.state !== prev) setMachine(next.state)
    next.effects.forEach(run)
  }

  onCleanup(() => dispatch({ type: "disposed" }))

  const allIds = createMemo(() => props.theme.ids())
  const committedId = () => props.theme.committedId()
  const mode = () => props.theme.mode()

  const query = () => selectQuery(machine())
  const popoverOpen = () => selectPopoverOpen(machine())
  const activeId = () => selectActiveThemeId(machine())
  const navSource = () => selectNavSource(machine())

  const matchesTheme = (id: string, needle: string) => {
    const q = needle.toLowerCase()

    return props.theme.name(id).toLowerCase().includes(q) || id.toLowerCase().includes(q)
  }

  const filteredIds = createMemo(() => filterThemeIds(allIds(), query(), matchesTheme))

  const optionId = (id: string) => listId + "-opt-" + encodeURIComponent(id)

  // Keep active row scrolled into view on keyboard nav and initial open — never on pointer move.
  createEffect(() => {
    if (!popoverOpen()) return
    const id = activeId()
    const source = navSource()

    if (!id || source === "pointer") return

    requestAnimationFrame(() => {
      const container = viewportEl
      const el = document.getElementById(optionId(id))

      if (!container || !el) return
      const elTop = el.offsetTop
      const elBottom = elTop + el.offsetHeight
      const viewTop = container.scrollTop
      const viewBottom = viewTop + container.clientHeight

      if (elTop < viewTop) {
        container.scrollTop = elTop - 4
      } else if (elBottom > viewBottom) {
        container.scrollTop = elBottom - container.clientHeight + 4
      }
    })
  })

  const handleOpenChange = (open: boolean) => {
    if (open) {
      lastPointer = undefined
      dispatch({ type: "popover.opened", committedId: committedId() })
    } else {
      dispatch({ type: "popover.closed", restoreFocus: false })
    }
  }

  const handleTriggerKeyDown = (event: KeyboardEvent) => {
    if ((event.key === "ArrowDown" || event.key === "ArrowUp") && !popoverOpen()) {
      event.preventDefault()
      handleOpenChange(true)
    }
  }

  const handleInput = (value: string) => {
    dispatch({ type: "query.changed", query: value, filteredIds: filterThemeIds(allIds(), value, matchesTheme) })
  }

  const handleInputKeyDown = (event: KeyboardEvent) => {
    if (event.isComposing) return
    const noMod = !event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey
    const flat = filteredIds()

    if (event.key === "ArrowDown" && noMod) {
      event.preventDefault()
      dispatch({ type: "keyboard.nav", direction: "next", filteredIds: flat })

      return
    }

    if (event.key === "ArrowUp" && noMod) {
      event.preventDefault()
      dispatch({ type: "keyboard.nav", direction: "prev", filteredIds: flat })

      return
    }

    if (event.key === "Home" && noMod && !query()) {
      event.preventDefault()
      dispatch({ type: "keyboard.nav", direction: "first", filteredIds: flat })

      return
    }

    if (event.key === "End" && noMod && !query()) {
      event.preventDefault()
      dispatch({ type: "keyboard.nav", direction: "last", filteredIds: flat })

      return
    }

    if (event.key === "Enter" && noMod) {
      event.preventDefault()
      const current = activeId()

      if (current && flat.includes(current)) {
        dispatch({ type: "theme.committed", id: current })
      }

      return
    }

    if (event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
      dispatch({ type: "popover.closed", restoreFocus: true })

      return
    }

    if (event.key === "Tab") {
      event.preventDefault()
      dispatch({ type: "popover.closed", restoreFocus: true })
    }
  }

  const renderOption = (id: string) => {
    const isSelected = () => committedId() === id
    const isActive = () => activeId() === id

    return (
      <div
        id={optionId(id)}
        role="option"
        aria-selected={isSelected()}
        data-slot="theme-picker-option"
        data-active={isActive() ? "true" : undefined}
        onMouseMove={(event) => {
          if (lastPointer && lastPointer.x === event.clientX && lastPointer.y === event.clientY) return
          lastPointer = { x: event.clientX, y: event.clientY }
          dispatch({ type: "pointer.moved", id })
        }}
        onMouseDown={(event) => event.preventDefault()}
        onClick={() => dispatch({ type: "theme.committed", id })}
      >
        <span data-slot="theme-picker-option-lead">
          <ThemeSwatch colors={props.theme.swatch(id, mode())} />
          <span data-slot="theme-picker-option-name">{props.theme.name(id)}</span>
        </span>
        <span data-slot="theme-picker-option-check">
          <Show when={isSelected()}>
            <Icon name="check" size="small" />
          </Show>
        </span>
      </div>
    )
  }

  return (
    <Popover open={popoverOpen()} onOpenChange={handleOpenChange} placement="bottom-end" gutter={6}>
      <Popover.Trigger
        ref={triggerEl}
        type="button"
        data-component="settings-theme-picker"
        data-action="settings-theme"
        data-slot="theme-picker-trigger"
        aria-label={language.t("settings.general.row.theme.title")}
        onKeyDown={handleTriggerKeyDown}
      >
        <ThemeSwatch colors={props.theme.swatch(committedId(), mode())} />
        <span data-slot="theme-picker-trigger-name">{props.theme.name(committedId())}</span>
        <Icon name="chevron-down" size="small" data-slot="theme-picker-chevron" />
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content
          data-component="theme-picker-popover"
          data-floating-overlay=""
          onCloseAutoFocus={(event) => event.preventDefault()}
        >
          <div data-slot="theme-picker-search">
            <Icon name="magnifying-glass" size="small" />
            <input
              ref={inputEl}
              role="combobox"
              aria-expanded="true"
              aria-controls={listId}
              aria-autocomplete="list"
              aria-activedescendant={activeId() ? optionId(activeId()) : undefined}
              aria-label={language.t("settings.appearance.theme.search")}
              placeholder={language.t("settings.appearance.theme.search")}
              value={query()}
              autocomplete="off"
              spellcheck={false}
              data-slot="theme-picker-input"
              onInput={(event) => handleInput(event.currentTarget.value)}
              onKeyDown={handleInputKeyDown}
            />
            <Show when={query()}>
              <button
                type="button"
                tabIndex={-1}
                data-slot="theme-picker-clear"
                aria-label={language.t("settings.appearance.theme.clear")}
                onPointerDown={(event) => event.preventDefault()}
                onClick={() => {
                  handleInput("")
                  inputEl?.focus()
                }}
              >
                <Icon name="close" size="small" />
              </button>
            </Show>
          </div>
          <div aria-hidden="true" data-slot="theme-picker-divider" />
          <MenuScroll
            id={listId}
            role="listbox"
            aria-label={language.t("settings.general.row.theme.title")}
            data-slot="theme-picker-scroll"
            data-empty={filteredIds().length === 0 ? "true" : undefined}
            viewportClass="p-1"
            viewportRef={(el) => {
              viewportEl = el
            }}
          >
            <For each={filteredIds()}>{(id) => renderOption(id)}</For>
          </MenuScroll>
          <Show when={filteredIds().length === 0}>
            <div data-slot="theme-picker-empty" role="status" aria-live="polite">
              {language.t("palette.empty")}
            </div>
          </Show>
        </Popover.Content>
      </Popover.Portal>
    </Popover>
  )
}
