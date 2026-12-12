export type DictationState =
  | { readonly status: "idle" }
  | { readonly status: "requesting"; readonly attempt: number }
  | { readonly status: "recording"; readonly attempt: number }
  | { readonly status: "transcribing"; readonly attempt: number }

export type DictationEvent =
  | { readonly type: "start"; readonly attempt: number }
  | { readonly type: "recording.started"; readonly attempt: number }
  | { readonly type: "stop"; readonly attempt?: number }
  | { readonly type: "transcribed"; readonly attempt: number }
  | { readonly type: "failed"; readonly attempt: number }
  | { readonly type: "cancel" }

export const IDLE: DictationState = Object.freeze({ status: "idle" as const })

/** The one transition the dictation lifecycle has. Events for another attempt never move it. */
export function transition(state: DictationState, event: DictationEvent): DictationState {
  if (event.type === "cancel") return state.status === "idle" ? state : IDLE

  if (state.status === "idle") {
    return event.type === "start" ? { status: "requesting", attempt: event.attempt } : state
  }

  if (state.status === "requesting") {
    if (event.type === "recording.started" && event.attempt === state.attempt)
      return { status: "recording", attempt: state.attempt }

    if (event.type === "failed" && event.attempt === state.attempt) return IDLE

    return state
  }

  if (state.status === "recording") {
    if (event.type === "stop" && (event.attempt === undefined || event.attempt === state.attempt))
      return { status: "transcribing", attempt: state.attempt }

    if (event.type === "failed" && event.attempt === state.attempt) return IDLE

    return state
  }

  if ((event.type === "transcribed" || event.type === "failed") && event.attempt === state.attempt) return IDLE

  return state
}

export const isRecording = (state: DictationState) => state.status === "recording"

export const isBusy = (state: DictationState) => state.status === "requesting" || state.status === "transcribing"

export const isIdle = (state: DictationState) => state.status === "idle"
