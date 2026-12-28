import { Effect, Schema } from "effect"
import { Base64 } from "effect/encoding"
import { Headers } from "effect/http"
import { Api } from "../api.js"
import { Protocol } from "../route/protocol.js"
import { HttpTransport } from "../route/transport/http.js"
import type { AIError, LLMRequest, ToolChanges, ToolDefinition, ToolEntry } from "../schema/index.js"
import { requestTTL } from "../cache-policy.js"
import { resolveEffortUpdates } from "../effort-updates.js"
import { toolUpdateKinds, type ToolUpdateEncoding } from "../tool-updates.js"
import { OpenResponses } from "./open-responses.js"
import { OpenResponsesOptions } from "./utils/open-responses-options.js"
import { JsonObject, lenient, optionalNull, ProviderShared } from "./shared.js"
import { ResponsesHostedTools } from "./utils/responses-hosted-tools.js"
import { OpenResponsesChannel } from "./open-responses-channel.js"
import { ResponsesCompaction } from "./utils/responses-compaction.js"
import { ResponsesCheckpoint } from "./utils/responses-checkpoint.js"
import * as Cache from "./utils/cache.js"
import { MediaInput } from "./utils/media-input.js"
import { OpenAIFreeform } from "./openai-freeform.js"

const ADAPTER = "openai-responses"
const NAME = "OpenAI Responses"
const WEBSOCKET_PROTOCOL_HEADER = "responses_websockets=2026-02-06"
const WEBSOCKET_ROTATE_AFTER_MS = 55 * 60 * 1000
export const DEFAULT_BASE_URL = "https://api.openai.com/v1"
export const PATH = OpenResponses.PATH

export const ContextManagement = Schema.Array(
  Schema.Struct({
    type: Schema.Literal("compaction"),
    compactThreshold: Schema.optional(Schema.Int.check(Schema.isGreaterThan(0))),
  }),
)
export type ContextManagement = typeof ContextManagement.Type

export const ReasoningMode = ProviderShared.knownString<"standard" | "pro">()
export type ReasoningMode = typeof ReasoningMode.Type
export const ReasoningContext = ProviderShared.knownString<"auto" | "current_turn" | "all_turns">()
export type ReasoningContext = typeof ReasoningContext.Type

const ReasoningOptions = Schema.Struct({
  reasoningMode: lenient(ReasoningMode),
  reasoningContext: lenient(ReasoningContext),
})

/** Experimental: OpenAI's persistent reasoning (beta). `"24h"` is the only deadline OpenAI accepts today. */
export const PersistentReasoning = Schema.Struct({ deadline: ProviderShared.knownString<"24h">() })
export type PersistentReasoning = typeof PersistentReasoning.Type

/** Experimental options: they may change without compatibility guarantees. */
export const Experimental = Schema.Struct({ persistentReasoning: Schema.optional(PersistentReasoning) })
export type Experimental = typeof Experimental.Type

const ImageOutputFormat = ProviderShared.knownString<"png" | "jpeg" | "webp" | "gif" | "svg">()

const OpenAIResponsesImageGenerationTool = Schema.Struct({
  type: Schema.tag("image_generation"),
  action: Schema.optional(ProviderShared.knownString<"auto" | "generate" | "edit">()),
  background: Schema.optional(ProviderShared.knownString<"auto" | "opaque" | "transparent">()),
  input_fidelity: Schema.optional(ProviderShared.knownString<"low" | "high">()),
  output_compression: Schema.optional(Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 100 }))),
  output_format: Schema.optional(ImageOutputFormat),
  partial_images: Schema.optional(Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))),
  quality: Schema.optional(ProviderShared.knownString<"auto" | "low" | "medium" | "high" | "xhigh" | "max">()),
  size: Schema.optional(
    Schema.String.check(
      Schema.makeFilter((value) => {
        if (value === "auto") return undefined
        const match = /^(\d+)x(\d+)$/.exec(value)
        if (!match) return "image size must be `auto` or `{width}x{height}`"
        return Number(match[1]) > 0 && Number(match[2]) > 0 ? undefined : "image dimensions must be positive integers"
      }),
    ),
  ),
})

const OpenAIResponsesWebSearchTool = Schema.Struct({
  type: Schema.tag("web_search"),
  external_web_access: Schema.optional(Schema.Boolean),
  filters: Schema.optional(
    Schema.Struct({
      allowed_domains: Schema.optional(Schema.Array(Schema.String)),
    }),
  ),
  search_content_types: Schema.optional(Schema.Array(ProviderShared.knownString<"text" | "image">())),
  search_context_size: Schema.optional(ProviderShared.knownString<"low" | "medium" | "high">()),
  user_location: Schema.optional(
    Schema.Struct({
      type: Schema.Literal("approximate"),
      city: Schema.optional(Schema.String),
      country: Schema.optional(Schema.String),
      region: Schema.optional(Schema.String),
      timezone: Schema.optional(Schema.String),
    }),
  ),
})

const OpenAIResponsesFileSearchTool = Schema.Struct({
  type: Schema.tag("file_search"),
  vector_store_ids: Schema.Array(Schema.String),
  max_num_results: Schema.optional(Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 50 }))),
  filters: Schema.optional(JsonObject),
  ranking_options: Schema.optional(
    Schema.Struct({
      ranker: Schema.optional(ProviderShared.knownString<"auto" | "default-2024-11-15">()),
      score_threshold: Schema.optional(Schema.Number.check(Schema.isBetween({ minimum: 0, maximum: 1 }))),
      hybrid_search: Schema.optional(
        Schema.Struct({
          embedding_weight: Schema.Finite,
          text_weight: Schema.Finite,
        }),
      ),
    }),
  ),
})

const OpenAIResponsesCodeInterpreterTool = Schema.Struct({
  type: Schema.tag("code_interpreter"),
  container: Schema.Union([
    Schema.String,
    Schema.Struct({
      type: Schema.Literal("auto"),
      file_ids: Schema.optional(Schema.Array(Schema.String)),
      memory_limit: Schema.optional(ProviderShared.knownString<"1g" | "4g" | "16g" | "64g">()),
    }),
  ]),
})

const OpenAIResponsesVideoReadTool = Schema.Struct({
  type: Schema.tag("video_read"),
  execution: Schema.Literal("server"),
})

const videoReadItem = <Type extends string>(type: Type) =>
  Schema.StructWithRest(Schema.Struct({ type: Schema.tag(type), id: Schema.String, call_id: Schema.String }), [
    JsonObject,
  ])

// Persistent reasoning's timing items. Replays must keep them whole, ids included, or OpenAI rejects the history.
const PERSISTENT_ITEMS = new Set(["reasoning_deadline", "current_time_reminder", "clock_call", "clock_call_output"])

const isPersistentWireItem = (item: unknown) =>
  ProviderShared.isRecord(item) && typeof item.type === "string" && PERSISTENT_ITEMS.has(item.type)

const persistentItem = <Type extends string, Fields extends Schema.Struct.Fields>(type: Type, fields: Fields) =>
  Schema.StructWithRest(Schema.Struct({ type: Schema.tag(type), id: Schema.String, ...fields }), [JsonObject])

const OpenAIResponsesHostedToolItem = Schema.Union([
  persistentItem("reasoning_deadline", { deadline: Schema.String }),
  persistentItem("current_time_reminder", { current_time: Schema.String }),
  persistentItem("clock_call", { call_id: Schema.String }),
  persistentItem("clock_call_output", { call_id: Schema.String }),
  videoReadItem("video_metadata_call"),
  videoReadItem("video_metadata_call_output"),
  videoReadItem("video_read_call"),
  videoReadItem("video_read_call_output"),
  Schema.StructWithRest(
    Schema.Struct({
      type: Schema.tag("computer_call"),
      id: Schema.String,
      status: Schema.optional(Schema.String),
      call_id: Schema.optional(Schema.String),
      action: optionalNull(JsonObject),
      pending_safety_checks: Schema.optional(Schema.Array(JsonObject)),
    }),
    [JsonObject],
  ),
  Schema.StructWithRest(
    Schema.Struct({
      type: Schema.tag("web_search_preview_call"),
      id: Schema.String,
      status: Schema.optional(Schema.String),
      action: optionalNull(JsonObject),
    }),
    [JsonObject],
  ),
  Schema.StructWithRest(
    Schema.Struct({
      type: Schema.tag("image_generation_call"),
      id: Schema.String,
      status: Schema.optional(Schema.String),
      result: optionalNull(Schema.String),
      output_format: Schema.optional(ImageOutputFormat),
      revised_prompt: optionalNull(Schema.String),
    }),
    [JsonObject],
  ),
])

type HostedToolChoiceType = "image_generation" | "web_search" | "file_search" | "code_interpreter"
const HOSTED_TOOL_CHOICE_TYPES = new Set<string>(["image_generation", "web_search", "file_search", "code_interpreter"])

type OpenAIResponsesTool =
  | OpenResponses.Tool
  | OpenResponses.CustomTool
  | {
      readonly type: "namespace"
      readonly name: string
      readonly description: string
      readonly tools: ReadonlyArray<OpenResponses.Tool>
    }
  | typeof OpenAIResponsesImageGenerationTool.Type
  | typeof OpenAIResponsesWebSearchTool.Type
  | typeof OpenAIResponsesFileSearchTool.Type
  | typeof OpenAIResponsesCodeInterpreterTool.Type
  | typeof OpenAIResponsesVideoReadTool.Type
  | { readonly type: "clock" }

export type OpenAIResponsesBody = Omit<OpenResponses.OpenResponsesBody, "tools" | "tool_choice" | "reasoning"> & {
  readonly prompt_cache_retention?: string
  readonly prompt_cache_options?: { readonly ttl?: string }
  readonly tools?: ReadonlyArray<OpenAIResponsesTool>
  readonly tool_choice?: OpenResponses.ToolChoice | { readonly type: HostedToolChoiceType }
  readonly reasoning?: NonNullable<OpenResponses.OpenResponsesBody["reasoning"]> & {
    readonly mode?: ReasoningMode
    readonly context?: ReasoningContext
    readonly experimental?: { readonly persistent: { readonly deadline: string } }
  }
  readonly context_management?: ReadonlyArray<{ readonly type: "compaction"; readonly compact_threshold?: number }>
}

const adapter = {
  id: ADAPTER,
  name: NAME,
  // A video uploaded through the Files API goes as a reference the `video_read` tool reads. Inline audio goes as an
  // `input_audio` data URL; headerless PCM also needs its sample rate.
  lowerMedia: ({ part, media, request }) => {
    const fileID = part.media.kind === "video" ? MediaInput.refID(part.media, request.model.provider) : undefined
    if (fileID !== undefined) return { type: "input_video_reference", execution: "server", file_id: fileID }
    if (part.media.kind !== "audio" || !media) return undefined
    if (media.mediaType !== "audio/pcm") return { type: "input_audio", audio_url: media.dataUrl }
    return {
      type: "input_audio",
      audio_url: media.dataUrl,
      format: { type: "audio/pcm", sample_rate: part.media.info?.sampleRate },
    }
  },
  restoreHostedToolItem: (item: unknown) => (Schema.is(OpenAIResponsesHostedToolItem)(item) ? item : undefined),
} satisfies OpenResponses.ProviderAdapter

// GPT-6 and later default to `configuration_update` support, except in `reasoning.mode: "pro"`
// or alongside automatic `context_management` compaction.
const persistentReasoningRequested = (request: LLMRequest) => {
  const experimental = request.native?.experimental
  return ProviderShared.isRecord(experimental) && experimental.persistentReasoning !== undefined
}

const decodeExperimental = ProviderShared.validateWith(Schema.decodeUnknownEffect(Schema.UndefinedOr(Experimental)))

const supportsEffortUpdates = (request: LLMRequest) => {
  if (request.native?.contextManagement !== undefined) return false
  // Persistent reasoning sends no effort at all.
  if (persistentReasoningRequested(request)) return false
  if (request.native?.reasoningMode === "pro") return false
  if (Schema.is(Schema.Struct({ mode: Schema.Literal("pro") }))(request.http?.body?.reasoning)) return false
  const override = request.model.capabilities?.reasoning?.updates
  if (override !== undefined) return override
  const match = /(?:^|\/)gpt-(\d+)(?:\.\d+)?(?:-|$)/i.exec(request.model.id)
  return match !== null && Number(match[1]) >= 6
}

// `additional_tools` adds tools, and redefines one by name only when that one was declared through `additional_tools`
// too. So a model whose `tools.updates` includes "add" gets every tool the request declares in a leading
// `additional_tools` item instead of top-level `tools`; without "add" nothing goes in place. Later additions and
// redefinitions ("replace") are later items. The API can't withdraw a tool, so a removal ("remove") is announced in
// a developer message and the tool stays declared. Hosted tools stay in `tools`, since the model doesn't use one
// declared in `additional_tools`, and changing one folds.
const toolUpdates = {
  kinds: ["add", "remove", "replace"],
  placeable: (request) => declaresInPlace(request),
  declarable: (tool) => !isHostedTool(tool),
} satisfies ToolUpdateEncoding

const isHostedTool = (tool: ToolEntry) => tool.type === "tool" && tool.native !== undefined

// Automatic `context_management` compaction drops developer messages, removal notices included, while the tools stay
// declared, so tool changes fold alongside it.
const declaresInPlace = (request: LLMRequest) =>
  request.native?.contextManagement === undefined && toolUpdateKinds(request).includes("add")

const hostedToolChoiceType = (tool: ToolDefinition): HostedToolChoiceType | undefined => {
  const native = tool.native?.openai
  if (!ProviderShared.isRecord(native) || typeof native.type !== "string") return undefined
  return HOSTED_TOOL_CHOICE_TYPES.has(native.type) ? (native.type as HostedToolChoiceType) : undefined
}

const lowerTool = Effect.fnUntraced(function* (
  tool: ToolDefinition,
  custom: ReadonlyMap<string, OpenAIFreeform.Custom>,
) {
  const native = tool.native?.openai
  if (ProviderShared.isRecord(native)) {
    if (native.type === "video_read") {
      if (Schema.is(OpenAIResponsesVideoReadTool)(native)) return native
      return yield* ProviderShared.invalidRequest("OpenAI Responses video_read tool supports only server execution")
    }
    if (native.type === "image_generation") {
      if (Schema.is(OpenAIResponsesImageGenerationTool)(native)) return native
      return yield* ProviderShared.invalidRequest("OpenAI Responses image generation tool options are invalid")
    }
    if (native.type === "web_search") {
      if (Schema.is(OpenAIResponsesWebSearchTool)(native)) return native
      return yield* ProviderShared.invalidRequest("OpenAI Responses web_search tool options are invalid")
    }
    if (native.type === "file_search") {
      if (Schema.is(OpenAIResponsesFileSearchTool)(native)) return native
      return yield* ProviderShared.invalidRequest("OpenAI Responses file_search tool options are invalid")
    }
    if (native.type === "code_interpreter") {
      if (Schema.is(OpenAIResponsesCodeInterpreterTool)(native)) return native
      return yield* ProviderShared.invalidRequest("OpenAI Responses code_interpreter tool options are invalid")
    }
  }
  const definition = tool.native === undefined ? custom.get(tool.name) : undefined
  if (definition) return OpenResponses.lowerCustomTool(tool, definition)
  return yield* OpenResponses.lowerTool(NAME, tool)
})

// Native namespaces hold only function tools, so deeper levels flatten into
// the leaf names the same way non-native protocols flatten the whole tree.
const lowerToolEntry = Effect.fnUntraced(function* (
  tool: ToolEntry,
  custom: ReadonlyMap<string, OpenAIFreeform.Custom>,
) {
  if (tool.type === "tool") return yield* lowerTool(tool, custom)
  // OpenAI requires a namespace description; fall back to a generic one so a
  // missing description never blocks the request.
  return {
    type: "namespace" as const,
    name: tool.name,
    description: tool.description ?? `Tools in the ${tool.name} namespace.`,
    tools: yield* Effect.forEach(ProviderShared.flattenTools(tool.tools), (leaf) =>
      OpenResponses.lowerTool(NAME, leaf),
    ),
  }
})

// Lowers one request's tool updates, in message order. Every `additional_tools` item after the first is preceded by
// a hint that it adds to the tools declared before it, naming tools removed and not declared again since. Without
// it, models can read the latest item as the whole set.
const toolChangeLowering = (declaredInPlace: boolean, custom: ReadonlyMap<string, OpenAIFreeform.Custom>) => {
  let declared = declaredInPlace
  const unavailable = new Set<string>()
  return Effect.fnUntraced(function* (changes: ToolChanges) {
    changes.add.forEach((tool) => unavailable.delete(tool.name))
    const hint = declared && changes.add.length > 0 ? [developer(incrementalNotice([...unavailable]))] : []
    const additions =
      changes.add.length === 0
        ? []
        : [
            {
              type: "additional_tools" as const,
              role: "developer" as const,
              tools: yield* Effect.forEach(changes.add, (tool) => lowerToolEntry(tool, custom)),
            },
          ]
    declared = declared || changes.add.length > 0
    changes.remove.forEach((name) => unavailable.add(name))
    return [...hint, ...additions, ...(changes.remove.length === 0 ? [] : [developer(removalNotice(changes.remove))])]
  })
}

const developer = (content: string) => ({ type: "message" as const, role: "developer" as const, content })

const incrementalNotice = (unavailable: ReadonlyArray<string>) =>
  [
    "Tool update: the tools below are added to the ones you already have. Earlier tools stay available unless marked unavailable, and a tool declared again replaces its earlier definition.",
    ...(unavailable.length === 0 ? [] : [`Still unavailable: ${unavailable.join(", ")}.`]),
  ].join("\n")

const removalNotice = (names: ReadonlyArray<string>) =>
  `These tools are no longer available. Do not call them: ${names.join(", ")}.`

// The leading declaration: top-level `tools`, or a leading `additional_tools` item on models that add tools in place.
const lowerToolLayout = Effect.fnUntraced(function* (
  request: LLMRequest,
  custom: ReadonlyMap<string, OpenAIFreeform.Custom>,
) {
  const lower = (tools: ReadonlyArray<ToolEntry>) => Effect.forEach(tools, (tool) => lowerToolEntry(tool, custom))
  const declared = declaresInPlace(request) ? request.tools.filter((tool) => !isHostedTool(tool)) : []
  const top = declared.length === 0 ? request.tools : request.tools.filter(isHostedTool)
  return {
    head:
      declared.length === 0
        ? []
        : [{ type: "additional_tools" as const, role: "developer" as const, tools: yield* lower(declared) }],
    tools: top.length === 0 ? undefined : yield* lower(top),
  }
})

const lowerToolChoice = (
  toolChoice: NonNullable<LLMRequest["toolChoice"]>,
  tools: ReadonlyArray<ToolEntry>,
  custom: ReadonlyMap<string, OpenAIFreeform.Custom>,
) =>
  ProviderShared.matchToolChoice(toolChoice, {
    auto: () => "auto" as const,
    none: () => "none" as const,
    required: () => "required" as const,
    tool: (name) => {
      const match = tools.find((tool) => tool.type === "tool" && tool.name === name)
      const type = match?.type === "tool" ? hostedToolChoiceType(match) : undefined
      return type !== undefined ? { type } : OpenResponses.namedTool(name, custom)
    },
  })

const fromRequest = Effect.fn("OpenAIResponses.fromRequest")(function* (
  request: LLMRequest,
): Effect.fn.Return<OpenAIResponsesBody, AIError> {
  const management = yield* ProviderShared.validateWith(
    Schema.decodeUnknownEffect(Schema.UndefinedOr(ContextManagement)),
  )(request.native?.contextManagement)
  const experimental = yield* decodeExperimental(request.native?.experimental)
  const persistent = experimental?.persistentReasoning
  const options = OpenResponsesOptions.resolve(request)
  if (persistent && options.truncation === "auto")
    return yield* ProviderShared.invalidRequest('OpenAI persistent reasoning requires truncation: "disabled"')
  const reasoning = Schema.decodeUnknownSync(ReasoningOptions)(request.native ?? {})
  const updates = resolveEffortUpdates(request, options.reasoningEffort)
  // Persistent reasoning replaces the effort: OpenAI rejects a request that sets both.
  const generation = OpenResponses.lowerGeneration(request, {
    ...options,
    reasoningEffort: persistent ? undefined : updates.effort,
  })
  const custom = OpenAIFreeform.tools(request)
  const layout = yield* lowerToolLayout(request, custom)
  const conversation = yield* OpenResponses.lowerConversation(updates.request, {
    ...adapter,
    lowerToolChanges: toolChangeLowering(layout.head.length > 0, custom),
  })
  return {
    model: conversation.model,
    // OpenAI treats a history holding timing items as persistent, so they go only while it stays on.
    input: [
      ...layout.head,
      ...(persistent ? conversation.input : conversation.input.filter((item) => !isPersistentWireItem(item))),
    ],
    ...generation,
    ...Cache.openAIRequestTTL(requestTTL(request)),
    ...(generation.reasoning || reasoning.reasoningMode || reasoning.reasoningContext || persistent
      ? {
          reasoning: {
            ...generation.reasoning,
            mode: reasoning.reasoningMode,
            context: reasoning.reasoningContext,
            ...(persistent ? { experimental: { persistent: { deadline: persistent.deadline } } } : {}),
          },
        }
      : {}),
    context_management: management?.map((edit) => ({ type: edit.type, compact_threshold: edit.compactThreshold })),
    // Persistent reasoning requires OpenAI's hosted clock.
    tools: persistent ? [...(layout.tools ?? []), { type: "clock" as const }] : layout.tools,
    tool_choice: OpenResponses.lowerChoice(request, options, custom, (choice) =>
      lowerToolChoice(choice, request.tools, custom),
    ),
  }
})

const checkpointBody = {
  from: Effect.fn("OpenAIResponses.checkpointBody")(function* (request: LLMRequest) {
    const overlay = request.http?.body
    // Complete history is required for stateless replay and SSE recovery. Raw input overrides bypass that contract.
    if (
      overlay?.input !== undefined ||
      overlay?.previous_response_id !== undefined ||
      overlay?.conversation !== undefined
    )
      return yield* ProviderShared.invalidRequest(
        "Trigger compaction requires complete canonical history, not an input or continuation override",
      )
    if (overlay?.stream !== undefined && overlay.stream !== true)
      return yield* ProviderShared.invalidRequest("Trigger compaction requires a streamed response")
    const native = yield* fromRequest(request)
    return {
      ...native,
      input: [...native.input, { type: "compaction_trigger" as const }],
    }
  }),
}

const ImageGenerationCallItem = Schema.Struct({
  result: optionalNull(Schema.String),
  output_format: optionalNull(Schema.String),
  error: Schema.optional(Schema.Unknown),
})

const hostedToolResult = Effect.fnUntraced(function* (raw: ResponsesHostedTools.Item) {
  const item = yield* Schema.decodeUnknownEffect(ImageGenerationCallItem)(raw).pipe(
    Effect.mapError((cause) =>
      ProviderShared.eventError(
        ADAPTER,
        "OpenAI Responses returned a malformed image_generation_call item",
        ProviderShared.encodeJson(raw),
        cause,
      ),
    ),
  )
  const isError = item.error !== undefined && item.error !== null
  if (item.result) {
    yield* Effect.fromResult(Base64.decode(item.result)).pipe(
      Effect.mapError((cause) =>
        ProviderShared.eventError(ADAPTER, "OpenAI Responses returned invalid image base64", undefined, cause),
      ),
    )
    const format = item.output_format ?? "png"
    const mime = format === "svg" ? "image/svg+xml" : `image/${format}`
    return {
      type: "content" as const,
      value: [
        {
          type: "file" as const,
          uri: `data:${mime};base64,${item.result}`,
          mime,
        },
      ],
    }
  }
  return isError ? { type: "error" as const, value: item.error } : { type: "json" as const, value: raw }
})

// The call's request: its call_id, source and, for reads, the interval, modalities and frame options.
const videoReadCallInput = ({ id: _id, type: _type, ...input }: ResponsesHostedTools.Item) => input

const HOSTED_TOOLS = {
  ...ResponsesHostedTools.common,
  web_search_preview_call: { name: "web_search_preview", input: (item) => item.action ?? {} },
  computer_call: { name: "computer_use", input: (item) => item.action ?? {} },
  image_generation_call: { name: "image_generation", input: () => ({}), result: hostedToolResult },
  // Each `video_read` call and its output arrive as separate items. They're kept whole, frames and audio included,
  // because a stateless follow-up must replay them unchanged after the video reference.
  video_metadata_call: { name: "video_read", input: videoReadCallInput },
  video_metadata_call_output: { name: "video_read", input: (item) => ({ call_id: item.call_id }) },
  video_read_call: { name: "video_read", input: videoReadCallInput },
  video_read_call_output: { name: "video_read", input: (item) => ({ call_id: item.call_id }) },
  // Persistent reasoning's deadline, time reminders and hosted clock reads. Each item is kept whole for replay.
  reasoning_deadline: {
    name: "reasoning_deadline",
    input: (item) => ({
      deadline: item.deadline,
      ...(item.reason !== undefined && item.reason !== null ? { reason: item.reason } : {}),
    }),
  },
  current_time_reminder: { name: "current_time_reminder", input: (item) => ({ current_time: item.current_time }) },
  clock_call: { name: "clock", input: (item) => ({ call_id: item.call_id }) },
  clock_call_output: { name: "clock", input: (item) => ({ call_id: item.call_id }) },
} as const satisfies ResponsesHostedTools.Definitions

export const protocol = Protocol.make({
  id: ADAPTER,
  body: {
    from: fromRequest,
  },
  nativeKeys: [
    ...OpenResponses.nativeKeys,
    ...Object.keys(ReasoningOptions.fields),
    "contextManagement",
    "experimental",
  ],
  stream: ResponsesHostedTools.stream(adapter, HOSTED_TOOLS),
  supportsEffortUpdates,
  toolUpdates,
  namespaces: true,
  asyncTools: true,
})

export const httpTransport = HttpTransport.sseJson.with<OpenAIResponsesBody>()
export const channelTransport = OpenResponsesChannel.transport<OpenAIResponsesBody>
export const transport = channelTransport({
  id: ADAPTER,
  name: NAME,
  rotateAfterMs: WEBSOCKET_ROTATE_AFTER_MS,
  headers: (headers) => Headers.set(headers, "openai-beta", headers["openai-beta"] ?? WEBSOCKET_PROTOCOL_HEADER),
})

const compact = {
  endpoint: ResponsesCompaction.make(
    adapter,
    (request) => {
      const custom = OpenAIFreeform.tools(request)
      return Effect.forEach(request.tools, (tool) => lowerToolEntry(tool, custom))
    },
    (request, body) =>
      Effect.gen(function* () {
        const experimental = yield* decodeExperimental(request.native?.experimental)
        const persistent = experimental?.persistentReasoning
        if (!persistent) {
          return {
            ...body,
            input: body.input.filter((item) => !isPersistentWireItem(item)),
          }
        }
        const reasoningEntries = Object.entries(body.reasoning ?? {}).filter(([key]) => key !== "effort")
        return {
          ...body,
          reasoning: {
            ...Object.fromEntries(reasoningEntries),
            experimental: { persistent: { deadline: persistent.deadline } },
          },
          tools: [...(body.tools ?? []), { type: "clock" }],
        }
      }),
  ),
  trigger: ResponsesCheckpoint.make(checkpointBody),
}

/** OpenAI Responses over the reusable WebSocket channel, with `/responses/compact` and in-band compaction. */
export const api = Api.http({
  name: "responses",
  kind: "language",
  protocol,
  path: PATH,
  transport,
  compact,
})

export * as OpenAIResponses from "./openai-responses.js"
