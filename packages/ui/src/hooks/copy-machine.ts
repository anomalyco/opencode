export const COPY_FEEDBACK_MS = 2_000

/** A clipboard write that never settles gives up, so the button can copy again. */
export const COPY_TIMEOUT_MS = 2_000

/**
 * Feedback state for a copy button. `copying` claims the click before the write starts, so a second click waits for it;
 * `keepCopied` keeps the checkmark of an earlier copy while a repeat copy settles. `attempt` lets only the latest
 * write, its timeout and its own reset timer move the button.
 */
export type CopyState =
  | { readonly status: "idle"; readonly issued: number }
  | { readonly status: "copying"; readonly attempt: number; readonly keepCopied: boolean }
  | { readonly status: "copied"; readonly attempt: number }
  | { readonly status: "disposed" }

export type CopyEvent =
  | { readonly type: "copy.requested"; readonly value: string; readonly enabled?: boolean }
  | { readonly type: "copy.succeeded"; readonly attempt: number }
  | { readonly type: "copy.failed"; readonly attempt: number }
  | { readonly type: "copy.timed-out"; readonly attempt: number }
  | { readonly type: "reset.elapsed"; readonly attempt: number }
  | { readonly type: "disposed" }

export type CopyEffect =
  | { readonly type: "clipboard.write"; readonly attempt: number; readonly value: string; readonly timeoutMs: number }
  | { readonly type: "reset.schedule"; readonly attempt: number; readonly delayMs: number }
  | { readonly type: "timer.clear" }

export type CopyTransition = {
  readonly state: CopyState
  readonly effects: readonly CopyEffect[]
}

export const INITIAL_COPY_STATE: CopyState = Object.freeze({ status: "idle", issued: 0 })

const NO_EFFECTS: readonly CopyEffect[] = Object.freeze([])

const TIMER_CLEAR: CopyEffect = Object.freeze({ type: "timer.clear" })

const DISPOSED: CopyState = Object.freeze({ status: "disposed" })

export function transitionCopy(state: CopyState, event: CopyEvent): CopyTransition {
  if (state.status === "disposed") return { state, effects: NO_EFFECTS }

  if (event.type === "disposed")
    return { state: DISPOSED, effects: state.status === "idle" ? NO_EFFECTS : [TIMER_CLEAR] }

  if (event.type === "copy.requested") {
    if (event.enabled === false || state.status === "copying") return { state, effects: NO_EFFECTS }
    const attempt = (state.status === "idle" ? state.issued : state.attempt) + 1
    const timeoutMs = COPY_TIMEOUT_MS
    const write: CopyEffect = { type: "clipboard.write", attempt, value: event.value, timeoutMs }

    if (state.status === "copied") {
      return { state: { status: "copying", attempt, keepCopied: true }, effects: [TIMER_CLEAR, write] }
    }

    return { state: { status: "copying", attempt, keepCopied: false }, effects: [write] }
  }

  if (state.status === "idle" || event.attempt !== state.attempt) return { state, effects: NO_EFFECTS }

  if (state.status === "copying" && event.type === "copy.succeeded") {
    return {
      state: { status: "copied", attempt: state.attempt },
      effects: [TIMER_CLEAR, { type: "reset.schedule", attempt: state.attempt, delayMs: COPY_FEEDBACK_MS }],
    }
  }

  if (state.status === "copying" && (event.type === "copy.failed" || event.type === "copy.timed-out")) {
    return { state: { status: "idle", issued: state.attempt }, effects: [TIMER_CLEAR] }
  }

  if (state.status === "copied" && event.type === "reset.elapsed") {
    return { state: { status: "idle", issued: state.attempt }, effects: NO_EFFECTS }
  }

  return { state, effects: NO_EFFECTS }
}

export function selectCopied(state: CopyState) {
  return state.status === "copied" || (state.status === "copying" && state.keepCopied)
}

// `navigator.clipboard` exists only in secure contexts, so plain-HTTP LAN origins copy through a selected textarea.
export async function writeClipboard(text: string) {
  const written = await navigator.clipboard?.writeText(text).then(
    () => true,
    () => false,
  )

  if (written) return true
  // Mount beside the focused control so a modal focus trap keeps the fallback textarea selectable.
  const active = document.activeElement instanceof HTMLElement ? document.activeElement : undefined
  const host = active && active !== document.body ? (active.parentElement ?? document.body) : document.body
  const textarea = document.createElement("textarea")
  textarea.value = text
  textarea.setAttribute("readonly", "")
  textarea.setAttribute("aria-hidden", "true")
  textarea.tabIndex = -1
  textarea.style.position = "fixed"
  textarea.style.opacity = "0"
  textarea.style.pointerEvents = "none"
  host.appendChild(textarea)
  textarea.select()
  const copied = document.execCommand("copy")
  textarea.remove()
  active?.focus({ preventScroll: true })

  return copied
}
