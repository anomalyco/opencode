import { Effect, Option, Schema } from "effect"
import { Api } from "../api.js"
import { HttpTransport } from "../route/transport/http.js"
import { Protocol } from "../route/protocol.js"
import {
  AIError,
  StreamEvent,
  Usage,
  type FinishReason,
  type TextRequest,
  type MediaPart,
  type NativeMetadata,
  type ReasoningPart,
  type TextPart,
  type ToolCallPart,
  type ToolChanges,
  type ToolContent,
  type ToolDefinition,
  type ToolResultPart,
  type UserMessage,
} from "../schema/index.js"
import { reportedCode } from "../utils/provider-codes.js"
import type { Media } from "../media.js"
import { JsonObject, lenient, optionalNull, optionalNullish, ProviderShared, withUntypedFrames } from "./shared.js"
import { classifyProviderFailure } from "../provider-error.js"
import { asyncToolsEnabled } from "../async-tools.js"
import { effortUpdate, resolveEffortUpdates } from "../effort-updates.js"
import { addsTools, toolsUpdate } from "../tool-updates.js"
import { OpenResponsesOptions } from "./utils/open-responses-options.js"
import { Lifecycle } from "./utils/lifecycle.js"
import { ToolStream } from "./utils/tool-stream.js"
import { OpenAIFreeform } from "./openai-freeform.js"

const ADAPTER = "open-responses"
const NAME = "Open Responses"
export const PATH = "/responses"

// =============================================================================
// Request Body
// =============================================================================
export const OpenResponsesInputText = Schema.Struct({
  type: Schema.tag("input_text"),
  text: Schema.String,
})
export const OpenResponsesInputImage = Schema.Struct({
  type: Schema.tag("input_image"),
  image_url: Schema.String,
  detail: Schema.optional(Schema.String),
})
export const OpenResponsesInputFile = Schema.Struct({
  type: Schema.tag("input_file"),
  filename: Schema.optional(Schema.String),
  detail: Schema.optional(Schema.String),
  file_data: Schema.optional(Schema.String),
  file_url: Schema.optional(Schema.String),
})
export type MediaInput =
  | typeof OpenResponsesInputImage.Type
  | typeof OpenResponsesInputFile.Type
  | { readonly type: "input_video"; readonly video_url: string }
  // OpenAI's `video_read` tool reads a video uploaded through the Files API.
  | { readonly type: "input_video_reference"; readonly execution: "server"; readonly file_id: string }
  | {
      readonly type: "input_audio"
      readonly audio_url: string
      readonly format?: { readonly type: "audio/pcm"; readonly sample_rate?: number }
    }
type OpenResponsesInputContent = typeof OpenResponsesInputText.Type | MediaInput

export const OpenResponsesOutputText = Schema.Struct({
  type: Schema.tag("output_text"),
  text: Schema.String,
})

// Intentionally strict: do not loosen without asking the owner.
export const MessagePhase = Schema.NullOr(Schema.Literals(["commentary", "final_answer"]))
type MessagePhase = Schema.Schema.Type<typeof MessagePhase>

export const MessageMetadata = Schema.Struct({
  itemId: Schema.optional(Schema.String),
  status: Schema.optional(Schema.String),
  phase: Schema.optional(MessagePhase),
})

const messagePhase = (value: unknown): MessagePhase | undefined => {
  if (value === null || value === "commentary" || value === "final_answer") return value
  return undefined
}

const OpenResponsesReasoningSummaryText = Schema.Struct({
  type: Schema.tag("summary_text"),
  text: Schema.String,
})

export const OpenResponsesReasoningItem = Schema.Struct({
  type: Schema.tag("reasoning"),
  id: Schema.optionalKey(Schema.String),
  summary: Schema.Array(OpenResponsesReasoningSummaryText),
  encrypted_content: optionalNull(Schema.String),
})

const OpenResponsesWebSearchCall = Schema.StructWithRest(
  Schema.Struct({
    type: Schema.tag("web_search_call"),
    id: Schema.String,
    status: Schema.optional(Schema.String),
    action: optionalNull(JsonObject),
  }),
  [JsonObject],
)

const OpenResponsesFileSearchCall = Schema.StructWithRest(
  Schema.Struct({
    type: Schema.tag("file_search_call"),
    id: Schema.String,
    status: Schema.optional(Schema.String),
    queries: Schema.optional(Schema.Array(Schema.String)),
    results: optionalNull(Schema.Array(JsonObject)),
  }),
  [JsonObject],
)

const OpenResponsesCodeInterpreterCall = Schema.StructWithRest(
  Schema.Struct({
    type: Schema.tag("code_interpreter_call"),
    id: Schema.String,
    status: Schema.optional(Schema.String),
    code: optionalNull(Schema.String),
    container_id: optionalNull(Schema.String),
    outputs: optionalNull(Schema.Array(JsonObject)),
  }),
  [JsonObject],
)

const OpenResponsesMCPCall = Schema.StructWithRest(
  Schema.Struct({
    type: Schema.tag("mcp_call"),
    id: Schema.String,
    status: Schema.optional(Schema.String),
    server_label: Schema.optional(Schema.String),
    name: Schema.optional(Schema.String),
    arguments: Schema.optional(Schema.String),
    output: optionalNull(Schema.String),
    error: Schema.optional(Schema.Unknown),
  }),
  [JsonObject],
)

export const HostedToolItem = Schema.Union([
  OpenResponsesWebSearchCall,
  OpenResponsesFileSearchCall,
  OpenResponsesCodeInterpreterCall,
  OpenResponsesMCPCall,
])
export type HostedToolItem = Schema.Schema.Type<typeof HostedToolItem>

export const CompactionItem = Schema.Struct({
  type: Schema.Literal("compaction"),
  id: optionalNull(Schema.String),
  encrypted_content: Schema.String,
})

// Kept out of the baseline `InputItem` union: only the OpenAI extension accepts it.
export type ConfigurationUpdate = {
  readonly type: "configuration_update"
  readonly reasoning: { readonly effort: OpenResponsesOptions.ReasoningEffort }
}

export type HostedToolReplayItem = { readonly type: string; readonly id: string; readonly [key: string]: unknown }

export type Tool = {
  readonly type: "function"
  readonly name: string
  readonly description: string
  readonly parameters: JsonObject
  readonly strict?: boolean
  readonly async?: true
}

export type CustomTool = {
  readonly type: "custom"
  readonly name: string
  readonly description: string
  readonly format:
    | { readonly type: "text" }
    | { readonly type: "grammar"; readonly syntax: "lark" | "regex"; readonly definition: string }
  readonly async?: true
}

export type HostedTool = { readonly type: string; readonly [key: string]: unknown }

type NamedTool = { readonly type: "function" | "custom"; readonly name: string }

// `function_call_output.output` accepts either a plain string or an ordered
// array of content items so tools can return images and files in addition to text.
// https://www.openresponses.org/reference
export type InputItem =
  | typeof CompactionItem.Type
  | ConfigurationUpdate
  // Tools added mid-conversation. Only the OpenAI extension lowers it; other hosts fold tool updates.
  | {
      readonly type: "additional_tools"
      readonly role: "developer"
      readonly tools: ReadonlyArray<Tool | CustomTool | HostedTool>
    }
  | { readonly type: "message"; readonly role: "system" | "developer"; readonly content: string }
  | {
      readonly type: "message"
      readonly role: "user"
      readonly content: ReadonlyArray<OpenResponsesInputContent>
      readonly id?: string
      readonly status?: string
    }
  | {
      readonly type: "message"
      readonly id?: string
      readonly role: "assistant"
      readonly content: ReadonlyArray<typeof OpenResponsesOutputText.Type>
      readonly phase?: MessagePhase
      readonly status?: string
    }
  | typeof OpenResponsesReasoningItem.Type
  | {
      readonly type: "function_call"
      readonly id?: string
      readonly call_id: string
      readonly name: string
      readonly namespace?: string
      readonly arguments: string
      readonly status?: string
      readonly async?: true
    }
  | {
      readonly type: "function_call_output" | "custom_tool_call_output"
      readonly call_id: string
      readonly output: string | ReadonlyArray<OpenResponsesInputContent>
    }
  | {
      readonly type: "custom_tool_call"
      readonly id?: string
      readonly call_id: string
      readonly name: string
      readonly input: string
      readonly status?: string
      readonly async?: true
    }
  | HostedToolItem
  | HostedToolReplayItem

// Mutable counterpart of the schema reasoning item so `lowerMessages` can fold
// multiple streamed summary parts into the same item before flushing.
type OpenResponsesReasoningInput = {
  type: "reasoning"
  id?: string
  summary: Array<{ type: "summary_text"; text: string }>
  encrypted_content?: string | null
}
export type ToolChoice =
  | "auto"
  | "none"
  | "required"
  | NamedTool
  | {
      readonly type: "allowed_tools"
      readonly mode: "auto" | "none" | "required"
      readonly tools: ReadonlyArray<NamedTool>
    }

// Fields shared between the HTTP body and the WebSocket `response.create`
// message. The HTTP body adds `stream: true`; the WebSocket message adds
// `type: "response.create"`.
export type CoreBody = {
  readonly model: string
  readonly input: ReadonlyArray<InputItem>
  readonly instructions?: string
  readonly tools?: ReadonlyArray<Tool | CustomTool | HostedTool>
  readonly tool_choice?: ToolChoice
  readonly store?: boolean
  readonly metadata?: Readonly<Record<string, string>>
  readonly safety_identifier?: string
  readonly stream_options?: { readonly include_obfuscation?: boolean }
  readonly top_logprobs?: number
  readonly truncation?: typeof OpenResponsesOptions.TruncationSchema.Type
  readonly service_tier?: OpenResponsesOptions.ServiceTier
  readonly prompt_cache_key?: string
  readonly include?: ReadonlyArray<OpenResponsesOptions.ResponseIncludable>
  readonly reasoning?: {
    readonly effort?: OpenResponsesOptions.ReasoningEffort
    readonly summary?: "auto" | "concise" | "detailed"
  }
  readonly text?: { readonly verbosity?: OpenResponsesOptions.TextVerbosity }
  readonly max_output_tokens?: number
  readonly max_tool_calls?: number
  readonly parallel_tool_calls?: boolean
  readonly temperature?: number
  readonly top_p?: number
  readonly presence_penalty?: number
  readonly frequency_penalty?: number
}

export type OpenResponsesBody = CoreBody & { readonly stream: true }

export const OpenResponsesUsage = Schema.StructWithRest(
  Schema.Struct({
    input_tokens: lenient(Schema.Number),
    input_tokens_details: optionalNull(
      Schema.StructWithRest(
        Schema.Struct({
          cached_tokens: lenient(Schema.Number),
          cache_write_tokens: lenient(Schema.Number),
        }),
        [JsonObject],
      ),
    ),
    output_tokens: lenient(Schema.Number),
    output_tokens_details: optionalNull(
      Schema.StructWithRest(Schema.Struct({ reasoning_tokens: lenient(Schema.Number) }), [JsonObject]),
    ),
    total_tokens: lenient(Schema.Number),
  }),
  [JsonObject],
)
type OpenResponsesUsage = Schema.Schema.Type<typeof OpenResponsesUsage>

// The spec requires `id` on every output item, but some gateways drop it from
// later item events (Bedrock Mantle renames it to `item_id` on
// `output_item.done` and `response.completed.output`). Decode it as optional
// and let `normalize` recover or mint it once before the parser runs.
// https://www.openresponses.org/specification#extending-items
export const StreamItem = Schema.StructWithRest(
  Schema.Struct({
    type: Schema.String,
    id: optionalNullish(Schema.String),
    call_id: optionalNullish(Schema.String),
    name: optionalNullish(Schema.String),
    namespace: optionalNullish(Schema.String),
    arguments: optionalNullish(Schema.String),
    encrypted_content: optionalNull(Schema.String),
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)
export type StreamItem = Schema.Schema.Type<typeof StreamItem>
export type OutputItem = StreamItem & { readonly id: string }

// Responses-compatible providers put error details at the top level, under `error`, or under
// `response.error`, and gateways reshape them freely: strings, numeric codes, extra fields. Those
// fields decode as opaque values and `errorDetail` reads them defensively, so an error frame can
// only fail on invalid JSON and otherwise always classifies with the raw body as the fallback.
// https://www.openresponses.org/specification
const asText = (value: unknown) =>
  typeof value === "string" && value.length > 0 ? value : typeof value === "number" ? String(value) : undefined

const TypedEvent = Schema.StructWithRest(
  Schema.Struct({
    type: Schema.String,
    delta: optionalNullish(Schema.String),
    arguments: optionalNullish(Schema.String),
    text: optionalNullish(Schema.String),
    // Kept strict: item-scoped events always carry an id, so null means a broken stream.
    item_id: Schema.optional(Schema.String),
    output_index: optionalNullish(Schema.Number),
    summary_index: optionalNullish(Schema.Number),
    content_index: optionalNullish(Schema.Number),
    // OutputItemAdded/Done permit a null item in the Open Responses OpenAPI schema.
    item: optionalNull(StreamItem),
    response: optionalNullish(
      Schema.StructWithRest(
        Schema.Struct({
          id: optionalNullish(Schema.String),
          service_tier: optionalNull(Schema.String),
          incomplete_details: optionalNull(Schema.Struct({ reason: optionalNullish(Schema.String) })),
          output: optionalNullish(Schema.Array(StreamItem)),
          usage: optionalNull(OpenResponsesUsage),
          error: Schema.optional(Schema.Unknown),
        }),
        [Schema.Record(Schema.String, Schema.Unknown)],
      ),
    ),
    code: Schema.optional(Schema.Unknown),
    message: Schema.optional(Schema.Unknown),
    error: Schema.optional(Schema.Unknown),
    status: Schema.optional(Schema.Unknown),
    status_code: Schema.optional(Schema.Unknown),
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)
export const Event = withUntypedFrames(TypedEvent)
export type Event = Schema.Schema.Type<typeof Event>
const isOptionalString = (value: unknown) => value === undefined || typeof value === "string"
const isOptionalNumber = (value: unknown) => value === undefined || typeof value === "number"

// Delta events carry no item or response, only these scalars. The event schema drops a null one, so null isn't plain.
const isPlainDeltaEvent = (event: unknown) =>
  ProviderShared.isRecord(event) &&
  typeof event.type === "string" &&
  event.item === undefined &&
  event.response === undefined &&
  isOptionalString(event.delta) &&
  isOptionalString(event.arguments) &&
  isOptionalString(event.text) &&
  isOptionalString(event.item_id) &&
  isOptionalNumber(event.output_index) &&
  isOptionalNumber(event.summary_index) &&
  isOptionalNumber(event.content_index)

const StreamEventJson = Protocol.jsonDeltaEvent(Event, isPlainDeltaEvent)
export type NormalizedEvent = Event & { readonly item?: OutputItem | null }

/** Decodes one WebSocket frame. */
export const decodeChannelEvent = Schema.decodeUnknownEffect(StreamEventJson)

export interface ProviderAdapter {
  readonly id: string
  readonly name: string
  readonly nativeTool?: (native: NonNullable<ToolDefinition["native"]>) => Effect.Effect<HostedTool, AIError>
  readonly lowerMedia?: (input: {
    readonly part: MediaPart
    readonly media: Media.Inline | undefined
    readonly request: TextRequest
  }) => MediaInput | undefined
  readonly restoreHostedToolItem?: (item: unknown) => HostedToolReplayItem | undefined
  /** Lowers a `Message.tools(...)` marker sent in place; routes without it must fold tool updates. */
  readonly lowerToolChanges?: (changes: ToolChanges) => Effect.Effect<ReadonlyArray<InputItem>, AIError>
}

const BASE_ADAPTER: ProviderAdapter = { id: ADAPTER, name: NAME }

export interface ParserState {
  readonly provider: TextRequest["model"]["provider"]
  readonly completedCompactions: ReadonlySet<string>
  readonly id: string
  readonly name: string
  readonly metadataKey: string
  readonly tools: ToolStream.State<string>
  readonly custom: ReadonlyMap<string, OpenAIFreeform.Custom>
  readonly hasFunctionCall: boolean
  readonly lifecycle: Lifecycle.State
  readonly outputItems: Readonly<Record<number, string>>
  readonly message: { readonly id: string; readonly phase: MessagePhase | null | undefined } | undefined
  readonly reasoningItems: Readonly<Record<string, ReasoningStreamItem>>
}

type ReasoningSummaryStatus = "active" | "can-conclude" | "concluded"

interface ReasoningStreamItem {
  readonly encryptedContent: string | null | undefined
  // Keyed by the wire protocol's numeric `summary_index`. JS object keys coerce to
  // strings, but typing the map as `Record<number, ...>` documents intent
  // and matches the wire field.
  readonly summaryParts: Readonly<Record<number, ReasoningSummaryStatus>>
  // Only one summary fragment is open at a time. Raw content shares :0 on screen.
  readonly summary?: string
  readonly raw?: Readonly<Record<number, string>>
  readonly final?: "raw" | "summary"
  readonly corrected?: boolean
}

// =============================================================================
// Request Lowering
// =============================================================================
export const lowerTool = Effect.fnUntraced(function* (protocolName: string, tool: ToolDefinition) {
  if (tool.native !== undefined)
    return yield* ProviderShared.invalidRequest(`${protocolName} does not support provider-native tool ${tool.name}`)
  return {
    type: "function" as const,
    name: tool.name,
    description: tool.description,
    parameters: tool.inputSchema,
    // The common tool definition does not currently express Responses strict-schema policy.
    strict: false,
    ...asyncFlag(tool),
  }
})

export const lowerCustomTool = (tool: ToolDefinition, custom: OpenAIFreeform.Custom) => {
  const grammar = OpenAIFreeform.grammar(custom)
  return {
    type: "custom" as const,
    name: tool.name,
    description: OpenAIFreeform.description(tool, custom),
    format: grammar ? { type: "grammar" as const, ...grammar } : { type: "text" as const },
    ...asyncFlag(tool),
  }
}

// `applyAsyncTools` drops `async` from tools on routes without async tools.
const asyncFlag = (tool: ToolDefinition) => (tool.async ? { async: true as const } : {})

export const lowerTools = (
  tools: ReadonlyArray<ToolDefinition>,
  adapter: ProviderAdapter,
  custom: ReadonlyMap<string, OpenAIFreeform.Custom>,
) =>
  Effect.forEach(tools, (tool): Effect.Effect<Tool | CustomTool | HostedTool, AIError> => {
    if (tool.native !== undefined && adapter.nativeTool) return adapter.nativeTool(tool.native)
    const definition = custom.get(tool.name)
    return definition ? Effect.succeed(lowerCustomTool(tool, definition)) : lowerTool(adapter.name, tool)
  })

export const namedTool = (name: string, custom: ReadonlyMap<string, OpenAIFreeform.Custom>) => ({
  type: custom.has(name) ? ("custom" as const) : ("function" as const),
  name,
})

export const lowerToolChoice = (
  toolChoice: NonNullable<TextRequest["toolChoice"]>,
  custom: ReadonlyMap<string, OpenAIFreeform.Custom>,
) =>
  ProviderShared.matchToolChoice(toolChoice, {
    auto: () => "auto" as const,
    none: () => "none" as const,
    required: () => "required" as const,
    tool: (toolName) => namedTool(toolName, custom),
  })

// Server-issued item ids need a nonempty prefix and suffix, but the prefix is
// provider-defined and does not necessarily identify the item's semantic type.
const itemID = (native: NativeMetadata | undefined, metadataKey: string) => {
  const metadata = native?.[metadataKey]
  if (!metadata || typeof metadata.itemId !== "string") return undefined
  const separator = metadata.itemId.indexOf("_")
  return separator > 0 && separator < metadata.itemId.length - 1 ? metadata.itemId : undefined
}

// A call replays as the type its tool is declared with now; the item id only survives when that type is unchanged.
// An async call keeps its `async` flag, which lets its output arrive in a later request: one the response marked, or
// one with a running result, such as a call another provider made.
const lowerToolCall = (
  part: ToolCallPart,
  metadataKey: string,
  custom: OpenAIFreeform.Custom | undefined,
  async: boolean,
): InputItem => {
  const id = OpenAIFreeform.keepsItemID(part.native, metadataKey, custom !== undefined)
    ? itemID(part.native, metadataKey)
    : undefined
  const flag = async ? { async: true as const } : {}
  if (custom)
    return {
      type: "custom_tool_call",
      ...(id === undefined ? {} : { id }),
      call_id: part.id,
      name: part.name,
      input: OpenAIFreeform.toRaw(custom, part.input, part.native?.[metadataKey]?.header),
      status: "completed",
      ...flag,
    }
  return {
    type: "function_call",
    ...(id === undefined ? {} : { id }),
    call_id: part.id,
    name: part.name,
    namespace: part.namespace,
    arguments: ProviderShared.encodeJson(part.input === undefined ? {} : part.input),
    // Responses returns calls as completed; replaying them the same way keeps continuation prefixes matching.
    status: "completed",
    ...flag,
  }
}

const lowerReasoning = (part: ReasoningPart, metadataKey: string): OpenResponsesReasoningInput | undefined => {
  const metadata = part.native?.[metadataKey]
  if (!metadata) return undefined
  const id = itemID(part.native, metadataKey)
  const encryptedContent =
    typeof metadata.reasoningEncryptedContent === "string" || metadata.reasoningEncryptedContent === null
      ? metadata.reasoningEncryptedContent
      : undefined
  if (part.text.length === 0 && !encryptedContent) return undefined
  return {
    type: "reasoning",
    ...(id === undefined ? {} : { id }),
    summary: part.text.length > 0 ? [{ type: "summary_text", text: part.text }] : [],
    encrypted_content: encryptedContent,
  }
}

const decodeImageDetail = ProviderShared.validateWith(Schema.decodeUnknownEffect(OpenResponsesInputImage.fields.detail))
const decodeMessageMetadata = ProviderShared.validateWith(Schema.decodeUnknownEffect(MessageMetadata))

const lowerMedia = Effect.fnUntraced(function* (part: MediaPart, request: TextRequest, adapter: ProviderAdapter) {
  const media = part.media.inline()
  const providerMedia = adapter.lowerMedia?.({ part, media, request })
  if (providerMedia) return providerMedia
  const rawDetail = part.native?.[metadataKey(request.model)]?.detail
  const detail = rawDetail === undefined ? undefined : yield* decodeImageDetail(rawDetail)
  const mime = part.media.mediaType.toLowerCase()
  const url = ProviderShared.mediaUrl(part.media)
  const location = url ?? (yield* ProviderShared.requireInlineMedia(adapter.name, part.media)).dataUrl
  if (part.media.kind !== "image") {
    if (part.media.kind === "video") return { type: "input_video" as const, video_url: location }
    if (url) return { type: "input_file" as const, file_url: url, detail }
    return {
      type: "input_file" as const,
      filename: part.filename ?? (mime === "application/pdf" ? "document.pdf" : "file"),
      detail,
      file_data: location,
    }
  }
  return {
    type: "input_image" as const,
    image_url: location,
    detail: detail ?? "auto",
  }
})

const lowerUserContent = Effect.fnUntraced(function* (
  part: UserMessage["content"][number],
  request: TextRequest,
  adapter: ProviderAdapter,
) {
  if (part.type === "text") return { type: "input_text" as const, text: part.text }
  return yield* lowerMedia(part, request, adapter)
})

// Tool results may carry structured text, images, and files. Keep media as provider-native
// content instead of JSON-stringifying base64 into a prompt string.
const lowerToolResultContentItem = Effect.fnUntraced(function* (
  item: ToolContent,
  request: TextRequest,
  adapter: ProviderAdapter,
) {
  if (item.type === "text") return { type: "input_text" as const, text: item.text }
  return yield* lowerMedia(ProviderShared.toolFileMedia(item), request, adapter)
})

const lowerToolResultOutput = Effect.fnUntraced(function* (
  part: ToolResultPart,
  request: TextRequest,
  adapter: ProviderAdapter,
) {
  // Text/json/error results are encoded as a plain string for backward
  // compatibility with existing cassettes and provider expectations.
  if (part.result.type !== "content") return ProviderShared.toolResultText(part)
  // Preserve the narrowed array element type when compiled through a consumer package.
  const content: ReadonlyArray<ToolContent> = part.result.value
  return yield* Effect.forEach(content, (item) => lowerToolResultContentItem(item, request, adapter))
})

const DEFAULT_EFFORT = "medium"

// Meta's Muse models share Meta's Responses quirks directly or through a gateway (OpenCode Zen, OpenRouter). The
// model carries no lab or family, and a gateway's base URL isn't Meta's, so the provider and model ID are the signal.
const servedByMeta = (request: TextRequest) =>
  request.model.provider === "meta" || /(?:^|\/)muse-/i.test(request.model.id)

// Workaround: Meta's Responses API takes media only in user messages and can't see video or audio in a tool output
// (it rejects audio with "input[N].output[M] did not match any supported type";
// https://dev.meta.ai/docs/media-understanding). Moves both to a user message after the complete result batch; the
// output keeps its text.
const attachToolMedia = (items: ReadonlyArray<InputItem>) => {
  const input: InputItem[] = []
  const media: MediaInput[] = []
  const flush = () => {
    if (media.length > 0) input.push({ type: "message", role: "user", content: media.splice(0) })
  }
  for (const item of items) {
    if (!isToolOutput(item)) {
      flush()
      input.push(item)
      continue
    }
    if (typeof item.output === "string") {
      input.push(item)
      continue
    }
    const moved = item.output.filter(isMovedMedia)
    const content = item.output.filter((part) => !isMovedMedia(part))
    media.push(...moved)
    input.push({
      ...item,
      output:
        content.length === 0 && moved.length > 0
          ? `${moved.every((part) => part.type === "input_video") ? "Video" : moved.some((part) => part.type === "input_video") ? "Media" : "Audio"} attached in the following user message.`
          : content,
    })
  }
  flush()
  return input
}

const isMovedMedia = (part: OpenResponsesInputContent): part is MediaInput =>
  part.type === "input_video" ||
  part.type === "input_audio" ||
  (part.type === "input_file" && part.file_data?.toLowerCase().startsWith("data:audio/") === true)

// Hosted replay items have an open `type`, so a plain tag check does not narrow the union.
const isToolOutput = (
  item: InputItem,
): item is Extract<InputItem, { type: "function_call_output" | "custom_tool_call_output" }> =>
  item.type === "function_call_output" || item.type === "custom_tool_call_output"

export const lowerMessages = Effect.fnUntraced(function* (request: TextRequest, adapter: ProviderAdapter) {
  const input: InputItem[] = []
  const key = metadataKey(request.model)
  const custom = OpenAIFreeform.tools(request)
  // A call's output only follows the whole assistant turn, and Meta rejects a commentary message replayed while a
  // call is waiting for it. Text after a call keeps its place without the phase there; other providers keep the phase.
  const pendingCommentaryRejected = servedByMeta(request)
  const asyncTools = asyncToolsEnabled(request)
  const running = new Set(
    request.messages.flatMap((message) =>
      message.role === "tool" ? message.content.flatMap((part) => (part.running ? [part.id] : [])) : [],
    ),
  )
  const asyncCall = (part: ToolCallPart) => asyncTools && (part.native?.[key]?.async === true || running.has(part.id))
  const customTool = (part: ToolCallPart | ToolResultPart) =>
    part.namespace === undefined ? custom.get(part.name) : undefined

  for (const message of request.messages) {
    const rawMetadata = message.role === "user" || message.role === "assistant" ? message.native?.[key] : undefined
    const metadata = rawMetadata === undefined ? undefined : yield* decodeMessageMetadata(rawMetadata)
    if (message.role === "system") {
      const update = effortUpdate(message)
      if (update) {
        // Consecutive updates are rejected, so a newer one replaces its predecessor.
        const last = input.at(-1)
        if (last !== undefined && "type" in last && last.type === "configuration_update") input.pop()
        input.push({ type: "configuration_update", reasoning: { effort: update.effort ?? DEFAULT_EFFORT } })
        continue
      }
      // Planning folds every marker on routes whose protocol has no `toolUpdates`, so only adapters with
      // `lowerToolChanges` see one.
      const tools = toolsUpdate(message)
      if (tools && adapter.lowerToolChanges) {
        input.push(...(yield* adapter.lowerToolChanges(tools)))
        if (message.content.length === 0) continue
      }
      input.push({
        type: "message",
        role: "developer",
        content: ProviderShared.joinText(yield* ProviderShared.systemUpdateText(adapter.name, message)),
      })
      continue
    }

    if (message.role === "user") {
      const content = yield* Effect.forEach(message.content, (part) => lowerUserContent(part, request, adapter))
      if (content.length > 0)
        input.push({ type: "message", role: "user", content, id: metadata?.itemId, status: metadata?.status })
      continue
    }

    if (message.role === "assistant") {
      const content: TextPart[] = []
      const reasoningItems: Record<string, OpenResponsesReasoningInput> = {}
      const hostedToolItems = new Set<string>()
      let calledTool = false
      const flushText = () => {
        if (content.length === 0) return
        const groups = content.reduce<
          Array<{ id: string | undefined; phase: MessagePhase | null | undefined; parts: TextPart[] }>
        >((groups, part) => {
          const partMetadata = part.native?.[key]
          const id = itemID(part.native, key) ?? metadata?.itemId
          const partPhase = messagePhase(partMetadata?.phase)
          const declared = partPhase === undefined ? metadata?.phase : partPhase
          const phase = calledTool && declared === "commentary" && pendingCommentaryRejected ? undefined : declared
          const group = groups.at(-1)
          if (group && group.id === id && group.phase === phase) group.parts.push(part)
          else groups.push({ id, phase, parts: [part] })
          return groups
        }, [])
        input.push(
          ...groups.map((group) => ({
            type: "message" as const,
            ...(group.id === undefined ? {} : { id: group.id }),
            role: "assistant" as const,
            // Replayed text is a finished input item, even if generation was cut short.
            status: "completed",
            content: group.parts.map((part) => ({ type: "output_text" as const, text: part.text })),
            ...(group.phase === undefined ? {} : { phase: group.phase }),
          })),
        )
        content.splice(0, content.length)
      }
      for (const part of message.content) {
        if (part.type === "compaction") {
          flushText()
          if (part.provider !== request.model.provider || part.encrypted === undefined)
            return yield* ProviderShared.invalidRequest(
              "Compaction state must be replayed to its originating provider and API",
            )
          input.push({ type: "compaction", id: part.id, encrypted_content: part.encrypted })
          continue
        }
        if (part.type === "text") {
          content.push(part)
          continue
        }
        if (part.type === "reasoning") {
          flushText()
          const reasoning = lowerReasoning(part, key)
          if (!reasoning) continue
          const existing = reasoning.id === undefined ? undefined : reasoningItems[reasoning.id]
          if (existing) {
            existing.summary.push(...reasoning.summary)
            if (typeof reasoning.encrypted_content === "string")
              existing.encrypted_content = reasoning.encrypted_content
            continue
          }
          if (reasoning.id !== undefined) reasoningItems[reasoning.id] = reasoning
          input.push(reasoning)
          continue
        }
        if (part.type === "tool-call") {
          flushText()
          if (part.providerExecuted === true) continue
          input.push(lowerToolCall(part, key, customTool(part), asyncCall(part)))
          calledTool = true
          continue
        }
        if (part.type === "tool-result" && part.providerExecuted === true) {
          flushText()
          const id = itemID(part.native, key)
          const hosted =
            part.result.type !== "json"
              ? undefined
              : Schema.is(HostedToolItem)(part.result.value)
                ? part.result.value
                : adapter.restoreHostedToolItem?.(part.result.value)
          if (id !== undefined && hosted?.id === id) {
            if (!hostedToolItems.has(id)) {
              input.push(hosted)
              hostedToolItems.add(id)
            }
            continue
          }
          const content: ReadonlyArray<ToolContent> =
            part.result.type === "content"
              ? part.result.value
              : [{ type: "text", text: ProviderShared.toolResultText(part) }]
          input.push({
            type: "message",
            role: "user",
            content: yield* Effect.forEach(content, (item) => lowerToolResultContentItem(item, request, adapter)),
          })
          continue
        }
        if (part.type === "media") {
          flushText()
          // Responses has no assistant-authored image item; replay generated media (e.g. from Gemini) as user input.
          input.push({
            type: "message",
            role: "user",
            content: [yield* lowerMedia(part, request, adapter)],
          })
          continue
        }
        return yield* ProviderShared.unsupportedContent(adapter.name, "assistant", [
          "text",
          "reasoning",
          "tool-call",
          "tool-result",
          "media",
        ])
      }
      flushText()
      continue
    }

    for (const part of message.content) {
      // An async call's running result has no output: the call stays unanswered until its final result.
      if (part.running) continue
      input.push({
        type: customTool(part) ? "custom_tool_call_output" : "function_call_output",
        call_id: part.id,
        output: yield* lowerToolResultOutput(part, request, adapter),
      })
    }
  }

  return input
})

// The system prompt leads `input` as a developer message: GPT-6.2 models never cache top-level `instructions`.
export const lowerConversation = Effect.fnUntraced(function* (request: TextRequest, adapter: ProviderAdapter) {
  const system = ProviderShared.joinText(request.system)
  const messages = yield* lowerMessages(request, adapter)
  return {
    model: request.model.id,
    input: [
      ...(system ? [{ type: "message" as const, role: "developer" as const, content: system }] : []),
      ...(servedByMeta(request) ? attachToolMedia(messages) : messages),
    ],
  }
})

export const lowerGeneration = (request: TextRequest, options = OpenResponsesOptions.resolve(request)) => {
  const cacheKey = ProviderShared.promptCacheKey(request)
  const parallelToolCalls = resolveParallelToolCalls(request, options)
  return {
    stream: true as const,
    max_output_tokens: request.maxTokens,
    temperature: request.temperature,
    top_p: request.topP,
    presence_penalty: request.presencePenalty,
    frequency_penalty: request.frequencyPenalty,
    ...(options.store !== undefined ? { store: options.store } : {}),
    ...(options.metadata ? { metadata: options.metadata } : {}),
    ...(options.safetyIdentifier ? { safety_identifier: options.safetyIdentifier } : {}),
    ...(options.streamOptions?.includeObfuscation !== undefined
      ? { stream_options: { include_obfuscation: options.streamOptions.includeObfuscation } }
      : {}),
    ...(options.topLogprobs !== undefined ? { top_logprobs: options.topLogprobs } : {}),
    ...(cacheKey ? { prompt_cache_key: cacheKey } : {}),
    ...(options.include ? { include: options.include } : {}),
    ...(options.reasoningEffort || options.reasoningSummary
      ? { reasoning: { effort: options.reasoningEffort, summary: options.reasoningSummary } }
      : {}),
    ...(options.textVerbosity ? { text: { verbosity: options.textVerbosity } } : {}),
    ...(options.serviceTier ? { service_tier: options.serviceTier } : {}),
    ...(options.maxToolCalls !== undefined ? { max_tool_calls: options.maxToolCalls } : {}),
    ...(parallelToolCalls !== undefined ? { parallel_tool_calls: parallelToolCalls } : {}),
    ...(options.truncation ? { truncation: options.truncation } : {}),
  }
}

export const resolveParallelToolCalls = (request: TextRequest, options = OpenResponsesOptions.resolve(request)) => {
  const configured = options.parallelToolCalls
  if (configured !== undefined) return configured
  const disabled = request.toolChoice?.disableParallelToolUse
  return disabled === undefined ? undefined : !disabled
}

export const allowedToolChoice = (
  options: OpenResponsesOptions.Resolved,
  custom: ReadonlyMap<string, OpenAIFreeform.Custom>,
) => {
  const allowed = options.allowedTools
  if (!allowed) return undefined
  return {
    type: "allowed_tools" as const,
    mode: allowed.mode,
    tools: allowed.toolNames.map((name) => namedTool(name, custom)),
  }
}

export const lowerChoice = <Choice = ToolChoice>(
  request: TextRequest,
  options: OpenResponsesOptions.Resolved,
  custom: ReadonlyMap<string, OpenAIFreeform.Custom>,
  lower: (choice: NonNullable<TextRequest["toolChoice"]>) => Choice = (choice) =>
    lowerToolChoice(choice, custom) as Choice,
): ToolChoice | Choice | undefined =>
  ProviderShared.flattenTools(request.tools).length === 0 && !addsTools(request)
    ? undefined
    : (allowedToolChoice(options, custom) ?? (request.toolChoice ? lower(request.toolChoice) : undefined))

/** Expects tool namespaces already flattened, as `protocol.body.from` passes it; otherwise run `ProviderShared.flattenRequest` first. */
export const fromRequestWithAdapter = Effect.fn("OpenResponses.fromRequestWithAdapter")(function* (
  request: TextRequest,
  adapter: ProviderAdapter,
): Effect.fn.Return<OpenResponsesBody, AIError> {
  const definitions = ProviderShared.flattenTools(request.tools)
  const options = OpenResponsesOptions.resolve(request)
  const custom = OpenAIFreeform.tools(request)
  const updates = resolveEffortUpdates(request, options.reasoningEffort)
  return {
    ...(yield* lowerConversation(updates.request, adapter)),
    ...lowerGeneration(request, { ...options, reasoningEffort: updates.effort }),
    tools: definitions.length === 0 ? undefined : yield* lowerTools(definitions, adapter, custom),
    tool_choice: lowerChoice(request, options, custom),
  }
})

/** Expects tool namespaces already flattened, as `protocol.body.from` passes it; otherwise run `ProviderShared.flattenRequest` first. */
export const fromRequest = (request: TextRequest) => fromRequestWithAdapter(request, BASE_ADAPTER)

export const nativeKeys = Object.keys(OpenResponsesOptions.Options.fields)

// =============================================================================
// Stream Parsing
// =============================================================================
// Responses APIs report `input_tokens` (inclusive total) with a
// cached-read and cache-write subsets, and `output_tokens` (inclusive total)
// with a `reasoning_tokens` subset. Pass the totals through and derive the
// non-cached breakdown.
export const mapUsage = (
  usage: OpenResponsesUsage | null | undefined,
  metadataKey: string,
  ...frames: ReadonlyArray<unknown>
) => {
  if (!usage) return undefined
  const cached = usage.input_tokens_details?.cached_tokens
  const cacheWrite = usage.input_tokens_details?.cache_write_tokens
  const reasoning = usage.output_tokens_details?.reasoning_tokens
  const nonCached = ProviderShared.subtractTokens(usage.input_tokens, ProviderShared.sumTokens(cached, cacheWrite))
  return new Usage({
    inputTokens: usage.input_tokens,
    outputTokens: usage.output_tokens,
    nonCachedInputTokens: nonCached,
    cacheReadInputTokens: cached,
    cacheWriteInputTokens: cacheWrite,
    reasoningTokens: reasoning,
    totalTokens: ProviderShared.totalTokens(usage.input_tokens, usage.output_tokens, usage.total_tokens),
    ...ProviderShared.reportedBilling(usage, ...frames),
    native: { [metadataKey]: usage },
  })
}

// GitHub Copilot lists the filters that ran; the blocking one names its rule in `content_filter_raw`.
const decodeContentFilters = Schema.decodeUnknownOption(
  Schema.Array(
    Schema.Struct({
      source_type: Schema.optional(Schema.String),
      blocked: Schema.optional(Schema.Boolean),
      content_filter_raw: Schema.optional(
        Schema.Array(
          Schema.Struct({
            action: Schema.optional(Schema.String),
            label: Schema.optional(Schema.String),
            result: Schema.optional(Schema.Unknown),
          }),
        ),
      ),
      content_filter_results: Schema.optional(Schema.Unknown),
    }),
  ),
)

const contentFilterCategory = (raw: unknown) => {
  const blocked = Option.getOrElse(decodeContentFilters(raw), () => []).filter((filter) => filter.blocked)
  const filter = blocked.find((item) => item.source_type === "completion") ?? blocked[0]
  if (!filter) return undefined
  return (
    filter.content_filter_raw?.find((rule) => rule.action === "BLOCK" && rule.result === true)?.label ??
    ProviderShared.contentFilterCategory(filter.content_filter_results)
  )
}

const mapFinishReason = (event: Event, hasFunctionCall: boolean): FinishReason => {
  const reason = event.response?.incomplete_details?.reason
  if (reason === undefined) {
    if (hasFunctionCall) return "tool-calls"
    if (event.type === "response.incomplete") return "unknown"
    return "stop"
  }
  if (reason === "max_output_tokens") return "length"
  if (reason === "content_filter") return "content-filter"
  if (reason === "reasoning_deadline_exceeded") return hasFunctionCall ? "tool-calls" : "stop"
  return hasFunctionCall ? "tool-calls" : "unknown"
}

export const metadataKey = (model: TextRequest["model"]) => model.api.metadataKey ?? "openresponses"

export const nativeMetadata = (state: ParserState, metadata: Record<string, unknown>): NativeMetadata => ({
  [state.metadataKey]: metadata,
})

export type StepResult = readonly [ParserState, ReadonlyArray<StreamEvent>]

const NO_EVENTS: StepResult["1"] = []

// `response.completed` / `response.incomplete` are clean finishes that emit a
// `finish` event; `response.failed` and `error` are hard failures. All four end
// the stream, so keep this set aligned with `step` and the protocol's terminal predicate.
const TERMINAL_TYPES = new Set(["error", "response.completed", "response.incomplete", "response.failed"])
export const terminal = (event: Event) => TERMINAL_TYPES.has(event.type)

const onOutputTextDelta = (state: ParserState, event: Event, id: string): StepResult => {
  if (!event.delta || state.message?.id !== id) return [state, NO_EVENTS]
  const events: StreamEvent[] = []
  const phase = state.message.phase
  const metadata = nativeMetadata(state, { itemId: id, ...(phase === undefined ? {} : { phase }) })
  const lifecycle = Lifecycle.textStart(state.lifecycle, events, id, metadata)
  return [{ ...state, lifecycle: Lifecycle.textDelta(lifecycle, events, id, event.delta) }, events]
}

const onOutputTextDone = (state: ParserState, event: Event, id: string): StepResult => {
  if (state.message?.id === id) {
    if (state.lifecycle.text.has(id) || event.text === undefined) return [state, NO_EVENTS]
    return onOutputTextDelta(state, { ...event, delta: event.text }, id)
  }
  const events: StreamEvent[] = []
  return [{ ...state, lifecycle: Lifecycle.textEnd(state.lifecycle, events, id) }, events]
}

const decodeMessagePart = Schema.decodeUnknownOption(
  Schema.Union([OpenResponsesOutputText, Schema.Struct({ type: Schema.tag("refusal"), refusal: Schema.String })]),
)

const decodeSummaryPart = Schema.decodeUnknownOption(OpenResponsesReasoningSummaryText)

const decodeReasoningPart = Schema.decodeUnknownOption(
  Schema.Struct({ type: Schema.tag("reasoning_text"), text: Schema.String }),
)

const joinReasoningText = (parts: ReadonlyArray<string | undefined>) => {
  if (!parts.some((part) => part !== undefined && part.length > 0)) return undefined
  return parts.filter((part) => part !== undefined).join("\n\n")
}

const outputItemID = (state: Pick<ParserState, "outputItems">, event: Event) =>
  event.output_index === undefined ? event.item_id : (state.outputItems[event.output_index] ?? event.item_id)

const ITEM_ID_PREFIX: Readonly<Record<string, string>> = {
  message: "msg",
  reasoning: "rs",
  function_call: "fc",
  custom_tool_call: "ctc",
  compaction: "cmp",
}

// An item adopts the id already open in its output slot, since GitHub Copilot
// sends a different id on every event, including the item's own done event.
// Otherwise it keeps its id or gets a locally minted one.
const resolveItem = (
  state: Pick<ParserState, "outputItems">,
  item: StreamItem,
  index: number | undefined,
): OutputItem => ({
  ...item,
  id:
    (index === undefined ? undefined : state.outputItems[index]) ??
    item.id ??
    `${ITEM_ID_PREFIX[item.type] ?? "item"}_${crypto.randomUUID().replaceAll("-", "")}`,
})

// Registered output slots are authoritative for `item_id` routing, and items
// are resolved here so everything downstream can rely on `item.id`.
export const normalize = (state: Pick<ParserState, "outputItems">, input: Event): NormalizedEvent => {
  const item_id = input.item_id === undefined ? undefined : outputItemID(state, input)
  if (!input.item && item_id === input.item_id) return input as NormalizedEvent
  return { ...input, item_id, item: input.item ? resolveItem(state, input.item, input.output_index) : input.item }
}

const startReasoningSummaryPart = (state: ParserState, itemID: string, index: number): StepResult => {
  const item = state.reasoningItems[itemID]
  if (!item || index === 0 || item.summaryParts[index] !== undefined) return [state, NO_EVENTS]

  const events: StreamEvent[] = []
  const lifecycle = Object.entries(item.summaryParts)
    .filter((entry) => entry[1] !== "concluded")
    .reduce(
      (lifecycle, entry) =>
        Lifecycle.reasoningEnd(
          lifecycle,
          events,
          `${itemID}:${entry[0]}`,
          nativeMetadata(state, { itemId: itemID }),
          item.raw || item.corrected ? (item.summary ?? "") : undefined,
        ),
      state.lifecycle,
    )
  return [
    {
      ...state,
      lifecycle: Lifecycle.reasoningStart(
        lifecycle,
        events,
        `${itemID}:${index}`,
        nativeMetadata(state, { itemId: itemID, reasoningEncryptedContent: item.encryptedContent ?? null }),
      ),
      reasoningItems: {
        ...state.reasoningItems,
        [itemID]: {
          ...item,
          summary: undefined,
          raw: undefined,
          final: undefined,
          corrected: undefined,
          summaryParts: {
            ...Object.fromEntries(
              Object.entries(item.summaryParts).map((entry) =>
                entry[1] === "concluded" ? entry : [entry[0], "concluded" as const],
              ),
            ),
            [index]: "active",
          },
        },
      },
    },
    events,
  ]
}

const onReasoningText = (state: ParserState, event: Event, itemID: string): StepResult => {
  const item = state.reasoningItems[itemID]
  const done = event.type.endsWith(".done")
  const text = done ? event.text : event.delta
  if (!item || text === undefined || (!text && event.type !== "response.reasoning_text.done")) return [state, NO_EVENTS]

  // Raw content indexes share the first live block, but each has its own final.
  const raw = event.type === "response.reasoning_text.delta" || event.type === "response.reasoning_text.done"
  const index = raw ? 0 : (event.summary_index ?? 0)
  if (item.summaryParts[index] === "concluded") return [state, NO_EVENTS]
  const [started, emitted] = startReasoningSummaryPart(state, itemID, index)
  const current = started.reasoningItems[itemID]
  const content = event.content_index ?? 0
  const previous = raw ? current.raw?.[content] : current.summary
  if (!text && previous === undefined) return [started, emitted]
  // Both channels feed one live block. A final for the other channel can
  // correct the saved text, but shouldn't append a second copy to the stream.
  const other = raw ? current.summary : current.raw
  const emit = !done || (previous === undefined && other === undefined)
  const value = done ? text : (previous ?? "") + text
  const next: ReasoningStreamItem = {
    ...current,
    ...(raw ? { raw: { ...current.raw, [content]: value } } : { summary: value }),
    final: !done || current.final === "summary" ? current.final : raw ? "raw" : "summary",
    corrected: current.corrected || (!emit && previous !== text),
  }
  const events: StreamEvent[] = [...emitted]
  const lifecycle =
    emit && text ? Lifecycle.reasoningDelta(started.lifecycle, events, `${itemID}:${index}`, text) : started.lifecycle
  return [{ ...started, lifecycle, reasoningItems: { ...started.reasoningItems, [itemID]: next } }, events]
}

// Completed item fields win. Between channels, a part final beats a draft;
// prefer the summary when both are final or both are drafts.
const reasoningText = (item: ReasoningStreamItem | undefined, content?: string) => {
  if (content !== undefined || !item) return content
  if (!item.raw) return item.corrected ? item.summary : undefined
  if (item.summary && item.final !== "raw") return item.summary
  const parts = Object.values(item.raw)
  return item.summary || item.corrected || parts.length > 1 ? parts.join("\n\n") : undefined
}

const reasoningMetadata = (state: ParserState, item: OutputItem) =>
  nativeMetadata(state, { itemId: item.id, reasoningEncryptedContent: item.encrypted_content ?? null })

// Responses APIs normally stream reasoning items in this order:
//   `output_item.added` (reasoning) →
//     `reasoning_summary_part.added` (index=0) →
//     `reasoning_summary_text.delta` →
//     `reasoning_summary_part.done` (index=0) →
//     (repeat for index>0) →
//   `output_item.done` (reasoning).
// `onOutputItemAdded` seeds the per-item entry, while each later part start is
// also an implicit boundary for the previous part. This keeps the common event
// lifecycle ordered when a compatible provider omits or delays a part-done event.
const onOutputItemAdded = (state: ParserState, event: NormalizedEvent): StepResult => {
  const item = event.item
  if (!item) return [state, NO_EVENTS]
  if (item.type === "message") {
    const phase = messagePhase(item.phase)
    // A new message closes earlier messages, including ones that never streamed.
    const events: StreamEvent[] = []
    const lifecycle = [...state.lifecycle.text]
      .filter((id) => id !== item.id)
      .reduce((lifecycle, id) => {
        const openPhase = state.message?.id === id ? state.message.phase : undefined
        return Lifecycle.textEnd(
          lifecycle,
          events,
          id,
          nativeMetadata(state, { itemId: id, ...(openPhase === undefined ? {} : { phase: openPhase }) }),
        )
      }, state.lifecycle)
    return [
      {
        ...state,
        lifecycle,
        message: {
          id: item.id,
          phase: phase === undefined && state.message?.id === item.id ? state.message.phase : phase,
        },
      },
      events,
    ]
  }
  if (item.type === "reasoning") {
    if (state.reasoningItems[item.id] !== undefined) return [state, NO_EVENTS]
    const events: StreamEvent[] = []
    return [
      {
        ...state,
        lifecycle: Lifecycle.reasoningStart(state.lifecycle, events, `${item.id}:0`, reasoningMetadata(state, item)),
        reasoningItems: {
          ...state.reasoningItems,
          [item.id]: {
            encryptedContent: item.encrypted_content,
            summaryParts: { 0: "active" },
          },
        },
      },
      events,
    ]
  }
  if ((item.type !== "function_call" && item.type !== "custom_tool_call") || !item.call_id) return [state, NO_EVENTS]
  if (state.tools[item.id] !== undefined) return [state, NO_EVENTS]
  const custom = item.type === "custom_tool_call"
  const metadata = callMetadata(state, item, custom)
  const events: StreamEvent[] = []
  const lifecycle = Lifecycle.start(state.lifecycle)
  const tools = ToolStream.start(state.tools, item.id, {
    id: item.call_id,
    name: item.name ?? "",
    namespace: item.namespace,
    input: custom ? "" : (item.arguments ?? ""),
    native: metadata,
  })
  const opened = custom
    ? ToolStream.append(tools, item.id, OpenAIFreeform.streamStart(state.custom.get(item.name ?? ""), rawInput(item)))
    : undefined
  return [
    { ...state, lifecycle, tools: opened?.tools ?? tools },
    [
      ...events,
      StreamEvent.toolInputStart({
        id: item.call_id,
        name: item.name ?? "",
        namespace: item.namespace,
        native: metadata,
      }),
      ...(opened?.events ?? []),
    ],
  ]
}

// An async call's flag is kept for replay.
const callMetadata = (state: ParserState, item: OutputItem, custom: boolean) =>
  nativeMetadata(state, {
    ...OpenAIFreeform.metadata(item.id, custom),
    ...(item.async === true ? { async: true } : {}),
  })

const rawInput = (item: OutputItem) => (typeof item.input === "string" ? item.input : "")

const onReasoningSummaryPartAdded = (state: ParserState, event: Event): StepResult => {
  if (event.item_id === undefined || event.summary_index === undefined) return [state, NO_EVENTS]
  return startReasoningSummaryPart(state, event.item_id, event.summary_index)
}

const onReasoningSummaryPartDone = (state: ParserState, event: Event): StepResult => {
  if (event.item_id === undefined || event.summary_index === undefined) return [state, NO_EVENTS]
  const item = state.reasoningItems[event.item_id]
  if (!item) return [state, NO_EVENTS]
  if (item.summaryParts[event.summary_index] !== "active") return [state, NO_EVENTS]
  return [
    {
      ...state,
      reasoningItems: {
        ...state.reasoningItems,
        [event.item_id]: {
          ...item,
          summaryParts: {
            ...item.summaryParts,
            [event.summary_index]: "can-conclude",
          },
        },
      },
    },
    NO_EVENTS,
  ]
}

const onFunctionCallArgumentsDelta = Effect.fnUntraced(function* (state: ParserState, event: Event) {
  if (event.item_id === undefined) return [state, NO_EVENTS] satisfies StepResult
  const tool = state.tools[event.item_id]
  if (!tool) return [state, NO_EVENTS] satisfies StepResult
  const final = event.type === "response.function_call_arguments.done" ? event.arguments : undefined
  if (event.type === "response.function_call_arguments.done" && final === undefined)
    return [state, NO_EVENTS] satisfies StepResult
  if (final !== undefined && !final.startsWith(tool.input))
    return [
      { ...state, tools: ToolStream.start(state.tools, event.item_id, { ...tool, input: final }) },
      NO_EVENTS,
    ] satisfies StepResult
  const delta = final === undefined ? event.delta : final.slice(tool.input.length)
  if (!delta) return [state, NO_EVENTS] satisfies StepResult
  const result = ToolStream.appendExisting(
    state.id,
    state.tools,
    event.item_id,
    delta,
    `${state.name} tool argument delta is missing its tool call`,
  )
  if (ToolStream.isError(result)) return yield* result
  const events: StreamEvent[] = []
  const lifecycle = result.events.length ? Lifecycle.start(state.lifecycle) : state.lifecycle
  events.push(...result.events)
  return [{ ...state, lifecycle, tools: result.tools }, events] satisfies StepResult
})

const onOutputItemDone = Effect.fnUntraced(function* (state: ParserState, item: NormalizedEvent["item"]) {
  if (!item) return [state, NO_EVENTS] satisfies StepResult

  if (item.type === "compaction") {
    if (typeof item.encrypted_content !== "string")
      return yield* ProviderShared.eventError(state.id, "Compaction output is missing its encrypted content")
    if (state.completedCompactions.has(item.id)) return [state, NO_EVENTS] satisfies StepResult
    const events: StreamEvent[] = []
    const lifecycle = Lifecycle.start(state.lifecycle)
    events.push(
      StreamEvent.compaction({
        provider: state.provider,
        id: item.id,
        encrypted: item.encrypted_content,
      }),
    )
    return [
      { ...state, lifecycle, completedCompactions: new Set([...state.completedCompactions, item.id]) },
      events,
    ] satisfies StepResult
  }

  if (item.type === "message") {
    const active = state.message?.id === item.id
    const itemPhase = messagePhase(item.phase)
    const phase = itemPhase === undefined && active ? state.message?.phase : itemPhase
    const parts: ReadonlyArray<unknown> = Array.isArray(item.content) ? item.content : []
    const decoded = parts.flatMap((part) => Option.toArray(decodeMessagePart(part)))
    const content = decoded.map((part) => (part.type === "output_text" ? part.text : part.refusal))
    const text = content.length > 0 ? content.join("") : undefined
    const metadata = nativeMetadata(state, { itemId: item.id, ...(phase === undefined ? {} : { phase }) })
    const events: StreamEvent[] = []
    const refused = decoded.some((part) => part.type === "refusal" && part.refusal !== "")
    const started = refused ? Lifecycle.refused(state.lifecycle) : state.lifecycle
    const lifecycle = text ? Lifecycle.textStart(started, events, item.id, metadata) : started
    return [
      {
        ...state,
        lifecycle: Lifecycle.textEnd(lifecycle, events, item.id, metadata, text),
        message: active ? undefined : state.message,
      },
      events,
    ] satisfies StepResult
  }

  if (item.type === "function_call" || item.type === "custom_tool_call") {
    if (!item.call_id || !item.name) return [state, NO_EVENTS] satisfies StepResult
    const custom = item.type === "custom_tool_call"
    const metadata = callMetadata(state, item, custom)
    const registered = state.tools[item.id] !== undefined
    const started = registered
      ? state.tools
      : ToolStream.start(state.tools, item.id, {
          id: item.call_id,
          name: item.name,
          namespace: item.namespace,
          native: metadata,
        })
    // A custom call's final raw text sets its input, so it finishes without an override.
    const closed = custom
      ? OpenAIFreeform.close(started, [item.id], state.custom, state.metadataKey, rawInput(item))
      : undefined
    const result = yield* ToolStream.finish(
      state.id,
      closed?.tools ?? started,
      item.id,
      custom ? undefined : item.arguments,
    )
    const events: StreamEvent[] = []
    const finished = [...(closed?.events ?? []), ...(result.events ?? [])]
    // A done-only call never streamed a start event, so open its lifecycle here.
    const resultEvents =
      registered || finished.length === 0
        ? finished
        : [
            StreamEvent.toolInputStart({
              id: item.call_id,
              name: item.name,
              namespace: item.namespace,
              native: metadata,
            }),
            ...finished,
          ]
    const lifecycle = resultEvents.length ? Lifecycle.start(state.lifecycle) : state.lifecycle
    events.push(...resultEvents)
    return [
      {
        ...state,
        lifecycle,
        hasFunctionCall:
          resultEvents.some((event) => event.type === "tool-call" || event.type === "tool-input-error") ||
          state.hasFunctionCall,
        tools: result.tools,
      },
      events,
    ] satisfies StepResult
  }

  if (item.type === "reasoning") {
    const metadata = reasoningMetadata(state, item)
    const summaryParts: ReadonlyArray<unknown> = Array.isArray(item.summary) ? item.summary : []
    const summary: Array<string | undefined> = []
    for (const part of summaryParts) {
      const decoded = Option.getOrUndefined(decodeSummaryPart(part))
      // Keep missing entries so the array still matches the provider's summary indexes.
      summary.push(decoded?.text)
    }
    const reasoningParts: ReadonlyArray<unknown> = Array.isArray(item.content) ? item.content : []
    const content: string[] = []
    for (const part of reasoningParts) {
      const decoded = Option.getOrUndefined(decodeReasoningPart(part))
      if (decoded) content.push(decoded.text)
    }
    const reasoningItem = state.reasoningItems[item.id]
    const itemText = joinReasoningText(summary) ?? reasoningText(reasoningItem, joinReasoningText(content))
    const events: StreamEvent[] = []
    if (reasoningItem) {
      const fragments = Object.entries(reasoningItem.summaryParts)
      let lifecycle = state.lifecycle
      for (const [index, status] of fragments) {
        if (status === "concluded") continue
        // Do not repeat earlier summaries that were already emitted as separate fragments.
        const finalText = fragments.length === 1 ? itemText : summary[Number(index)] || reasoningText(reasoningItem)
        lifecycle = Lifecycle.reasoningEnd(lifecycle, events, `${item.id}:${index}`, metadata, finalText)
      }
      const reasoningItems = { ...state.reasoningItems }
      delete reasoningItems[item.id]
      return [{ ...state, lifecycle, reasoningItems }, events] satisfies StepResult
    }
    const lifecycle = Lifecycle.start(state.lifecycle)
    events.push(StreamEvent.reasoningStart({ id: item.id, native: metadata }))
    events.push(StreamEvent.reasoningEnd({ id: item.id, native: metadata, text: itemText }))
    return [{ ...state, lifecycle }, events] satisfies StepResult
  }

  return [state, NO_EVENTS] satisfies StepResult
})

const onResponseFinish = Effect.fnUntraced(function* (state: ParserState, event: Event) {
  let current = state
  const events: StreamEvent[] = []
  if (event.type === "response.completed") {
    const finalizeTools = ProviderShared.canFinalizeTools(mapFinishReason(event, false))
    // An output item's array position is its output index.
    for (const item of (event.response?.output ?? []).map((item, index) => resolveItem(state, item, index))) {
      // Terminal recovery cannot insert a checkpoint before already-emitted content.
      if (item.type === "compaction" && state.lifecycle.started && !state.completedCompactions.has(item.id))
        return yield* ProviderShared.eventError(
          state.id,
          "Cannot recover a compaction checkpoint after output has been emitted",
        )
      const recoverable =
        item.type === "compaction" ||
        (finalizeTools &&
          (item.type === "function_call" || item.type === "custom_tool_call") &&
          current.tools[item.id] !== undefined)
      if (!recoverable) continue
      const [next, emitted] = yield* onOutputItemDone(current, item)
      current = next
      events.push(...emitted)
    }
    if (finalizeTools) {
      // Some compatible providers omit output_item.done even after completing the response.
      const open = OpenAIFreeform.close(
        current.tools,
        Object.keys(current.tools).filter((key) => current.tools[key]?.native?.[current.metadataKey]?.custom === true),
        current.custom,
        current.metadataKey,
      )
      events.push(...open.events)
      const pending = yield* ToolStream.finishAll(current.id, open.tools)
      current = {
        ...current,
        tools: pending.tools,
        hasFunctionCall:
          current.hasFunctionCall ||
          pending.events.some((event) => event.type === "tool-call" || event.type === "tool-input-error"),
      }
      events.push(...pending.events)
    }
  }
  // Some streams omit output_item.done. Reconcile open fragments before finish closes them.
  for (const [id, item] of Object.entries(current.reasoningItems)) {
    const text = reasoningText(item)
    if (text === undefined) continue
    for (const [index, status] of Object.entries(item.summaryParts)) {
      if (status === "concluded") continue
      current = {
        ...current,
        lifecycle: Lifecycle.reasoningEnd(current.lifecycle, events, `${id}:${index}`, undefined, text),
      }
    }
  }
  const reason = mapFinishReason(event, current.hasFunctionCall)
  const lifecycle = Lifecycle.finish(current.lifecycle, events, {
    reason,
    raw: event.response?.incomplete_details?.reason,
    ...(reason === "content-filter" ? { detail: contentFilterCategory(event.response?.content_filters) } : {}),
    // Copilot reports its billing on the terminal event, beside `response`.
    usage: mapUsage(event.response?.usage, current.metadataKey, event, event.response),
    native:
      event.response?.id || event.response?.service_tier
        ? nativeMetadata(current, {
            responseId: event.response.id,
            serviceTier: event.response.service_tier,
          })
        : undefined,
  })
  return [{ ...current, lifecycle }, events] satisfies StepResult
})

/** Error code and message from wherever the frame put them; top-level fields win over nested ones. */
export const errorDetail = (event: Event) => {
  const raw = event.error ?? event.response?.error
  const nested = typeof raw === "string" ? { message: raw } : ProviderShared.isRecord(raw) ? raw : undefined
  return {
    message: asText(event.message) ?? asText(nested?.message),
    code: asText(event.code) ?? asText(nested?.code),
  }
}

// Prefix the code when both are present (`rate_limit_exceeded: Slow down`) so the failure mode is
// visible; fall back to the raw frame rather than a generic message when neither decodes.
export const providerFailure = (event: Event, fallback: string, body = ProviderShared.encodeJson(event)) => {
  const detail = errorDetail(event)
  const summary = detail.message && detail.code ? `${detail.code}: ${detail.message}` : (detail.message ?? detail.code)
  const message = summary ?? (body === "{}" ? fallback : body)
  const status =
    typeof event.status === "number"
      ? event.status
      : typeof event.status_code === "number"
        ? event.status_code
        : undefined
  const reason =
    event.type === "error" &&
    event.error === undefined &&
    event.response === undefined &&
    summary === undefined &&
    status === undefined
      ? new AIError.Provider({ message, body, code: reportedCode(body, undefined), problem: "internal" })
      : classifyProviderFailure({ message, status, rawBody: body })
  return new AIError({ reason })
}

// Callers must pass events through `normalize` first. The OpenAPI requires
// string IDs but imposes no minLength; empty is not missing.
export const step = (state: ParserState, event: NormalizedEvent) => {
  if (event.type === "response.output_text.delta" || event.type === "response.output_text.done") {
    if (event.item_id === undefined) return ProviderShared.eventError(state.id, `${event.type} is missing item_id`)
    return Effect.succeed(
      event.type === "response.output_text.delta"
        ? onOutputTextDelta(state, event, event.item_id)
        : onOutputTextDone(state, event, event.item_id),
    )
  }
  if (event.type === "response.refusal.delta" || event.type === "response.refusal.done") {
    const value = event.type === "response.refusal.delta" ? event.delta : event.refusal
    if (event.item_id === undefined || typeof value !== "string")
      return ProviderShared.eventError(state.id, `${event.type} is malformed`)
    // Only the active message's refusal reaches its text, as with `output_text`.
    const refused =
      state.message?.id === event.item_id && value !== ""
        ? { ...state, lifecycle: Lifecycle.refused(state.lifecycle) }
        : state
    return Effect.succeed(
      event.type === "response.refusal.delta"
        ? onOutputTextDelta(refused, event, event.item_id)
        : onOutputTextDone(refused, { ...event, text: value }, event.item_id),
    )
  }
  if (
    event.type === "response.reasoning.delta" ||
    event.type === "response.reasoning_summary_text.delta" ||
    event.type === "response.reasoning_text.delta" ||
    event.type === "response.reasoning.done" ||
    event.type === "response.reasoning_summary_text.done" ||
    event.type === "response.reasoning_text.done"
  ) {
    if (event.item_id === undefined) return ProviderShared.eventError(state.id, `${event.type} is missing item_id`)
    return Effect.succeed(onReasoningText(state, event, event.item_id))
  }
  if (event.type === "response.reasoning_summary_part.added")
    return event.item_id !== undefined
      ? Effect.succeed(onReasoningSummaryPartAdded(state, event))
      : ProviderShared.eventError(state.id, `${event.type} is missing item_id`)
  if (event.type === "response.reasoning_summary_part.done")
    return event.item_id !== undefined
      ? Effect.succeed(onReasoningSummaryPartDone(state, event))
      : ProviderShared.eventError(state.id, `${event.type} is missing item_id`)
  if (event.type === "response.output_item.added") {
    if (
      event.item?.type === "reasoning" &&
      state.reasoningItems[event.item.id] === undefined &&
      state.lifecycle.reasoning.size > 0
    )
      return ProviderShared.eventError(state.id, `${event.type} started reasoning before the previous item ended`)
    return Effect.succeed(
      onOutputItemAdded(
        event.output_index !== undefined && event.item
          ? { ...state, outputItems: { ...state.outputItems, [event.output_index]: event.item.id } }
          : state,
        event,
      ),
    )
  }
  if (event.type === "response.function_call_arguments.delta" || event.type === "response.function_call_arguments.done")
    return event.item_id !== undefined
      ? onFunctionCallArgumentsDelta(state, event)
      : ProviderShared.eventError(state.id, `${event.type} is missing item_id`)
  if (event.type === "response.custom_tool_call_input.delta")
    return event.item_id !== undefined
      ? onFunctionCallArgumentsDelta(state, {
          ...event,
          type: "response.function_call_arguments.delta",
          delta: OpenAIFreeform.streamDelta(event.delta ?? ""),
        })
      : ProviderShared.eventError(state.id, `${event.type} is missing item_id`)
  if (event.type === "response.output_item.done") return onOutputItemDone(state, event.item)
  if (event.type === "response.completed" || event.type === "response.incomplete") return onResponseFinish(state, event)
  if (event.type === "response.failed") return providerFailure(event, `${state.name} response failed`)
  if (event.type === "error") return providerFailure(event, `${state.name} stream error`)
  return Effect.succeed<StepResult>([state, NO_EVENTS])
}

// =============================================================================
// Protocol
// =============================================================================
/**
 * The provider-neutral Open Responses protocol. Provider-specific Responses
 * implementations compose this baseline with their own tools and event variants.
 */
export const initial = (request: TextRequest, adapter: ProviderAdapter = BASE_ADAPTER): ParserState => ({
  provider: request.model.provider,
  completedCompactions: new Set<string>(),
  id: adapter.id,
  name: adapter.name,
  metadataKey: metadataKey(request.model),
  hasFunctionCall: false,
  tools: ToolStream.empty<string>(),
  custom: OpenAIFreeform.tools(request),
  lifecycle: Lifecycle.initial(),
  outputItems: {},
  message: undefined,
  reasoningItems: {},
})

export const protocol = Protocol.make({
  id: ADAPTER,
  body: {
    from: fromRequest,
  },
  nativeKeys,
  stream: {
    event: StreamEventJson,
    initial,
    step: (state: ParserState, event: Event) => step(state, normalize(state, event)),
    terminal,
  },
  // Not every Open Responses server accepts `configuration_update`, so only models that opt in get it.
  supportsEffortUpdates: (request) => request.model.capabilities?.reasoning?.updates === true,
})

export const httpTransport = HttpTransport.sseJson.with<OpenResponsesBody>()

/** The provider-neutral Responses baseline that Responses-compatible hosts serve. */
export const api = Api.http({
  name: "responses",
  kind: "language",
  protocol,
  path: PATH,
  transport: httpTransport,
})

export * as OpenResponses from "./open-responses.js"
