import { Option, Schema } from "effect"
import { ContentBlockID, ToolCallID } from "./ids.js"
import {
  AssistantMessage,
  Message,
  CompactionPart,
  EncryptedCompactionPart,
  ToolCallPart,
  ToolResultPart,
  ToolResultValue,
} from "./messages.js"
import { NativeMetadata } from "./options.js"
import { FinishDetails, type PartialResponse } from "./finish.js"

export { FinishDetails, FinishReason, PartialResponse } from "./finish.js"
import { Media } from "../media.js"

/** Image usage in the units the provider reported. `tokens` is a subset of `Usage.inputTokens` or `outputTokens`. */
export const ImageMeter = Schema.Struct({
  tokens: Schema.optional(Schema.Number),
  images: Schema.optional(Schema.Number),
  megapixels: Schema.optional(Schema.Number),
}).annotate({ identifier: "AI.ImageMeter" })
export type ImageMeter = Schema.Schema.Type<typeof ImageMeter>

/** Audio usage in the units the provider reported. `tokens` is a subset of `Usage.inputTokens` or `outputTokens`. */
export const AudioMeter = Schema.Struct({
  tokens: Schema.optional(Schema.Number),
  seconds: Schema.optional(Schema.Number),
}).annotate({ identifier: "AI.AudioMeter" })
export type AudioMeter = Schema.Schema.Type<typeof AudioMeter>

/** Video usage in the units the provider reported. `tokens` is a subset of `Usage.inputTokens` or `outputTokens`. */
export const VideoMeter = Schema.Struct({
  tokens: Schema.optional(Schema.Number),
  seconds: Schema.optional(Schema.Number),
}).annotate({ identifier: "AI.VideoMeter" })
export type VideoMeter = Schema.Schema.Type<typeof VideoMeter>

/**
 * Token usage reported by an LLM provider.
 *
 * **Inclusive totals** (match AI SDK / OpenAI / LangChain convention — a
 * reader from any of those ecosystems sees the number they expect):
 *
 * - `inputTokens` — total prompt tokens, *including* cached reads/writes.
 * - `outputTokens` — total output tokens, *including* reasoning.
 * - `totalTokens` — provider-supplied total, or `inputTokens + outputTokens`.
 *
 * **Non-overlapping breakdown** (every field is independently meaningful;
 * consumers never have to subtract):
 *
 * - `nonCachedInputTokens` — the "fresh" portion of the prompt.
 * - `cacheReadInputTokens` — input tokens served from cache.
 * - `cacheWriteInputTokens` — input tokens written to cache.
 * - `reasoningTokens` — subset of `outputTokens` spent on hidden reasoning.
 *
 * **Invariant**: `nonCachedInputTokens + cacheReadInputTokens +
 * cacheWriteInputTokens = inputTokens`, and `reasoningTokens ≤ outputTokens`.
 * Each protocol mapper computes whichever side it doesn't get natively,
 * with `Math.max(0, …)` clamping for defense against provider bugs. Because
 * every breakdown field is stored independently, downstream consumers can
 * read whatever they need (cost-by-category, context-pressure, AI-SDK-style
 * inclusive total) without ever subtracting — eliminating the underflow
 * class of bug where a clamped difference would silently store the wrong
 * value.
 *
 * **Semantics by provider**:
 *
 * - OpenAI Chat / Responses / Gemini: provider reports inclusive
 *   `inputTokens` and an inclusive `outputTokens`; mapper subtracts to
 *   derive the breakdown.
 * - Anthropic and Bedrock report the input breakdown natively: Anthropic's
 *   `input_tokens` and Bedrock's `inputTokens` are non-cached only. Their
 *   mappers sum the breakdown to derive the inclusive `inputTokens`.
 *   Anthropic's `outputTokens` includes extended thinking. Newer responses
 *   expose that subset as `output_tokens_details.thinking_tokens`, which maps
 *   to `reasoningTokens`; older responses leave it undefined.
 *
 * Media endpoints (images, video, speech, transcription) and decision or embedding
 * hosts report through the same type. `image`, `audio` and `video` hold what
 * the provider metered per modality, `webSearches` the provider-executed
 * searches, and `experimental` units still being settled. Every field holds
 * only provider-reported values; nothing is derived from the request.
 *
 * `native` always carries the provider's raw usage payload —
 * keyed by provider name (`{ openai: ... }`, `{ anthropic: ... }`, etc.)
 * — for fields we don't normalize and for billing-level audit trails.
 * Matches the same escape-hatch field on `StreamEvent`.
 */
export class Usage extends Schema.Class<Usage>("AI.Usage")({
  /** Effective input size of the final message iteration, when reported; not billed totals. */
  contextTokens: Schema.optional(Schema.Number),
  inputTokens: Schema.optional(Schema.Number),
  outputTokens: Schema.optional(Schema.Number),
  nonCachedInputTokens: Schema.optional(Schema.Number),
  cacheReadInputTokens: Schema.optional(Schema.Number),
  cacheWriteInputTokens: Schema.optional(Schema.Number),
  reasoningTokens: Schema.optional(Schema.Number),
  totalTokens: Schema.optional(Schema.Number),
  /** Web searches the provider ran with its built-in search tool for this request. */
  webSearches: Schema.optional(Schema.Number),
  image: Schema.optional(Schema.Struct({ input: Schema.optional(ImageMeter), output: Schema.optional(ImageMeter) })),
  audio: Schema.optional(Schema.Struct({ input: Schema.optional(AudioMeter), output: Schema.optional(AudioMeter) })),
  video: Schema.optional(Schema.Struct({ input: Schema.optional(VideoMeter), output: Schema.optional(VideoMeter) })),
  /** Units whose place in `Usage` may still change. */
  experimental: Schema.optional(
    Schema.Struct({
      /** Input text characters a character-metered endpoint reported, such as text-to-speech. */
      inputCharacters: Schema.optional(Schema.Number),
      /** Credits the provider charged in its plan's own unit, not USD (ElevenLabs `character-cost`). */
      planCredits: Schema.optional(Schema.Number),
    }),
  ),
  /**
   * What the call cost in USD. `provider`: what the host reported it charged (OpenRouter, LiteLLM, OpenCode, xAI, ...),
   * where `0` means free or covered by a subscription; it always wins. `estimate`: computed from the model's `cost`
   * when the host reported nothing. Absent when neither is known.
   */
  cost: Schema.optional(Schema.Struct({ usd: Schema.Number, source: Schema.Literals(["provider", "estimate"]) })),
  native: Schema.optional(NativeMetadata),
}) {
  /**
   * Non-reasoning output tokens (including compaction summaries) — `outputTokens` minus `reasoningTokens`, clamped
   * to zero. The one place subtraction happens in this contract; the clamp
   * means a provider reporting `reasoningTokens > outputTokens` produces a
   * harmless zero rather than a negative that crashes downstream schemas.
   */
  static visibleOutputTokens(usage: Usage) {
    return Math.max(0, (usage.outputTokens ?? 0) - (usage.reasoningTokens ?? 0))
  }

  static override make(input: UsageInput) {
    return input instanceof Usage ? input : new Usage(input)
  }
}

export type UsageInput = Usage | ConstructorParameters<typeof Usage>[0]

/** A replacement context window, not an assistant message to append to prior history. */
export class CompactionResponse extends Schema.Class<CompactionResponse>("AI.CompactionResponse")({
  replacement: Schema.Array(Message),
  usage: Schema.optional(Usage),
}) {}

/** A checkpoint only; retained history and replacement-window construction belong to the caller. */
export class CompactionCheckpointResponse extends Schema.Class<CompactionCheckpointResponse>(
  "AI.CompactionCheckpointResponse",
)({
  checkpoint: EncryptedCompactionPart,
  responseID: Schema.String.check(Schema.isPattern(/\S/)),
  usage: Schema.optional(Usage),
}) {}

export const StepStart = Schema.Struct({
  type: Schema.tag("step-start"),
  index: Schema.Number,
}).annotate({ identifier: "AI.Event.StepStart" })
export type StepStart = Schema.Schema.Type<typeof StepStart>

export const TextStart = Schema.Struct({
  type: Schema.tag("text-start"),
  id: ContentBlockID,
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.TextStart" })
export type TextStart = Schema.Schema.Type<typeof TextStart>

export const TextDelta = Schema.Struct({
  type: Schema.tag("text-delta"),
  id: ContentBlockID,
  text: Schema.String,
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.TextDelta" })
export type TextDelta = Schema.Schema.Type<typeof TextDelta>

export const TextEnd = Schema.Struct({
  type: Schema.tag("text-end"),
  id: ContentBlockID,
  /** Authoritative complete value; replaces accumulated deltas when present. */
  text: Schema.optional(Schema.String),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.TextEnd" })
export type TextEnd = Schema.Schema.Type<typeof TextEnd>

export const ReasoningStart = Schema.Struct({
  type: Schema.tag("reasoning-start"),
  id: ContentBlockID,
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.ReasoningStart" })
export type ReasoningStart = Schema.Schema.Type<typeof ReasoningStart>

export const ReasoningDelta = Schema.Struct({
  type: Schema.tag("reasoning-delta"),
  id: ContentBlockID,
  text: Schema.String,
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.ReasoningDelta" })
export type ReasoningDelta = Schema.Schema.Type<typeof ReasoningDelta>

export const ReasoningEnd = Schema.Struct({
  type: Schema.tag("reasoning-end"),
  id: ContentBlockID,
  /** Authoritative complete value; replaces accumulated deltas when present. */
  text: Schema.optional(Schema.String),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.ReasoningEnd" })
export type ReasoningEnd = Schema.Schema.Type<typeof ReasoningEnd>

export const ToolInputStart = Schema.Struct({
  type: Schema.tag("tool-input-start"),
  id: ToolCallID,
  name: Schema.String,
  namespace: Schema.optional(Schema.String),
  providerExecuted: Schema.optional(Schema.Boolean),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.ToolInputStart" })
export type ToolInputStart = Schema.Schema.Type<typeof ToolInputStart>

export const ToolInputDelta = Schema.Struct({
  type: Schema.tag("tool-input-delta"),
  id: ToolCallID,
  name: Schema.String,
  namespace: Schema.optional(Schema.String),
  text: Schema.String,
  /** Best-effort parse of all input fragments received through this delta. */
  input: Schema.optional(Schema.Unknown),
}).annotate({ identifier: "AI.Event.ToolInputDelta" })
export type ToolInputDelta = Schema.Schema.Type<typeof ToolInputDelta>

export const ToolInputEnd = Schema.Struct({
  type: Schema.tag("tool-input-end"),
  id: ToolCallID,
  name: Schema.String,
  namespace: Schema.optional(Schema.String),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.ToolInputEnd" })
export type ToolInputEnd = Schema.Schema.Type<typeof ToolInputEnd>

/** A local tool call whose final input could not be decoded. */
export const ToolInputError = Schema.Struct({
  type: Schema.tag("tool-input-error"),
  id: ToolCallID,
  name: Schema.String,
  namespace: Schema.optional(Schema.String),
  raw: Schema.String,
}).annotate({ identifier: "AI.Event.ToolInputError" })
export type ToolInputError = Schema.Schema.Type<typeof ToolInputError>

export const ToolCall = Schema.Struct({
  type: Schema.tag("tool-call"),
  id: ToolCallID,
  name: Schema.String,
  namespace: Schema.optional(Schema.String),
  input: Schema.Unknown,
  providerExecuted: Schema.optional(Schema.Boolean),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.ToolCall" })
export type ToolCall = Schema.Schema.Type<typeof ToolCall>

export const ToolResult = Schema.Struct({
  type: Schema.tag("tool-result"),
  id: ToolCallID,
  name: Schema.String,
  namespace: Schema.optional(Schema.String),
  result: ToolResultValue,
  providerExecuted: Schema.optional(Schema.Boolean),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.ToolResult" })
export type ToolResult = Schema.Schema.Type<typeof ToolResult>

export const StepFinish = Schema.Struct({
  type: Schema.tag("step-finish"),
  index: Schema.Number,
  ...FinishDetails.fields,
  usage: Schema.optional(Usage),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.StepFinish" })
export type StepFinish = Schema.Schema.Type<typeof StepFinish>

export const Finish = Schema.Struct({
  type: Schema.tag("finish"),
  ...FinishDetails.fields,
  usage: Schema.optional(Usage),
  /** The final assistant message, set by `ai.stream` and `ai.loop`. */
  message: Schema.optional(AssistantMessage),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.Finish" })
export type Finish = Schema.Schema.Type<typeof Finish>

/** A generated media asset (image, audio, …) emitted by the model as first-class output rather than a tool result. */
export const MediaEvent = Schema.Struct({
  type: Schema.tag("media"),
  media: Media.AssetSchema,
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "AI.Event.Media" })
export type MediaEvent = Schema.Schema.Type<typeof MediaEvent>

/** One provider frame as received, emitted before the events parsed from it when the request sets `includeRaw`. */
export const RawEvent = Schema.Struct({
  type: Schema.tag("raw"),
  data: Schema.Unknown,
}).annotate({ identifier: "AI.Event.Raw" })
export type RawEvent = Schema.Schema.Type<typeof RawEvent>

const streamEventTagged = Schema.Union([
  CompactionPart,
  StepStart,
  TextStart,
  TextDelta,
  TextEnd,
  ReasoningStart,
  ReasoningDelta,
  ReasoningEnd,
  ToolInputStart,
  ToolInputDelta,
  ToolInputEnd,
  ToolInputError,
  ToolCall,
  ToolResult,
  MediaEvent,
  StepFinish,
  Finish,
  RawEvent,
]).pipe(Schema.toTaggedUnion("type"))

type WithID<Event extends { readonly id: unknown }, ID> = Omit<Event, "type" | "id"> & { readonly id: ID | string }
type WithUsage<Event extends { readonly usage?: Usage }> = Omit<Event, "type" | "usage"> & {
  readonly usage?: UsageInput
}

const contentBlockID = (value: ContentBlockID | string) => ContentBlockID.make(value)
const toolCallID = (value: ToolCallID | string) => ToolCallID.make(value)
const decodeJsonText = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))

const isOptionalNative = (value: unknown): value is NativeMetadata | undefined => {
  if (value === undefined) return true
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false
  for (const v of Object.values(value)) if (typeof v !== "object" || v === null || Array.isArray(v)) return false
  return true
}

export const StreamEvent = Object.assign(streamEventTagged, {
  compaction: CompactionPart.make,
  stepStart: StepStart.make,
  textStart: (input: WithID<TextStart, ContentBlockID>) => TextStart.make({ ...input, id: contentBlockID(input.id) }),
  textDelta: (input: WithID<TextDelta, ContentBlockID>) =>
    typeof input.id === "string" && typeof input.text === "string" && isOptionalNative(input.native)
      ? (("native" in input
          ? { type: "text-delta", id: input.id, text: input.text, native: input.native }
          : { type: "text-delta", id: input.id, text: input.text }) as ReturnType<typeof TextDelta.make>)
      : TextDelta.make({ ...input, id: contentBlockID(input.id) }),
  textEnd: (input: WithID<TextEnd, ContentBlockID>) => TextEnd.make({ ...input, id: contentBlockID(input.id) }),
  reasoningStart: (input: WithID<ReasoningStart, ContentBlockID>) =>
    ReasoningStart.make({ ...input, id: contentBlockID(input.id) }),
  reasoningDelta: (input: WithID<ReasoningDelta, ContentBlockID>) =>
    typeof input.id === "string" && typeof input.text === "string" && isOptionalNative(input.native)
      ? (("native" in input
          ? { type: "reasoning-delta", id: input.id, text: input.text, native: input.native }
          : { type: "reasoning-delta", id: input.id, text: input.text }) as ReturnType<typeof ReasoningDelta.make>)
      : ReasoningDelta.make({ ...input, id: contentBlockID(input.id) }),
  reasoningEnd: (input: WithID<ReasoningEnd, ContentBlockID>) =>
    ReasoningEnd.make({ ...input, id: contentBlockID(input.id) }),
  toolInputStart: (input: WithID<ToolInputStart, ToolCallID>) =>
    ToolInputStart.make({ ...input, id: toolCallID(input.id) }),
  toolInputDelta: (input: WithID<ToolInputDelta, ToolCallID>) =>
    ToolInputDelta.make({ ...input, id: toolCallID(input.id) }),
  toolInputEnd: (input: WithID<ToolInputEnd, ToolCallID>) => ToolInputEnd.make({ ...input, id: toolCallID(input.id) }),
  toolInputError: (input: WithID<ToolInputError, ToolCallID>) =>
    ToolInputError.make({ ...input, id: toolCallID(input.id) }),
  toolCall: (input: WithID<ToolCall, ToolCallID>) => ToolCall.make({ ...input, id: toolCallID(input.id) }),
  /**
   * A tool call whose input arrived as JSON text: a `tool-call` with the parsed input (empty text is `{}`), or a
   * `tool-input-error` carrying the text when it is not JSON.
   */
  toolCallText: (input: Omit<WithID<ToolCall, ToolCallID>, "input"> & { readonly input: string }) =>
    Option.match(decodeJsonText(input.input || "{}"), {
      onNone: (): ToolCall | ToolInputError =>
        ToolInputError.make({
          id: toolCallID(input.id),
          name: input.name,
          namespace: input.namespace,
          raw: input.input,
        }),
      onSome: (parsed) => ToolCall.make({ ...input, id: toolCallID(input.id), input: parsed }),
    }),
  toolResult: (input: WithID<ToolResult, ToolCallID>) => ToolResult.make({ ...input, id: toolCallID(input.id) }),
  media: MediaEvent.make,
  stepFinish: (input: WithUsage<StepFinish>) =>
    StepFinish.make({
      ...input,
      usage: input.usage === undefined ? undefined : Usage.make(input.usage),
    }),
  finish: (input: WithUsage<Finish>) =>
    Finish.make({
      ...input,
      usage: input.usage === undefined ? undefined : Usage.make(input.usage),
    }),
  raw: RawEvent.make,
})
export type StreamEvent = Schema.Schema.Type<typeof streamEventTagged>

interface ContentAssembly {
  readonly contentIndex: number
  readonly text: string
  readonly native?: NativeMetadata
}

interface ToolInputAssembly {
  readonly name: string
  readonly namespace?: string
  readonly text: string
  readonly native?: NativeMetadata
}

interface ResponseState {
  readonly events: StreamEvent[]
  readonly message: AssistantMessage
  readonly usage?: Usage
  readonly finish?: FinishDetails
  readonly textParts: Readonly<Record<string, ContentAssembly>>
  readonly reasoningParts: Readonly<Record<string, ContentAssembly>>
  readonly toolInputs: Readonly<Record<string, ToolInputAssembly>>
}

interface ContentSlot {
  readonly kind: ContentKind
  readonly contentIndex: number
  readonly chunks: string[]
  text?: string
  native?: NativeMetadata
}

interface ToolInputSlot {
  name: string
  namespace?: string
  readonly chunks: string[]
  native?: NativeMetadata
}

const slotText = (slot: ContentSlot): string => {
  if (slot.text !== undefined) return slot.text
  const joined = slot.chunks.length <= 1 ? (slot.chunks[0] ?? "") : slot.chunks.join("")
  slot.chunks.length = 0
  return (slot.text = joined)
}

const materializeSlots = (slots: Map<string, ContentSlot>): Record<string, ContentAssembly> =>
  Object.fromEntries(
    [...slots].map(([id, slot]) => [id, { contentIndex: slot.contentIndex, text: slotText(slot), native: slot.native }]),
  )

class MutableResponseState implements ResponseState {
  readonly events: StreamEvent[] = []
  usage?: Usage
  finish?: FinishDetails
  readonly parts: Array<AssistantPart | ContentSlot> = []
  readonly textSlots = new Map<string, ContentSlot>()
  readonly reasoningSlots = new Map<string, ContentSlot>()
  readonly toolInputSlots = new Map<string, ToolInputSlot>()

  get message(): AssistantMessage {
    return Message.assistant(
      this.parts.map((entry) => ("kind" in entry ? contentPart(entry.kind, slotText(entry), entry.native) : entry)),
    )
  }
  get textParts() {
    return materializeSlots(this.textSlots)
  }
  get reasoningParts() {
    return materializeSlots(this.reasoningSlots)
  }
  get toolInputs(): Readonly<Record<string, ToolInputAssembly>> {
    return Object.fromEntries(
      [...this.toolInputSlots].map(([id, s]) => [
        id,
        { name: s.name, namespace: s.namespace, text: s.chunks.join(""), native: s.native },
      ]),
    )
  }
}

const emptyResponseState = (): ResponseState => new MutableResponseState()

const finishDetails = (event: FinishDetails): FinishDetails => ({
  reason: event.reason,
  ...(event.detail === undefined ? {} : { detail: event.detail }),
  ...(event.raw === undefined ? {} : { raw: event.raw }),
})

type ContentKind = "text" | "reasoning"
type AssistantPart = AssistantMessage["content"][number]

const contentPart = (type: ContentKind, text: string, native: NativeMetadata | undefined): AssistantPart =>
  native === undefined ? { type, text } : { type, text, native }

const ensureSlot = (state: MutableResponseState, kind: ContentKind, id: string, native?: NativeMetadata) => {
  const slots = kind === "text" ? state.textSlots : state.reasoningSlots
  const existing = slots.get(id)
  if (existing !== undefined) return existing
  const slot: ContentSlot = { kind, contentIndex: state.parts.length, chunks: [], text: "", native }
  state.parts.push(slot)
  slots.set(id, slot)
  return slot
}

const reduceContentDelta = (state: MutableResponseState, kind: ContentKind, event: TextDelta | ReasoningDelta) => {
  const slot = ensureSlot(state, kind, event.id, event.native)
  if (event.text.length > 0) {
    if (slot.text !== undefined) {
      if (slot.text.length > 0) slot.chunks.push(slot.text)
      slot.text = undefined
    }
    slot.chunks.push(event.text)
  }
  if (event.native !== undefined) slot.native = event.native
}

const reduceContentEnd = (state: MutableResponseState, kind: ContentKind, event: TextEnd | ReasoningEnd) => {
  // An end that carries the final text still counts when no start or delta came before it.
  const slot =
    event.text === undefined
      ? (kind === "text" ? state.textSlots : state.reasoningSlots).get(event.id)
      : ensureSlot(state, kind, event.id, event.native)
  if (slot === undefined) return
  if (event.text !== undefined) {
    slot.chunks.length = 0
    slot.text = event.text
  }
  if (event.native !== undefined) slot.native = event.native
}

const toolCallContent = (event: ToolCall): AssistantPart =>
  ToolCallPart.make({
    id: event.id,
    name: event.name,
    namespace: event.namespace,
    input: event.input,
    ...(event.providerExecuted === undefined ? {} : { providerExecuted: event.providerExecuted }),
    ...(event.native === undefined ? {} : { native: event.native }),
  })

const toolResultContent = (event: ToolResult): AssistantPart =>
  ToolResultPart.make({
    id: event.id,
    name: event.name,
    namespace: event.namespace,
    result: event.result,
    ...(event.providerExecuted === undefined ? {} : { providerExecuted: event.providerExecuted }),
    ...(event.native === undefined ? {} : { native: event.native }),
  })

const reduceResponseState = (state: ResponseState, event: StreamEvent): ResponseState => {
  if (event.type === "raw") return state
  const next = state as MutableResponseState
  next.events.push(event)
  if (event.type === "finish") {
    if (event.usage !== undefined) next.usage = event.usage
    next.finish = finishDetails(event)
    return next
  }
  if ("usage" in event && event.usage !== undefined) next.usage = event.usage
  switch (event.type) {
    case "compaction":
      next.parts.push(event)
      break
    case "text-start":
      ensureSlot(next, "text", event.id, event.native)
      break
    case "text-delta":
      reduceContentDelta(next, "text", event)
      break
    case "text-end":
      reduceContentEnd(next, "text", event)
      break
    case "reasoning-start":
      ensureSlot(next, "reasoning", event.id, event.native)
      break
    case "reasoning-delta":
      reduceContentDelta(next, "reasoning", event)
      break
    case "reasoning-end":
      reduceContentEnd(next, "reasoning", event)
      break
    case "tool-input-start":
      next.toolInputSlots.set(event.id, { name: event.name, namespace: event.namespace, chunks: [], native: event.native })
      break
    case "tool-input-delta": {
      const slot = next.toolInputSlots.get(event.id)
      if (slot) slot.chunks.push(event.text)
      else next.toolInputSlots.set(event.id, { name: event.name, namespace: event.namespace, chunks: [event.text] })
      break
    }
    case "tool-input-end": {
      const slot = next.toolInputSlots.get(event.id)
      if (slot) {
        slot.name = event.name
        slot.namespace = event.namespace
        if (event.native !== undefined) slot.native = event.native
      } else {
        next.toolInputSlots.set(event.id, { name: event.name, namespace: event.namespace, chunks: [], native: event.native })
      }
      break
    }
    case "tool-input-error":
      next.toolInputSlots.delete(event.id)
      break
    case "tool-call":
      next.toolInputSlots.delete(event.id)
      next.parts.push(toolCallContent(event))
      break
    case "tool-result":
      next.parts.push(toolResultContent(event))
      break
    case "media":
      next.parts.push(event.native === undefined ? { type: "media", media: event.media } : { type: "media", media: event.media, native: event.native })
      break
  }
  return next
}

/** The result of one model call: its assistant message, its usage, and why it stopped. */
export interface TextResponse {
  readonly message: AssistantMessage
  readonly usage?: Usage
  readonly finish: FinishDetails
}

/**
 * Internal fold that assembles one provider attempt. Not exported from the package.
 * A state has a single owner: `reduce` appends to the events buffer in place, so earlier states must not be reused.
 */
export namespace ResponseFold {
  export type State = ResponseState

  /** The finish details of a `finish` or `step-finish` event, without the event's other fields. */
  export const finish = finishDetails

  /** Initial state with a fresh events buffer. */
  export const empty = emptyResponseState

  /** Fold one provider-neutral event into the state. */
  export const reduce = reduceResponseState

  /** Return the completed response only after the terminal finish. */
  export const complete = (state: State): TextResponse | undefined =>
    state.finish === undefined ? undefined : result(state.message, state.usage, state.finish)

  /** The `TextResponse` for a call, as `generate` returns it. */
  export const result = (message: AssistantMessage, usage: Usage | undefined, finish: FinishDetails): TextResponse =>
    usage === undefined ? { message, finish } : { message, usage, finish }

  /** Output that arrived before a failure, or `undefined` if only `step-start` did. */
  export const partial = (state: State): PartialResponse | undefined =>
    state.events.every((event) => event.type === "step-start") ? undefined : partialOf(state.message)

  /** The serializable part of a response for `AIError.partial`: its answer text. */
  export const partialOf = (message: AssistantMessage): PartialResponse => ({ text: Message.text(message) })
}
