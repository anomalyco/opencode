export type FontPickerNavSource = "init" | "keyboard" | "pointer"

export type FontPickerNavDirection = "next" | "prev" | "first" | "last"

export type FontPickerState =
  | { readonly status: "closed" }
  | {
      readonly status: "open"
      readonly query: string
      readonly activeKey: string
      readonly navSource: FontPickerNavSource
    }

export type FontPickerEvent =
  | { readonly type: "popover.opened"; readonly currentKey: string }
  | { readonly type: "popover.closed"; readonly restoreFocus?: boolean }
  | { readonly type: "query.changed"; readonly query: string; readonly filteredKeys: readonly string[] }
  | {
      readonly type: "keyboard.nav"
      readonly direction: FontPickerNavDirection
      readonly filteredKeys: readonly string[]
    }
  | { readonly type: "pointer.moved"; readonly key: string }
  | { readonly type: "option.selected"; readonly key: string }
  | { readonly type: "disposed" }

export type FontPickerEffect =
  | { readonly type: "focus.input" }
  | { readonly type: "focus.trigger" }
  | { readonly type: "commit"; readonly key: string }

export type FontPickerTransition = {
  readonly state: FontPickerState
  readonly effects: readonly FontPickerEffect[]
}

type OpenFontPickerState = Extract<FontPickerState, { readonly status: "open" }>

const CLOSED: FontPickerState = Object.freeze({ status: "closed" })

const NONE: readonly FontPickerEffect[] = Object.freeze([])

const FOCUS_INPUT: readonly FontPickerEffect[] = Object.freeze([{ type: "focus.input" }])

const FOCUS_TRIGGER: readonly FontPickerEffect[] = Object.freeze([{ type: "focus.trigger" }])

export function createFontPickerState(): FontPickerState {
  return CLOSED
}

/** Filters options by a trimmed query, matching through the caller's own `match`. */
export function filterFontOptions<O>(options: readonly O[], query: string, match: (option: O, query: string) => boolean): O[] {
  const trimmed = query.trim()

  if (trimmed.length === 0) return [...options]

  return options.filter((option) => match(option, trimmed))
}

export function transitionFontPicker(state: FontPickerState, event: FontPickerEvent): FontPickerTransition {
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

export function selectPopoverOpen(state: FontPickerState): boolean {
  return state.status === "open"
}

export function selectQuery(state: FontPickerState): string {
  return state.status === "open" ? state.query : ""
}

export function selectActiveKey(state: FontPickerState): string {
  return state.status === "open" ? state.activeKey : ""
}

export function selectNavSource(state: FontPickerState): FontPickerNavSource {
  return state.status === "open" ? state.navSource : "init"
}

function popoverOpened(currentKey: string): FontPickerTransition {
  return {
    state: { status: "open", query: "", activeKey: currentKey, navSource: "init" },
    effects: FOCUS_INPUT,
  }
}

function optionSelected(state: FontPickerState, key: string): FontPickerTransition {
  const effects: FontPickerEffect[] = [{ type: "commit", key }]

  if (state.status === "open") effects.push({ type: "focus.trigger" })

  return { state: CLOSED, effects }
}

function queryChanged(state: OpenFontPickerState, query: string, filteredKeys: readonly string[]): FontPickerTransition {
  const activeKey = filteredKeys.includes(state.activeKey) ? state.activeKey : (filteredKeys[0] ?? "")

  if (state.query === query && state.activeKey === activeKey) return { state, effects: NONE }

  return { state: { ...state, query, activeKey, navSource: "keyboard" }, effects: NONE }
}

function keyboardNav(
  state: OpenFontPickerState,
  direction: FontPickerNavDirection,
  filteredKeys: readonly string[],
): FontPickerTransition {
  if (filteredKeys.length === 0) return { state, effects: NONE }

  const activeKey = resolveKeyboardTarget(direction, state.activeKey, filteredKeys)

  if (state.activeKey === activeKey && state.navSource === "keyboard") return { state, effects: NONE }

  return { state: { ...state, activeKey, navSource: "keyboard" }, effects: NONE }
}

function resolveKeyboardTarget(
  direction: FontPickerNavDirection,
  activeKey: string,
  filteredKeys: readonly string[],
): string {
  const length = filteredKeys.length

  if (direction === "first") return filteredKeys[0]!

  if (direction === "last") return filteredKeys[length - 1]!

  const index = filteredKeys.indexOf(activeKey)

  if (index === -1) return direction === "next" ? filteredKeys[0]! : filteredKeys[length - 1]!

  const offset = direction === "next" ? 1 : -1

  return filteredKeys[(index + offset + length) % length]!
}
