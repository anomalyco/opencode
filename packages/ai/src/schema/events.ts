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

const isPlainObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value)

const isOptionalString = (value: unknown): value is string | undefined => value === undefined || typeof value === "string"

const isOptionalBoolean = (value: unknown): value is boolean | undefined =>
  value === undefined || typeof value === "boolean"

const isOptionalNative = (value: unknown): value is NativeMetadata | undefined => {
  if (value === undefined) return true
  if (!isPlainObject(value)) return false
  for (const key in value) {
    if (!isPlainObject(value[key])) return false
  }
  return true
}

export const StreamEvent = Object.assign(streamEventTagged, {
  compaction: CompactionPart.make,
  stepStart: StepStart.make,
  textStart: (input: WithID<TextStart, ContentBlockID>) =>
    typeof input.id === "string" && isOptionalNative(input.native)
      ? (("native" in input
          ? { type: "text-start", id: input.id, native: input.native }
          : { type: "text-start", id: input.id }) as ReturnType<typeof TextStart.make>)
      : TextStart.make({ ...input, id: contentBlockID(input.id) }),
  textDelta: (input: WithID<TextDelta, ContentBlockID>) =>
    typeof input.id === "string" && typeof input.text === "string" && isOptionalNative(input.native)
      ? (("native" in input
          ? { type: "text-delta", id: input.id, text: input.text, native: input.native }
          : { type: "text-delta", id: input.id, text: input.text }) as ReturnType<typeof TextDelta.make>)
      : TextDelta.make({ ...input, id: contentBlockID(input.id) }),
  textEnd: (input: WithID<TextEnd, ContentBlockID>) =>
    typeof input.id === "string" && isOptionalString(input.text) && isOptionalNative(input.native)
      ? ({
          type: "text-end",
          id: input.id,
          ...("text" in input ? { text: input.text } : {}),
          ...("native" in input ? { native: input.native } : {}),
        } as ReturnType<typeof TextEnd.make>)
      : TextEnd.make({ ...input, id: contentBlockID(input.id) }),
  reasoningStart: (input: WithID<ReasoningStart, ContentBlockID>) =>
    typeof input.id === "string" && isOptionalNative(input.native)
      ? (("native" in input
          ? { type: "reasoning-start", id: input.id, native: input.native }
          : { type: "reasoning-start", id: input.id }) as ReturnType<typeof ReasoningStart.make>)
      : ReasoningStart.make({ ...input, id: contentBlockID(input.id) }),
  reasoningDelta: (input: WithID<ReasoningDelta, ContentBlockID>) =>
    typeof input.id === "string" && typeof input.text === "string" && isOptionalNative(input.native)
      ? (("native" in input
          ? { type: "reasoning-delta", id: input.id, text: input.text, native: input.native }
          : { type: "reasoning-delta", id: input.id, text: input.text }) as ReturnType<typeof ReasoningDelta.make>)
      : ReasoningDelta.make({ ...input, id: contentBlockID(input.id) }),
  reasoningEnd: (input: WithID<ReasoningEnd, ContentBlockID>) =>
    typeof input.id === "string" && isOptionalString(input.text) && isOptionalNative(input.native)
      ? ({
          type: "reasoning-end",
          id: input.id,
          ...("text" in input ? { text: input.text } : {}),
          ...("native" in input ? { native: input.native } : {}),
        } as ReturnType<typeof ReasoningEnd.make>)
      : ReasoningEnd.make({ ...input, id: contentBlockID(input.id) }),
  toolInputStart: (input: WithID<ToolInputStart, ToolCallID>) =>
    typeof input.id === "string" &&
    typeof input.name === "string" &&
    isOptionalString(input.namespace) &&
    isOptionalBoolean(input.providerExecuted) &&
    isOptionalNative(input.native)
      ? ({
          type: "tool-input-start",
          id: input.id,
          name: input.name,
          ...("namespace" in input ? { namespace: input.namespace } : {}),
          ...("providerExecuted" in input ? { providerExecuted: input.providerExecuted } : {}),
          ...("native" in input ? { native: input.native } : {}),
        } as ReturnType<typeof ToolInputStart.make>)
      : ToolInputStart.make({ ...input, id: toolCallID(input.id) }),
  toolInputDelta: (input: WithID<ToolInputDelta, ToolCallID>) =>
    typeof input.id === "string" &&
    typeof input.name === "string" &&
    isOptionalString(input.namespace) &&
    typeof input.text === "string"
      ? ({
          type: "tool-input-delta",
          id: input.id,
          name: input.name,
          ...("namespace" in input ? { namespace: input.namespace } : {}),
          text: input.text,
          ...("input" in input ? { input: input.input } : {}),
        } as ReturnType<typeof ToolInputDelta.make>)
      : ToolInputDelta.make({ ...input, id: toolCallID(input.id) }),
  toolInputEnd: (input: WithID<ToolInputEnd, ToolCallID>) =>
    typeof input.id === "string" &&
    typeof input.name === "string" &&
    isOptionalString(input.namespace) &&
    isOptionalNative(input.native)
      ? ({
          type: "tool-input-end",
          id: input.id,
          name: input.name,
          ...("namespace" in input ? { namespace: input.namespace } : {}),
          ...("native" in input ? { native: input.native } : {}),
        } as ReturnType<typeof ToolInputEnd.make>)
      : ToolInputEnd.make({ ...input, id: toolCallID(input.id) }),
  toolInputError: (input: WithID<ToolInputError, ToolCallID>) =>
    typeof input.id === "string" &&
    typeof input.name === "string" &&
    isOptionalString(input.namespace) &&
    typeof input.raw === "string"
      ? ({
          type: "tool-input-error",
          id: input.id,
          name: input.name,
          ...("namespace" in input ? { namespace: input.namespace } : {}),
          raw: input.raw,
        } as ReturnType<typeof ToolInputError.make>)
      : ToolInputError.make({ ...input, id: toolCallID(input.id) }),
  toolCall: (input: WithID<ToolCall, ToolCallID>) =>
    typeof input.id === "string" &&
    typeof input.name === "string" &&
    isOptionalString(input.namespace) &&
    isOptionalBoolean(input.providerExecuted) &&
    isOptionalNative(input.native)
      ? ({
          type: "tool-call",
          id: input.id,
          name: input.name,
          ...("namespace" in input ? { namespace: input.namespace } : {}),
          input: input.input,
          ...("providerExecuted" in input ? { providerExecuted: input.providerExecuted } : {}),
          ...("native" in input ? { native: input.native } : {}),
        } as ReturnType<typeof ToolCall.make>)
      : ToolCall.make({ ...input, id: toolCallID(input.id) }),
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

type ContentKind = "text" | "reasoning"
type AssistantPart = AssistantMessage["content"][number]

interface ContentSlot {
  readonly kind: ContentKind
  readonly contentIndex: number
  readonly chunks: string[]
  text: string | undefined
  native: NativeMetadata | undefined
}

interface ToolInputSlot {
  name: string
  namespace: string | undefined
  readonly chunks: string[]
  native: NativeMetadata | undefined
}

const slotText = (slot: ContentSlot): string => {
  if (slot.text !== undefined) return slot.text
  const joined = slot.chunks.length === 0 ? "" : slot.chunks.length === 1 ? slot.chunks[0]! : slot.chunks.join("")
  slot.chunks.length = 0
  slot.text = joined
  return joined
}

const contentPart = (type: ContentKind, text: string, native: NativeMetadata | undefined): AssistantPart =>
  native === undefined ? { type, text } : { type, text, native }

const materializeSlots = (slots: Map<string, ContentSlot>): Record<string, ContentAssembly> => {
  const out: Record<string, ContentAssembly> = {}
  for (const [id, slot] of slots) {
    out[id] =
      slot.native === undefined
        ? { contentIndex: slot.contentIndex, text: slotText(slot), native: undefined }
        : { contentIndex: slot.contentIndex, text: slotText(slot), native: slot.native }
  }
  return out
}

class MutableResponseState implements ResponseState {
  readonly events: StreamEvent[] = []
  usage?: Usage
  finish?: FinishDetails
  readonly parts: Array<AssistantPart | ContentSlot> = []
  readonly textSlots = new Map<string, ContentSlot>()
  readonly reasoningSlots = new Map<string, ContentSlot>()
  readonly toolInputSlots = new Map<string, ToolInputSlot>()

  get message(): AssistantMessage {
    const content: AssistantPart[] = new Array(this.parts.length)
    for (let i = 0; i < this.parts.length; i++) {
      const entry = this.parts[i]!
      content[i] =
        "kind" in entry ? contentPart(entry.kind, slotText(entry), entry.native) : entry
    }
    return Message.assistant(content)
  }

  get textParts(): Readonly<Record<string, ContentAssembly>> {
    return materializeSlots(this.textSlots)
  }

  get reasoningParts(): Readonly<Record<string, ContentAssembly>> {
    return materializeSlots(this.reasoningSlots)
  }

  get toolInputs(): Readonly<Record<string, ToolInputAssembly>> {
    const out: Record<string, ToolInputAssembly> = {}
    for (const [id, slot] of this.toolInputSlots) {
      out[id] = {
        name: slot.name,
        namespace: slot.namespace,
        text: slot.chunks.length === 1 ? slot.chunks[0]! : slot.chunks.join(""),
        native: slot.native,
      }
    }
    return out
  }

  partialText(): string {
    const chunks: string[] = []
    for (let i = 0; i < this.parts.length; i++) {
      const entry = this.parts[i]!
      if ("kind" in entry && entry.kind === "text") chunks.push(slotText(entry))
      else if (!("kind" in entry) && entry.type === "text") chunks.push(entry.text)
    }
    return chunks.length === 1 ? chunks[0]! : chunks.join("")
  }
}

const emptyResponseState = (): ResponseState => new MutableResponseState()

const finishDetails = (event: FinishDetails): FinishDetails => ({
  reason: event.reason,
  ...(event.detail === undefined ? {} : { detail: event.detail }),
  ...(event.raw === undefined ? {} : { raw: event.raw }),
})

const ensureSlot = (
  state: MutableResponseState,
  kind: ContentKind,
  id: string,
  native: NativeMetadata | undefined,
): ContentSlot => {
  const slots = kind === "text" ? state.textSlots : state.reasoningSlots
  const existing = slots.get(id)
  if (existing !== undefined) return existing
  const slot: ContentSlot = {
    kind,
    contentIndex: state.parts.length,
    chunks: [],
    text: "",
    native,
  }
  state.parts.push(slot)
  slots.set(id, slot)
  return slot
}

const reduceContentDelta = (
  state: MutableResponseState,
  kind: ContentKind,
  event: TextDelta | ReasoningDelta,
): void => {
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

const reduceContentEnd = (
  state: MutableResponseState,
  kind: ContentKind,
  event: TextEnd | ReasoningEnd,
): void => {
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
  const mutable = state as MutableResponseState
  mutable.events.push(event)
  if (event.type === "finish") {
    if (event.usage !== undefined) mutable.usage = event.usage
    mutable.finish = finishDetails(event)
    return mutable
  }
  if (event.type === "step-finish" && event.usage !== undefined) {
    mutable.usage = event.usage
    return mutable
  }
  switch (event.type) {
    case "compaction":
      mutable.parts.push(event)
      return mutable
    case "text-start":
      ensureSlot(mutable, "text", event.id, event.native)
      return mutable
    case "text-delta":
      reduceContentDelta(mutable, "text", event)
      return mutable
    case "text-end":
      reduceContentEnd(mutable, "text", event)
      return mutable
    case "reasoning-start":
      ensureSlot(mutable, "reasoning", event.id, event.native)
      return mutable
    case "reasoning-delta":
      reduceContentDelta(mutable, "reasoning", event)
      return mutable
    case "reasoning-end":
      reduceContentEnd(mutable, "reasoning", event)
      return mutable
    case "tool-input-start":
      mutable.toolInputSlots.set(event.id, {
        name: event.name,
        namespace: event.namespace,
        chunks: [],
        native: event.native,
      })
      return mutable
    case "tool-input-delta": {
      const existing = mutable.toolInputSlots.get(event.id)
      if (existing !== undefined) {
        if (event.text.length > 0) existing.chunks.push(event.text)
        return mutable
      }
      mutable.toolInputSlots.set(event.id, {
        name: event.name,
        namespace: event.namespace,
        chunks: event.text.length > 0 ? [event.text] : [],
        native: undefined,
      })
      return mutable
    }
    case "tool-input-end": {
      const existing = mutable.toolInputSlots.get(event.id)
      if (existing !== undefined) {
        existing.name = event.name
        existing.namespace = event.namespace
        if (event.native !== undefined) existing.native = event.native
        return mutable
      }
      mutable.toolInputSlots.set(event.id, {
        name: event.name,
        namespace: event.namespace,
        chunks: [],
        native: event.native,
      })
      return mutable
    }
    case "tool-input-error":
      mutable.toolInputSlots.delete(event.id)
      return mutable
    case "tool-call":
      mutable.toolInputSlots.delete(event.id)
      mutable.parts.push(toolCallContent(event))
      return mutable
    case "tool-result":
      mutable.parts.push(toolResultContent(event))
      return mutable
    case "media":
      mutable.parts.push(
        event.native === undefined
          ? { type: "media", media: event.media }
          : { type: "media", media: event.media, native: event.native },
      )
      return mutable
    default:
      return mutable
  }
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
    state.events.every((event) => event.type === "step-start")
      ? undefined
      : state instanceof MutableResponseState
        ? { text: state.partialText() }
        : partialOf(state.message)

  /** The serializable part of a response for `AIError.partial`: its answer text. */
  export const partialOf = (message: AssistantMessage): PartialResponse => ({ text: Message.text(message) })
}
