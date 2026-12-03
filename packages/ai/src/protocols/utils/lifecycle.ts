import { StreamEvent, type FinishDetails, type ProviderMetadata, type Usage } from "../../schema/index.js"

export interface State {
  /** The response has started streaming events. */
  readonly started: boolean
  readonly text: ReadonlySet<string>
  readonly reasoning: ReadonlySet<string>
}

export const initial = (): State => ({ started: false, text: new Set(), reasoning: new Set() })

export const start = (state: State): State => (state.started ? state : { ...state, started: true })

export const textStart = (
  state: State,
  events: StreamEvent[],
  id: string,
  providerMetadata?: ProviderMetadata,
): State => {
  if (state.text.has(id)) return state
  const stepped = start(state)
  events.push(StreamEvent.textStart({ id, providerMetadata }))
  return { ...stepped, text: new Set([...stepped.text, id]) }
}

export const textDelta = (
  state: State,
  events: StreamEvent[],
  id: string,
  text: string,
  providerMetadata?: ProviderMetadata,
): State => {
  const started = textStart(state, events, id)
  events.push(StreamEvent.textDelta({ id, text, providerMetadata }))
  return started
}

export const reasoningStart = (
  state: State,
  events: StreamEvent[],
  id: string,
  providerMetadata?: ProviderMetadata,
): State => {
  if (state.reasoning.has(id)) return state
  const stepped = start(state)
  events.push(StreamEvent.reasoningStart({ id, providerMetadata }))
  return { ...stepped, reasoning: new Set([...stepped.reasoning, id]) }
}

export const reasoningDelta = (
  state: State,
  events: StreamEvent[],
  id: string,
  text: string,
  providerMetadata?: ProviderMetadata,
): State => {
  const started = reasoningStart(state, events, id, providerMetadata)
  events.push(StreamEvent.reasoningDelta({ id, text, providerMetadata }))
  return started
}

export const reasoningEnd = (
  state: State,
  events: StreamEvent[],
  id: string,
  providerMetadata?: ProviderMetadata,
  /** Authoritative complete value; replaces accumulated deltas when present. */
  text?: string,
): State => {
  if (!state.reasoning.has(id)) return state
  const stepped = start(state)
  events.push(StreamEvent.reasoningEnd({ id, text, providerMetadata }))
  const reasoning = new Set(stepped.reasoning)
  reasoning.delete(id)
  return { ...stepped, reasoning }
}

export const textEnd = (
  state: State,
  events: StreamEvent[],
  id: string,
  providerMetadata?: ProviderMetadata,
  /** Authoritative complete value; replaces accumulated deltas when present. */
  text?: string,
): State => {
  if (!state.text.has(id)) return state
  const stepped = start(state)
  events.push(StreamEvent.textEnd({ id, text, providerMetadata }))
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
    readonly providerMetadata?: ProviderMetadata
  },
): State => {
  const closed = closeOpenBlocks(state, events)
  events.push(StreamEvent.finish(input))
  return { ...closed, started: false }
}

export * as Lifecycle from "./lifecycle.js"
