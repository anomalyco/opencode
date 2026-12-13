import { Popover } from "@kobalte/core/popover"
import { For, Show, createEffect, createMemo, createSignal, createUniqueId, onCleanup, untrack, type JSX } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { MenuScroll } from "@opencode/ui/menu-scroll"
import { filterList } from "./picker-list"
import type { FilterablePickerEvent } from "./filterable-picker-machine"

/**
 * The shared filterable popover used by the font and theme pickers. It owns the trigger, search input, option list,
 * keyboard navigation, pointer tracking, scroll-into-view and focus handling. The picker supplies its own machine
 * (`createState`, `transition`, selectors) and handles its own non-focus effects through `onEffect`.
 */
export function FilterablePicker<T, State extends { readonly status: string }, Effect extends { readonly type: string }>(
  props: {
    action: string
    title: string
    searchPlaceholder: string
    clearLabel: string
    emptyLabel: string
    options: readonly T[]
    current: T
    optionKey: (option: T) => string
    optionLabel: (option: T) => string
    match: (option: T, query: string) => boolean
    triggerSlot: string
    triggerComponent?: string
    popoverComponent: string
    optionLeadSlot?: string
    sameWidth?: boolean
    renderTriggerLead?: (current: T) => JSX.Element
    renderOptionLead?: (option: T) => JSX.Element
    createState: () => State
    transition: (state: State, event: FilterablePickerEvent) => { readonly state: State; readonly effects: readonly Effect[] }
    onEffect: (effect: Effect, dispatch: (event: FilterablePickerEvent) => void) => void
    selectOpen: (state: State) => boolean
    selectQuery: (state: State) => string
    selectActiveKey: (state: State) => string
    selectNavSource: (state: State) => "init" | "keyboard" | "pointer"
  },
) {
  const listId = createUniqueId()

  const [machine, setMachine] = createSignal<State>(props.createState())

  let triggerEl: HTMLButtonElement | undefined
  let inputEl: HTMLInputElement | undefined
  let viewportEl: HTMLDivElement | undefined
  let lastPointer: { x: number; y: number } | undefined

  const dispatch = (event: FilterablePickerEvent) => {
    const previous = untrack(machine)
    const next = props.transition(previous, event)

    if (next.state !== previous) setMachine(() => next.state)
    next.effects.forEach(run)
  }

  const run = (effect: Effect) => {
    if (effect.type === "focus.input") {
      requestAnimationFrame(() => inputEl?.focus())

      return
    }

    if (effect.type === "focus.trigger") {
      requestAnimationFrame(() => triggerEl?.focus())

      return
    }

    props.onEffect(effect, dispatch)
  }

  onCleanup(() => dispatch({ type: "disposed" }))

  const query = () => props.selectQuery(machine())
  const open = () => props.selectOpen(machine())
  const activeKey = () => props.selectActiveKey(machine())
  const navSource = () => props.selectNavSource(machine())

  const filtered = createMemo(() => filterList(props.options, query(), props.match))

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
      filteredKeys: filterList(props.options, value, props.match).map(props.optionKey),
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

  const renderOption = (option: T) => {
    const key = () => props.optionKey(option)
    const isSelected = () => props.optionKey(props.current) === key()
    const isActive = () => activeKey() === key()

    return (
      <div
        id={optionId(key())}
        role="option"
        aria-selected={isSelected()}
        data-slot="picker-option"
        data-active={isActive() ? "true" : undefined}
        onMouseMove={(event) => {
          if (lastPointer && lastPointer.x === event.clientX && lastPointer.y === event.clientY) return
          lastPointer = { x: event.clientX, y: event.clientY }
          dispatch({ type: "pointer.moved", key: key() })
        }}
        onMouseDown={(event) => event.preventDefault()}
        onClick={() => dispatch({ type: "option.selected", key: key() })}
      >
        {props.renderOptionLead === undefined ? (
          <span data-slot="picker-option-name">{props.optionLabel(option)}</span>
        ) : (
          <span data-slot={props.optionLeadSlot}>
            {props.renderOptionLead(option)}
            <span data-slot="picker-option-name">{props.optionLabel(option)}</span>
          </span>
        )}
        <span data-slot="picker-option-check">
          <Show when={isSelected()}>
            <Icon name="check" size="small" />
          </Show>
        </span>
      </div>
    )
  }

  return (
    <Popover open={open()} onOpenChange={handleOpenChange} placement="bottom-end" gutter={6} sameWidth={props.sameWidth}>
      <Popover.Trigger
        ref={triggerEl}
        type="button"
        data-action={props.action}
        data-component={props.triggerComponent}
        data-slot={props.triggerSlot}
        data-picker-trigger=""
        aria-label={props.title}
        onKeyDown={handleTriggerKeyDown}
      >
        {props.renderTriggerLead?.(props.current)}
        <span data-slot={`${props.triggerSlot}-name`}>{props.optionLabel(props.current)}</span>
        <Icon name="chevron-down" size="small" data-slot="picker-chevron" />
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content
          data-component={props.popoverComponent}
          data-slot="picker-popover"
          data-floating-overlay=""
          onCloseAutoFocus={(event) => event.preventDefault()}
        >
          <div data-slot="picker-search">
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
              data-slot="picker-input"
              onInput={(event) => handleInput(event.currentTarget.value)}
              onKeyDown={handleInputKeyDown}
            />
            <Show when={query()}>
              <button
                type="button"
                tabIndex={-1}
                data-slot="picker-clear"
                aria-label={props.clearLabel}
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
          <div aria-hidden="true" data-slot="picker-divider" />
          <MenuScroll
            id={listId}
            role="listbox"
            aria-label={props.title}
            data-slot="picker-scroll"
            data-empty={filtered().length === 0 ? "true" : undefined}
            viewportClass="p-1"
            viewportRef={(element) => {
              viewportEl = element
            }}
          >
            <For each={filtered()}>{renderOption}</For>
          </MenuScroll>
          <Show when={filtered().length === 0}>
            <div data-slot="picker-empty" role="status" aria-live="polite">
              {props.emptyLabel}
            </div>
          </Show>
        </Popover.Content>
      </Popover.Portal>
    </Popover>
  )
}
