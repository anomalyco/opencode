import { Effect, Schema } from "effect"
import { Base64 } from "effect/encoding"
import { Headers } from "effect/http"
import { Api } from "../api.js"
import { Route } from "../route/client.js"
import { Auth } from "../route/auth.js"
import { Endpoint } from "../route/endpoint.js"
import { Protocol } from "../route/protocol.js"
import { HttpTransport } from "../route/transport/index.js"
import type { LLMRequest, ToolChanges, ToolDefinition, ToolEntry } from "../schema/index.js"
import { requestTTL } from "../cache-policy.js"
import { resolveEffortUpdates } from "../effort-updates.js"
import { addsTools, toolUpdateKinds, type ToolUpdateEncoding } from "../tool-updates.js"
import { OpenResponses } from "./open-responses.js"
import { OpenResponsesOptions } from "./utils/open-responses-options.js"
import { JsonObject, lenient, optionalArray, optionalNull, ProviderShared } from "./shared.js"
import { ResponsesHostedTools } from "./utils/responses-hosted-tools.js"
import { OpenResponsesChannel } from "./open-responses-channel.js"
import { ResponsesCompaction } from "./utils/responses-compaction.js"
import { ResponsesCheckpoint } from "./utils/responses-checkpoint.js"
import * as Cache from "./utils/cache.js"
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

const OpenAIResponsesImageGenerationTool = Schema.Struct({
  type: Schema.tag("image_generation"),
  action: Schema.optional(Schema.Literals(["auto", "generate", "edit"])),
  background: Schema.optional(Schema.Literals(["auto", "opaque", "transparent"])),
  input_fidelity: Schema.optional(Schema.Literals(["low", "high"])),
  output_compression: Schema.optional(Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 100 }))),
  output_format: Schema.optional(Schema.Literals(["png", "jpeg", "webp"])),
  partial_images: Schema.optional(Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))),
  quality: Schema.optional(Schema.Literals(["auto", "low", "medium", "high"])),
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

const OpenAIResponsesHostedToolItem = Schema.Union([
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
      output_format: Schema.optional(Schema.Literals(["png", "jpeg", "webp"])),
      revised_prompt: optionalNull(Schema.String),
    }),
    [JsonObject],
  ),
])

const OpenAIResponsesNamespace = Schema.Struct({
  type: Schema.tag("namespace"),
  name: Schema.String,
  description: Schema.String,
  tools: Schema.Array(OpenResponses.Tool),
})

const OpenAIResponsesTools = Schema.Union([
  OpenResponses.Tool,
  OpenResponses.CustomTool,
  OpenAIResponsesNamespace,
  OpenAIResponsesImageGenerationTool,
])

const OpenAIResponsesToolChoice = Schema.Union([
  OpenResponses.ToolChoice,
  Schema.Struct({ type: Schema.tag("image_generation") }),
])

const OpenAIResponsesCoreFields = {
  ...OpenResponses.coreFields,
  prompt_cache_retention: Schema.optional(Schema.String),
  prompt_cache_options: Schema.optional(Schema.Struct({ ttl: Schema.optional(Schema.String) })),
  tools: optionalArray(OpenAIResponsesTools),
  tool_choice: Schema.optional(OpenAIResponsesToolChoice),
  reasoning: Schema.optional(
    Schema.Struct({
      effort: Schema.optional(OpenResponsesOptions.ReasoningEffort),
      summary: Schema.optional(Schema.Literals(["auto", "concise", "detailed"])),
      mode: Schema.optional(ReasoningMode),
      context: Schema.optional(ReasoningContext),
    }),
  ),
  context_management: Schema.optional(
    Schema.Array(
      Schema.Struct({
        type: Schema.Literal("compaction"),
        compact_threshold: Schema.optional(Schema.Int.check(Schema.isGreaterThan(0))),
      }),
    ),
  ),
}

const OpenAIResponsesBody = Schema.Struct({
  ...OpenAIResponsesCoreFields,
  stream: Schema.Literal(true),
})
export type OpenAIResponsesBody = Schema.Schema.Type<typeof OpenAIResponsesBody>

/** Request control, never conversation content. */
export const CompactionTrigger = Schema.Struct({ type: Schema.Literal("compaction_trigger") })
const CheckpointBody = Schema.Struct({
  ...OpenAIResponsesBody.fields,
  input: Schema.Array(Schema.Union([OpenResponses.InputItem, CompactionTrigger])),
})

const adapter = {
  id: ADAPTER,
  name: NAME,
  restoreHostedToolItem: (item: unknown) => (Schema.is(OpenAIResponsesHostedToolItem)(item) ? item : undefined),
} satisfies OpenResponses.ProviderAdapter

// GPT-6 and later default to `configuration_update` support, except in `reasoning.mode: "pro"`
// or alongside automatic `context_management` compaction.
const supportsEffortUpdates = (request: LLMRequest) => {
  if (request.providerOptions?.contextManagement !== undefined) return false
  if (request.providerOptions?.reasoningMode === "pro") return false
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
  request.providerOptions?.contextManagement === undefined && toolUpdateKinds(request).includes("add")

const nativeImageToolInput = (tool: ToolDefinition) => {
  const native = tool.native?.openai
  return ProviderShared.isRecord(native) && native.type === "image_generation" ? native : undefined
}

const nativeImageTool = (tool: ToolDefinition) => {
  const native = nativeImageToolInput(tool)
  return Schema.is(OpenAIResponsesImageGenerationTool)(native) ? native : undefined
}

const lowerTool = Effect.fnUntraced(function* (
  tool: ToolDefinition,
  custom: ReadonlyMap<string, OpenAIFreeform.Custom>,
) {
  const native = nativeImageToolInput(tool)
  if (native !== undefined) {
    if (Schema.is(OpenAIResponsesImageGenerationTool)(native)) return native
    return yield* ProviderShared.invalidRequest("OpenAI Responses image generation tool options are invalid")
  }
  const definition = custom.get(tool.name)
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
    tool: (name) =>
      tools.some((tool) => tool.type === "tool" && tool.name === name && nativeImageTool(tool) !== undefined)
        ? ({ type: "image_generation" } as const)
        : OpenResponses.namedTool(name, custom),
  })

const fromRequest = Effect.fn("OpenAIResponses.fromRequest")(function* (request: LLMRequest) {
  const management = yield* ProviderShared.validateWith(
    Schema.decodeUnknownEffect(Schema.UndefinedOr(ContextManagement)),
  )(request.providerOptions?.contextManagement)
  const options = OpenResponsesOptions.resolve(request)
  const reasoning = Schema.decodeUnknownSync(ReasoningOptions)(request.providerOptions ?? {})
  const updates = resolveEffortUpdates(request, options.reasoningEffort)
  const generation = OpenResponses.lowerGeneration(request, { ...options, reasoningEffort: updates.effort })
  const custom = OpenAIFreeform.tools(request)
  const layout = yield* lowerToolLayout(request, custom)
  const conversation = yield* OpenResponses.lowerConversation(updates.request, {
    ...adapter,
    lowerToolChanges: toolChangeLowering(layout.head.length > 0, custom),
  })
  return {
    model: conversation.model,
    input: [...layout.head, ...conversation.input],
    ...generation,
    ...Cache.openAIRequestTTL(requestTTL(request)),
    ...(generation.reasoning || reasoning.reasoningMode || reasoning.reasoningContext
      ? {
          reasoning: {
            ...generation.reasoning,
            mode: reasoning.reasoningMode,
            context: reasoning.reasoningContext,
          },
        }
      : {}),
    context_management: management?.map((edit) => ({ type: edit.type, compact_threshold: edit.compactThreshold })),
    tools: layout.tools,
    tool_choice:
      request.tools.length === 0 && !addsTools(request)
        ? undefined
        : (OpenResponses.allowedToolChoice(options, custom) ??
          (request.toolChoice ? lowerToolChoice(request.toolChoice, request.tools, custom) : undefined)),
  }
})

const checkpointBody = {
  schema: CheckpointBody,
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

const hostedToolResult = Effect.fnUntraced(function* (item: ResponsesHostedTools.Item) {
  const isError = item.error !== undefined && item.error !== null
  if (item.type === "image_generation_call" && item.result) {
    yield* Effect.fromResult(Base64.decode(item.result)).pipe(
      Effect.mapError((cause) =>
        ProviderShared.eventError(ADAPTER, "OpenAI Responses returned invalid image base64", undefined, cause),
      ),
    )
    const format = item.output_format ?? "png"
    return {
      type: "content" as const,
      value: [
        {
          type: "file" as const,
          uri: `data:image/${format};base64,${item.result}`,
          mime: `image/${format}`,
        },
      ],
    }
  }
  return isError ? { type: "error" as const, value: item.error } : { type: "json" as const, value: item }
})

const HOSTED_TOOLS = {
  ...ResponsesHostedTools.common,
  web_search_preview_call: { name: "web_search_preview", input: (item) => item.action ?? {} },
  computer_call: { name: "computer_use", input: (item) => item.action ?? {} },
  image_generation_call: { name: "image_generation", input: () => ({}), result: hostedToolResult },
} as const satisfies ResponsesHostedTools.Definitions

export const protocol = Protocol.make({
  id: ADAPTER,
  body: {
    schema: OpenAIResponsesBody,
    from: fromRequest,
  },
  stream: ResponsesHostedTools.stream(adapter, HOSTED_TOOLS, (state, event) => {
    if (event.type !== "response.reasoning_text.delta") return undefined
    return event.item_id !== undefined
      ? Effect.succeed(OpenResponses.onReasoningDelta(state, event, event.item_id))
      : ProviderShared.eventError(ADAPTER, `${event.type} is missing item_id`)
  }),
  supportsEffortUpdates,
  toolUpdates,
  namespaces: true,
})

const endpoint = Endpoint.path<OpenAIResponsesBody>(PATH, { baseURL: DEFAULT_BASE_URL })
const auth = Auth.none

export const httpTransport = HttpTransport.sseJson.with<OpenAIResponsesBody>()
export const channelTransport = OpenResponsesChannel.transport<OpenAIResponsesBody>
export const transport = channelTransport({
  id: ADAPTER,
  name: NAME,
  rotateAfterMs: WEBSOCKET_ROTATE_AFTER_MS,
  headers: (headers) => Headers.set(headers, "openai-beta", headers["openai-beta"] ?? WEBSOCKET_PROTOCOL_HEADER),
})

const compact = {
  endpoint: ResponsesCompaction.make(adapter, (request) => {
    const custom = OpenAIFreeform.tools(request)
    return Effect.forEach(request.tools, (tool) => lowerToolEntry(tool, custom))
  }),
  trigger: ResponsesCheckpoint.make(checkpointBody),
}

export const route = Route.make({
  compact,
  id: ADAPTER,
  provider: "openai",
  providerMetadataKey: "openai",
  protocol,
  endpoint,
  auth,
  transport,
  options: { providerOptions: { store: false, include: ["reasoning.encrypted_content"] } },
})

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
