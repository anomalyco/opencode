import { resolveListTarget } from "./picker-list"

export type FilterablePickerNavSource = "init" | "keyboard" | "pointer"

export type FilterablePickerNavDirection = "next" | "prev" | "first" | "last"

export type FilterablePickerState =
  | { readonly status: "closed" }
  | {
      readonly status: "open"
      readonly query: string
      readonly activeKey: string
      readonly navSource: FilterablePickerNavSource
    }

export type FilterablePickerEvent =
  | { readonly type: "popover.opened"; readonly currentKey: string }
  | { readonly type: "popover.closed"; readonly restoreFocus?: boolean }
  | { readonly type: "query.changed"; readonly query: string; readonly filteredKeys: readonly string[] }
  | {
      readonly type: "keyboard.nav"
      readonly direction: FilterablePickerNavDirection
      readonly filteredKeys: readonly string[]
    }
  | { readonly type: "pointer.moved"; readonly key: string }
  | { readonly type: "option.selected"; readonly key: string }
  | { readonly type: "disposed" }
  // Timer-driven; pickers without a hover preview (the font picker) ignore it through the transition fallback.
  | { readonly type: "warmup.elapsed"; readonly attempt: number }

export type FilterablePickerEffect =
  | { readonly type: "focus.input" }
  | { readonly type: "focus.trigger" }
  | { readonly type: "commit"; readonly key: string }

export type FilterablePickerTransition = {
  readonly state: FilterablePickerState
  readonly effects: readonly FilterablePickerEffect[]
}

type OpenFilterablePickerState = Extract<FilterablePickerState, { readonly status: "open" }>

const CLOSED: FilterablePickerState = Object.freeze({ status: "closed" })

const NONE: readonly FilterablePickerEffect[] = Object.freeze([])

const FOCUS_INPUT: readonly FilterablePickerEffect[] = Object.freeze([{ type: "focus.input" }])

const FOCUS_TRIGGER: readonly FilterablePickerEffect[] = Object.freeze([{ type: "focus.trigger" }])

export function createFilterablePickerState(): FilterablePickerState {
  return CLOSED
}

export function transitionFilterablePicker(
  state: FilterablePickerState,
  event: FilterablePickerEvent,
): FilterablePickerTransition {
  if (event.type === "popover.opened") return popoverOpened(event.currentKey)

  if (event.type === "option.selected") return optionSelected(state, event.key)

  if (state.status === "closed") return { state, effects: NONE }

  if (event.type === "disposed") return { state: CLOSED, effects: NONE }

  if (event.type === "popover.closed") return { state: CLOSED, effects: event.restoreFocus === true ? FOCUS_TRIGGER : NONE }

  if (event.type === "query.changed") return queryChanged(state, event.query, event.filteredKeys)

  if (event.type === "keyboard.nav") return keyboardNav(state, event.direction, event.filteredKeys)

  if (event.type === "pointer.moved") {
    if (state.activeKey === event.key && state.navSource === "pointer") return { state, effects: NONE }

    return { state: { ...state, activeKey: event.key, navSource: "pointer" }, effects: NONE }
  }

  return { state, effects: NONE }
}

export function selectPopoverOpen(state: FilterablePickerState): boolean {
  return state.status === "open"
}

export function selectQuery(state: FilterablePickerState): string {
  return state.status === "open" ? state.query : ""
}

export function selectActiveKey(state: FilterablePickerState): string {
  return state.status === "open" ? state.activeKey : ""
}

export function selectNavSource(state: FilterablePickerState): FilterablePickerNavSource {
  return state.status === "open" ? state.navSource : "init"
}

function popoverOpened(currentKey: string): FilterablePickerTransition {
  return {
    state: { status: "open", query: "", activeKey: currentKey, navSource: "init" },
    effects: FOCUS_INPUT,
  }
}

function optionSelected(state: FilterablePickerState, key: string): FilterablePickerTransition {
  const effects: FilterablePickerEffect[] = [{ type: "commit", key }]

  if (state.status === "open") effects.push({ type: "focus.trigger" })

  return { state: CLOSED, effects }
}

function queryChanged(state: OpenFilterablePickerState, query: string, filteredKeys: readonly string[]): FilterablePickerTransition {
  const activeKey = filteredKeys.includes(state.activeKey) ? state.activeKey : (filteredKeys[0] ?? "")

  if (state.query === query && state.activeKey === activeKey) return { state, effects: NONE }

  return { state: { ...state, query, activeKey, navSource: "keyboard" }, effects: NONE }
}

function keyboardNav(
  state: OpenFilterablePickerState,
  direction: FilterablePickerNavDirection,
  filteredKeys: readonly string[],
): FilterablePickerTransition {
  if (filteredKeys.length === 0) return { state, effects: NONE }

  const activeKey = resolveListTarget(direction, state.activeKey, filteredKeys)

  if (state.activeKey === activeKey && state.navSource === "keyboard") return { state, effects: NONE }

  return { state: { ...state, activeKey, navSource: "keyboard" }, effects: NONE }
}
