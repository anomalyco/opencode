import type { ServerConnection } from "@/runtime/server/registry"

// Covers a configured title-model call plus fallback to the session's primary model on slow providers.
export const SESSION_TITLE_REGENERATE_TIMEOUT_MS = 90_000

export type SessionTitleRegenerateTarget = {
  readonly server: ServerConnection.Key
  readonly sessionID: string
  readonly previousTitle?: string
}

/**
 * In-flight AI title regenerations, keyed by server and session. One shared instance at the app root owns every
 * surface so repeated triggers join the active regeneration and UI unmounts never abort it.
 */
export type SessionTitleRegenerateState =
  | {
      readonly status: "active"
      readonly issued: number
      readonly regenerating: Readonly<Record<string, number>>
    }
  | { readonly status: "disposed" }

export type SessionTitleRegenerateEvent =
  | { readonly type: "regenerate.requested"; readonly target: SessionTitleRegenerateTarget }
  | {
      readonly type: "regenerate.succeeded"
      readonly attempt: number
      readonly target: SessionTitleRegenerateTarget
      readonly previousTitle: string | undefined
    }
  | {
      readonly type: "regenerate.failed"
      readonly attempt: number
      readonly target: SessionTitleRegenerateTarget
      readonly message?: string
    }
  | {
      readonly type: "regenerate.timed-out"
      readonly attempt: number
      readonly target: SessionTitleRegenerateTarget
      readonly previousTitle?: string
    }
  | { readonly type: "disposed" }

export type SessionTitleRegenerateEffect =
  | {
      readonly type: "regenerate.run"
      readonly attempt: number
      readonly target: SessionTitleRegenerateTarget
      readonly timeoutMs: number
    }
  | { readonly type: "regenerate.abort"; readonly attempt: number }
  | {
      readonly type: "session.refresh"
      readonly target: SessionTitleRegenerateTarget
      readonly previousTitle?: string
      readonly outcome: "succeeded" | "timed-out"
    }
  | { readonly type: "toast.regenerate-failed"; readonly message?: string }

export type SessionTitleRegenerateTransition = {
  readonly state: SessionTitleRegenerateState
  readonly effects: readonly SessionTitleRegenerateEffect[]
}

const NO_EFFECTS: readonly never[] = Object.freeze([])

const DISPOSED: SessionTitleRegenerateState = Object.freeze({ status: "disposed" })

export function createSessionTitleRegenerateState(): SessionTitleRegenerateState {
  return { status: "active", issued: 0, regenerating: {} }
}

export function transitionSessionTitleRegenerate(
  state: SessionTitleRegenerateState,
  event: SessionTitleRegenerateEvent,
): SessionTitleRegenerateTransition {
  if (state.status === "disposed") return { state, effects: NO_EFFECTS }

  if (event.type === "disposed") {
    return {
      state: DISPOSED,
      effects: Object.values(state.regenerating).map((attempt) => ({ type: "regenerate.abort", attempt })),
    }
  }

  const key = sessionTitleRegenerateKey(event.target)

  if (event.type === "regenerate.requested") {
    if (state.regenerating[key] !== undefined) return { state, effects: NO_EFFECTS }
    const attempt = state.issued + 1

    return {
      state: { status: "active", issued: attempt, regenerating: { ...state.regenerating, [key]: attempt } },
      effects: [
        {
          type: "regenerate.run",
          attempt,
          target: event.target,
          timeoutMs: SESSION_TITLE_REGENERATE_TIMEOUT_MS,
        },
      ],
    }
  }

  if (state.regenerating[key] !== event.attempt) return { state, effects: NO_EFFECTS }

  const next: SessionTitleRegenerateState = {
    ...state,
    regenerating: Object.fromEntries(Object.entries(state.regenerating).filter(([entry]) => entry !== key)),
  }

  if (event.type === "regenerate.succeeded")
    return {
      state: next,
      effects: [
        {
          type: "session.refresh",
          target: event.target,
          previousTitle: event.previousTitle,
          outcome: "succeeded",
        },
      ],
    }

  if (event.type === "regenerate.timed-out")
    // Aborting the client fetch does not undo a title the server already saved; refresh before reporting failure
    // so a late server commit is not contradicted by an error toast.
    return {
      state: next,
      effects: [
        { type: "regenerate.abort", attempt: event.attempt },
        {
          type: "session.refresh",
          target: event.target,
          previousTitle: event.previousTitle,
          outcome: "timed-out",
        },
      ],
    }

  return { state: next, effects: [{ type: "toast.regenerate-failed", message: event.message }] }
}

export function selectSessionTitleRegenerating(
  state: SessionTitleRegenerateState,
  target: SessionTitleRegenerateTarget,
) {
  return state.status === "active" && state.regenerating[sessionTitleRegenerateKey(target)] !== undefined
}

function sessionTitleRegenerateKey(target: SessionTitleRegenerateTarget) {
  return `${target.server}\0${target.sessionID}`
}
