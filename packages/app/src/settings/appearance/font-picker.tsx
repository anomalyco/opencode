import { Popover } from "@kobalte/core/popover"
import { Component, For, Show, createEffect, createMemo, createSignal, createUniqueId, onCleanup, untrack } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { MenuScroll } from "@opencode/ui/menu-scroll"
import { useLanguage } from "@/runtime/i18n/language"
import type { FontOption } from "@/settings/general/controllers"
import {
  createFontPickerState,
  filterFontOptions,
  selectActiveKey,
  selectNavSource,
  selectPopoverOpen,
  selectQuery,
  transitionFontPicker,
  type FontPickerEffect,
  type FontPickerEvent,
  type FontPickerState,
} from "./font-picker-machine"
import "./font-picker.css"

export const FontPicker: Component<{
  action: string
  title: string
  searchPlaceholder: string
  options: FontOption[]
  current: FontOption
  optionKey: (option: FontOption) => string
  optionLabel: (option: FontOption) => string
  onSelect: (option: FontOption) => void
}> = (props) => {
  const language = useLanguage()
  const listId = createUniqueId()

  const [machine, setMachine] = createSignal<FontPickerState>(createFontPickerState())

  let triggerEl: HTMLButtonElement | undefined
  let inputEl: HTMLInputElement | undefined
  let viewportEl: HTMLDivElement | undefined
  let lastPointer: { x: number; y: number } | undefined

  const run = (effect: FontPickerEffect) => {
    if (effect.type === "focus.input") {
      requestAnimationFrame(() => inputEl?.focus())

      return
    }

    if (effect.type === "focus.trigger") {
      requestAnimationFrame(() => triggerEl?.focus())

      return
    }

    if (effect.type === "commit") {
      const option = props.options.find((candidate) => props.optionKey(candidate) === effect.key)

      if (option) props.onSelect(option)
    }
  }

  const dispatch = (event: FontPickerEvent) => {
    const previous = untrack(machine)
    const next = transitionFontPicker(previous, event)

    if (next.state !== previous) setMachine(next.state)
    next.effects.forEach(run)
  }

  onCleanup(() => dispatch({ type: "disposed" }))

  const query = () => selectQuery(machine())
  const open = () => selectPopoverOpen(machine())
  const activeKey = () => selectActiveKey(machine())
  const navSource = () => selectNavSource(machine())

  const matches = (option: FontOption, needle: string) => {
    return props.optionLabel(option).toLowerCase().includes(needle.toLowerCase())
  }

  const filtered = createMemo(() => filterFontOptions(props.options, query(), matches))

  const optionId = (key: string) => listId + "-opt-" + encodeURIComponent(key)

  // Keep the active row scrolled into view on keyboard navigation and initial open — never on pointer move.
  createEffect(() => {
    if (!open()) return
    const key = activeKey()
    const source = navSource()

    if (!key || source === "pointer") return

    requestAnimationFrame(() => {
      const container = viewportEl
      const element = document.getElementById(optionId(key))

      if (!container || !element) return
      const top = element.offsetTop
      const bottom = top + element.offsetHeight
      const viewTop = container.scrollTop
      const viewBottom = viewTop + container.clientHeight

      if (top < viewTop) {
        container.scrollTop = top - 4
      } else if (bottom > viewBottom) {
        container.scrollTop = bottom - container.clientHeight + 4
      }
    })
  })

  const handleOpenChange = (open: boolean) => {
    if (open) {
      lastPointer = undefined
      dispatch({ type: "popover.opened", currentKey: props.optionKey(props.current) })
    } else {
      dispatch({ type: "popover.closed", restoreFocus: false })
    }
  }

  const handleTriggerKeyDown = (event: KeyboardEvent) => {
    if ((event.key === "ArrowDown" || event.key === "ArrowUp") && !open()) {
      event.preventDefault()
      handleOpenChange(true)
    }
  }

  const handleInput = (value: string) => {
    dispatch({
      type: "query.changed",
      query: value,
      filteredKeys: filterFontOptions(props.options, value, matches).map(props.optionKey),
    })
  }

  const handleInputKeyDown = (event: KeyboardEvent) => {
    if (event.isComposing) return
    const noMod = !event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey
    const flat = filtered()

    if (event.key === "ArrowDown" && noMod) {
      event.preventDefault()
      dispatch({ type: "keyboard.nav", direction: "next", filteredKeys: flat.map(props.optionKey) })

      return
    }

    if (event.key === "ArrowUp" && noMod) {
      event.preventDefault()
      dispatch({ type: "keyboard.nav", direction: "prev", filteredKeys: flat.map(props.optionKey) })

      return
    }

    if (event.key === "Home" && noMod && !query()) {
      event.preventDefault()
      dispatch({ type: "keyboard.nav", direction: "first", filteredKeys: flat.map(props.optionKey) })

      return
    }

    if (event.key === "End" && noMod && !query()) {
      event.preventDefault()
      dispatch({ type: "keyboard.nav", direction: "last", filteredKeys: flat.map(props.optionKey) })

      return
    }

    if (event.key === "Enter" && noMod) {
      event.preventDefault()
      const active = flat.find((option) => props.optionKey(option) === activeKey())

      if (active) dispatch({ type: "option.selected", key: props.optionKey(active) })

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

  const renderOption = (option: FontOption) => {
    const key = () => props.optionKey(option)
    const isSelected = () => props.optionKey(props.current) === key()
    const isActive = () => activeKey() === key()

    return (
      <div
        id={optionId(key())}
        role="option"
        aria-selected={isSelected()}
        data-slot="font-picker-option"
        data-active={isActive() ? "true" : undefined}
        onMouseMove={(event) => {
          if (lastPointer && lastPointer.x === event.clientX && lastPointer.y === event.clientY) return
          lastPointer = { x: event.clientX, y: event.clientY }
          dispatch({ type: "pointer.moved", key: key() })
        }}
        onMouseDown={(event) => event.preventDefault()}
        onClick={() => dispatch({ type: "option.selected", key: key() })}
      >
        <span data-slot="font-picker-option-name">{props.optionLabel(option)}</span>
        <span data-slot="font-picker-option-check">
          <Show when={isSelected()}>
            <Icon name="check" size="small" />
          </Show>
        </span>
      </div>
    )
  }

  return (
    <Popover open={open()} onOpenChange={handleOpenChange} placement="bottom-end" gutter={6} sameWidth>
      <Popover.Trigger
        ref={triggerEl}
        type="button"
        data-action={props.action}
        data-slot="font-picker-trigger"
        aria-label={props.title}
        onKeyDown={handleTriggerKeyDown}
      >
        <span data-slot="font-picker-trigger-name">{props.optionLabel(props.current)}</span>
        <Icon name="chevron-down" size="small" data-slot="font-picker-chevron" />
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content
          data-component="font-picker-popover"
          data-floating-overlay=""
          onCloseAutoFocus={(event) => event.preventDefault()}
        >
          <div data-slot="font-picker-search">
            <Icon name="magnifying-glass" size="small" />
            <input
              ref={inputEl}
              role="combobox"
              aria-expanded="true"
              aria-controls={listId}
              aria-autocomplete="list"
              aria-activedescendant={activeKey() ? optionId(activeKey()) : undefined}
              aria-label={props.searchPlaceholder}
              placeholder={props.searchPlaceholder}
              value={query()}
              autocomplete="off"
              spellcheck={false}
              data-slot="font-picker-input"
              onInput={(event) => handleInput(event.currentTarget.value)}
              onKeyDown={handleInputKeyDown}
            />
            <Show when={query()}>
              <button
                type="button"
                tabIndex={-1}
                data-slot="font-picker-clear"
                aria-label={language.t("settings.appearance.font.clear")}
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
          <div aria-hidden="true" data-slot="font-picker-divider" />
          <MenuScroll
            id={listId}
            role="listbox"
            aria-label={props.title}
            data-slot="font-picker-scroll"
            data-empty={filtered().length === 0 ? "true" : undefined}
            viewportClass="p-1"
            viewportRef={(element) => {
              viewportEl = element
            }}
          >
            <For each={filtered()}>{renderOption}</For>
          </MenuScroll>
          <Show when={filtered().length === 0}>
            <div data-slot="font-picker-empty" role="status" aria-live="polite">
              {language.t("settings.appearance.font.empty")}
            </div>
          </Show>
        </Popover.Content>
      </Popover.Portal>
    </Popover>
  )
}
