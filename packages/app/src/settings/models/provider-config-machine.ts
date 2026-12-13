/** One model to add to or remove from a provider's config entry. */
export type ConfigEdit = {
  readonly providerID: string
  readonly modelID: string
  readonly add: boolean
}

/**
 * Writes to a provider's config, one at a time: the document is shared, so two updates in flight could overwrite each
 * other. Buttons are disabled while `writing`, and a result that belongs to an older attempt is ignored.
 */
export type ConfigEditState =
  | { readonly status: "idle"; readonly attempt: number }
  | { readonly status: "writing"; readonly attempt: number; readonly edit: ConfigEdit }
  | { readonly status: "disposed" }

export type ConfigEditEvent =
  | { readonly type: "edit.requested"; readonly edit: ConfigEdit }
  | { readonly type: "edit.settled"; readonly attempt: number }
  | { readonly type: "disposed" }

export type ConfigEditEffect = { readonly type: "write"; readonly attempt: number; readonly edit: ConfigEdit }

export function createConfigEditState(): ConfigEditState {
  return { status: "idle", attempt: 0 }
}

export function transitionConfigEdit(
  state: ConfigEditState,
  event: ConfigEditEvent,
): { readonly state: ConfigEditState; readonly effects: readonly ConfigEditEffect[] } {
  if (state.status === "disposed") return { state, effects: [] }

  if (event.type === "disposed") return { state: { status: "disposed" }, effects: [] }

  if (event.type === "edit.requested") {
    if (state.status === "writing") return { state, effects: [] }
    const attempt = state.attempt + 1

    return {
      state: { status: "writing", attempt, edit: event.edit },
      effects: [{ type: "write", attempt, edit: event.edit }],
    }
  }

  if (state.status !== "writing" || state.attempt !== event.attempt) return { state, effects: [] }

  return { state: { status: "idle", attempt: state.attempt }, effects: [] }
}
