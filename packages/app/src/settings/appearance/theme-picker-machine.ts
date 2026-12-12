import { resolveListTarget } from "./picker-list"
import {
  transitionFilterablePicker,
  type FilterablePickerEvent,
  type FilterablePickerNavSource,
} from "./filterable-picker-machine"

export { selectActiveKey, selectNavSource, selectPopoverOpen, selectQuery } from "./filterable-picker-machine"

export const HOVER_WARMUP_MS = 180

export const HOVER_SETTLE_MS = 35

export type ThemePickerPreview =
  | { readonly kind: "idle" }
  | { readonly kind: "warming"; readonly key: string; readonly attempt: number }
  | {
      readonly kind: "active"
      readonly key: string
      readonly settling?: { readonly key: string; readonly attempt: number }
    }

export type ThemePickerState =
  | { readonly status: "closed" }
  | {
      readonly status: "open"
      readonly query: string
      readonly activeKey: string
      readonly navSource: FilterablePickerNavSource
      readonly preview: ThemePickerPreview
    }

export type ThemePickerEvent = FilterablePickerEvent

export type ThemePickerEffect =
  | { readonly type: "timer.start"; readonly attempt: number; readonly delayMs: number }
  | { readonly type: "timer.cancel" }
  | { readonly type: "preview.apply"; readonly key: string }
  | { readonly type: "preview.cancel" }
  | { readonly type: "theme.select"; readonly key: string }
  | { readonly type: "focus.input" }
  | { readonly type: "focus.trigger" }

export type ThemePickerTransition = {
  readonly state: ThemePickerState
  readonly effects: readonly ThemePickerEffect[]
}

type OpenThemePickerState = Extract<ThemePickerState, { readonly status: "open" }>

type PreviewTransition = {
  readonly preview: ThemePickerPreview
  readonly effects: readonly ThemePickerEffect[]
}

const CLOSED: ThemePickerState = Object.freeze({ status: "closed" })

const IDLE: ThemePickerPreview = Object.freeze({ kind: "idle" })

const NONE: readonly ThemePickerEffect[] = Object.freeze([])

const TIMER_CANCEL: readonly ThemePickerEffect[] = Object.freeze([{ type: "timer.cancel" }])

export function createThemePickerState(): ThemePickerState {
  return CLOSED
}

export function transitionThemePicker(state: ThemePickerState, event: ThemePickerEvent): ThemePickerTransition {
  // The two theme-specific events keep their own logic: the query change preserves navSource, and the warmup timer
  // only advances the preview.
  if (event.type === "warmup.elapsed") {
    if (state.status !== "open") return { state, effects: NONE }

    return warmupElapsed(state, event.attempt)
  }

  if (event.type === "query.changed") {
    if (state.status !== "open") return { state, effects: NONE }

    return queryChanged(state, event.query, event.filteredKeys)
  }

  // The remaining events share their navigation with the generic machine; the preview is layered on top.
  const nav = transitionFilterablePicker(state, event)
  const preview = previewTransition(state, event)

  if (nav.state === state && (state.status === "closed" || preview.preview === state.preview)) {
    return { state, effects: NONE }
  }

  const navEffects = nav.effects.map(
    (effect): ThemePickerEffect => (effect.type === "commit" ? { type: "theme.select", key: effect.key } : effect),
  )

  return {
    state: nav.state.status === "open" ? { ...nav.state, preview: preview.preview } : CLOSED,
    effects: [...preview.effects, ...navEffects],
  }
}

export function selectPreviewThemeId(state: ThemePickerState): string | undefined {
  if (state.status !== "open" || state.preview.kind !== "active") return undefined

  return state.preview.key
}

function hasPendingTimer(preview: ThemePickerPreview): boolean {
  if (preview.kind === "warming") return true

  if (preview.kind === "active") return preview.settling !== undefined

  return false
}

function previewTransition(
  state: ThemePickerState,
  event: Exclude<FilterablePickerEvent, { type: "warmup.elapsed" | "query.changed" }>,
): PreviewTransition {
  if (event.type === "popover.opened") {
    const effects: ThemePickerEffect[] = []

    if (state.status === "open") {
      if (hasPendingTimer(state.preview)) effects.push({ type: "timer.cancel" })

      if (state.preview.kind === "active") effects.push({ type: "preview.cancel" })
    }

    return { preview: IDLE, effects }
  }

  if (event.type === "option.selected") {
    const effects: ThemePickerEffect[] = []

    if (state.status === "open" && hasPendingTimer(state.preview)) effects.push({ type: "timer.cancel" })

    return { preview: IDLE, effects }
  }

  if (state.status !== "open") return { preview: IDLE, effects: NONE }

  if (event.type === "popover.closed" || event.type === "disposed") {
    const effects: ThemePickerEffect[] = []

    if (hasPendingTimer(state.preview)) effects.push({ type: "timer.cancel" })

    if (state.preview.kind === "active") effects.push({ type: "preview.cancel" })

    return { preview: IDLE, effects }
  }

  if (event.type === "keyboard.nav") {
    if (event.filteredKeys.length === 0) return { preview: state.preview, effects: NONE }

    const nextKey = resolveListTarget(event.direction, state.activeKey, event.filteredKeys)
    const pending = hasPendingTimer(state.preview)

    if (state.preview.kind === "active" && state.preview.key === nextKey) {
      if (!pending) return { preview: state.preview, effects: NONE }

      return { preview: { kind: "active", key: nextKey }, effects: TIMER_CANCEL }
    }

    return {
      preview: { kind: "active", key: nextKey },
      effects: pending
        ? [{ type: "timer.cancel" }, { type: "preview.apply", key: nextKey }]
        : [{ type: "preview.apply", key: nextKey }],
    }
  }

  // pointer.moved
  const key = event.key

  if (state.preview.kind === "idle") {
    return {
      preview: { kind: "warming", key, attempt: 1 },
      effects: [{ type: "timer.start", attempt: 1, delayMs: HOVER_WARMUP_MS }],
    }
  }

  if (state.preview.kind === "warming") {
    if (state.preview.key === key) return { preview: state.preview, effects: NONE }

    const attempt = state.preview.attempt + 1

    return {
      preview: { kind: "warming", key, attempt },
      effects: [{ type: "timer.cancel" }, { type: "timer.start", attempt, delayMs: HOVER_WARMUP_MS }],
    }
  }

  if (state.preview.settling !== undefined && state.preview.settling.key === key) {
    return { preview: state.preview, effects: NONE }
  }

  if (state.preview.key === key) {
    if (state.preview.settling === undefined) return { preview: state.preview, effects: NONE }

    return { preview: { kind: "active", key }, effects: TIMER_CANCEL }
  }

  const settling = state.preview.settling
  const attempt = settling ? settling.attempt + 1 : 1

  return {
    preview: { kind: "active", key: state.preview.key, settling: { key, attempt } },
    effects: settling
      ? [{ type: "timer.cancel" }, { type: "timer.start", attempt, delayMs: HOVER_SETTLE_MS }]
      : [{ type: "timer.start", attempt, delayMs: HOVER_SETTLE_MS }],
  }
}

function queryChanged(
  state: OpenThemePickerState,
  query: string,
  filteredKeys: readonly string[],
): ThemePickerTransition {
  if (filteredKeys.length === 0) {
    if (state.query === query && state.activeKey === "" && state.preview.kind === "idle") {
      return { state, effects: NONE }
    }

    const effects: ThemePickerEffect[] = []

    if (hasPendingTimer(state.preview)) effects.push({ type: "timer.cancel" })

    if (state.preview.kind === "active") effects.push({ type: "preview.cancel" })

    return {
      state: { ...state, query, activeKey: "", preview: IDLE },
      effects: effects.length > 0 ? effects : NONE,
    }
  }

  const nextActiveKey = filteredKeys.includes(state.activeKey) ? state.activeKey : filteredKeys[0]!

  if (state.preview.kind === "idle") {
    if (state.query === query && state.activeKey === nextActiveKey) return { state, effects: NONE }

    return { state: { ...state, query, activeKey: nextActiveKey }, effects: NONE }
  }

  if (state.preview.kind === "warming") {
    if (filteredKeys.includes(state.preview.key)) {
      if (state.query === query && state.activeKey === nextActiveKey) return { state, effects: NONE }

      return { state: { ...state, query, activeKey: nextActiveKey }, effects: NONE }
    }

    return {
      state: { ...state, query, activeKey: nextActiveKey, preview: IDLE },
      effects: TIMER_CANCEL,
    }
  }

  const previewInList = filteredKeys.includes(state.preview.key)
  const settling = state.preview.settling

  if (!previewInList) {
    const effects: ThemePickerEffect[] = []

    if (settling !== undefined) effects.push({ type: "timer.cancel" })
    effects.push({ type: "preview.apply", key: nextActiveKey })

    return {
      state: { ...state, query, activeKey: nextActiveKey, preview: { kind: "active", key: nextActiveKey } },
      effects,
    }
  }

  if (settling !== undefined && !filteredKeys.includes(settling.key)) {
    return {
      state: { ...state, query, activeKey: nextActiveKey, preview: { kind: "active", key: state.preview.key } },
      effects: TIMER_CANCEL,
    }
  }

  if (state.query === query && state.activeKey === nextActiveKey) return { state, effects: NONE }

  return { state: { ...state, query, activeKey: nextActiveKey }, effects: NONE }
}

function warmupElapsed(state: OpenThemePickerState, attempt: number): ThemePickerTransition {
  if (state.preview.kind === "warming") {
    if (state.preview.attempt !== attempt) return { state, effects: NONE }

    return {
      state: { ...state, preview: { kind: "active", key: state.preview.key } },
      effects: [{ type: "preview.apply", key: state.preview.key }],
    }
  }

  if (state.preview.kind === "active") {
    if (state.preview.settling === undefined || state.preview.settling.attempt !== attempt) {
      return { state, effects: NONE }
    }

    const key = state.preview.settling.key

    return {
      state: { ...state, preview: { kind: "active", key } },
      effects: [{ type: "preview.apply", key }],
    }
  }

  return { state, effects: NONE }
}
