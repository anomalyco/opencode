/**
 * Painting model visibility: pressing a row toggles it and starts `painting` that value, and every row the pointer
 * then crosses gets the same value until the pointer is released.
 */
export type ModelPaintState =
  | { readonly status: "idle"; readonly suppressClick: boolean }
  | { readonly status: "painting"; readonly pointerId: number; readonly visible: boolean; readonly last: string }

export type ModelPaintEvent =
  | { readonly type: "row.pressed"; readonly pointerId: number; readonly key: string; readonly visible: boolean }
  | { readonly type: "row.entered"; readonly pointerId: number; readonly key: string }
  | { readonly type: "pointer.released"; readonly pointerId: number }
  | { readonly type: "pointer.cancelled"; readonly pointerId: number }
  | { readonly type: "pointer.ignored" }
  | { readonly type: "click.consumed" }
  | { readonly type: "disposed" }

export type ModelPaintEffect = { readonly type: "visibility.set"; readonly key: string; readonly visible: boolean }

export type ModelPaintTransition = {
  readonly state: ModelPaintState
  readonly effects: readonly ModelPaintEffect[]
}

const IDLE: ModelPaintState = Object.freeze({ status: "idle", suppressClick: false })

const SUPPRESSING_CLICK: ModelPaintState = Object.freeze({ status: "idle", suppressClick: true })

const NO_EFFECTS: readonly ModelPaintEffect[] = Object.freeze([])

export function createModelPaintState(): ModelPaintState {
  return IDLE
}

/** Whether a paint is in progress, so the row under the pointer shows the value being painted. */
export function painting(state: ModelPaintState) {
  return state.status === "painting"
}

/** Whether the click following a painted press should be suppressed so controls do not toggle twice. */
export function suppressesClick(state: ModelPaintState) {
  return state.status === "painting" || state.suppressClick
}

export function transitionModelPaint(state: ModelPaintState, event: ModelPaintEvent): ModelPaintTransition {
  if (event.type === "disposed") {
    return state === IDLE ? unchanged(state) : { state: IDLE, effects: NO_EFFECTS }
  }

  if (event.type === "pointer.ignored" || event.type === "click.consumed") {
    return state === SUPPRESSING_CLICK ? { state: IDLE, effects: NO_EFFECTS } : unchanged(state)
  }

  if (event.type === "row.pressed") {
    // A second pointer pressing while one paints doesn't start another paint.
    if (state.status === "painting") return unchanged(state)
    const visible = !event.visible

    return {
      state: { status: "painting", pointerId: event.pointerId, visible, last: event.key },
      effects: [{ type: "visibility.set", key: event.key, visible }],
    }
  }

  if (state.status === "idle" || state.pointerId !== event.pointerId) return unchanged(state)

  if (event.type === "pointer.cancelled") return { state: IDLE, effects: NO_EFFECTS }

  if (event.type === "pointer.released") return { state: SUPPRESSING_CLICK, effects: NO_EFFECTS }

  // Moving within one row reports it again; it is set once.
  if (event.key === state.last) return unchanged(state)

  return {
    state: { ...state, last: event.key },
    effects: [{ type: "visibility.set", key: event.key, visible: state.visible }],
  }
}

function unchanged(state: ModelPaintState): ModelPaintTransition {
  return { state, effects: NO_EFFECTS }
}
