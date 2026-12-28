import { Buffer } from "node:buffer"
import { Effect, Option, Schema, SchemaGetter } from "effect"
import { Tool } from "@opencode/schema/tool"
import { Api } from "../api.js"
import { httpApi } from "../api-internal.js"
import type { EndpointInput } from "../route/endpoint.js"
import { Framing } from "../route/framing.js"
import { Protocol } from "../route/protocol.js"
import { Headers } from "effect/http"
import { HttpTransport } from "../route/transport/http.js"
import {
  AIError,
  CacheTTL,
  type LLMRequest,
  StreamEvent,
  mergeJsonRecords,
  Usage,
  type CacheHint,
  type FinishDetails,
  type FinishReason,
  type MediaPart,
  type NativeMetadata,
  type NativeOptions,
  type ToolCall,
  type ToolCallPart,
  type ToolDefinition,
  type ToolChanges,
  type ToolResultPart,
} from "../schema/index.js"
import { JsonObject, knownString, optionalNull, ProviderShared, withUntypedFrames } from "./shared.js"
import { classifyProviderFailure } from "../provider-error.js"
import { effortUpdate, resolveEffortUpdates } from "../effort-updates.js"
import { addsTools, toolsUpdate, type ToolUpdateEncoding } from "../tool-updates.js"
import * as Cache from "./utils/cache.js"
import {
  claudeVersion,
  defaultClaudeEffort,
  supportsThinkingBlockBinding,
  THINKING_BINDING_BETA,
  THINKING_TITLES_BETA,
  THINKING_UPDATES_BETA,
} from "./utils/claude-model.js"
import { Lifecycle } from "./utils/lifecycle.js"
import { ToolStream } from "./utils/tool-stream.js"

const ADAPTER = "anthropic-messages"
export const DEFAULT_BASE_URL = "https://api.anthropic.com/v1"
export const PATH = "/messages"
export const DEFAULT_MAX_TOKENS = 32_000
const MIN_THINKING_BUDGET = 1_024

const SSE_EVENTS = new Set([
  "message",
  "message_start",
  "message_delta",
  "message_stop",
  "content_block_start",
  "content_block_delta",
  "content_block_stop",
  "ping",
  "error",
])
export const framing = Framing.sseEvents(SSE_EVENTS)

export type ThinkingInput = typeof Thinking.Encoded
/** Caller-facing provider options; unknown keys are accepted and ignored. `Options.Type` is the wire-ready form. */
export type OptionsInput = NativeOptions & typeof Options.Encoded
export type NativeOptionsInput = OptionsInput

export const ContextManagement = Schema.Struct({
  edits: Schema.Array(
    Schema.Struct({
      type: Schema.Literal("compact_20260112"),
      trigger: Schema.optional(
        Schema.Struct({
          type: Schema.Literal("input_tokens"),
          value: Schema.Int.check(Schema.isGreaterThanOrEqualTo(50000)),
        }),
      ),
      pauseAfterCompaction: Schema.optional(Schema.Boolean),
      instructions: Schema.optional(Schema.String),
    }),
  ),
})
export type ContextManagement = typeof ContextManagement.Type

// =============================================================================
// Request Body
// =============================================================================
const AnthropicCacheControl = Schema.Struct({
  type: Schema.tag("ephemeral"),
  ttl: Schema.optional(CacheTTL),
})
const AnthropicServiceTier = knownString<"auto" | "standard_only">()
const AnthropicSpeed = knownString<"fast" | "standard">()

type AnthropicCacheControl = typeof AnthropicCacheControl.Type

type AnthropicTextBlock = {
  readonly type: "text"
  readonly text: string
  readonly cache_control?: AnthropicCacheControl
}

// SDK: Base64ImageSource:201 {type:"base64", media_type:"image/jpeg"|... , data}, URLImageSource:3817 {type:"url", url}, FileImageSource:2350 {type:"file", file_id}
// SDK: ImageBlockParam:2356 {source: Base64|URL|File, cache_control, transformations:2381 {oversized_image?}}
type AnthropicImageSource =
  | { readonly type: "base64"; readonly media_type: string; readonly data: string }
  | { readonly type: "url"; readonly url: string }
  | { readonly type: "file"; readonly file_id: string }
const AnthropicImageTransformations = Schema.Struct({
  oversized_image: Schema.optional(Schema.Literals(["downsize", "error"])),
})

type AnthropicImageBlock = {
  readonly type: "image"
  readonly source: AnthropicImageSource
  readonly cache_control?: AnthropicCacheControl
  readonly transformations?: typeof AnthropicImageTransformations.Type
}

type AnthropicVideoBlock = {
  readonly type: "video"
  readonly source: AnthropicImageSource
  readonly cache_control?: AnthropicCacheControl
}

// SDK: Base64PDFSource:209 {type:"base64", media_type:"application/pdf", data}, PlainTextSource:2716 {type:"text", media_type:"text/plain", data},
// SDK: URLPDFSource:3823 {type:"url", url}, FileDocumentSource:2344 {type:"file", file_id}, ContentBlockSource:2266 {type:"content", content}
// SDK: DocumentBlockParam:2297 {source: 5-way union, cache_control, citations, context, title}
type AnthropicDocumentBlock = {
  readonly type: "document"
  readonly source:
    | { readonly type: "base64"; readonly media_type: "application/pdf"; readonly data: string }
    | { readonly type: "text"; readonly media_type: "text/plain"; readonly data: string }
    | { readonly type: "url"; readonly url: string }
    | { readonly type: "file"; readonly file_id: string }
  readonly cache_control?: AnthropicCacheControl
  readonly title?: string
  readonly context?: string
  readonly citations?: { readonly enabled: boolean }
}

type AnthropicToolUseBlock = {
  readonly type: "tool_use"
  readonly id: string
  readonly name: string
  readonly input: unknown
  readonly cache_control?: AnthropicCacheControl
}

type AnthropicServerToolUseBlock = Omit<AnthropicToolUseBlock, "type"> & {
  readonly type: "server_tool_use"
  readonly caller?: JsonObject
}

// Server tool result blocks: the provider executes the tool and inlines the
// structured result into the assistant turn — there is no client tool_result
// round-trip. We round-trip the structured `content` payload (and `caller` when
// present, e.g. for dynamic web-tool calls inside code execution) as opaque JSON
// so the next request can echo it back when continuing the conversation.
type AnthropicServerToolResultType =
  | "web_search_tool_result"
  | "code_execution_tool_result"
  | "bash_code_execution_tool_result"
  | "text_editor_code_execution_tool_result"
  | "web_fetch_tool_result"

type AnthropicServerToolResultBlock = {
  readonly type: AnthropicServerToolResultType
  readonly tool_use_id: string
  readonly content: unknown
  readonly caller?: JsonObject
  readonly cache_control?: AnthropicCacheControl
}

// Anthropic accepts either a plain string or an ordered array of text, image, and
// document blocks inside `tool_result.content`. The array form keeps media as native
// model input instead of JSON-stringifying base64 into prompt text.
type AnthropicToolResultBlock = {
  readonly type: "tool_result"
  readonly tool_use_id: string
  readonly content:
    | string
    | ReadonlyArray<AnthropicTextBlock | AnthropicImageBlock | AnthropicDocumentBlock | AnthropicVideoBlock>
  readonly is_error?: boolean
  readonly cache_control?: AnthropicCacheControl
}

type AnthropicUserBlock =
  | AnthropicTextBlock
  | AnthropicImageBlock
  | AnthropicDocumentBlock
  | AnthropicVideoBlock
  | AnthropicToolResultBlock
const AnthropicCompactionBlock = Schema.Struct({
  type: Schema.Literal("compaction"),
  content: Schema.NullOr(Schema.String),
})
type AnthropicAssistantBlock =
  | typeof AnthropicCompactionBlock.Type
  | AnthropicTextBlock
  | {
      readonly type: "thinking"
      readonly thinking: string
      readonly signature: string
      readonly cache_control?: AnthropicCacheControl
    }
  // Safety-filtered thinking arrives as an opaque encrypted `data` payload with
  // no visible text. It must round-trip verbatim so multi-turn thinking + tool
  // use conversations keep their reasoning continuity.
  | { readonly type: "redacted_thinking"; readonly data: string; readonly cache_control?: AnthropicCacheControl }
  | AnthropicToolUseBlock
  | AnthropicServerToolUseBlock
  | AnthropicServerToolResultBlock

type AnthropicTool = {
  readonly name: string
  readonly description: string
  readonly input_schema: JsonObject
  readonly cache_control?: AnthropicCacheControl
}

const NonNegativeCount = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))

const AnthropicHostedTool = Schema.Union([
  Schema.Struct({
    type: Schema.String,
    name: Schema.Literal("web_search"),
    max_uses: Schema.optional(NonNegativeCount),
    allowed_domains: Schema.optional(Schema.Array(Schema.String)),
    blocked_domains: Schema.optional(Schema.Array(Schema.String)),
    user_location: Schema.optional(
      Schema.Struct({
        type: Schema.Literal("approximate"),
        city: Schema.optional(Schema.String),
        region: Schema.optional(Schema.String),
        country: Schema.optional(Schema.String),
        timezone: Schema.optional(Schema.String),
      }),
    ),
    allowed_callers: Schema.optional(Schema.Array(Schema.String)),
    response_inclusion: Schema.optional(Schema.String),
  }),
  Schema.Struct({
    type: Schema.String,
    name: Schema.Literal("web_fetch"),
    max_uses: Schema.optional(NonNegativeCount),
    allowed_domains: Schema.optional(Schema.Array(Schema.String)),
    blocked_domains: Schema.optional(Schema.Array(Schema.String)),
    citations: Schema.optional(Schema.Struct({ enabled: Schema.optional(Schema.Boolean) })),
    max_content_tokens: Schema.optional(NonNegativeCount),
    use_cache: Schema.optional(Schema.Boolean),
    response_inclusion: Schema.optional(Schema.String),
    allowed_callers: Schema.optional(Schema.Array(Schema.String)),
  }),
  Schema.Struct({
    type: Schema.String,
    name: Schema.Literal("code_execution"),
    allowed_callers: Schema.optional(Schema.Array(Schema.String)),
  }),
])
type AnthropicHostedTool = typeof AnthropicHostedTool.Type & { readonly cache_control?: AnthropicCacheControl }
const decodeHostedTool = ProviderShared.validateWith(Schema.decodeUnknownEffect(AnthropicHostedTool))

type AnthropicMessage =
  | { readonly role: "user"; readonly content: ReadonlyArray<AnthropicUserBlock> }
  | { readonly role: "assistant"; readonly content: ReadonlyArray<AnthropicAssistantBlock> }
  | {
      readonly role: "system"
      readonly content: ReadonlyArray<
        | AnthropicTextBlock
        | {
            readonly type: "tool_addition"
            readonly tool: { readonly type: "tool_definition"; readonly definition: AnthropicTool }
          }
        | { readonly type: "tool_removal"; readonly tool: { readonly type: "tool_reference"; readonly name: string } }
      >
      readonly output_config?: { readonly effort: string }
    }

const AnthropicThinkingBlockBinding = Schema.Struct({
  prefix_mismatch_behavior: Schema.optional(knownString<"error" | "drop_block">()),
})

const AnthropicThinkingFields = {
  display: Schema.optional(knownString<"summarized" | "omitted" | "titles" | "updates">()),
  block_binding: Schema.optional(AnthropicThinkingBlockBinding),
}
const AnthropicThinkingEnabled = Schema.Struct({
  type: Schema.tag("enabled"),
  budget_tokens: Schema.Number,
  ...AnthropicThinkingFields,
})
const AnthropicThinkingAdaptive = Schema.Struct({ type: Schema.tag("adaptive"), ...AnthropicThinkingFields })
const AnthropicThinkingDisabled = Schema.Struct({ type: Schema.Literals(["disabled", "between_tools"]) })
const AnthropicThinking = Schema.Union([AnthropicThinkingEnabled, AnthropicThinkingAdaptive, AnthropicThinkingDisabled])
type AnthropicThinking = typeof AnthropicThinking.Type

// SDK OutputConfig:2684 {effort?: "low"|"medium"|"high"|"xhigh"|"max"|null, format?: JSONOutputFormat:2399}
const AnthropicJsonOutputFormat = Schema.Struct({
  type: Schema.Literal("json_schema"),
  schema: JsonObject,
})

// SDK Metadata:2649 {user_id?: string|null}
const AnthropicMetadata = Schema.Struct({ user_id: optionalNull(Schema.String) })

// SDK MessageCreateParamsContainer:2596 ContainerParams|string; ContainerParams:2172 {id?, skills?}
const AnthropicContainer = Schema.Union([
  Schema.String,
  Schema.Struct({
    id: optionalNull(Schema.String),
    skills: optionalNull(Schema.Array(JsonObject)),
  }),
])

// =============================================================================
// Provider Options
// =============================================================================
// Callers spell the budget as `budgetTokens` or the wire `budget_tokens`; the
// keys are disjoint per variant so the input type requires exactly one and the
// transform can narrow on it. Decoding straight to the wire block keeps the
// alias out of the rest of the file.
const ThinkingEnabledInput = Schema.Union([
  Schema.Struct({ type: Schema.tag("enabled"), budgetTokens: Schema.Number, ...AnthropicThinkingFields }),
  Schema.Struct({ type: Schema.tag("enabled"), budget_tokens: Schema.Number, ...AnthropicThinkingFields }),
]).pipe(
  Schema.decodeTo(AnthropicThinkingEnabled, {
    decode: SchemaGetter.transform((input) => ({
      type: "enabled" as const,
      budget_tokens: "budgetTokens" in input ? input.budgetTokens : input.budget_tokens,
      display: input.display,
      block_binding: input.block_binding,
    })),
    encode: SchemaGetter.passthrough({ strict: false }),
  }),
)
const Thinking = Schema.Union([ThinkingEnabledInput, AnthropicThinkingAdaptive, AnthropicThinkingDisabled])

const OutputConfigInput = Schema.Struct({
  effort: optionalNull(Schema.String),
  format: optionalNull(AnthropicJsonOutputFormat),
})

// Both key spellings are accepted; `fromRequest` prefers the snake_case one.
const Options = Schema.Struct({
  /** Advanced in-band compaction. The caller owns checkpoint persistence and recovery. */
  contextManagement: Schema.optional(ContextManagement),
  thinking: Schema.optional(Thinking),
  effort: Schema.optional(Schema.String),
  service_tier: Schema.optional(AnthropicServiceTier),
  serviceTier: Schema.optional(AnthropicServiceTier),
  speed: Schema.optional(AnthropicSpeed),
  metadata: Schema.optional(AnthropicMetadata),
  container: Schema.optional(AnthropicContainer),
  inference_geo: optionalNull(Schema.String),
  inferenceGeo: optionalNull(Schema.String),
  cache_control: Schema.optional(AnthropicCacheControl),
  cacheControl: Schema.optional(AnthropicCacheControl),
  output_config: Schema.optional(OutputConfigInput),
  outputConfig: Schema.optional(OutputConfigInput),
})
const decodeOptions = ProviderShared.validateWith(Schema.decodeUnknownEffect(Options))

type Edit = ContextManagement["edits"][number]

export type AnthropicMessagesBody = {
  readonly context_management?: {
    readonly edits: ReadonlyArray<{
      readonly type: Edit["type"]
      readonly trigger?: Edit["trigger"]
      readonly pause_after_compaction?: boolean
      readonly instructions?: string
    }>
  }
  readonly model: string
  readonly system?: ReadonlyArray<AnthropicTextBlock>
  readonly messages: ReadonlyArray<AnthropicMessage>
  readonly tools?: ReadonlyArray<AnthropicTool | AnthropicHostedTool>
  readonly tool_choice?:
    | { readonly type: "auto" | "any" | "none"; readonly disable_parallel_tool_use?: boolean }
    | { readonly type: "tool"; readonly name: string; readonly disable_parallel_tool_use?: boolean }
  readonly stream: true
  readonly max_tokens: number
  readonly temperature?: number
  readonly top_p?: number
  readonly top_k?: number
  readonly stop_sequences?: ReadonlyArray<string>
  readonly thinking?: AnthropicThinking
  readonly output_config?: {
    readonly effort?: string
    readonly format?: typeof AnthropicJsonOutputFormat.Type | null
  }
  // SDK top-level passthrough: cache_control:4638, container:4643, inference_geo:4649, metadata:4654, service_tier:4670
  readonly cache_control?: AnthropicCacheControl
  readonly container?: typeof AnthropicContainer.Type | null
  readonly inference_geo?: string | null
  readonly metadata?: typeof AnthropicMetadata.Type
  readonly service_tier?: typeof AnthropicServiceTier.Type
  readonly speed?: typeof AnthropicSpeed.Type
}

const AnthropicIterationUsage = Schema.StructWithRest(
  Schema.Struct({
    input_tokens: optionalNull(Schema.Number),
    output_tokens: Schema.optional(Schema.Number),
    cache_creation_input_tokens: optionalNull(Schema.Number),
    cache_read_input_tokens: optionalNull(Schema.Number),
    server_tool_use: optionalNull(
      Schema.StructWithRest(Schema.Struct({ web_search_requests: Schema.optional(Schema.Number) }), [
        Schema.Record(Schema.String, Schema.Unknown),
      ]),
    ),
    output_tokens_details: optionalNull(
      Schema.StructWithRest(Schema.Struct({ thinking_tokens: Schema.optional(Schema.Number) }), [
        Schema.Record(Schema.String, Schema.Unknown),
      ]),
    ),
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)
const AnthropicUsage = Schema.StructWithRest(
  Schema.Struct({
    ...AnthropicIterationUsage.schema.fields,
    iterations: optionalNull(Schema.Array(AnthropicIterationUsage)),
  }),
  [JsonObject],
)
type AnthropicUsage = Schema.Schema.Type<typeof AnthropicUsage>

const AnthropicStreamBlock = Schema.StructWithRest(
  Schema.Struct({
    type: Schema.String,
    id: Schema.optional(Schema.String),
    name: Schema.optional(Schema.String),
    text: Schema.optional(Schema.String),
    thinking: Schema.optional(Schema.String),
    signature: Schema.optional(Schema.String),
    // redacted_thinking blocks arrive whole in content_block_start with the
    // encrypted payload in `data`; there is no streaming delta sequence.
    data: Schema.optional(Schema.String),
    input: Schema.optional(Schema.Unknown),
    // *_tool_result blocks arrive whole as content_block_start (no streaming
    // delta) with the structured payload in `content` and the originating
    // server_tool_use id in `tool_use_id`.
    tool_use_id: Schema.optional(Schema.String),
    content: Schema.optional(Schema.Unknown),
    caller: optionalNull(JsonObject),
  }),
  [JsonObject],
)
type AnthropicStreamBlock = Schema.Schema.Type<typeof AnthropicStreamBlock>
const decodeAnthropicStreamBlock = Schema.decodeUnknownOption(AnthropicStreamBlock)

const AnthropicStreamDelta = Schema.StructWithRest(
  Schema.Struct({
    content: optionalNull(Schema.String),
    type: Schema.optional(Schema.String),
    text: Schema.optional(Schema.String),
    thinking: Schema.optional(Schema.String),
    partial_json: Schema.optional(Schema.String),
    signature: Schema.optional(Schema.String),
    stop_reason: optionalNull(Schema.String),
    stop_sequence: optionalNull(Schema.String),
    stop_details: optionalNull(
      Schema.StructWithRest(
        Schema.Struct({ category: optionalNull(Schema.String), explanation: optionalNull(Schema.String) }),
        [JsonObject],
      ),
    ),
  }),
  [JsonObject],
)
type AnthropicStreamDelta = Schema.Schema.Type<typeof AnthropicStreamDelta>
const decodeAnthropicStreamDelta = Schema.decodeUnknownOption(AnthropicStreamDelta)

const TypedAnthropicEvent = Schema.StructWithRest(
  Schema.Struct({
    type: Schema.String,
    index: Schema.optional(Schema.Number),
    incomplete: optionalNull(Schema.Boolean),
    message: Schema.optional(
      Schema.StructWithRest(Schema.Struct({ usage: Schema.optional(AnthropicUsage) }), [JsonObject]),
    ),
    content_block: Schema.optional(Schema.Unknown),
    delta: Schema.optional(Schema.Unknown),
    usage: Schema.optional(AnthropicUsage),
    // `type` and `message` are both required per Anthropic's spec, but
    // OpenAI-compatible proxies and gateway translations occasionally drop one
    // or the other; mark them optional so a partial payload still parses and
    // the parser can fall back to whichever field is populated.
    error: Schema.optional(
      Schema.StructWithRest(
        Schema.Struct({ type: Schema.optional(Schema.String), message: Schema.optional(Schema.String) }),
        [JsonObject],
      ),
    ),
  }),
  [JsonObject],
)
const AnthropicEvent = withUntypedFrames(TypedAnthropicEvent)
type AnthropicEvent = Schema.Schema.Type<typeof AnthropicEvent>

interface ParserState {
  readonly provider: LLMRequest["model"]["provider"]
  readonly compactions: Readonly<Record<number, string | null>>
  readonly metadataKey: string
  readonly tools: ToolStream.State<number>
  // `streamed` once a `signature_delta` arrived: the first replaces the `content_block_start` signature, later ones append.
  readonly reasoningSignatures: Readonly<Record<number, { readonly signature: string; readonly streamed: boolean }>>
  readonly usage?: Usage
  readonly pendingFinish?: FinishDetails & { readonly native?: NativeMetadata }
  // Hold the last completed tool-call until the next non-fallback block starts
  // or a safe terminal stop_reason arrives, so refused/truncated replies never
  // dispatch a cut-off tool call that happened to close as valid JSON.
  readonly pendingToolCall?: ToolCall
  readonly lifecycle: Lifecycle.State
}

const invalid = ProviderShared.invalidRequest

// =============================================================================
// Request Lowering
// =============================================================================
// Anthropic accepts at most 4 explicit cache_control breakpoints per request,
// across `tools`, `system`, and `messages`. Beyond the cap the API returns a
// 400 — so the lowering layer counts emitted markers and drops (with a warning)
// any that exceed it.
const ANTHROPIC_BREAKPOINT_CAP = 4

const cacheControl = (breakpoints: Cache.Breakpoints, cache: CacheHint | undefined) => {
  if (cache?.type !== "ephemeral" && cache?.type !== "persistent") return undefined
  if (!Cache.take(breakpoints)) return undefined
  return { type: "ephemeral" as const, ...(cache.ttl === undefined ? {} : { ttl: cache.ttl }) }
}

const nativeMetadata = (key: string, metadata: Record<string, unknown>): NativeMetadata => ({ [key]: metadata })

const signatureFromMetadata = (metadata: NativeMetadata | undefined, key: string): string | undefined => {
  const provider = metadata?.[key]
  if (!provider) return undefined
  return typeof provider.signature === "string" ? provider.signature : undefined
}

const redactedDataFromMetadata = (metadata: NativeMetadata | undefined, key: string): string | undefined => {
  const provider = metadata?.[key]
  if (!provider) return undefined
  return typeof provider.redactedData === "string" ? provider.redactedData : undefined
}

const lowerFunctionTool = (breakpoints: Cache.Breakpoints, tool: ToolDefinition): AnthropicTool => ({
  name: tool.name,
  description: tool.description,
  input_schema: tool.inputSchema,
  cache_control: cacheControl(breakpoints, tool.cache),
})

const lowerTool = Effect.fnUntraced(function* (
  breakpoints: Cache.Breakpoints,
  tool: ToolDefinition,
  deferNative: boolean,
): Effect.fn.Return<AnthropicTool | AnthropicHostedTool, AIError> {
  if (tool.native === undefined || deferNative) return lowerFunctionTool(breakpoints, tool)
  const raw = tool.native.anthropic
  if (raw === undefined) return yield* invalid(`Anthropic Messages does not support provider-native tool ${tool.name}`)
  const hosted = yield* decodeHostedTool(raw)
  if (hosted.type.length === 0)
    return yield* invalid(`Anthropic Messages hosted tool ${tool.name} requires a non-empty type`)
  const cache = cacheControl(breakpoints, tool.cache)
  return cache === undefined ? hosted : { ...hosted, cache_control: cache }
})

const lowerToolChoice = (toolChoice: NonNullable<LLMRequest["toolChoice"]>) =>
  ProviderShared.matchToolChoice(toolChoice, {
    auto: () => ({
      type: "auto" as const,
      ...(toolChoice.disableParallelToolUse === undefined
        ? {}
        : { disable_parallel_tool_use: toolChoice.disableParallelToolUse }),
    }),
    none: () => ({ type: "none" as const }),
    required: () => ({
      type: "any" as const,
      ...(toolChoice.disableParallelToolUse === undefined
        ? {}
        : { disable_parallel_tool_use: toolChoice.disableParallelToolUse }),
    }),
    tool: (name) => ({
      type: "tool" as const,
      name,
      ...(toolChoice.disableParallelToolUse === undefined
        ? {}
        : { disable_parallel_tool_use: toolChoice.disableParallelToolUse }),
    }),
  })

const scrubToolCallID = (id: string) => id.replace(/[^a-zA-Z0-9_-]/g, "_")

const lowerToolCall = (part: ToolCallPart, breakpoints: Cache.Breakpoints): AnthropicToolUseBlock => ({
  type: "tool_use",
  id: scrubToolCallID(part.id),
  name: part.name,
  input: part.input === undefined ? {} : part.input,
  cache_control: cacheControl(breakpoints, part.cache),
})

const lowerServerToolCall = (part: ToolCallPart, metadataKey: string): AnthropicServerToolUseBlock => {
  const caller = part.native?.[metadataKey]?.["caller"]
  return {
    type: "server_tool_use",
    id: scrubToolCallID(part.id),
    name: part.name,
    input: part.input === undefined ? {} : part.input,
    ...(ProviderShared.isRecord(caller) ? { caller } : {}),
  }
}

// Server tool result blocks are typed by name. The block content is the
// structured payload returned by the provider, which we round-trip as-is.
const serverToolResultType = (name: string): AnthropicServerToolResultType | undefined => {
  if (name === "web_search") return "web_search_tool_result"
  if (name === "code_execution") return "code_execution_tool_result"
  if (name === "bash_code_execution") return "bash_code_execution_tool_result"
  if (name === "text_editor_code_execution") return "text_editor_code_execution_tool_result"
  if (name === "web_fetch") return "web_fetch_tool_result"
  return undefined
}

const lowerServerToolResult = Effect.fnUntraced(function* (part: ToolResultPart, metadataKey: string) {
  const wireType = serverToolResultType(part.name)
  if (!wireType)
    return yield* invalid(`Anthropic Messages does not know how to round-trip server tool result for ${part.name}`)
  // Prefer the provider-owned replay payload; fall back to the result value for
  // histories constructed directly from provider events.
  const payload = part.native?.[metadataKey]?.["result"] ?? part.result.value
  const caller = part.native?.[metadataKey]?.["caller"]
  return {
    type: wireType,
    tool_use_id: scrubToolCallID(part.id),
    content: payload,
    ...(ProviderShared.isRecord(caller) ? { caller } : {}),
  } satisfies AnthropicServerToolResultBlock
})

// Per-part Anthropic block fields, read from `native[metadataKey]` with Anthropic's wire names.
const MediaOptions = Schema.Struct({
  file_id: Schema.optional(Schema.String),
  title: Schema.optional(Schema.String),
  context: Schema.optional(Schema.String),
  citations: Schema.optional(Schema.Struct({ enabled: Schema.Boolean })),
  transformations: Schema.optional(AnthropicImageTransformations),
})
const decodeMediaOptions = ProviderShared.validateWith(Schema.decodeUnknownEffect(MediaOptions))

const isHttpUrl = (value: string) => /^https?:\/\//i.test(value.trim())

const lowerMedia = Effect.fnUntraced(function* (part: MediaPart, request: LLMRequest, breakpoints?: Cache.Breakpoints) {
  const mime = part.media.mediaType.toLowerCase()
  const cacheControlValue = breakpoints ? cacheControl(breakpoints, part.cache) : undefined
  if (mime.startsWith("video/")) {
    const inline = part.media.inline()
    const source = inline
      ? { type: "base64" as const, media_type: mime, data: inline.base64 }
      : yield* ProviderShared.mediaReference(part.media, request.model.provider, "Messages video").pipe(
          Effect.map((reference) =>
            reference.type === "ref" && !reference.value.includes("://")
              ? { type: "file" as const, file_id: reference.value }
              : { type: "url" as const, url: reference.value },
          ),
        )
    return {
      type: "video" as const,
      source,
      ...(cacheControlValue === undefined ? {} : { cache_control: cacheControlValue }),
    } satisfies AnthropicVideoBlock
  }
  const options = yield* decodeMediaOptions(
    part.native?.[request.model.api.metadataKey ?? request.model.provider] ?? {},
  )
  const image = (source: AnthropicImageBlock["source"]): AnthropicImageBlock => ({
    type: "image",
    source,
    ...(cacheControlValue === undefined ? {} : { cache_control: cacheControlValue }),
    ...(options.transformations === undefined ? {} : { transformations: options.transformations }),
  })
  const document = (source: AnthropicDocumentBlock["source"]): AnthropicDocumentBlock => {
    const title = options.title ?? (part.filename ? part.filename : undefined)
    return {
      type: "document",
      source,
      ...(cacheControlValue === undefined ? {} : { cache_control: cacheControlValue }),
      ...(title === undefined ? {} : { title }),
      ...(options.context === undefined ? {} : { context: options.context }),
      ...(options.citations === undefined ? {} : { citations: options.citations }),
    }
  }

  // SDK file sources: FileImageSource:2350 / FileDocumentSource:2344 {type:"file", file_id}
  if (options.file_id) {
    if (mime.startsWith("image/")) return image({ type: "file", file_id: options.file_id })
    return document({ type: "file", file_id: options.file_id })
  }

  const rawString = ProviderShared.mediaUrl(part.media)?.trim()
  // SDK URL sources: URLImageSource:3817 / URLPDFSource:3823 {type:"url", url}
  if (rawString && isHttpUrl(rawString)) {
    if (mime.startsWith("image/")) return image({ type: "url", url: rawString })
    if (mime === "application/pdf") return document({ type: "url", url: rawString })
  }

  const media = yield* ProviderShared.requireInlineMedia("Anthropic Messages", part.media)

  // SDK PlainTextSource:2716 {type:"text", media_type:"text/plain", data}
  if (mime === "text/plain")
    return document({
      type: "text",
      media_type: "text/plain",
      data: Buffer.from(media.base64, "base64").toString("utf8"),
    })

  if (media.mediaType === "application/pdf")
    return document({ type: "base64", media_type: "application/pdf", data: media.base64 })
  if (!media.mediaType.startsWith("image/"))
    return yield* invalid(`Anthropic Messages does not support media type ${part.media.mediaType}`)
  return image({ type: "base64", media_type: media.mediaType, data: media.base64 })
})

// Tool results may carry structured text, images, and documents. Keep media as provider-native
// content instead of JSON-stringifying base64 into a prompt string.
const lowerToolResultContentItem = Effect.fnUntraced(function* (item: Tool.Content, request: LLMRequest) {
  if (item.type === "text") return { type: "text" as const, text: item.text } satisfies AnthropicTextBlock
  return yield* lowerMedia(ProviderShared.toolFileMedia(item), request)
})

const lowerToolResultContent = Effect.fnUntraced(function* (part: ToolResultPart, request: LLMRequest) {
  // Text / json / error results stay as a string for backward compatibility
  // with existing cassettes and provider expectations.
  if (part.result.type !== "content") return ProviderShared.toolResultText(part)
  // Preserve the narrowed array element type when compiled through a consumer package.
  const content: ReadonlyArray<Tool.Content> = part.result.value
  return yield* Effect.forEach(content, (item) => lowerToolResultContentItem(item, request))
})

const requireThinkingSignature = (request: LLMRequest, signature: string | undefined) => {
  if (request.model.compatibility?.requireSignature !== undefined) return request.model.compatibility.requireSignature
  // This route streamed the block with an empty signature, so it takes one back. Anthropic only leaves the
  // signature empty on a block cut off mid-stream, which callers must not replay.
  if (signature === "") return false
  const provider = request.model.provider.toLowerCase()
  const model = request.model.id.toLowerCase()
  const baseURL = (request.model.api.baseURL ?? "").toLowerCase()
  if (
    provider === "kimi-for-coding" ||
    provider === "moonshotai" ||
    provider === "moonshotai-cn" ||
    model.startsWith("kimi-") ||
    baseURL.includes("api.kimi.com/coding") ||
    baseURL.includes("api.moonshot.ai/anthropic") ||
    baseURL.includes("api.moonshot.cn/anthropic")
  )
    return false
  if (provider.includes("xiaomi") || model.includes("mimo") || baseURL.includes("xiaomimimo.com")) return false
  if (model.startsWith("qwen") || model.startsWith("minimax-")) return false
  return true
}

// Opus 4.8 and every Claude 5 model accept mid-conversation system messages; later versions inherit support.
const supportsNativeSystemUpdates = (request: LLMRequest) => {
  const override = request.model.capabilities?.systemUpdates
  if (override !== undefined) return override
  const version = claudeVersion(request.model.id)
  if (version === undefined) return false
  if (version.family === "opus" && version.major === 4) return version.minor >= 8
  return version.major >= 5
}

// Native system messages must follow a user turn (tool results count) or a paused server-tool turn.
const acceptsNativeSystemAfter = (message: AnthropicMessage | undefined) =>
  message?.role === "user" || (message?.role === "assistant" && message.content.at(-1)?.type === "server_tool_use")

const splitsLocalToolResults = (messages: LLMRequest["messages"], index: number) => {
  const pending = new Set<string>()
  for (const message of messages.slice(0, index)) {
    for (const part of message.content) {
      if (message.role === "assistant" && part.type === "tool-call" && part.providerExecuted !== true)
        pending.add(part.id)
      if (message.role === "tool" && part.type === "tool-result") pending.delete(part.id)
    }
  }
  return pending.size > 0
}

const lowerNativeSystemUpdate = Effect.fnUntraced(function* (
  message: LLMRequest["messages"][number],
  breakpoints: Cache.Breakpoints,
) {
  const content = yield* ProviderShared.systemUpdateText("Anthropic Messages", message)
  return {
    role: "system" as const,
    content: content.map((part) => ({
      type: "text" as const,
      text: part.text,
      cache_control: cacheControl(breakpoints, part.cache),
    })),
  }
})

const lowerWrappedSystemUpdate = Effect.fnUntraced(function* (
  message: LLMRequest["messages"][number],
  breakpoints: Cache.Breakpoints,
) {
  const part = yield* ProviderShared.wrappedSystemUpdate("Anthropic Messages", message)
  return { type: "text" as const, text: part.text, cache_control: cacheControl(breakpoints, part.cache) }
})

const lowerToolsUpdate = Effect.fnUntraced(function* (
  message: LLMRequest["messages"][number],
  update: ToolChanges,
  breakpoints: Cache.Breakpoints,
) {
  const text = message.content.length === 0 ? [] : (yield* lowerNativeSystemUpdate(message, breakpoints)).content
  return {
    role: "system" as const,
    content: [
      ...ProviderShared.flattenTools(update.add).map((tool) => ({
        type: "tool_addition" as const,
        tool: { type: "tool_definition" as const, definition: lowerFunctionTool(breakpoints, tool) },
      })),
      ...update.remove.map((name) => ({
        type: "tool_removal" as const,
        tool: { type: "tool_reference" as const, name },
      })),
      ...text,
    ],
  }
})

const appendToUserTurn = (messages: AnthropicMessage[], block: AnthropicUserBlock) => {
  const last = messages.at(-1)
  if (last?.role === "user") messages[messages.length - 1] = { role: "user", content: [...last.content, block] }
  else messages.push({ role: "user", content: [block] })
}

const lowerMessages = Effect.fnUntraced(function* (request: LLMRequest, breakpoints: Cache.Breakpoints) {
  const messages: AnthropicMessage[] = []
  const metadataKey = request.model.api.metadataKey ?? request.model.provider
  // Text updates stay where they are unless a user turn follows them; then they move after the latest
  // user turn, the nearest spot where Anthropic accepts a native system message.
  const holdUpdates = supportsNativeSystemUpdates(request)
  const held: Array<LLMRequest["messages"][number]> = []
  const releaseHeld = Effect.fnUntraced(function* () {
    const native = acceptsNativeSystemAfter(messages.findLast((message) => message.role !== "system"))
    for (const update of held.splice(0)) {
      const tools = toolsUpdate(update)
      if (tools !== undefined) {
        if (!native) return yield* invalid("Anthropic Messages tool updates must follow a user message or tool result")
        const lowered = yield* lowerToolsUpdate(update, tools, breakpoints)
        if (lowered.content.length > 0) messages.push(lowered)
        continue
      }
      if (native) messages.push(yield* lowerNativeSystemUpdate(update, breakpoints))
      else appendToUserTurn(messages, yield* lowerWrappedSystemUpdate(update, breakpoints))
    }
  })

  for (const [index, message] of request.messages.entries()) {
    if (message.role === "system") {
      const update = effortUpdate(message)
      if (update) {
        // Accepted at any position, so the text-update placement rules do not apply.
        messages.push({
          role: "system",
          content: [],
          output_config: { effort: update.effort ?? defaultClaudeEffort(request.model) },
        })
        continue
      }
      // Held like text updates, so one between a tool call and its result lands after the result. Planning keeps a
      // marker in place only on models that take native system messages.
      if (toolsUpdate(message) !== undefined) {
        held.push(message)
        continue
      }
      if (splitsLocalToolResults(request.messages, index))
        return yield* invalid("Anthropic Messages system updates cannot split a local tool call from its tool result")
      if (holdUpdates) held.push(message)
      else appendToUserTurn(messages, yield* lowerWrappedSystemUpdate(message, breakpoints))
      continue
    }

    if (message.role === "user") {
      const content: AnthropicUserBlock[] = []
      for (const part of message.content) {
        if (part.type === "text") {
          if (part.text.trim().length === 0) continue
          content.push({ type: "text", text: part.text, cache_control: cacheControl(breakpoints, part.cache) })
          continue
        }
        if (part.type === "media") {
          content.push(yield* lowerMedia(part, request, breakpoints))
          continue
        }
      }
      if (content.length > 0) messages.push({ role: "user", content })
      continue
    }

    if (message.role === "assistant") {
      const content: AnthropicAssistantBlock[] = []
      for (const part of message.content) {
        if (part.type === "compaction") {
          if (part.provider !== request.model.provider || part.text === undefined)
            return yield* invalid("Compaction state must be replayed to its originating provider and API")
          content.push({ type: "compaction", content: part.text })
          continue
        }
        if (part.type === "text") {
          if (part.text.trim().length === 0) continue
          content.push({ type: "text", text: part.text, cache_control: cacheControl(breakpoints, part.cache) })
          continue
        }
        if (part.type === "reasoning") {
          // A signature marks visible thinking; only signature-less parts carrying
          // redactedData round-trip as opaque redacted_thinking blocks.
          const signature = part.encrypted ?? signatureFromMetadata(part.native, metadataKey)
          const redactedData = redactedDataFromMetadata(part.native, metadataKey)
          if (signature === undefined && redactedData !== undefined) {
            content.push({ type: "redacted_thinking", data: redactedData })
            continue
          }
          if (!signature || signature.trim().length === 0) {
            if (part.text.trim().length > 0 && !requireThinkingSignature(request, signature)) {
              content.push({ type: "thinking", thinking: part.text, signature: "" })
            }
            continue
          }
          content.push({ type: "thinking", thinking: part.text, signature })
          continue
        }
        if (part.type === "tool-call") {
          content.push(
            part.providerExecuted ? lowerServerToolCall(part, metadataKey) : lowerToolCall(part, breakpoints),
          )
          continue
        }
        if (part.type === "tool-result" && part.providerExecuted) {
          content.push(yield* lowerServerToolResult(part, metadataKey))
          continue
        }
        return yield* invalid(
          `Anthropic Messages assistant messages only support text, reasoning, and tool-call content for now`,
        )
      }
      if (content.length === 0) continue
      yield* releaseHeld()
      messages.push({ role: "assistant", content })
      continue
    }

    const content: AnthropicToolResultBlock[] = []
    for (const part of message.content) {
      content.push({
        type: "tool_result",
        tool_use_id: scrubToolCallID(part.id),
        content: yield* lowerToolResultContent(part, request),
        is_error: part.result.type === "error" ? true : undefined,
        cache_control: cacheControl(breakpoints, part.cache),
      })
    }
    const previous = messages.at(-1)
    if (previous?.role === "user" && previous.content.every((block) => block.type === "tool_result"))
      messages[messages.length - 1] = { role: "user", content: [...previous.content, ...content] }
    else messages.push({ role: "user", content })
  }
  yield* releaseHeld()

  return messages
})

// The model-ID checks below are fallbacks for models that leave `capabilities.reasoning.updates`,
// `capabilities.systemUpdates` and `capabilities.reasoning.blockBinding` unset.
const isThinkingOff = Schema.is(AnthropicThinkingDisabled)

// Per-turn effort started with Claude Opus 5 and every Claude 5.1 model; later versions of any family inherit it.
const supportsEffortUpdates = (request: LLMRequest) => {
  if (isThinkingOff(request.native?.thinking)) return false
  const override = request.model.capabilities?.reasoning?.updates
  if (override !== undefined) return override
  const version = claudeVersion(request.model.id)
  if (version === undefined) return false
  if (version.family === "opus" && version.major >= 5) return true
  return version.major > 5 || (version.major === 5 && version.minor >= 1)
}

const emitsMessage = (request: LLMRequest, message: LLMRequest["messages"][number]) => {
  if (message.role === "system") return false
  if (message.role === "user")
    return message.content.some(
      (part) => (part.type === "text" && part.text.trim().length > 0) || part.type === "media",
    )
  if (message.role === "tool") return message.content.length > 0
  const metadataKey = request.model.api.metadataKey ?? request.model.provider
  return message.content.some((part) => {
    if (part.type === "text") return part.text.trim().length > 0
    if (part.type !== "reasoning") return true
    const signature = part.encrypted ?? signatureFromMetadata(part.native, metadataKey)
    if (signature === undefined && redactedDataFromMetadata(part.native, metadataKey) !== undefined) return true
    if (signature && signature.trim().length > 0) return true
    return part.text.trim().length > 0 && !requireThinkingSignature(request, signature)
  })
}

// `tool_addition` adds a tool, or redefines one with the same name; `tool_removal` removes one. A held marker is
// released just before the next assistant message, where Anthropic only accepts a native system message after a
// user message or tool result; a marker that would land elsewhere folds.
const toolUpdates = {
  kinds: ["add", "remove", "replace"],
  placeable: (request, index) => {
    if (!supportsNativeSystemUpdates(request)) return false
    const end = request.messages.findIndex(
      (next, at) => at > index && next.role === "assistant" && emitsMessage(request, next),
    )
    const role = request.messages
      .slice(0, end === -1 ? undefined : end)
      .findLast((next) => emitsMessage(request, next))?.role
    return role === "user" || role === "tool"
  },
  declarable: (tool) => ProviderShared.flattenTools([tool]).every((definition) => definition.native === undefined),
} satisfies ToolUpdateEncoding

const applyThinkingBindingDefault = (model: LLMRequest["model"], thinking: AnthropicThinking | undefined) => {
  if (isThinkingOff(thinking)) return thinking
  if (!supportsThinkingBlockBinding(model)) return thinking
  return {
    ...(thinking ?? { type: "adaptive" as const }),
    block_binding: {
      prefix_mismatch_behavior: "drop_block",
      ...thinking?.block_binding,
    },
  }
}

// Anthropic also requires an explicit thinking budget below `max_tokens` and at or above its minimum.
const fitThinking = (thinking: AnthropicThinking | undefined, maxTokens: number) =>
  thinking?.type === "enabled"
    ? {
        ...thinking,
        budget_tokens: ProviderShared.fitThinkingBudget(thinking.budget_tokens, maxTokens, MIN_THINKING_BUDGET),
      }
    : thinking

const fromRequest = Effect.fn("AnthropicMessages.fromRequest")(function* (
  request: LLMRequest,
): Effect.fn.Return<AnthropicMessagesBody, AIError> {
  const options = yield* decodeOptions(request.native ?? {})
  const management = options.contextManagement
  const outputConfig = options.output_config ?? options.outputConfig
  const format = outputConfig?.format ?? undefined
  const updates = resolveEffortUpdates(request, options.effort ?? outputConfig?.effort ?? undefined)
  const topLevelCacheControl = options.cache_control ?? options.cacheControl
  // Allocate the 4-breakpoint budget in invalidation order: tools → system →
  // messages. Tools live highest in the cache hierarchy, so when callers
  // over-mark we keep their tool hints and shed the message-tail ones first.
  // Top-level cache_control counts against the same 4-breakpoint limit.
  const breakpoints = Cache.newBreakpoints(
    topLevelCacheControl === undefined ? ANTHROPIC_BREAKPOINT_CAP : ANTHROPIC_BREAKPOINT_CAP - 1,
  )
  // meta-messages lowers and validates tool.native after calling base(request).
  const deferNative = httpApi(request.model)?.protocol.id === "meta-messages"
  const definitions = ProviderShared.flattenTools(updates.request.tools)
  const tools =
    definitions.length === 0
      ? undefined
      : yield* Effect.forEach(definitions, (tool) => lowerTool(breakpoints, tool, deferNative))
  // Anthropic rejects tool_choice when no tool is declared; "none" is only meaningful with tools present.
  const declared = tools !== undefined || addsTools(request)
  const toolChoice = !declared || !request.toolChoice ? undefined : lowerToolChoice(request.toolChoice)
  const systemParts = request.system.filter((part) => part.text.length > 0)
  const system =
    systemParts.length === 0
      ? undefined
      : systemParts.map((part) => ({
          type: "text" as const,
          text: part.text,
          cache_control: cacheControl(breakpoints, part.cache),
        }))
  const messages = yield* lowerMessages(updates.request, breakpoints)
  yield* Cache.warnDropped(breakpoints, "Anthropic Messages", ANTHROPIC_BREAKPOINT_CAP)
  const output_config =
    updates.effort === undefined && format === undefined ? undefined : { effort: updates.effort, format }
  const maxTokens = request.maxTokens ?? DEFAULT_MAX_TOKENS
  const body = {
    model: request.model.id,
    system,
    messages,
    tools,
    tool_choice: toolChoice,
    stream: true as const,
    max_tokens: maxTokens,
    temperature: request.temperature,
    top_p: request.topP,
    top_k: request.topK,
    stop_sequences: request.stop,
    thinking: applyThinkingBindingDefault(request.model, fitThinking(options.thinking, maxTokens)),
    output_config,
    // top-level passthrough per SDK MessageCreateParamsBase:4638,4643,4649,4654,4670
    cache_control: topLevelCacheControl,
    container: options.container,
    inference_geo: options.inference_geo ?? options.inferenceGeo ?? undefined,
    metadata: options.metadata,
    service_tier: options.service_tier ?? options.serviceTier,
    speed: options.speed,
  }
  if (!management) return body
  return {
    ...body,
    context_management: {
      edits: management.edits.map((edit) => ({
        type: edit.type,
        trigger: edit.trigger,
        pause_after_compaction: edit.pauseAfterCompaction,
        instructions: edit.instructions,
      })),
    },
  }
})

// =============================================================================
// Stream Parsing
// =============================================================================
const mapFinishReason = (reason: string | null | undefined): FinishReason => {
  if (reason === "end_turn" || reason === "stop_sequence" || reason === "pause_turn") return "stop"
  if (reason === "max_tokens" || reason === "model_context_window_exceeded") return "length"
  if (reason === "tool_use") return "tool-calls"
  if (reason === "refusal") return "content-filter"
  if (reason === "schema_enforcement_failed") return "error"
  return "unknown"
}

const allowsAnthropicToolRelease = (finish: FinishDetails) =>
  ProviderShared.canFinalizeTools(finish.reason) && finish.raw !== "pause_turn"

// Anthropic reports the non-overlapping breakdown natively — its
// `input_tokens` is the *non-cached* count per the Messages API docs, with
// cache reads and writes as separate fields. We sum them to derive the
// inclusive `inputTokens` the rest of the contract expects. Extended
// thinking tokens are included in `output_tokens`; newer responses also
// expose that subset through `output_tokens_details.thinking_tokens`.
const mapUsage = (
  usage: AnthropicUsage | undefined,
  metadataKey: string,
  frame?: AnthropicEvent,
): Usage | undefined => {
  if (!usage) return undefined
  const iterations = usage.iterations?.length ? usage.iterations : [usage]
  const last = usage.iterations?.at(-1)
  const nonCached = ProviderShared.sumTokens(...iterations.map((item) => item.input_tokens ?? undefined))
  const cacheRead = ProviderShared.sumTokens(...iterations.map((item) => item.cache_read_input_tokens ?? undefined))
  const cacheWrite = ProviderShared.sumTokens(
    ...iterations.map((item) => item.cache_creation_input_tokens ?? undefined),
  )
  const inputTokens = ProviderShared.sumTokens(nonCached, cacheRead, cacheWrite)
  const outputTokens = ProviderShared.sumTokens(...iterations.map((item) => item.output_tokens))
  return new Usage({
    inputTokens,
    outputTokens,
    contextTokens:
      last?.type === "message" || last?.type === "fallback_message"
        ? ProviderShared.sumTokens(
            last.input_tokens ?? undefined,
            last.cache_read_input_tokens ?? undefined,
            last.cache_creation_input_tokens ?? undefined,
          )
        : undefined,
    nonCachedInputTokens: nonCached,
    cacheReadInputTokens: cacheRead,
    cacheWriteInputTokens: cacheWrite,
    reasoningTokens:
      ProviderShared.sumTokens(...iterations.map((item) => item.output_tokens_details?.thinking_tokens)) ??
      usage.output_tokens_details?.thinking_tokens,
    totalTokens: ProviderShared.totalTokens(inputTokens, outputTokens, undefined),
    webSearches:
      ProviderShared.sumTokens(...iterations.map((item) => item.server_tool_use?.web_search_requests)) ??
      usage.server_tool_use?.web_search_requests,
    ...ProviderShared.reportedBilling(usage, frame),
    native: { [metadataKey]: usage },
  })
}

// Anthropic emits usage on `message_start` and again on `message_delta` — the
// final delta carries the authoritative totals. Right-biased merge: each
// field prefers `right` when defined, falls back to `left`. `inputTokens` is
// recomputed from the merged breakdown so the inclusive total stays
// consistent with `nonCached + cacheRead + cacheWrite`.
const mergeUsage = (left: Usage | undefined, right: Usage | undefined, metadataKey: string) => {
  if (!left) return right
  if (!right) return left
  const nonCachedInputTokens = right.nonCachedInputTokens ?? left.nonCachedInputTokens
  const cacheReadInputTokens = right.cacheReadInputTokens ?? left.cacheReadInputTokens
  const cacheWriteInputTokens = right.cacheWriteInputTokens ?? left.cacheWriteInputTokens
  const inputTokens = ProviderShared.sumTokens(nonCachedInputTokens, cacheReadInputTokens, cacheWriteInputTokens)
  const outputTokens = right.outputTokens ?? left.outputTokens
  const reasoningTokens = right.reasoningTokens ?? left.reasoningTokens
  return new Usage({
    inputTokens,
    outputTokens,
    contextTokens: right.contextTokens ?? left.contextTokens,
    nonCachedInputTokens,
    cacheReadInputTokens,
    cacheWriteInputTokens,
    reasoningTokens,
    totalTokens: ProviderShared.totalTokens(inputTokens, outputTokens, undefined),
    webSearches: right.webSearches ?? left.webSearches,
    cost: right.cost ?? left.cost,
    native: {
      [metadataKey]: mergeJsonRecords(left.native?.[metadataKey], right.native?.[metadataKey]) ?? {},
    },
  })
}

// Server tool result blocks come whole in `content_block_start` (no streaming
// delta sequence). We convert the payload to a `tool-result` event with
// `providerExecuted: true`. The runtime appends it to the assistant message
// for round-trip; downstream consumers can inspect `result.value` for the
// structured payload.
const SERVER_TOOL_RESULT_NAMES: Record<AnthropicServerToolResultType, string> = {
  web_search_tool_result: "web_search",
  code_execution_tool_result: "code_execution",
  bash_code_execution_tool_result: "bash_code_execution",
  text_editor_code_execution_tool_result: "text_editor_code_execution",
  web_fetch_tool_result: "web_fetch",
}

const isServerToolResultType = (type: string): type is AnthropicServerToolResultType => type in SERVER_TOOL_RESULT_NAMES

const serverToolResultEvent = (block: AnthropicStreamBlock, metadataKey: string): StreamEvent | undefined => {
  if (!block.type || !isServerToolResultType(block.type)) return undefined
  const content = block.content ?? null
  const errorPayload = ProviderShared.isRecord(content) && "type" in content ? String(content.type) : ""
  const isError = errorPayload.endsWith("_tool_result_error")
  return StreamEvent.toolResult({
    id: block.tool_use_id ?? "",
    name: SERVER_TOOL_RESULT_NAMES[block.type],
    result: isError ? { type: "error", value: content } : { type: "json", value: content },
    providerExecuted: true,
    // The complete payload is irreducible provider replay state: subsequent
    // stateless requests must round-trip the typed result block verbatim.
    native: nativeMetadata(metadataKey, {
      blockType: block.type,
      result: content,
      ...(ProviderShared.isRecord(block.caller) ? { caller: block.caller } : {}),
    }),
  })
}

type StepResult = readonly [ParserState, ReadonlyArray<StreamEvent>]

const NO_EVENTS: StepResult["1"] = []

const onMessageStart = (state: ParserState, event: AnthropicEvent): StepResult => {
  const usage = mapUsage(event.message?.usage, state.metadataKey)
  return [usage ? { ...state, usage: mergeUsage(state.usage, usage, state.metadataKey) } : state, NO_EVENTS]
}

const onContentBlockStart = (
  state: ParserState,
  event: AnthropicEvent & { readonly content_block: AnthropicStreamBlock },
): StepResult => {
  const block = event.content_block
  const released = state.pendingToolCall ? [state.pendingToolCall] : NO_EVENTS
  const nextState: ParserState = state.pendingToolCall ? { ...state, pendingToolCall: undefined } : state

  if (block.type === "tool_use" || block.type === "server_tool_use") {
    if (event.index === undefined || !block.id) return [state, NO_EVENTS]
    const lifecycle = Lifecycle.start(nextState.lifecycle)
    const providerExecuted = block.type === "server_tool_use"
    const native =
      providerExecuted && ProviderShared.isRecord(block.caller)
        ? nativeMetadata(state.metadataKey, { caller: block.caller })
        : undefined
    return [
      {
        ...nextState,
        lifecycle,
        tools: ToolStream.start(nextState.tools, event.index, {
          id: block.id,
          name: block.name ?? "",
          input:
            block.input !== undefined && (!ProviderShared.isRecord(block.input) || Object.keys(block.input).length > 0)
              ? ProviderShared.encodeJson(block.input)
              : undefined,
          providerExecuted,
          native,
        }),
      },
      [
        ...released,
        StreamEvent.toolInputStart({
          id: block.id,
          name: block.name ?? "",
          providerExecuted: providerExecuted ? true : undefined,
          native,
        }),
      ],
    ]
  }

  if (block.type === "text" && block.text !== undefined) {
    const events: StreamEvent[] = [...released]
    const id = `text-${event.index ?? 0}`
    const lifecycle = Lifecycle.textStart(nextState.lifecycle, events, id)
    return [
      { ...nextState, lifecycle: block.text ? Lifecycle.textDelta(lifecycle, events, id, block.text) : lifecycle },
      events,
    ]
  }

  if (block.type === "thinking" && block.thinking !== undefined) {
    const events: StreamEvent[] = [...released]
    const id = `reasoning-${event.index ?? 0}`
    const metadata =
      block.signature === undefined ? undefined : nativeMetadata(nextState.metadataKey, { signature: block.signature })
    const lifecycle = Lifecycle.reasoningStart(nextState.lifecycle, events, id, metadata)
    return [
      {
        ...nextState,
        lifecycle: block.thinking
          ? Lifecycle.reasoningDelta(lifecycle, events, id, block.thinking, metadata)
          : lifecycle,
        reasoningSignatures:
          event.index === undefined || block.signature === undefined
            ? nextState.reasoningSignatures
            : { ...nextState.reasoningSignatures, [event.index]: { signature: block.signature, streamed: false } },
      },
      events,
    ]
  }

  // Redacted thinking surfaces as an empty reasoning part carrying the opaque
  // payload as `redactedData` metadata (same model as Vercel's
  // @ai-sdk/anthropic). The existing content_block_stop closes the part.
  if (block.type === "redacted_thinking" && block.data !== undefined) {
    const events: StreamEvent[] = [...released]
    return [
      {
        ...nextState,
        lifecycle: Lifecycle.reasoningStart(
          nextState.lifecycle,
          events,
          `reasoning-${event.index ?? 0}`,
          nativeMetadata(nextState.metadataKey, { redactedData: block.data }),
        ),
      },
      events,
    ]
  }

  const result = serverToolResultEvent(block, nextState.metadataKey)
  if (!result) return [nextState, released]
  return [{ ...nextState, lifecycle: Lifecycle.start(nextState.lifecycle) }, [...released, result]]
}

const onContentBlockDelta = Effect.fnUntraced(function* (
  state: ParserState,
  event: AnthropicEvent & { readonly delta: AnthropicStreamDelta },
) {
  const delta = event.delta

  if (delta.type === "compaction_delta") {
    if (event.index === undefined || !(event.index in state.compactions) || delta.content === undefined)
      return yield* ProviderShared.eventError(ADAPTER, "Compaction delta is missing its block or content")
    return [
      { ...state, compactions: { ...state.compactions, [event.index]: delta.content } },
      NO_EVENTS,
    ] satisfies StepResult
  }

  if (delta.type === "text_delta" && delta.text) {
    if (!state.lifecycle.text.has(`text-${event.index ?? 0}`)) return [state, NO_EVENTS] satisfies StepResult
    const events: StreamEvent[] = []
    return [
      { ...state, lifecycle: Lifecycle.textDelta(state.lifecycle, events, `text-${event.index ?? 0}`, delta.text) },
      events,
    ] satisfies StepResult
  }

  if (delta.type === "thinking_delta" && delta.thinking) {
    if (!state.lifecycle.reasoning.has(`reasoning-${event.index ?? 0}`)) return [state, NO_EVENTS] satisfies StepResult
    const events: StreamEvent[] = []
    return [
      {
        ...state,
        lifecycle: Lifecycle.reasoningDelta(state.lifecycle, events, `reasoning-${event.index ?? 0}`, delta.thinking),
      },
      events,
    ] satisfies StepResult
  }

  if (delta.type === "signature_delta" && delta.signature !== undefined) {
    const index = event.index ?? 0
    if (!state.lifecycle.reasoning.has(`reasoning-${index}`)) return [state, NO_EVENTS] satisfies StepResult
    return [
      {
        ...state,
        reasoningSignatures: {
          ...state.reasoningSignatures,
          [index]: {
            signature: state.reasoningSignatures[index]?.streamed
              ? state.reasoningSignatures[index].signature + delta.signature
              : delta.signature,
            streamed: true,
          },
        },
      },
      NO_EVENTS,
    ] satisfies StepResult
  }

  if (delta.type === "input_json_delta" && event.index !== undefined) {
    if (!delta.partial_json) return [state, NO_EVENTS] satisfies StepResult
    if (!state.tools[event.index]) return [state, NO_EVENTS] satisfies StepResult
    const result = ToolStream.appendExisting(
      ADAPTER,
      state.tools,
      event.index,
      delta.partial_json,
      "Anthropic Messages tool argument delta is missing its tool call",
    )
    if (ToolStream.isError(result)) return yield* result
    const events: StreamEvent[] = []
    const lifecycle = result.events.length ? Lifecycle.start(state.lifecycle) : state.lifecycle
    events.push(...result.events)
    return [{ ...state, lifecycle, tools: result.tools }, events] satisfies StepResult
  }

  return [state, NO_EVENTS] satisfies StepResult
})

const onContentBlockStop = Effect.fnUntraced(function* (state: ParserState, event: AnthropicEvent) {
  if (event.index === undefined) return [state, NO_EVENTS] satisfies StepResult
  if (event.incomplete) {
    if (event.index in state.compactions) {
      const compactions = { ...state.compactions }
      delete compactions[event.index]
      return [{ ...state, compactions }, NO_EVENTS] satisfies StepResult
    }
    if (state.tools[event.index] !== undefined) {
      return [{ ...state, tools: ToolStream.discard(state.tools, event.index) }, NO_EVENTS] satisfies StepResult
    }
    const events: StreamEvent[] = []
    const lifecycle = Lifecycle.reasoningEnd(
      Lifecycle.textEnd(state.lifecycle, events, `text-${event.index}`),
      events,
      `reasoning-${event.index}`,
    )
    const reasoningSignatures = { ...state.reasoningSignatures }
    delete reasoningSignatures[event.index]
    return [{ ...state, lifecycle, reasoningSignatures }, events] satisfies StepResult
  }
  if (event.index in state.compactions) {
    const { [event.index]: content, ...compactions } = state.compactions
    const events: StreamEvent[] = []
    const lifecycle = Lifecycle.start(state.lifecycle)
    events.push(
      StreamEvent.compaction({
        provider: state.provider,
        text: content,
      }),
    )
    return [{ ...state, compactions, lifecycle }, events] satisfies StepResult
  }
  const result = yield* ToolStream.finish(ADAPTER, state.tools, event.index)
  const events: StreamEvent[] = []
  const resultEvents = result.events ?? []
  const heldCall = resultEvents.find((item): item is ToolCall => item.type === "tool-call")
  const emittedToolEvents = heldCall ? resultEvents.filter((item) => item.type !== "tool-call") : resultEvents
  const releasedPrior = heldCall && state.pendingToolCall ? [state.pendingToolCall] : NO_EVENTS
  const pendingToolCall = heldCall ?? state.pendingToolCall
  const signature = state.reasoningSignatures[event.index]?.signature
  const lifecycle = resultEvents.length
    ? Lifecycle.start(state.lifecycle)
    : Lifecycle.reasoningEnd(
        Lifecycle.textEnd(state.lifecycle, events, `text-${event.index}`),
        events,
        `reasoning-${event.index}`,
        signature === undefined ? undefined : nativeMetadata(state.metadataKey, { signature }),
      )
  events.push(...releasedPrior, ...emittedToolEvents)
  const reasoningSignatures = { ...state.reasoningSignatures }
  delete reasoningSignatures[event.index]
  return [
    { ...state, lifecycle, tools: result.tools, pendingToolCall, reasoningSignatures },
    events,
  ] satisfies StepResult
})

const onMessageDelta = (
  state: ParserState,
  event: AnthropicEvent & { readonly delta?: AnthropicStreamDelta },
): StepResult => {
  const usage = mergeUsage(state.usage, mapUsage(event.usage, state.metadataKey, event), state.metadataKey)
  const stopReason = event.delta?.stop_reason
  const hasStopReason = stopReason !== null && stopReason !== undefined
  const pendingFinish = (() => {
    if (!hasStopReason) return state.pendingFinish

    const stopSequence = event.delta?.stop_sequence
    const finishMetadata =
      stopSequence === null || stopSequence === undefined
        ? state.pendingFinish?.native
        : nativeMetadata(state.metadataKey, { stopSequence })
    const category = event.delta?.stop_details?.category
    const explanation = event.delta?.stop_details?.explanation
    const detail = explanation && category ? `${explanation} (${category})` : explanation || category
    return {
      reason: mapFinishReason(stopReason),
      raw: stopReason,
      ...(detail ? { detail } : {}),
      native: finishMetadata,
    }
  })()
  const released =
    hasStopReason && pendingFinish && allowsAnthropicToolRelease(pendingFinish) && state.pendingToolCall
      ? [state.pendingToolCall]
      : NO_EVENTS
  const pendingToolCall = hasStopReason ? undefined : state.pendingToolCall
  return [
    {
      ...state,
      usage,
      pendingFinish,
      pendingToolCall,
    },
    released,
  ]
}

const onMessageStop = Effect.fnUntraced(function* (state: ParserState) {
  if (Object.keys(state.compactions).length)
    return yield* ProviderShared.eventError(ADAPTER, "Response ended with an incomplete compaction block")
  const finish = state.pendingFinish ?? { reason: "unknown" as const }
  const events: StreamEvent[] =
    allowsAnthropicToolRelease(finish) && state.pendingToolCall ? [state.pendingToolCall] : []
  const lifecycle = events.length ? Lifecycle.start(state.lifecycle) : state.lifecycle
  const closed = Object.entries(state.reasoningSignatures).reduce(
    (current, [index, reasoning]) =>
      Lifecycle.reasoningEnd(
        current,
        events,
        `reasoning-${index}`,
        nativeMetadata(state.metadataKey, { signature: reasoning.signature }),
      ),
    lifecycle,
  )
  const finished = Lifecycle.finish(closed, events, {
    ...finish,
    usage: state.usage,
  })
  return [
    { ...state, lifecycle: finished, tools: ToolStream.empty<number>(), pendingToolCall: undefined },
    events,
  ] satisfies StepResult
})

// Prefix `error.type` so overloads, rate limits, and quota errors are visible
// even when the provider message is generic or empty.
const providerErrorMessage = (event: AnthropicEvent): string => {
  const type = event.error?.type
  const message = event.error?.message
  if (type && message) return `${type}: ${message}`
  return message || type || "Anthropic Messages stream error"
}

const onError = (event: AnthropicEvent) => {
  const message = providerErrorMessage(event)
  const body = ProviderShared.encodeJson(event)
  return Effect.fail(
    new AIError({
      reason: classifyProviderFailure({ message, rawBody: body }),
    }),
  )
}

const STREAM_BLOCK_TYPES = new Set([
  "compaction",
  "text",
  "thinking",
  "redacted_thinking",
  "tool_use",
  "server_tool_use",
])
const STREAM_DELTA_TYPES = new Set([
  "compaction_delta",
  "text_delta",
  "thinking_delta",
  "signature_delta",
  "input_json_delta",
])

const invalidStreamEvent = (event: AnthropicEvent) =>
  Effect.fail(
    ProviderShared.eventError(ADAPTER, "Invalid anthropic/messages stream event", ProviderShared.encodeJson(event)),
  )

const step = (state: ParserState, event: AnthropicEvent) => {
  if (!SSE_EVENTS.has(event.type)) return Effect.succeed<StepResult>([state, NO_EVENTS])
  if (
    event.type !== "content_block_start" &&
    event.content_block !== undefined &&
    Option.isNone(decodeAnthropicStreamBlock(event.content_block))
  )
    return invalidStreamEvent(event)
  if (
    event.type !== "content_block_delta" &&
    event.delta !== undefined &&
    Option.isNone(decodeAnthropicStreamDelta(event.delta))
  )
    return invalidStreamEvent(event)
  if (event.type === "message_start") return Effect.succeed(onMessageStart(state, event))
  if (event.type === "content_block_start") {
    if (!ProviderShared.isRecord(event.content_block) || typeof event.content_block.type !== "string")
      return invalidStreamEvent(event)
    if (event.content_block.type === "fallback")
      return Effect.succeed<StepResult>([
        state.pendingToolCall ? { ...state, pendingToolCall: undefined } : state,
        NO_EVENTS,
      ])
    if (event.content_block.type === "compaction") {
      const decoded = Schema.decodeUnknownOption(AnthropicCompactionBlock)(event.content_block)
      if (event.index === undefined || Option.isNone(decoded)) return invalidStreamEvent(event)
      const released = state.pendingToolCall ? [state.pendingToolCall] : NO_EVENTS
      return Effect.succeed<StepResult>([
        {
          ...state,
          pendingToolCall: undefined,
          compactions: { ...state.compactions, [event.index]: decoded.value.content },
        },
        released,
      ])
    }
    if (!STREAM_BLOCK_TYPES.has(event.content_block.type) && !isServerToolResultType(event.content_block.type)) {
      const released = state.pendingToolCall ? [state.pendingToolCall] : NO_EVENTS
      return Effect.succeed<StepResult>([
        state.pendingToolCall ? { ...state, pendingToolCall: undefined } : state,
        released,
      ])
    }
    const decoded = decodeAnthropicStreamBlock(event.content_block)
    if (Option.isNone(decoded)) return invalidStreamEvent(event)
    const block = decoded.value
    if (block.type === "tool_use" || block.type === "server_tool_use") {
      if (event.index === undefined)
        return Effect.fail(ProviderShared.eventError(ADAPTER, `Anthropic ${block.type} missing index`))
      if (!block.id)
        return Effect.fail(ProviderShared.eventError(ADAPTER, `Anthropic tool_use missing id at index ${event.index}`))
    }
    return Effect.succeed(onContentBlockStart(state, { ...event, content_block: block }))
  }
  if (event.type === "content_block_delta") {
    if (!ProviderShared.isRecord(event.delta)) return invalidStreamEvent(event)
    if (typeof event.delta.type === "string" && !STREAM_DELTA_TYPES.has(event.delta.type))
      return Effect.succeed<StepResult>([state, NO_EVENTS])
    const decoded = decodeAnthropicStreamDelta(event.delta)
    if (Option.isNone(decoded)) return invalidStreamEvent(event)
    return onContentBlockDelta(state, { ...event, delta: decoded.value })
  }
  if (event.type === "content_block_stop") return onContentBlockStop(state, event)
  if (event.type === "message_delta") {
    const decoded = decodeAnthropicStreamDelta(event.delta)
    if (Option.isNone(decoded)) return invalidStreamEvent(event)
    if (decoded.value.stop_reason === "schema_enforcement_failed") {
      return Effect.fail(
        new AIError({
          reason: new AIError.Provider({
            message: "Anthropic Messages stopped with schema_enforcement_failed",
            body: ProviderShared.encodeJson(event),
            code: "schema_enforcement_failed",
            problem: "incomplete-stream",
          }),
        }),
      )
    }
    return Effect.succeed(onMessageDelta(state, { ...event, delta: decoded.value }))
  }
  if (event.type === "message_stop") return onMessageStop(state)
  if (event.type === "error") return onError(event)
  return Effect.succeed<StepResult>([state, NO_EVENTS])
}

// =============================================================================
// Protocol And Anthropic Route
// =============================================================================
/**
 * The Anthropic Messages protocol — request body construction
 * and the streaming-event state machine shared by Anthropic-compatible and
 * Vertex-hosted Messages routes.
 */
export const nativeKeys = Object.keys(Options.fields)

export const protocol = Protocol.make({
  id: ADAPTER,
  body: {
    from: fromRequest,
  },
  nativeKeys,
  stream: {
    event: Protocol.jsonEvent(AnthropicEvent),
    initial: (request) => ({
      provider: request.model.provider,
      compactions: {},
      metadataKey: request.model.api.metadataKey ?? request.model.provider,
      tools: ToolStream.empty<number>(),
      reasoningSignatures: {},
      lifecycle: Lifecycle.initial(),
    }),
    step,
  },
  supportsEffortUpdates,
  toolUpdates,
})

export const transport = <
  Body extends Pick<AnthropicMessagesBody, "messages" | "context_management" | "thinking" | "speed">,
>() => {
  const http = HttpTransport.httpJson<Body, string>({ framing })
  return {
    ...http,
    prepare: (input: Parameters<typeof http.prepare>[0]) => {
      const requiredBetas = requiredBetaHeaders(input.body)
      if (requiredBetas.length === 0) return http.prepare(input)
      const headers = Headers.fromInput(input.request.http?.headers)
      const existingBetas = (headers["anthropic-beta"] ?? "")
        .split(",")
        .map((item) => item.trim())
        .filter(Boolean)
      const betas = new Set([...existingBetas, ...requiredBetas])
      return http.prepare({
        ...input,
        request: {
          ...input.request,
          http: { ...input.request.http, headers: { ...headers, "anthropic-beta": [...betas].join(",") } },
        },
      })
    },
  }
}

function requiredBetaHeaders(
  body: Pick<AnthropicMessagesBody, "messages" | "context_management" | "thinking" | "speed">,
) {
  // Always request interleaved thinking. The API accepts the header on any
  // model and ignores it where unsupported, while manual-thinking models need
  // it for thinking between tool calls.
  const betas: string[] = ["interleaved-thinking-2025-05-14"]
  const requestsCompaction = (body.context_management?.edits.length ?? 0) > 0
  const replaysCompaction = body.messages.some((message) =>
    message.content.some((block) => block.type === "compaction"),
  )
  if (requestsCompaction || replaysCompaction) betas.push("compact-2026-01-12")

  if (body.messages.some((message) => message.role === "system" && message.output_config !== undefined))
    betas.push("mid-conversation-output-config-2026-07-01")
  if (
    body.messages.some(
      (message) =>
        message.role === "system" &&
        message.content.some((block) => block.type === "tool_addition" || block.type === "tool_removal"),
    )
  )
    betas.push("inline-tools-2026-09-15")

  // Opus 5.5 accepts `speed` without this header; earlier fast-mode models reject `speed` without it.
  if (body.speed !== undefined) betas.push("fast-mode-2026-02-01")

  const thinking = body.thinking
  if (thinking && !isThinkingOff(thinking)) {
    if (thinking.block_binding) betas.push(THINKING_BINDING_BETA)
    if (thinking.display === "titles") betas.push(THINKING_TITLES_BETA)
    if (thinking.display === "updates") betas.push(THINKING_UPDATES_BETA)
  }
  return betas
}

const path = (input: EndpointInput<AnthropicMessagesBody>) =>
  input.request.model.provider === "anthropic" ? `${PATH}?beta=true` : PATH

const VERSION_HEADER = () => ({ "anthropic-version": "2023-06-01" })

/** The Anthropic Messages API, which any host binds with its own base URL and auth. */
export const api = Api.http({
  name: "messages",
  kind: "language",
  protocol,
  path,
  transport: transport<AnthropicMessagesBody>(),
  headers: VERSION_HEADER,
  capabilities: { cache: { explicit: true } },
})

/** Anthropic Messages over plain HTTP+SSE (without Anthropic's beta-header transport), for compatible hosts. */
export const compatibleApi = <Body = AnthropicMessagesBody, Event = AnthropicEvent, State = ParserState>(
  options: {
    readonly protocol?: Protocol<Body, string, Event, State>
    readonly headers?: (() => Record<string, string>) | undefined
  } = {},
) =>
  Api.http({
    name: "messages",
    kind: "language",
    protocol: (options.protocol ?? protocol) as Protocol<Body, string, Event, State>,
    path: PATH,
    framing,
    headers: "headers" in options ? options.headers : VERSION_HEADER,
    capabilities: { cache: { explicit: true } },
  })

export * as AnthropicMessages from "./anthropic-messages.js"
