export const HOVER_WARMUP_MS = 180

export const HOVER_SETTLE_MS = 35

export type ThemePickerNavSource = "init" | "keyboard" | "pointer"

export type ThemePickerPreview =
  | { readonly kind: "idle" }
  | { readonly kind: "warming"; readonly id: string; readonly attempt: number }
  | {
      readonly kind: "active"
      readonly id: string
      readonly settling?: { readonly id: string; readonly attempt: number }
    }

export type ThemePickerState =
  | { readonly status: "closed" }
  | {
      readonly status: "open"
      readonly query: string
      readonly activeId: string
      readonly navSource: ThemePickerNavSource
      readonly preview: ThemePickerPreview
    }

export type ThemePickerEvent =
  | { readonly type: "popover.opened"; readonly committedId: string }
  | { readonly type: "popover.closed"; readonly restoreFocus?: boolean }
  | { readonly type: "query.changed"; readonly query: string; readonly filteredIds: readonly string[] }
  | {
      readonly type: "keyboard.nav"
      readonly direction: "next" | "prev" | "first" | "last"
      readonly filteredIds: readonly string[]
    }
  | { readonly type: "pointer.moved"; readonly id: string }
  | { readonly type: "warmup.elapsed"; readonly attempt: number }
  | { readonly type: "theme.committed"; readonly id: string }
  | { readonly type: "disposed" }

export type ThemePickerEffect =
  | { readonly type: "timer.start"; readonly attempt: number; readonly delayMs: number }
  | { readonly type: "timer.cancel" }
  | { readonly type: "preview.apply"; readonly id: string }
  | { readonly type: "preview.cancel" }
  | { readonly type: "theme.select"; readonly id: string }
  | { readonly type: "focus.input" }
  | { readonly type: "focus.trigger" }

export type ThemePickerTransition = {
  readonly state: ThemePickerState
  readonly effects: readonly ThemePickerEffect[]
}

type OpenThemePickerState = Extract<ThemePickerState, { readonly status: "open" }>

const CLOSED: ThemePickerState = Object.freeze({ status: "closed" })

const IDLE: ThemePickerPreview = Object.freeze({ kind: "idle" })

const NONE: readonly ThemePickerEffect[] = Object.freeze([])

const FOCUS_INPUT: readonly ThemePickerEffect[] = Object.freeze([{ type: "focus.input" }])

const TIMER_CANCEL: readonly ThemePickerEffect[] = Object.freeze([{ type: "timer.cancel" }])

export function filterThemeIds(
  allIds: readonly string[],
  query: string,
  match: (id: string, query: string) => boolean,
): string[] {
  const trimmed = query.trim()

  if (trimmed.length === 0) return [...allIds]

  return allIds.filter((id) => match(id, trimmed))
}

export function createThemePickerState(): ThemePickerState {
  return CLOSED
}

export function transitionThemePicker(state: ThemePickerState, event: ThemePickerEvent): ThemePickerTransition {
  if (event.type === "popover.opened") return popoverOpened(state, event.committedId)

  if (event.type === "theme.committed") return themeCommitted(state, event.id)

  if (state.status === "closed") return { state, effects: NONE }

  if (event.type === "popover.closed") return popoverClosed(state, event.restoreFocus === true)

  if (event.type === "disposed") return popoverClosed(state, false)

  if (event.type === "query.changed") return queryChanged(state, event.query, event.filteredIds)

  if (event.type === "keyboard.nav") return keyboardNav(state, event.direction, event.filteredIds)

  if (event.type === "pointer.moved") return pointerMoved(state, event.id)

  return warmupElapsed(state, event.attempt)
}

export function selectPopoverOpen(state: ThemePickerState): boolean {
  return state.status === "open"
}

export function selectQuery(state: ThemePickerState): string {
  return state.status === "open" ? state.query : ""
}

export function selectActiveThemeId(state: ThemePickerState): string {
  return state.status === "open" ? state.activeId : ""
}

export function selectNavSource(state: ThemePickerState): ThemePickerNavSource {
  return state.status === "open" ? state.navSource : "init"
}

export function selectPreviewThemeId(state: ThemePickerState): string | undefined {
  if (state.status !== "open" || state.preview.kind !== "active") return undefined

  return state.preview.id
}

function hasPendingTimer(preview: ThemePickerPreview): boolean {
  if (preview.kind === "warming") return true

  if (preview.kind === "active") return preview.settling !== undefined

  return false
}

function popoverOpened(state: ThemePickerState, committedId: string): ThemePickerTransition {
  const next: OpenThemePickerState = {
    status: "open",
    query: "",
    activeId: committedId,
    navSource: "init",
    preview: IDLE,
  }

  if (state.status === "closed") return { state: next, effects: FOCUS_INPUT }

  const effects: ThemePickerEffect[] = []

  if (hasPendingTimer(state.preview)) effects.push({ type: "timer.cancel" })

  if (state.preview.kind === "active") effects.push({ type: "preview.cancel" })
  effects.push({ type: "focus.input" })

  return { state: next, effects }
}

function popoverClosed(state: OpenThemePickerState, restoreFocus: boolean): ThemePickerTransition {
  const effects: ThemePickerEffect[] = []

  if (hasPendingTimer(state.preview)) effects.push({ type: "timer.cancel" })

  if (state.preview.kind === "active") effects.push({ type: "preview.cancel" })

  if (restoreFocus) effects.push({ type: "focus.trigger" })

  return { state: CLOSED, effects: effects.length > 0 ? effects : NONE }
}

function themeCommitted(state: ThemePickerState, id: string): ThemePickerTransition {
  const effects: ThemePickerEffect[] = []

  if (state.status === "open" && hasPendingTimer(state.preview)) effects.push({ type: "timer.cancel" })
  effects.push({ type: "theme.select", id })

  if (state.status === "open") effects.push({ type: "focus.trigger" })

  return { state: CLOSED, effects }
}

function queryChanged(
  state: OpenThemePickerState,
  query: string,
  filteredIds: readonly string[],
): ThemePickerTransition {
  if (filteredIds.length === 0) {
    if (state.query === query && state.activeId === "" && state.preview.kind === "idle") {
      return { state, effects: NONE }
    }

    const effects: ThemePickerEffect[] = []

    if (hasPendingTimer(state.preview)) effects.push({ type: "timer.cancel" })

    if (state.preview.kind === "active") effects.push({ type: "preview.cancel" })

    return {
      state: { ...state, query, activeId: "", preview: IDLE },
      effects: effects.length > 0 ? effects : NONE,
    }
  }

  const nextActiveId = filteredIds.includes(state.activeId) ? state.activeId : filteredIds[0]!

  if (state.preview.kind === "idle") {
    if (state.query === query && state.activeId === nextActiveId) return { state, effects: NONE }

    return { state: { ...state, query, activeId: nextActiveId }, effects: NONE }
  }

  if (state.preview.kind === "warming") {
    if (filteredIds.includes(state.preview.id)) {
      if (state.query === query && state.activeId === nextActiveId) return { state, effects: NONE }

      return { state: { ...state, query, activeId: nextActiveId }, effects: NONE }
    }

    return {
      state: { ...state, query, activeId: nextActiveId, preview: IDLE },
      effects: TIMER_CANCEL,
    }
  }

  const previewInList = filteredIds.includes(state.preview.id)
  const settling = state.preview.settling

  if (!previewInList) {
    const effects: ThemePickerEffect[] = []

    if (settling !== undefined) effects.push({ type: "timer.cancel" })
    effects.push({ type: "preview.apply", id: nextActiveId })

    return {
      state: { ...state, query, activeId: nextActiveId, preview: { kind: "active", id: nextActiveId } },
      effects,
    }
  }

  if (settling !== undefined && !filteredIds.includes(settling.id)) {
    return {
      state: { ...state, query, activeId: nextActiveId, preview: { kind: "active", id: state.preview.id } },
      effects: TIMER_CANCEL,
    }
  }

  if (state.query === query && state.activeId === nextActiveId) return { state, effects: NONE }

  return { state: { ...state, query, activeId: nextActiveId }, effects: NONE }
}

function keyboardNav(
  state: OpenThemePickerState,
  direction: "next" | "prev" | "first" | "last",
  filteredIds: readonly string[],
): ThemePickerTransition {
  if (filteredIds.length === 0) return { state, effects: NONE }

  const nextId = resolveKeyboardTarget(direction, state.activeId, filteredIds)
  const pending = hasPendingTimer(state.preview)

  if (state.preview.kind === "active" && state.preview.id === nextId) {
    if (!pending && state.activeId === nextId && state.navSource === "keyboard") {
      return { state, effects: NONE }
    }

    return {
      state: { ...state, activeId: nextId, navSource: "keyboard", preview: { kind: "active", id: nextId } },
      effects: pending ? TIMER_CANCEL : NONE,
    }
  }

  const effects: ThemePickerEffect[] = pending
    ? [{ type: "timer.cancel" }, { type: "preview.apply", id: nextId }]
    : [{ type: "preview.apply", id: nextId }]

  return {
    state: { ...state, activeId: nextId, navSource: "keyboard", preview: { kind: "active", id: nextId } },
    effects,
  }
}

function resolveKeyboardTarget(
  direction: "next" | "prev" | "first" | "last",
  activeId: string,
  filteredIds: readonly string[],
): string {
  const length = filteredIds.length

  if (direction === "first") return filteredIds[0]!

  if (direction === "last") return filteredIds[length - 1]!

  const index = filteredIds.indexOf(activeId)

  if (index === -1) return direction === "next" ? filteredIds[0]! : filteredIds[length - 1]!

  const offset = direction === "next" ? 1 : -1

  return filteredIds[(index + offset + length) % length]!
}

function pointerMoved(state: OpenThemePickerState, id: string): ThemePickerTransition {
  if (state.preview.kind === "idle") {
    return {
      state: { ...state, activeId: id, navSource: "pointer", preview: { kind: "warming", id, attempt: 1 } },
      effects: [{ type: "timer.start", attempt: 1, delayMs: HOVER_WARMUP_MS }],
    }
  }

  if (state.preview.kind === "warming") {
    if (state.preview.id === id) {
      if (state.activeId === id && state.navSource === "pointer") return { state, effects: NONE }

      return { state: { ...state, activeId: id, navSource: "pointer" }, effects: NONE }
    }

    const attempt = state.preview.attempt + 1

    return {
      state: { ...state, activeId: id, navSource: "pointer", preview: { kind: "warming", id, attempt } },
      effects: [{ type: "timer.cancel" }, { type: "timer.start", attempt, delayMs: HOVER_WARMUP_MS }],
    }
  }

  if (state.preview.settling !== undefined && state.preview.settling.id === id) {
    if (state.activeId === id && state.navSource === "pointer") return { state, effects: NONE }

    return { state: { ...state, activeId: id, navSource: "pointer" }, effects: NONE }
  }

  if (state.preview.id === id) {
    if (state.preview.settling === undefined) {
      if (state.activeId === id && state.navSource === "pointer") return { state, effects: NONE }

      return { state: { ...state, activeId: id, navSource: "pointer" }, effects: NONE }
    }

    return {
      state: { ...state, activeId: id, navSource: "pointer", preview: { kind: "active", id } },
      effects: TIMER_CANCEL,
    }
  }

  const settling = state.preview.settling
  const attempt = settling ? settling.attempt + 1 : 1

  return {
    state: {
      ...state,
      activeId: id,
      navSource: "pointer",
      preview: { kind: "active", id: state.preview.id, settling: { id, attempt } },
    },
    effects: settling
      ? [{ type: "timer.cancel" }, { type: "timer.start", attempt, delayMs: HOVER_SETTLE_MS }]
      : [{ type: "timer.start", attempt, delayMs: HOVER_SETTLE_MS }],
  }
}

function warmupElapsed(state: OpenThemePickerState, attempt: number): ThemePickerTransition {
  if (state.preview.kind === "warming") {
    if (state.preview.attempt !== attempt) return { state, effects: NONE }

    return {
      state: { ...state, preview: { kind: "active", id: state.preview.id } },
      effects: [{ type: "preview.apply", id: state.preview.id }],
    }
  }

  if (state.preview.kind === "active") {
    if (state.preview.settling === undefined || state.preview.settling.attempt !== attempt) {
      return { state, effects: NONE }
    }

    const id = state.preview.settling.id

    return {
      state: { ...state, preview: { kind: "active", id } },
      effects: [{ type: "preview.apply", id }],
    }
  }

  return { state, effects: NONE }
}
