import { Effect, Option, Schema, SchemaGetter, SchemaIssue } from "effect"
import { Tool } from "@opencode/schema/tool"
import { Api } from "../api.js"
import { Framing } from "../route/framing.js"
import { HttpTransport } from "../route/transport/http.js"
import { Protocol } from "../route/protocol.js"
import {
  AIError,
  StreamEvent,
  withContext,
  Usage,
  type FinishDetails,
  type AssistantMessage,
  type CacheHint,
  type LLMRequest,
  type MediaPart,
  type ReasoningPart,
  type ToolCallPart,
  type ToolDefinition,
  type ToolMessage,
  type UserMessage,
} from "../schema/index.js"
import { reportedCode } from "../utils/provider-codes.js"
import { classifyProviderFailure } from "../provider-error.js"
import { type JsonObject, optionalNull, ProviderShared } from "./shared.js"
import { explicitCache, placesMarkers, requestTTL } from "../cache-policy.js"
import * as Cache from "./utils/cache.js"
import { resolveParallelToolCalls } from "./open-responses.js"
import { OpenResponsesOptions } from "./utils/open-responses-options.js"
import { Lifecycle } from "./utils/lifecycle.js"
import { DSML } from "./utils/dsml.js"
import { ToolStream } from "./utils/tool-stream.js"
import { OpenAIFreeform } from "./openai-freeform.js"

const ADAPTER = "openai-chat"
const RESERVED_REASONING_FIELDS = new Set(["role", "content", "refusal", "tool_calls"])
export const DEFAULT_BASE_URL = "https://api.openai.com/v1"
export const PATH = "/chat/completions"

// =============================================================================
// Request Body
// =============================================================================
// The provider-native JSON body. `fromRequest` below builds this shape from the
// common `LLMRequest`, then the text runtime JSON-encodes it before transport.
type OpenAIChatCacheControl = { readonly type: "ephemeral"; readonly ttl?: string }

type OpenAIChatTool =
  | {
      readonly type: "function"
      readonly function: {
        readonly name: string
        readonly description: string
        readonly parameters: JsonObject
        readonly strict?: boolean
      }
      readonly cache_control?: OpenAIChatCacheControl
    }
  | {
      readonly type: "custom"
      readonly custom: {
        readonly name: string
        readonly description: string
        readonly format:
          | { readonly type: "text" }
          | {
              readonly type: "grammar"
              readonly grammar: { readonly syntax: "lark" | "regex"; readonly definition: string }
            }
      }
      readonly cache_control?: OpenAIChatCacheControl
    }

// Gemini's OpenAI-compatible surface carries thought signatures in tool call
// `extra_content` and rejects replayed parallel calls without them:
// https://ai.google.dev/gemini-api/docs/thinking#signatures
const ExtraContent = Schema.Struct({
  google: Schema.Struct({ thought_signature: Schema.String }),
})
const decodeExtraContent = (value: unknown) => Option.getOrUndefined(Schema.decodeUnknownOption(ExtraContent)(value))

export type OpenAIChatAssistantToolCall =
  | {
      readonly id: string
      readonly type: "function"
      readonly function: { readonly name: string; readonly arguments: string }
      readonly extra_content?: typeof ExtraContent.Type
    }
  | { readonly id: string; readonly type: "custom"; readonly custom: { readonly name: string; readonly input: string } }

// `reasoning_details` carries two dialects. OpenRouter's `reasoning.*` entries
// must be replayed unmodified (`index` included), so they keep every field they
// arrived with. Kimi's OpenAI-compatible surface streams preserved thinking as
// bare `summary` / `encrypted` entries keyed by a stream-only `index`; Kimi does
// not document this publicly, so the handling follows Kimi Code (Kimi's own
// client): merge summary deltas by `index`, replay without `index`, and always
// send `reasoning_content` alongside. Anything else is dropped at the boundary.
const OpenRouterDetailFields = {
  id: Schema.optional(Schema.NullOr(Schema.String)),
  format: Schema.optional(Schema.String),
  index: Schema.optional(Schema.Number),
  signature: Schema.optional(Schema.NullOr(Schema.String)),
}
const ReasoningDetail = Schema.Union([
  Schema.StructWithRest(
    Schema.Struct({
      type: Schema.Literal("reasoning.text"),
      text: Schema.optional(Schema.String),
      ...OpenRouterDetailFields,
    }),
    [Schema.Record(Schema.String, Schema.Unknown)],
  ),
  Schema.StructWithRest(
    Schema.Struct({
      type: Schema.Literal("reasoning.summary"),
      summary: Schema.optional(Schema.String),
      ...OpenRouterDetailFields,
    }),
    [Schema.Record(Schema.String, Schema.Unknown)],
  ),
  Schema.StructWithRest(
    Schema.Struct({ type: Schema.Literal("reasoning.encrypted"), data: Schema.String, ...OpenRouterDetailFields }),
    [Schema.Record(Schema.String, Schema.Unknown)],
  ),
  Schema.Struct({ type: Schema.Literal("summary"), summary: Schema.String, index: Schema.optional(Schema.Number) }),
  Schema.Struct({ type: Schema.Literal("encrypted"), encrypted: Schema.String, index: Schema.optional(Schema.Number) }),
])
type ReasoningDetail = Schema.Schema.Type<typeof ReasoningDetail>
const decodeReasoningDetail = Schema.decodeUnknownOption(ReasoningDetail)
const knownReasoningDetails = (details: ReadonlyArray<unknown>) =>
  details.flatMap((detail) => Option.toArray(decodeReasoningDetail(detail)))

type OpenAIChatTextContent = {
  readonly type: "text"
  readonly text: string
  readonly cache_control?: OpenAIChatCacheControl
}

type OpenAIChatUserContent =
  | OpenAIChatTextContent
  | { readonly type: "image_url"; readonly image_url: { readonly url: string } }
  | { readonly type: "video_url"; readonly video_url: { readonly url: string } }
  | { readonly type: "input_audio"; readonly input_audio: { readonly data: string; readonly format: string } }
  | { readonly type: "file"; readonly file: { readonly filename: string; readonly file_data: string } }

export type OpenAIChatMessage =
  | { readonly role: "system" | "user"; readonly content: string | ReadonlyArray<OpenAIChatUserContent> }
  | {
      readonly role: "assistant"
      readonly content: string | ReadonlyArray<OpenAIChatTextContent> | null
      readonly tool_calls?: ReadonlyArray<OpenAIChatAssistantToolCall>
      readonly reasoning_content?: string
      readonly reasoning?: string
      readonly reasoning_text?: string
      readonly reasoning_details?: unknown
      readonly reasoning_opaque?: string
      readonly [key: string]: unknown
    }
  | {
      readonly role: "tool"
      readonly tool_call_id: string
      readonly content: string | ReadonlyArray<OpenAIChatTextContent>
    }

export type OpenAIChatBody = {
  readonly model: string
  readonly messages: ReadonlyArray<OpenAIChatMessage>
  readonly tools?: ReadonlyArray<OpenAIChatTool>
  readonly tool_choice?:
    | "auto"
    | "none"
    | "required"
    | { readonly type: "function"; readonly function: { readonly name: string } }
    | { readonly type: "custom"; readonly custom: { readonly name: string } }
  readonly stream: true
  readonly stream_options?: { readonly include_usage: boolean }
  readonly store?: boolean
  readonly prompt_cache_key?: string
  readonly prompt_cache_retention?: string
  readonly prompt_cache_options?: { readonly ttl?: string }
  readonly reasoning_effort?: OpenResponsesOptions.ReasoningEffort
  readonly verbosity?: OpenResponsesOptions.TextVerbosity
  readonly service_tier?: OpenResponsesOptions.ServiceTier
  readonly parallel_tool_calls?: boolean
  readonly metadata?: Readonly<Record<string, string>>
  readonly safety_identifier?: string
  readonly tool_stream?: boolean
  readonly max_completion_tokens?: number
  readonly max_tokens?: number
  readonly temperature?: number
  readonly top_p?: number
  readonly frequency_penalty?: number
  readonly presence_penalty?: number
  readonly seed?: number
  readonly stop?: ReadonlyArray<string>
}

// =============================================================================
// Streaming Event Schema
// =============================================================================
// The event schema is one decoded SSE `data:` payload. `Framing.sse` splits the
// byte stream into strings, then `Protocol.jsonEvent` decodes each string into
// this provider-native event shape.
export const OpenAIChatUsage = Schema.StructWithRest(
  Schema.Struct({
    prompt_tokens: optionalNull(Schema.Number),
    completion_tokens: optionalNull(Schema.Number),
    total_tokens: optionalNull(Schema.Number),
    // Provider-specific cache accounting fields.
    cached_tokens: optionalNull(Schema.Number),
    prompt_cache_hit_tokens: optionalNull(Schema.Number),
    cache_read_input_tokens: optionalNull(Schema.Number),
    cache_created_input_tokens: optionalNull(Schema.Number),
    // GitHub Copilot reports reasoning at the top level instead of in `completion_tokens_details`.
    reasoning_tokens: optionalNull(Schema.Number),
    prompt_tokens_details: optionalNull(
      Schema.StructWithRest(
        Schema.Struct({
          cached_tokens: optionalNull(Schema.Number),
          cache_write_tokens: optionalNull(Schema.Number),
        }),
        [Schema.Record(Schema.String, Schema.Unknown)],
      ),
    ),
    completion_tokens_details: optionalNull(
      Schema.StructWithRest(
        Schema.Struct({
          reasoning_tokens: optionalNull(Schema.Number),
          accepted_prediction_tokens: optionalNull(Schema.Number),
          rejected_prediction_tokens: optionalNull(Schema.Number),
        }),
        [Schema.Record(Schema.String, Schema.Unknown)],
      ),
    ),
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)

const OpenAIChatToolCallDeltaFunction = Schema.Struct({
  name: optionalNull(Schema.String),
  arguments: optionalNull(Schema.String),
})

export const OpenAIChatToolCallDelta = Schema.Struct({
  index: optionalNull(Schema.Number),
  id: optionalNull(Schema.String),
  function: optionalNull(OpenAIChatToolCallDeltaFunction),
  custom: optionalNull(Schema.Struct({ name: optionalNull(Schema.String), input: optionalNull(Schema.String) })),
  extra_content: optionalNull(Schema.Unknown),
})
type OpenAIChatToolCallDelta = Schema.Schema.Type<typeof OpenAIChatToolCallDelta>

export const OpenAIChatDelta = Schema.StructWithRest(
  Schema.Struct({
    content: optionalNull(Schema.String),
    refusal: optionalNull(Schema.String),
    reasoning_content: optionalNull(Schema.String),
    reasoning: optionalNull(Schema.String),
    reasoning_text: optionalNull(Schema.String),
    reasoning_details: optionalNull(Schema.Unknown),
    // GitHub Copilot's opaque reasoning state, which must be replayed for multi-turn reasoning.
    reasoning_opaque: optionalNull(Schema.String),
    tool_calls: optionalNull(Schema.Array(OpenAIChatToolCallDelta)),
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)

export const OpenAIChatChoice = Schema.StructWithRest(
  Schema.Struct({
    delta: optionalNull(OpenAIChatDelta),
    finish_reason: optionalNull(Schema.String),
    native_finish_reason: optionalNull(Schema.String),
    // Moonshot streams usage on `choice.usage` instead of top-level `usage`.
    usage: optionalNull(OpenAIChatUsage),
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)

const OpenAIChatError = Schema.StructWithRest(
  Schema.Struct({
    code: optionalNull(Schema.Union([Schema.String, Schema.Number])),
    message: optionalNull(Schema.String),
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)

export const OpenAIChatEvent = Schema.StructWithRest(
  Schema.Struct({
    choices: optionalNull(Schema.Array(OpenAIChatChoice)),
    usage: optionalNull(OpenAIChatUsage),
    error: optionalNull(Schema.Union([Schema.String, OpenAIChatError])),
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)
export type OpenAIChatEvent = Schema.Schema.Type<typeof OpenAIChatEvent>
const DONE = "[DONE]" as const
const decodeOpenAIChatEventEffect = Schema.decodeUnknownEffect(OpenAIChatEvent)

const isNullableString = (v: unknown) => v === undefined || v === null || typeof v === "string"

// Fast-path validation for the 99% streaming delta chunk shape (text/reasoning chunks without usage/error/tool_calls),
// bypassing nested StructWithRest unknown-key cloning on every token while falling back to the full schema for anything else.
const isFastDeltaEvent = (value: unknown): value is OpenAIChatEvent => {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return false
  const obj = value as Record<string, unknown>
  if (obj.usage != null || obj.error != null) return false
  const choices = obj.choices
  if (choices === undefined || choices === null) return true
  if (!Array.isArray(choices)) return false
  for (let i = 0; i < choices.length; i++) {
    const choice = choices[i]
    if (choice === null || typeof choice !== "object" || Array.isArray(choice)) return false
    const c = choice as Record<string, unknown>
    if (c.usage != null) return false
    if (!isNullableString(c.finish_reason) || !isNullableString(c.native_finish_reason)) return false
    const delta = c.delta
    if (delta === undefined || delta === null) continue
    if (typeof delta !== "object" || Array.isArray(delta)) return false
    const d = delta as Record<string, unknown>
    if (d.tool_calls != null) return false
    if (
      !isNullableString(d.content) ||
      !isNullableString(d.refusal) ||
      !isNullableString(d.reasoning_content) ||
      !isNullableString(d.reasoning) ||
      !isNullableString(d.reasoning_text) ||
      !isNullableString(d.reasoning_opaque)
    )
      return false
  }
  return true
}

const OpenAIChatStreamEventTarget = Schema.declare<OpenAIChatEvent | typeof DONE>(
  (input): input is OpenAIChatEvent | typeof DONE =>
    input === DONE || (typeof input === "object" && input !== null && !Array.isArray(input)),
)

const OpenAIChatStreamEvent: Schema.Codec<OpenAIChatEvent | typeof DONE, string> = Schema.String.pipe(
  Schema.decodeTo(OpenAIChatStreamEventTarget, {
    decode: SchemaGetter.transformEffect(
      (frame: string): Effect.Effect<OpenAIChatEvent | typeof DONE, SchemaIssue.Issue> => {
        if (frame === DONE) return Effect.succeed(DONE)
        let parsed: unknown
        try {
          parsed = JSON.parse(frame)
        } catch (cause) {
          return Effect.fail(new SchemaIssue.InvalidValue({ message: String(cause) }, frame))
        }
        if (isFastDeltaEvent(parsed)) return Effect.succeed(parsed)
        return decodeOpenAIChatEventEffect(parsed).pipe(Effect.mapError((error) => error.issue))
      },
    ),
    encode: SchemaGetter.transform((event) => (event === DONE ? DONE : JSON.stringify(event))),
  }),
)

interface PendingToolDelta {
  readonly id?: string
  readonly name?: string
  readonly input: string
  readonly extraContent?: Schema.Schema.Type<typeof ExtraContent>
}

export interface ParserState {
  readonly metadataKey: string
  readonly tools: ToolStream.State<number>
  readonly custom: ReadonlyMap<string, OpenAIFreeform.Custom>
  /** Stream indexes of custom tool calls, whose JSON fragment closes when the call finishes. */
  readonly customCalls: ReadonlySet<number>
  readonly pendingTools: Partial<Record<number, PendingToolDelta>>
  readonly toolCallEvents: ReadonlyArray<StreamEvent>
  readonly usage?: Usage
  readonly finish?: FinishDetails
  readonly lifecycle: Lifecycle.State
  readonly reasoningField?: string
  /** A scalar reasoning field (`reasoning_content`, ...) has carried text in this stream. */
  readonly reasoningTextObserved: boolean
  readonly reasoningDetails: Array<ReasoningDetail>
  readonly reasoningDetailsObserved: boolean
  /** Latest `reasoning_opaque`; interleaved reasoning sends a new one before each tool call. */
  readonly reasoningOpaque?: string
  readonly reasoningEmitted: boolean
  readonly latestToolIndex?: number
  readonly nextToolIndex: number
  /** Where a wire `index` reused by a call with a new `id` now points, so its later chunks follow that call. */
  readonly toolIndexAliases: ReadonlyMap<number, number>
  readonly requireFinishReason: boolean
  /** DeepSeek DSML recovery state; undefined when recovery is disabled for this request. */
  readonly recovery?: DSML.State
}

// =============================================================================
// Request Lowering
// =============================================================================
// Lowering is the only place that knows how common LLM messages map onto the
// OpenAI Chat wire format. Keep provider quirks here instead of leaking native
// fields into `LLMRequest`.
interface LoweringOptions {
  readonly audioData?: "base64" | "data-url"
  readonly replayReasoningDetails?: boolean
  readonly cacheControl?: (cache: CacheHint | undefined) => OpenAIChatCacheControl | undefined
  readonly toolCallID?: (id: string) => string
  /** Project provider-specific fields from the exact source, even when other messages are dropped during lowering. */
  readonly assistant?: (source: AssistantMessage, message: OpenAIChatMessage) => OpenAIChatMessage
}

type MessageLoweringOptions = LoweringOptions & {
  readonly metadataKey: string
  readonly requireAssistantContent?: boolean
  readonly custom: ReadonlyMap<string, OpenAIFreeform.Custom>
}

const lowerTool = (
  tool: ToolDefinition,
  options: LoweringOptions,
  supportsStrictMode: boolean,
  custom: OpenAIFreeform.Custom | undefined,
): OpenAIChatTool => {
  if (custom) {
    const grammar = OpenAIFreeform.grammar(custom)
    return {
      type: "custom",
      custom: {
        name: tool.name,
        description: OpenAIFreeform.description(tool, custom),
        format: grammar ? { type: "grammar", grammar } : { type: "text" },
      },
      cache_control: options.cacheControl?.(tool.cache),
    }
  }
  return {
    type: "function",
    function: {
      name: tool.name,
      description: tool.description,
      parameters: tool.inputSchema,
      ...(supportsStrictMode ? { strict: false } : {}),
    },
    cache_control: options.cacheControl?.(tool.cache),
  }
}

const lowerToolChoice = (
  toolChoice: NonNullable<LLMRequest["toolChoice"]>,
  custom: ReadonlyMap<string, OpenAIFreeform.Custom>,
) =>
  ProviderShared.matchToolChoice(toolChoice, {
    auto: () => "auto" as const,
    none: () => "none" as const,
    required: () => "required" as const,
    tool: (name) =>
      custom.has(name)
        ? { type: "custom" as const, custom: { name } }
        : { type: "function" as const, function: { name } },
  })

// A call replays as the type its tool is declared with in this request.
const lowerToolCall = (part: ToolCallPart, options: MessageLoweringOptions): OpenAIChatAssistantToolCall => {
  const custom = options.custom.get(part.name)
  if (custom)
    return {
      id: options.toolCallID?.(part.id) ?? part.id,
      type: "custom",
      custom: {
        name: part.name,
        input: OpenAIFreeform.toRaw(custom, part.input, part.native?.[options.metadataKey]?.header),
      },
    }
  return {
    id: options.toolCallID?.(part.id) ?? part.id,
    type: "function",
    function: {
      name: part.name,
      arguments: ProviderShared.encodeJson(part.input === undefined ? {} : part.input),
    },
    extra_content: decodeExtraContent(part.native?.[options.metadataKey]?.extraContent),
  }
}

const lowerMedia = Effect.fnUntraced(function* (part: MediaPart, options: LoweringOptions) {
  if (part.media.kind === "audio") {
    const media = yield* ProviderShared.requireInlineMedia("OpenAI Chat", part.media)
    const data = options.audioData === "data-url" ? media.dataUrl : media.base64
    return { type: "input_audio" as const, input_audio: { data, format: audioFormat(media.mediaType) } }
  }
  // Chat Completions accepts PDFs, and no other documents, as inline `file` parts; file URLs are not supported.
  if (part.media.mediaType.toLowerCase() === "application/pdf")
    return {
      type: "file" as const,
      file: {
        filename: part.filename ?? "document.pdf",
        file_data: (yield* ProviderShared.requireInlineMedia("OpenAI Chat", part.media)).dataUrl,
      },
    }
  if (part.media.kind !== "image" && part.media.kind !== "video")
    return yield* ProviderShared.invalidRequest(`OpenAI Chat does not support media type ${part.media.mediaType}`)
  const url =
    ProviderShared.mediaUrl(part.media) ?? (yield* ProviderShared.requireInlineMedia("OpenAI Chat", part.media)).dataUrl
  if (part.media.kind === "video") return { type: "video_url" as const, video_url: { url } }
  return { type: "image_url" as const, image_url: { url } }
})

// Chat uses format names, not MIME types. Compatible hosts accept additional formats beyond WAV and MP3.
const audioFormat = (mime: string) => {
  const subtype = mime.slice("audio/".length).split(";", 1)[0].trim().replace(/^x-/, "")
  if (subtype === "mpeg") return "mp3"
  if (subtype === "wave" || subtype === "vnd.wave") return "wav"
  return subtype
}

const reasoningField = (part: ReasoningPart, metadataKey: string) => {
  const field = part.native?.[metadataKey]?.reasoningField
  return typeof field === "string" ? field : undefined
}

const reasoningDetails = (parts: ReadonlyArray<ReasoningPart>, metadataKey: string) => {
  const observed = parts.flatMap((part) => {
    const details = part.native?.[metadataKey]?.reasoningDetails
    return Array.isArray(details) ? details : []
  })
  if (parts.some((part) => Array.isArray(part.native?.[metadataKey]?.reasoningDetails)))
    return knownReasoningDetails(observed).map(lowerReasoningDetail)
}

// Kimi rejects its stream-only `index` on requests
// ("the reasoning_details ... must not contain streaming index").
const lowerReasoningDetail = (detail: ReasoningDetail) => {
  if (detail.type === "summary") return { type: detail.type, summary: detail.summary }
  if (detail.type === "encrypted") return { type: detail.type, encrypted: detail.encrypted }
  return detail
}

// Interleaved reasoning yields one opaque value per segment; like the Copilot VS Code
// client, replay the latest one with the concatenated reasoning text.
const reasoningOpaque = (parts: ReadonlyArray<ReasoningPart>, metadataKey: string) =>
  parts.map((part) => part.native?.[metadataKey]?.reasoningOpaque).findLast((value) => typeof value === "string")

const isKimiDetail = (detail: { readonly type: string }) => detail.type === "summary" || detail.type === "encrypted"

const lowerUserMessage = Effect.fnUntraced(function* (message: UserMessage, options: LoweringOptions) {
  const content: OpenAIChatUserContent[] = []
  for (const part of message.content) {
    if (part.type === "text") {
      content.push({ type: "text", text: part.text, cache_control: options.cacheControl?.(part.cache) })
      continue
    }
    if (part.type === "media") {
      content.push(yield* lowerMedia(part, options))
      continue
    }
  }
  if (content.every((part) => part.type === "text" && part.cache_control === undefined))
    return {
      role: "user" as const,
      content: content.map((part) => (part.type === "text" ? part.text : "")).join(""),
    }
  return { role: "user" as const, content }
})

const lowerAssistantMessage = Effect.fnUntraced(function* (
  message: AssistantMessage,
  configuredField: string | undefined,
  requireReasoning: boolean,
  options: MessageLoweringOptions,
) {
  const content: OpenAIChatTextContent[] = []
  const reasoning: ReasoningPart[] = []
  const toolCalls: OpenAIChatAssistantToolCall[] = []
  for (const part of message.content) {
    if (!ProviderShared.supportsContent(part, ["text", "reasoning", "tool-call"]))
      return yield* ProviderShared.unsupportedContent("OpenAI Chat", "assistant", ["text", "reasoning", "tool-call"])
    if (part.type === "text") {
      content.push({ type: "text", text: part.text, cache_control: options.cacheControl?.(part.cache) })
      continue
    }
    if (part.type === "reasoning") {
      reasoning.push(part)
      continue
    }
    if (part.type === "tool-call") {
      toolCalls.push(lowerToolCall(part, options))
      continue
    }
  }
  const text = reasoning.map((part) => part.text).join("")
  const details = reasoningDetails(reasoning, options.metadataKey)
  const observedField = reasoning
    .map((part) => reasoningField(part, options.metadataKey))
    .find((value) => value !== undefined)
  const fullyStructured = reasoning.every((part) => Array.isArray(part.native?.[options.metadataKey]?.reasoningDetails))
  const field = (() => {
    if (configuredField !== undefined && (requireReasoning || reasoning.length > 0)) return configuredField
    if (reasoning.length === 0) return requireReasoning ? "reasoning_content" : undefined
    if (observedField !== undefined) return observedField
    if (!fullyStructured || requireReasoning) return "reasoning_content"
    // Kimi always expects `reasoning_content` on replayed assistant messages,
    // even when thinking arrived only through structured details.
    if (details?.some(isKimiDetail)) return "reasoning_content"
  })()
  const opaque = reasoningOpaque(reasoning, options.metadataKey)
  const reasoningText =
    reasoning.length === 0 || (opaque !== undefined && text === "") ? (requireReasoning ? "" : undefined) : text
  // A model switch can keep the same metadata key. Only replay details alongside a configured scalar field
  // when the provider explicitly accepts them; opaque values still follow the model field.
  const replaysStructured = configuredField === undefined || configuredField === "reasoning_details"
  const result = {
    role: "assistant" as const,
    content: (() => {
      if (content.some((part) => part.cache_control !== undefined)) return content
      if (content.length === 0 && toolCalls.length > 0) return options.requireAssistantContent ? "" : null
      return content.map((part) => part.text).join("")
    })(),
    ...(toolCalls.length > 0 ? { tool_calls: toolCalls } : {}),
    ...(details !== undefined && (replaysStructured || options.replayReasoningDetails)
      ? { reasoning_details: details }
      : {}),
    ...(opaque !== undefined && replaysStructured ? { reasoning_opaque: opaque } : {}),
  }
  // `reasoning_details` is the structured list itself, so scalar text must not be written over it.
  if (field === undefined || reasoningText === undefined || field === "reasoning_details") return result
  return { ...result, [field]: reasoningText }
})

const lowerToolMessages = Effect.fnUntraced(function* (message: ToolMessage, options: LoweringOptions) {
  const messages: OpenAIChatMessage[] = []
  const attachments: OpenAIChatUserContent[] = []
  for (const part of message.content) {
    if (part.result.type !== "content") {
      messages.push(
        toolMessage(
          options.toolCallID?.(part.id) ?? part.id,
          ProviderShared.toolResultText(part),
          options.cacheControl?.(part.cache),
        ),
      )
      continue
    }
    const content: ReadonlyArray<Tool.Content> = part.result.value
    const text = content.filter((item) => item.type === "text").map((item) => item.text)
    messages.push(
      toolMessage(options.toolCallID?.(part.id) ?? part.id, text.join("\n"), options.cacheControl?.(part.cache)),
    )
    const files = content.filter((item) => item.type === "file")
    // Image, video, and audio parts have no wire filename field, so label hoisted attachments with their name;
    // PDFs already carry file.filename.
    const media = yield* Effect.forEach(files, (item) =>
      Effect.map(lowerMedia(ProviderShared.toolFileMedia(item), options), (lowered): OpenAIChatUserContent[] =>
        item.name && lowered.type !== "file" ? [{ type: "text", text: item.name }, lowered] : [lowered],
      ),
    )
    attachments.push(...media.flat())
  }
  return { messages, attachments }
})

const userParts = (content: string | ReadonlyArray<OpenAIChatUserContent>): ReadonlyArray<OpenAIChatUserContent> =>
  typeof content === "string" ? [{ type: "text", text: content }] : content

// Chat cache breakpoints belong on text content parts, not on the message itself.
const toolMessage = (toolCallID: string, text: string, cacheControl: OpenAIChatCacheControl | undefined) => ({
  role: "tool" as const,
  tool_call_id: toolCallID,
  content: cacheControl === undefined ? text : [{ type: "text" as const, text, cache_control: cacheControl }],
})

const lowerMessage = Effect.fnUntraced(function* (
  message: UserMessage | AssistantMessage,
  reasoningField: string | undefined,
  requireReasoning: boolean,
  options: MessageLoweringOptions,
) {
  if (message.role === "user") return [yield* lowerUserMessage(message, options)]
  const lowered = yield* lowerAssistantMessage(message, reasoningField, requireReasoning, options)
  return [options.assistant?.(message, lowered) ?? lowered]
})

const lowerMessages = Effect.fnUntraced(function* (
  request: LLMRequest,
  options: Omit<MessageLoweringOptions, "metadataKey">,
) {
  const system: OpenAIChatMessage[] =
    request.system.length === 0
      ? []
      : request.system.some((part) => part.cache !== undefined) && options.cacheControl !== undefined
        ? [
            {
              role: "system",
              content: request.system.map((part) => ({
                type: "text",
                text: part.text,
                cache_control: options.cacheControl?.(part.cache),
              })),
            },
          ]
        : [{ role: "system", content: ProviderShared.joinText(request.system) }]
  const messages = [...system]
  const modelID = request.model.id.toLowerCase()
  const requireReasoning =
    request.model.compatibility?.requireReasoning ??
    (request.model.compatibility?.reasoningField !== undefined ||
      request.model.provider === "deepseek" ||
      request.model.api.baseURL?.toLowerCase().includes("deepseek.com") ||
      modelID.includes("deepseek"))
  const reasoningField = request.model.compatibility?.reasoningField
  const mistral = ["mistral", "devstral", "codestral", "pixtral", "mixtral"].some((family) => modelID.includes(family))
  const nativeMidTurnSystem = request.model.capabilities?.systemUpdates === true
  const lowering = {
    ...options,
    metadataKey: request.model.api.metadataKey ?? request.model.provider,
    requireAssistantContent: request.model.compatibility?.requireAssistantContent,
    toolCallID: (id: string) => {
      if (mistral)
        return id
          .replace(/[^a-zA-Z0-9]/g, "")
          .slice(0, 9)
          .padEnd(9, "0")
      if (modelID.includes("claude")) return id.replace(/[^a-zA-Z0-9_-]/g, "_")
      if (request.model.provider === "openai" || request.model.provider === "azure" || modelID.startsWith("openai/"))
        return id.slice(0, 40)
      return id
    },
  }
  const requireAssistantAfterTool = request.model.compatibility?.requireAssistantAfterTool ?? mistral
  const bridgeTools = () => {
    if (requireAssistantAfterTool && messages.at(-1)?.role === "tool")
      messages.push({ role: "assistant", content: "Done." })
  }
  // Templates that need an assistant turn after a tool (Mistral's) also reject two user messages in a row, which a
  // turn that failed before answering leaves behind, so those merge.
  const pushUser = (next: OpenAIChatMessage) => {
    const previous = messages.at(-1)
    if (!requireAssistantAfterTool || previous?.role !== "user" || next.role !== "user") return void messages.push(next)
    messages[messages.length - 1] = {
      role: "user",
      content:
        typeof previous.content === "string" && typeof next.content === "string"
          ? `${previous.content}\n${next.content}`
          : [...userParts(previous.content), ...userParts(next.content)],
    }
  }
  const pendingAttachments: OpenAIChatUserContent[] = []
  const pendingToolCalls = new Set<string>()
  const pendingSystemUpdates: OpenAIChatMessage[] = []
  const flushAttachments = () => {
    if (pendingAttachments.length === 0) return
    bridgeTools()
    messages.push({ role: "user", content: pendingAttachments.splice(0) })
  }
  const flushSystemUpdates = () => {
    if (pendingSystemUpdates.length === 0) return
    flushAttachments()
    bridgeTools()
    messages.push(...pendingSystemUpdates.splice(0))
  }
  for (const message of request.messages) {
    if (message.role !== "tool" && message.role !== "system") {
      pendingToolCalls.clear()
      flushSystemUpdates()
    }
    if (message.role === "user") bridgeTools()
    if (message.role === "system") {
      if (nativeMidTurnSystem) {
        const parts = yield* ProviderShared.systemUpdateText("OpenAI Chat", message)
        const lowered: OpenAIChatMessage =
          parts.some((part) => part.cache !== undefined) && options.cacheControl !== undefined
            ? {
                role: "system",
                content: parts.map((part) => ({
                  type: "text",
                  text: part.text,
                  cache_control: options.cacheControl?.(part.cache),
                })),
              }
            : { role: "system", content: ProviderShared.joinText(parts) }
        if (pendingToolCalls.size > 0) {
          pendingSystemUpdates.push(lowered)
        } else {
          flushAttachments()
          bridgeTools()
          messages.push(lowered)
        }
        continue
      }
      const part = yield* ProviderShared.wrappedSystemUpdate("OpenAI Chat", message)
      const cacheControl = options.cacheControl?.(part.cache)
      // Sent as a user message, the update needs the same bridge after a tool result as a prompt.
      bridgeTools()
      if (pendingAttachments.length > 0) {
        messages.push({
          role: "user",
          content: [...pendingAttachments.splice(0), { type: "text", text: part.text, cache_control: cacheControl }],
        })
        continue
      }
      const previous = messages.at(-1)
      if (previous?.role === "user" && typeof previous.content === "string")
        messages[messages.length - 1] = cacheControl
          ? {
              role: "user",
              content: [
                { type: "text", text: previous.content },
                { type: "text", text: part.text, cache_control: cacheControl },
              ],
            }
          : { role: "user", content: `${previous.content}\n${part.text}` }
      else if (previous?.role === "user" && Array.isArray(previous.content))
        messages[messages.length - 1] = {
          role: "user",
          content: [...previous.content, { type: "text", text: part.text, cache_control: cacheControl }],
        }
      else
        messages.push(
          cacheControl
            ? {
                role: "user",
                content: [{ type: "text", text: part.text, cache_control: cacheControl }],
              }
            : { role: "user", content: part.text },
        )
      continue
    }
    if (
      message.role === "assistant" &&
      message.content.every((part) => part.type === "reasoning" || (part.type === "text" && part.text.trim() === ""))
    )
      continue
    if (message.role === "tool") {
      const lowered = yield* lowerToolMessages(message, lowering)
      messages.push(...lowered.messages)
      pendingAttachments.push(...lowered.attachments)
      for (const part of message.content) {
        if (part.type === "tool-result") pendingToolCalls.delete(part.id)
      }
      if (pendingToolCalls.size === 0) flushSystemUpdates()
      continue
    }
    flushAttachments()
    if (message.role === "assistant") {
      for (const part of message.content) {
        if (part.type === "tool-call") pendingToolCalls.add(part.id)
      }
    }
    for (const lowered of yield* lowerMessage(message, reasoningField, requireReasoning, lowering)) pushUser(lowered)
  }
  flushSystemUpdates()
  flushAttachments()
  return messages
})

// Anthropic via LiteLLM and Amazon Bedrock require `tools` to be present
// whenever the conversation history contains tool calls/results. Send an
// explicit empty array when we have history but no active tools.
const hasToolHistory = (messages: ReadonlyArray<LLMRequest["messages"][number]>) => {
  for (const message of messages) {
    if (message.role === "tool") return true
    if (message.role === "assistant" && message.content.some((part) => part.type === "tool-call")) return true
  }
  return false
}

// Fallback `max_tokens` vs `max_completion_tokens` from provider/baseURL when
// explicit `compatibility.maxTokensField` is not set (for custom or compatible
// routes; built-in providers set `compatibility.maxTokensField` directly).
const detectMaxTokensField = (
  provider: string,
  baseURL: string | undefined,
): "max_tokens" | "max_completion_tokens" => {
  const p = provider.toLowerCase()
  const url = (baseURL ?? "").toLowerCase()
  if (
    p === "deepseek" ||
    url.includes("deepseek.com") ||
    p === "moonshotai" ||
    url.includes("api.moonshot.ai") ||
    p === "togetherai" ||
    url.includes("api.together.") ||
    p === "zai" ||
    p === "zai-coding-plan" ||
    p === "zhipuai" ||
    p === "zhipuai-coding-plan" ||
    url.includes("api.z.ai") ||
    url.includes("open.bigmodel.cn") ||
    p === "nvidia" ||
    url.includes("integrate.api.nvidia.com") ||
    p === "cerebras" ||
    url.includes("cerebras.ai") ||
    url.includes("llm.chutes.ai") ||
    p === "chutes" ||
    p === "cloudflare-ai-gateway" ||
    url.includes("gateway.ai.cloudflare.com") ||
    p === "cloudflare-workers-ai" ||
    url.includes("api.cloudflare.com")
  )
    return "max_tokens"
  return "max_completion_tokens"
}

// `store` defaults to false on OpenAI and Azure, but org-level logging can still
// store requests that omit it, so send an explicit `store: false` there. Strict
// OpenAI-style APIs reject the field with a 400, so omit it everywhere else.
const detectSupportsStore = (provider: string, baseURL: string | undefined): boolean => {
  const p = provider.toLowerCase()
  const url = (baseURL ?? "").toLowerCase()
  return (
    p === "openai" ||
    p === "azure" ||
    url.includes("api.openai.com") ||
    url.includes(".openai.azure.com") ||
    url.includes(".cognitiveservices.azure.com") ||
    url.includes(".services.ai.azure.com")
  )
}

const detectSupportsStrictMode = (provider: string, baseURL: string | undefined): boolean => {
  const p = provider.toLowerCase()
  const url = (baseURL ?? "").toLowerCase()
  const isMoonshot = p === "moonshotai" || p === "moonshotai-cn" || url.includes("api.moonshot.")
  const isTogether = p === "togetherai" || p === "together" || url.includes("api.together.")
  const isCloudflareAiGateway = p === "cloudflare-ai-gateway" || url.includes("gateway.ai.cloudflare.com")
  const isNvidia = p === "nvidia" || url.includes("integrate.api.nvidia.com")
  return !isMoonshot && !isTogether && !isCloudflareAiGateway && !isNvidia
}

const detectZaiToolStream = (provider: string, baseURL: string | undefined, modelID: string): boolean => {
  const p = provider.toLowerCase()
  const url = (baseURL ?? "").toLowerCase()
  const isZai =
    p === "zai" ||
    p === "zai-coding-plan" ||
    p === "zhipuai" ||
    p === "zhipuai-coding-plan" ||
    url.includes("api.z.ai") ||
    url.includes("open.bigmodel.cn")
  if (!isZai) return false
  const id = modelID.toLowerCase()
  if (id === "glm-4.5" || id === "glm-4.5-air" || id === "glm-4.5-flash" || id === "glm-4.5v") return false
  return true
}

// DeepSeek serving lanes describe tool calls with DSML markup, and a
// misconfigured or saturated text→tool-call conversion leaks that markup into
// `content` instead of structured tool calls (anomalyco/opencode#50206).
// Recovery is enabled for DeepSeek families while tools are declared; other
// lanes opt in through `compatibility.dsmlRecovery`.
const detectDSMLRecovery = (provider: string, baseURL: string | undefined, modelID: string): boolean =>
  provider === "deepseek" ||
  (baseURL ?? "").toLowerCase().includes("deepseek") ||
  modelID.toLowerCase().includes("deepseek")

/** The typed OpenAI options: `lowerOptions` maps some, and drops Responses-only ones like `reasoningSummary` and `include`. */
export const nativeKeys = [
  ...Object.keys(OpenResponsesOptions.Options.fields),
  "contextManagement",
  "reasoningMode",
  "reasoningContext",
]

const lowerOptions = (request: LLMRequest, supportsStore: boolean, hasActiveTools: boolean) => {
  const options = OpenResponsesOptions.resolve(request)
  // OpenAI rejects `parallel_tool_calls` unless tools are present.
  const parallelToolCalls = hasActiveTools ? resolveParallelToolCalls(request, options) : undefined
  // Default off: strict providers 400 on unknown body fields, so only send
  // the key where compatibility explicitly allows it. Header-based affinity
  // (x-session-affinity, x-grok-conv-id, ...) is unaffected.
  const cacheKey =
    (ProviderShared.acceptsAffinity(request.model) ?? false) ? ProviderShared.promptCacheKey(request) : undefined
  return {
    ...(supportsStore ? { store: options.store ?? false } : {}),
    ...(cacheKey ? { prompt_cache_key: cacheKey } : {}),
    // Inline markers carry the lifetime when the policy places them.
    ...(placesMarkers(request) ? {} : Cache.openAIRequestTTL(requestTTL(request))),
    ...(options.reasoningEffort ? { reasoning_effort: options.reasoningEffort } : {}),
    ...(options.textVerbosity ? { verbosity: options.textVerbosity } : {}),
    ...(options.serviceTier ? { service_tier: options.serviceTier } : {}),
    ...(parallelToolCalls !== undefined ? { parallel_tool_calls: parallelToolCalls } : {}),
    ...(options.metadata ? { metadata: options.metadata } : {}),
    ...(options.safetyIdentifier ? { safety_identifier: options.safetyIdentifier } : {}),
  }
}

/** Expects tool namespaces already flattened, as `protocol.body.from` passes it; otherwise run `ProviderShared.flattenRequest` first. */
export const fromRequest = Effect.fn("OpenAIChat.fromRequest")(function* (
  request: LLMRequest,
  options: LoweringOptions = {},
): Effect.fn.Return<OpenAIChatBody, AIError> {
  // `fromRequest` returns the provider body only. Endpoint, auth, framing,
  // and HTTP execution are composed by the text runtime.
  const reasoningField = request.model.compatibility?.reasoningField
  if (reasoningField && RESERVED_REASONING_FIELDS.has(reasoningField))
    return yield* ProviderShared.invalidRequest(
      `OpenAI Chat reasoning field conflicts with reserved field ${reasoningField}`,
    )
  const definitions = ProviderShared.flattenTools(request.tools)
  const provider = request.model.provider
  const baseURL = request.model.api.baseURL
  const detectedMaxTokensField = detectMaxTokensField(provider, baseURL)
  const maxTokensField = request.model.compatibility?.maxTokensField ?? detectedMaxTokensField
  const supportsStore = request.model.capabilities?.store ?? detectSupportsStore(provider, baseURL)
  const supportsStrictMode = request.model.capabilities?.tools?.strict ?? detectSupportsStrictMode(provider, baseURL)
  const zaiToolStream =
    request.model.compatibility?.zaiToolStream ?? detectZaiToolStream(provider, baseURL, request.model.id)
  const hasHistory = hasToolHistory(request.messages)
  const hasActiveTools = definitions.length > 0
  const custom = OpenAIFreeform.tools(request)
  const lowering = { ...options, cacheControl: options.cacheControl ?? declaredCacheControl(request), custom }
  return {
    model: request.model.id,
    messages: yield* lowerMessages(request, lowering),
    tools:
      definitions.length === 0
        ? hasHistory
          ? []
          : undefined
        : definitions.map((tool) => lowerTool(tool, lowering, supportsStrictMode, custom.get(tool.name))),
    tool_choice: hasActiveTools && request.toolChoice ? lowerToolChoice(request.toolChoice, custom) : undefined,
    stream: true as const,
    ...((request.model.capabilities?.streamUsage ?? true) ? { stream_options: { include_usage: true } } : {}),
    ...(zaiToolStream && hasActiveTools ? { tool_stream: true } : {}),
    ...(maxTokensField === "max_completion_tokens"
      ? { max_completion_tokens: request.maxTokens }
      : { max_tokens: request.maxTokens }),
    temperature: request.temperature,
    top_p: request.topP,
    frequency_penalty: request.frequencyPenalty,
    presence_penalty: request.presencePenalty,
    seed: request.seed,
    stop: request.stop,
    ...lowerOptions(request, supportsStore, hasActiveTools),
  }
})

// Provider wrappers that pass their own marker writer keep it; otherwise a model that takes markers adds one.
const declaredCacheControl = (request: LLMRequest) =>
  explicitCache(request) === undefined ? undefined : Cache.cacheControl()

// =============================================================================
// Stream Parsing
// =============================================================================
// Streaming parsers are small state machines: every event returns a new state
// plus the common `StreamEvent`s produced by that event. Tool calls are accumulated
// because OpenAI streams JSON arguments across multiple deltas.
const mapFinishReason = Effect.fnUntraced(function* (event: OpenAIChatEvent, reason: string) {
  switch (reason) {
    case "error":
      return yield* new AIError({
        reason: new AIError.Provider({
          message: "Provider reported an error (finish_reason: error)",
          body: ProviderShared.encodeJson(event),
          code: reportedCode(ProviderShared.encodeJson(event), undefined),
          problem: "unknown",
        }),
      })
    case "network_error":
      return yield* new AIError({
        reason: new AIError.Provider({
          message: "Provider reported a network error (finish_reason: network_error)",
          body: ProviderShared.encodeJson(event),
          code: reportedCode(ProviderShared.encodeJson(event), undefined),
          problem: "internal",
        }),
      })
    case "stop":
    case "end":
      return "stop" as const
    case "length":
    // Z.AI stops with this when the prompt plus the generated output fill the context window.
    case "model_context_window_exceeded":
      return "length" as const
    case "content_filter":
    // Z.AI ends a response its safety review blocked with "sensitive".
    case "sensitive":
      return "content-filter" as const
    case "function_call":
    case "tool_calls":
      return "tool-calls" as const
    default:
      return "unknown" as const
  }
})

// OpenAI Chat reports `prompt_tokens` (inclusive total) with a
// cached-read and cache-write subsets, and `completion_tokens` (inclusive
// total) with a `reasoning_tokens` subset. We pass the inclusive totals
// through and derive the non-cached breakdown so the `AI.Usage` contract is
// satisfied on both sides.
// Providers differ on cache-hit location: OpenAI uses
// `prompt_tokens_details.cached_tokens`, DeepSeek uses
// `prompt_cache_hit_tokens`, Zai uses top-level `cached_tokens`, and
// DigitalOcean uses top-level `cache_read_input_tokens` / `cache_created_input_tokens`.
const mapUsage = (usage: OpenAIChatEvent["usage"], metadataKey: string, frame: OpenAIChatEvent): Usage | undefined => {
  if (!usage) return undefined
  const input = usage.prompt_tokens ?? undefined
  const completion = usage.completion_tokens ?? undefined
  const cached =
    usage.prompt_tokens_details?.cached_tokens ??
    usage.prompt_cache_hit_tokens ??
    usage.cached_tokens ??
    usage.cache_read_input_tokens ??
    undefined
  const cacheWrite = usage.prompt_tokens_details?.cache_write_tokens ?? usage.cache_created_input_tokens ?? undefined
  const reasoning = usage.completion_tokens_details?.reasoning_tokens ?? usage.reasoning_tokens ?? undefined
  // Copilot's Gemini counts reasoning beside `completion_tokens` rather than inside it; the total tells which.
  const output =
    completion !== undefined &&
    reasoning !== undefined &&
    usage.total_tokens === ProviderShared.sumTokens(input, completion, reasoning)
      ? completion + reasoning
      : completion
  const nonCached = ProviderShared.subtractTokens(input, ProviderShared.sumTokens(cached, cacheWrite))
  return new Usage({
    inputTokens: input,
    outputTokens: output,
    nonCachedInputTokens: nonCached,
    cacheReadInputTokens: cached,
    cacheWriteInputTokens: cacheWrite,
    reasoningTokens: reasoning,
    totalTokens: ProviderShared.totalTokens(input, output, usage.total_tokens ?? undefined),
    ...ProviderShared.reportedBilling(usage, frame),
    native: { [metadataKey]: usage },
  })
}

const toolIndexByID = (
  tools: ParserState["tools"],
  pendingTools: ParserState["pendingTools"],
  id: string | undefined,
) => {
  if (!id) return undefined
  for (const key in tools) if (tools[key]?.id === id) return Number(key)
  for (const key in pendingTools) if (pendingTools[key]?.id === id) return Number(key)
  return undefined
}

const reasoningDelta = (
  delta: Schema.Schema.Type<typeof OpenAIChatDelta> | null | undefined,
  configuredField?: string,
) => {
  if (!delta) return undefined
  if (configuredField !== undefined && typeof delta[configuredField] === "string" && delta[configuredField].length > 0)
    return { field: configuredField, text: delta[configuredField] }
  if (typeof delta.reasoning_content === "string" && delta.reasoning_content.length > 0)
    return { field: "reasoning_content", text: delta.reasoning_content }
  if (typeof delta.reasoning === "string" && delta.reasoning.length > 0)
    return { field: "reasoning", text: delta.reasoning }
  if (typeof delta.reasoning_text === "string" && delta.reasoning_text.length > 0)
    return { field: "reasoning_text", text: delta.reasoning_text }
  return undefined
}

const detailText = (details: ReadonlyArray<ReasoningDetail>, hideKimiSummary: boolean) => {
  const text = details.flatMap((detail) => {
    if (detail.type === "reasoning.text") return detail.text ? [detail.text] : []
    if (detail.type === "reasoning.summary") return detail.summary ? [detail.summary] : []
    // Kimi streams the full thinking through `reasoning_content` and a separate
    // summary through details; show the summary only when nothing else does.
    if (detail.type === "summary") return detail.summary && !hideKimiSummary ? [detail.summary] : []
    return []
  })
  if (text.length > 0) return text.join("")
}

const appendReasoningDetails = (result: Array<ReasoningDetail>, details: ReadonlyArray<ReasoningDetail>) => {
  for (const detail of details) {
    const previous = result.at(-1)
    const merged = previous === undefined ? undefined : mergeReasoningDetails(previous, detail)
    if (merged === undefined) {
      result.push(detail)
      continue
    }
    result[result.length - 1] = merged
  }
}

// Consecutive text or summary deltas of the same kind accumulate into one
// entry; encrypted entries are opaque and never merge.
const mergeReasoningDetails = (previous: ReasoningDetail, detail: ReasoningDetail): ReasoningDetail | undefined => {
  if (conflictingReasoningDetails(previous, detail)) return undefined
  if (previous.type === "reasoning.text" && detail.type === "reasoning.text")
    return {
      ...previous,
      ...detail,
      text: `${previous.text ?? ""}${detail.text ?? ""}`,
      ...mergeDetailIdentity(previous, detail),
    }
  if (previous.type === "reasoning.summary" && detail.type === "reasoning.summary")
    return {
      ...previous,
      ...detail,
      summary: `${previous.summary ?? ""}${detail.summary ?? ""}`,
      ...mergeDetailIdentity(previous, detail),
    }
  if (previous.type === "summary" && detail.type === "summary")
    return { ...previous, ...detail, summary: previous.summary + detail.summary }
}

type DetailIdentity = {
  readonly id?: string | null
  readonly index?: number
  readonly format?: string
  readonly signature?: string | null
}

// The first non-empty signature and format win; a later delta may carry the
// signature for text that streamed earlier.
const mergeDetailIdentity = (previous: DetailIdentity, current: DetailIdentity) => {
  const signature = mergeDetailValue(previous.signature, current.signature)
  const format = mergeDetailValue(previous.format, current.format)
  return {
    ...(signature === undefined ? {} : { signature }),
    ...(format === undefined ? {} : { format }),
  }
}

const mergeDetailValue = <T>(previous: T | undefined, current: T | undefined) =>
  previous || current || (previous !== undefined ? previous : current)

const conflictingReasoningDetails = (previous: DetailIdentity, current: DetailIdentity) =>
  conflictingDetailValue(previous.id, current.id) ||
  conflictingDetailValue(previous.index, current.index) ||
  conflictingDetailValue(previous.format, current.format) ||
  (Boolean(previous.signature) && Boolean(current.signature) && previous.signature !== current.signature)

const conflictingDetailValue = (previous: unknown, current: unknown) =>
  previous !== undefined && previous !== null && current !== undefined && current !== null && previous !== current

const reasoningMetadata = (
  metadataKey: string,
  field: ParserState["reasoningField"],
  details?: ReadonlyArray<ReasoningDetail>,
  opaque?: string,
) => ({
  [metadataKey]: {
    ...(field ? { reasoningField: field } : {}),
    ...(details ? { reasoningDetails: details } : {}),
    ...(opaque ? { reasoningOpaque: opaque } : {}),
  },
})

const step = (state: ParserState, event: OpenAIChatEvent) =>
  Effect.gen(function* () {
    const error = event.error
    if (error != null) {
      const body = ProviderShared.encodeJson(event)
      const code = typeof error === "string" ? undefined : error.code
      return yield* new AIError({
        reason: classifyProviderFailure({
          message: typeof error === "string" ? error : (error.message ?? "OpenAI Chat stream error"),
          status: typeof code === "number" && Number.isInteger(code) && code >= 100 && code <= 599 ? code : undefined,
          rawBody: body,
        }),
      })
    }
    const events: StreamEvent[] = []
    const choice = event.choices?.[0]
    // Moonshot (and a few other OpenAI-compatible providers) attach usage to
    // `choice.usage` instead of the top-level `usage` field.
    const usage =
      mapUsage(event.usage, state.metadataKey, event) ??
      mapUsage(choice?.usage, state.metadataKey, event) ??
      state.usage
    const rawFinishReason = choice?.finish_reason
    const finish = rawFinishReason
      ? {
          reason: yield* mapFinishReason(event, rawFinishReason),
          raw: choice?.native_finish_reason ?? rawFinishReason,
          ...(rawFinishReason === "content_filter"
            ? {
                detail: ProviderShared.contentFilterCategory(
                  choice?.delta?.copilot_annotations,
                  choice?.content_filter_results,
                ),
              }
            : {}),
        }
      : state.finish
    const delta = choice?.delta
    const toolDeltas = delta?.tool_calls ?? []
    let tools = state.tools
    let pendingTools = state.pendingTools
    let customCalls = state.customCalls
    let latestToolIndex = state.latestToolIndex
    let nextToolIndex = state.nextToolIndex
    let toolIndexAliases = state.toolIndexAliases

    let lifecycle = state.lifecycle
    let recovery = state.recovery

    const reasoning = reasoningDelta(delta, state.reasoningField)
    if (
      state.finish !== undefined &&
      toolDeltas.some(
        (tool) =>
          Boolean(tool.id) ||
          Boolean(tool.function?.name) ||
          Boolean(tool.function?.arguments) ||
          Boolean(tool.custom?.input),
      )
    )
      return yield* ProviderShared.eventError(
        ADAPTER,
        "OpenAI Chat received content after the finish reason",
        ProviderShared.encodeJson(event),
      )

    const reasoningField = state.reasoningField ?? reasoning?.field
    const reasoningTextObserved = state.reasoningTextObserved || reasoning !== undefined
    const detailDelta = Array.isArray(delta?.reasoning_details)
      ? knownReasoningDetails(delta.reasoning_details)
      : undefined
    let reasoningDetails = state.reasoningDetails
    if (detailDelta !== undefined) {
      reasoningDetails = [...state.reasoningDetails]
      appendReasoningDetails(reasoningDetails, detailDelta)
    }
    const reasoningDetailsObserved = state.reasoningDetailsObserved || detailDelta !== undefined
    const reasoningOpaque = delta?.reasoning_opaque || state.reasoningOpaque
    const text = detailDelta?.length
      ? (detailText(detailDelta, reasoningTextObserved) ?? reasoning?.text)
      : reasoning?.text
    if (text !== undefined)
      lifecycle = Lifecycle.reasoningDelta(
        lifecycle,
        events,
        "reasoning-0",
        text,
        reasoningMetadata(state.metadataKey, reasoningField),
      )
    else if (
      (reasoningDetailsObserved || reasoningOpaque !== undefined) &&
      !lifecycle.reasoning.has("reasoning-0") &&
      (Boolean(delta?.content) || Boolean(delta?.refusal) || toolDeltas.length > 0)
    )
      lifecycle = Lifecycle.reasoningStart(
        lifecycle,
        events,
        "reasoning-0",
        reasoningMetadata(state.metadataKey, reasoningField),
      )
    const reasoningEmitted = state.reasoningEmitted || lifecycle.reasoning.has("reasoning-0")

    // Reasoning is one response-wide channel: it stays open alongside text and
    // refusal output so late reasoning deltas and details join the same block,
    // and `finishEvents` closes it once with the complete metadata.
    if (delta?.content) {
      if (recovery === undefined) {
        lifecycle = Lifecycle.textDelta(lifecycle, events, "text-0", delta.content)
      } else {
        // DSML recovery withholds and parses tool-call markup that a serving
        // lane leaked into the text channel, emitting tool-call events instead.
        const [next, leaked] = DSML.push(recovery, delta.content)
        recovery = next
        if (leaked.text) lifecycle = Lifecycle.textDelta(lifecycle, events, "text-0", leaked.text)
        if (leaked.events.length > 0) {
          lifecycle = Lifecycle.start(lifecycle)
          events.push(...leaked.events)
        }
      }
    }

    if (delta?.refusal) lifecycle = Lifecycle.refused(Lifecycle.textDelta(lifecycle, events, "text-0", delta.refusal))

    // Compatible providers may omit indexes. Prefer durable identity, then use
    // batch position for parallel deltas or the latest call for sparse chunks.
    // Some (Ollama) send every parallel call at the same `index`, each with a new `id`: that `index` then names the
    // newest call.
    for (const [position, tool] of toolDeltas.entries()) {
      const matched = toolIndexByID(tools, pendingTools, tool.id || undefined)
      const wire = tool.index == null ? undefined : (toolIndexAliases.get(tool.index) ?? tool.index)
      const occupant = wire === undefined ? undefined : (tools[wire] ?? pendingTools[wire])
      const reused = Boolean(tool.id && occupant?.id && occupant.id !== tool.id)
      const fallback = toolDeltas.length > 1 ? position : (latestToolIndex ?? position)
      const fallbackTool = tools[fallback] ?? pendingTools[fallback]
      const index =
        (reused ? (matched ?? nextToolIndex) : wire) ??
        matched ??
        (tool.id && fallbackTool?.id && fallbackTool.id !== tool.id ? nextToolIndex : fallback)
      if (reused && tool.index != null) toolIndexAliases = new Map([...toolIndexAliases, [tool.index, index]])
      const current = tools[index]
      const pending = pendingTools[index]
      const id = current?.id ?? pending?.id ?? (tool.id || undefined)
      const name = current?.name ?? pending?.name ?? (tool.function?.name || tool.custom?.name || undefined)
      // Custom calls stream raw text; re-encode it as JSON arguments for the call's field.
      const opening = Boolean(tool.custom) && !customCalls.has(index)
      if (opening) customCalls = new Set([...customCalls, index])
      const raw = tool.custom?.input ?? ""
      const fragment = tool.custom
        ? opening
          ? OpenAIFreeform.streamStart(state.custom.get(name ?? ""), raw)
          : OpenAIFreeform.streamDelta(raw)
        : (tool.function?.arguments ?? "")
      const text = `${pending?.input ?? ""}${fragment}`
      const extraContent = pending?.extraContent ?? decodeExtraContent(tool.extra_content)
      latestToolIndex = index
      nextToolIndex = Math.max(nextToolIndex, index + 1)
      if (!current && (!id || !name)) {
        pendingTools = {
          ...pendingTools,
          [index]: { id: id || undefined, name: name || undefined, input: text, extraContent },
        }
        continue
      }
      if (pending) {
        pendingTools = { ...pendingTools }
        delete pendingTools[index]
      }
      const result = ToolStream.appendOrStart(
        ADAPTER,
        tools,
        index,
        {
          id: id || undefined,
          name: name || undefined,
          text,
          native: extraContent && { [state.metadataKey]: { extraContent } },
        },
        "OpenAI Chat tool call delta is missing id or name",
      )
      if (ToolStream.isError(result))
        return yield* new AIError({
          reason: withContext(result.reason, {
            body: ProviderShared.encodeJson(event),
          }),
        })
      tools = result.tools
      if (result.events.length) lifecycle = Lifecycle.start(lifecycle)
      events.push(...result.events)
    }

    const finalizeTools = ProviderShared.canFinalizeTools(finish?.reason)
    if (finalizeTools && state.finish === undefined && Object.keys(pendingTools).length)
      return yield* ProviderShared.eventError(
        ADAPTER,
        "OpenAI Chat tool call delta is missing id or name",
        ProviderShared.encodeJson(event),
      )

    // Only normal stop / tool-calls finishes confirm pending tool calls.
    const finished =
      finalizeTools && state.finish === undefined && Object.keys(tools).length > 0
        ? yield* finishTools(state, tools, customCalls)
        : undefined

    return [
      {
        metadataKey: state.metadataKey,
        tools: finished?.tools ?? tools,
        custom: state.custom,
        customCalls,
        pendingTools,
        toolCallEvents: finished?.events ?? state.toolCallEvents,
        usage,
        finish: state.finish ?? finish,
        lifecycle,
        reasoningField,
        reasoningTextObserved,
        reasoningDetails,
        reasoningDetailsObserved,
        reasoningOpaque,
        reasoningEmitted,
        latestToolIndex,
        nextToolIndex,
        toolIndexAliases,
        requireFinishReason: state.requireFinishReason,
        recovery,
      },
      events,
    ] as const
  })

// Custom calls close their JSON fragment before every pending call finishes.
const finishTools = Effect.fnUntraced(function* (
  state: ParserState,
  tools: ParserState["tools"],
  customCalls: ReadonlySet<number>,
) {
  const closed = OpenAIFreeform.close(tools, customCalls, state.custom, state.metadataKey)
  const finished = yield* ToolStream.finishAll(ADAPTER, closed.tools)
  return { tools: finished.tools, events: [...closed.events, ...finished.events] }
})

export const finishEvents = Effect.fnUntraced(function* (state: ParserState) {
  if (state.finish === undefined && state.requireFinishReason)
    return yield* new AIError({
      reason: new AIError.Provider({
        message: "OpenAI Chat stream ended without finish_reason",
        problem: "incomplete-stream",
      }),
    })
  const events: StreamEvent[] = []
  const toolCallEvents =
    state.finish === undefined && Object.keys(state.tools).length > 0
      ? (yield* finishTools(state, state.tools, state.customCalls)).events
      : state.toolCallEvents
  // Recovered invokes flush at stream end: complete calls inside a truncated
  // block still execute, leftover markup noise is dropped, and the withheld
  // idle tail is ordinary text that gets published.
  const flushed = state.recovery === undefined ? undefined : DSML.flush(state.recovery)
  const recoveredEvents = flushed?.[1].events ?? []
  const hasToolCalls = toolCallEvents.length > 0 || (flushed?.[0].recovered ?? 0) > 0
  const finish = state.finish
    ? { ...state.finish, reason: state.finish.reason === "stop" && hasToolCalls ? "tool-calls" : state.finish.reason }
    : { reason: hasToolCalls ? ("tool-calls" as const) : ("stop" as const) }
  // Snapshot details at publish time so the emitted event never observes later
  // mutation of the accumulated `reasoningDetails` array.
  const metadata = reasoningMetadata(
    state.metadataKey,
    state.reasoningField,
    state.reasoningDetailsObserved ? [...state.reasoningDetails] : undefined,
    state.reasoningOpaque,
  )
  const started =
    (state.reasoningDetailsObserved || state.reasoningOpaque !== undefined) && !state.reasoningEmitted
      ? Lifecycle.reasoningStart(
          state.lifecycle,
          events,
          "reasoning-0",
          reasoningMetadata(state.metadataKey, state.reasoningField),
        )
      : state.lifecycle
  // Text withheld by recovery's tag-prefix holdback is published before the step closes.
  const text = flushed?.[1].text
  const published = text === undefined ? started : Lifecycle.textDelta(started, events, "text-0", text)
  const ended = Lifecycle.reasoningEnd(published, events, "reasoning-0", metadata)
  const lifecycle = toolCallEvents.length || recoveredEvents.length > 0 ? Lifecycle.start(ended) : ended
  events.push(...recoveredEvents, ...toolCallEvents)
  Lifecycle.finish(lifecycle, events, { ...finish, usage: state.usage })
  return events
})

// =============================================================================
// Protocol And OpenAI Route
// =============================================================================
/**
 * The OpenAI Chat protocol — request body construction and the
 * streaming-event state machine. Reused by every route that speaks OpenAI Chat
 * over HTTP+SSE: OpenAI, Azure, DeepSeek, TogetherAI, Cerebras, Baseten,
 * Fireworks, DeepInfra, and compatible hosts.
 */
export const protocol = Protocol.make({
  id: ADAPTER,
  body: {
    from: fromRequest,
  },
  nativeKeys,
  stream: {
    event: OpenAIChatStreamEvent,
    initial: (request) => ({
      metadataKey: request.model.api.metadataKey ?? request.model.provider,
      tools: ToolStream.empty<number>(),
      custom: OpenAIFreeform.tools(request),
      customCalls: new Set<number>(),
      pendingTools: {},
      toolCallEvents: [],
      lifecycle: Lifecycle.initial(),
      reasoningField: request.model.compatibility?.reasoningField,
      reasoningTextObserved: false,
      reasoningDetails: [],
      reasoningDetailsObserved: false,
      reasoningEmitted: false,
      nextToolIndex: 0,
      toolIndexAliases: new Map(),
      requireFinishReason: request.model.compatibility?.requireFinishReason ?? true,
      recovery:
        request.tools.length > 0 &&
        (request.model.compatibility?.dsmlRecovery ??
          detectDSMLRecovery(request.model.provider, request.model.api.baseURL, request.model.id))
          ? DSML.initial()
          : undefined,
    }),
    step: (state: ParserState, event) => (event === DONE ? Effect.succeed([state, []] as const) : step(state, event)),
    terminal: (event) => event === DONE,
    onHalt: finishEvents,
  },
})

export const framing = Framing.sseWithDone
export const httpTransport = HttpTransport.sseJson.with<OpenAIChatBody>().with({ framing })

/** The Chat Completions API, which any host binds with its own base URL and auth. */
export const api = Api.http({
  name: "chat-completions",
  kind: "language",
  protocol,
  path: PATH,
  transport: httpTransport,
})

export * as OpenAIChat from "./openai-chat.js"
