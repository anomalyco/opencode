import {
  StreamEvent,
  type FinishDetails,
  type NativeMetadata,
  type ReasoningDeltaEvent,
  type TextDeltaEvent,
  type Usage,
} from "../../schema/index.js"

export interface State {
  /** The response has started streaming events. */
  readonly started: boolean
  readonly text: ReadonlySet<string>
  readonly reasoning: ReadonlySet<string>
  /** The provider flagged the response as a refusal; see `refused`. */
  readonly refused: boolean
}

export const initial = (): State => ({ started: false, text: new Set(), reasoning: new Set(), refused: false })

/**
 * Mark the response as a structured refusal, such as OpenAI's `refusal` field; its text stays ordinary text. This is
 * the one place a refusal decides the finish: `finish` reports the response's `stop` as `content-filter` with raw
 * `refusal`, so a refused answer never reads as a complete one.
 */
export const refused = (state: State): State => ({ ...start(state), refused: true })

export const start = (state: State): State => (state.started ? state : { ...state, started: true })

export const textStart = (state: State, events: StreamEvent[], id: string, native?: NativeMetadata): State => {
  if (state.text.has(id)) return state
  const stepped = start(state)
  events.push(StreamEvent.textStart({ id, native }))
  return { ...stepped, text: new Set([...stepped.text, id]) }
}

export const textDelta = (
  state: State,
  events: StreamEvent[],
  id: string,
  text: string,
  native?: NativeMetadata,
): State => {
  const started = textStart(state, events, id)
  events.push({ type: "text-delta", id, text, native } satisfies TextDeltaEvent)
  return started
}

export const reasoningStart = (state: State, events: StreamEvent[], id: string, native?: NativeMetadata): State => {
  if (state.reasoning.has(id)) return state
  const stepped = start(state)
  events.push(StreamEvent.reasoningStart({ id, native }))
  return { ...stepped, reasoning: new Set([...stepped.reasoning, id]) }
}

export const reasoningDelta = (
  state: State,
  events: StreamEvent[],
  id: string,
  text: string,
  native?: NativeMetadata,
): State => {
  const started = reasoningStart(state, events, id, native)
  events.push({ type: "reasoning-delta", id, text, native } satisfies ReasoningDeltaEvent)
  return started
}

export const reasoningEnd = (
  state: State,
  events: StreamEvent[],
  id: string,
  native?: NativeMetadata,
  /** Authoritative complete value; replaces accumulated deltas when present. */
  text?: string,
): State => {
  if (!state.reasoning.has(id)) return state
  const stepped = start(state)
  events.push(StreamEvent.reasoningEnd({ id, text, native }))
  const reasoning = new Set(stepped.reasoning)
  reasoning.delete(id)
  return { ...stepped, reasoning }
}

export const textEnd = (
  state: State,
  events: StreamEvent[],
  id: string,
  native?: NativeMetadata,
  /** Authoritative complete value; replaces accumulated deltas when present. */
  text?: string,
): State => {
  if (!state.text.has(id)) return state
  const stepped = start(state)
  events.push(StreamEvent.textEnd({ id, text, native }))
  const open = new Set(stepped.text)
  open.delete(id)
  return { ...stepped, text: open }
}

const closeOpenBlocks = (state: State, events: StreamEvent[]): State => {
  for (const id of state.reasoning) events.push(StreamEvent.reasoningEnd({ id }))
  for (const id of state.text) events.push(StreamEvent.textEnd({ id }))
  return { ...state, text: new Set(), reasoning: new Set() }
}

export const finish = (
  state: State,
  events: StreamEvent[],
  input: FinishDetails & {
    readonly usage?: Usage
    readonly native?: NativeMetadata
  },
): State => {
  const closed = closeOpenBlocks(state, events)
  events.push(
    StreamEvent.finish(
      closed.refused && input.reason === "stop" ? { ...input, reason: "content-filter", raw: "refusal" } : input,
    ),
  )
  return { ...closed, started: false, refused: false }
}

export * as Lifecycle from "./lifecycle.js"
