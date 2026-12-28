import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import { Protocol } from "../route/protocol.js"
import type { CompactOperation } from "../route/client.js"
import type { AIError, LLMRequest } from "../schema/index.js"
import { OpenResponses } from "./open-responses.js"
import { OpenResponsesChannel } from "./open-responses-channel.js"
import { JsonObject, optionalNull, ProviderShared } from "./shared.js"
import { ResponsesHostedTools } from "./utils/responses-hosted-tools.js"
import { ResponsesCompaction } from "./utils/responses-compaction.js"
import { OpenAIFreeform } from "./openai-freeform.js"

const ADAPTER = "xai-responses"
const NAME = "xAI Responses"

const XAIResponsesHostedToolItem = Schema.Union([
  Schema.StructWithRest(
    Schema.Struct({
      type: Schema.tag("x_search_call"),
      id: Schema.String,
      status: Schema.optional(Schema.String),
      action: optionalNull(JsonObject),
    }),
    [JsonObject],
  ),
  Schema.StructWithRest(
    Schema.Struct({
      type: Schema.tag("custom_tool_call"),
      id: Schema.String,
      call_id: Schema.String,
      name: Schema.String,
      input: Schema.optional(Schema.String),
      status: Schema.optional(Schema.String),
    }),
    [JsonObject],
  ),
  Schema.StructWithRest(
    Schema.Struct({
      type: Schema.tag("image_generation_call"),
      id: Schema.String,
      status: Schema.optional(Schema.String),
      result: Schema.optional(Schema.Unknown),
      error: Schema.optional(Schema.Unknown),
    }),
    [JsonObject],
  ),
])

// xAI streams server-side x_search invocations as `custom_tool_call` items (not `x_search_call`).
const X_SEARCH_SUB_TOOLS = new Set(["x_user_search", "x_keyword_search", "x_semantic_search", "x_thread_fetch"])
const isHostedXSearchCall = (state: OpenResponses.ParserState, item: OpenResponses.OutputItem | null | undefined) =>
  item?.type === "custom_tool_call" &&
  typeof item.name === "string" &&
  X_SEARCH_SUB_TOOLS.has(item.name) &&
  !state.custom.has(item.name)

const WebSearch = Schema.Struct({
  type: Schema.Literal("web_search"),
  allowed_domains: Schema.optional(Schema.Array(Schema.String)),
  excluded_domains: Schema.optional(Schema.Array(Schema.String)),
  enable_image_search: Schema.optional(Schema.Boolean),
  enable_image_understanding: Schema.optional(Schema.Boolean),
})

const XSearch = Schema.Struct({
  type: Schema.Literal("x_search"),
  allowed_x_handles: Schema.optional(Schema.Array(Schema.String)),
  excluded_x_handles: Schema.optional(Schema.Array(Schema.String)),
  from_date: Schema.optional(Schema.String),
  to_date: Schema.optional(Schema.String),
  enable_image_understanding: Schema.optional(Schema.Boolean),
  enable_video_understanding: Schema.optional(Schema.Boolean),
})

const CodeExecution = Schema.Struct({
  type: Schema.Literal("code_interpreter"),
})

const FileSearch = Schema.Struct({
  type: Schema.Literal("file_search"),
  vector_store_ids: Schema.Array(Schema.String),
  max_num_results: Schema.optional(Schema.Int.check(Schema.isGreaterThanOrEqualTo(1))),
})

const NativeTool = Schema.Union([WebSearch, XSearch, CodeExecution, FileSearch])

const Options = Schema.Struct({
  minP: Schema.optional(Schema.Number),
})
export type OptionsInput = typeof Options.Type

type Body = OpenResponses.OpenResponsesBody & { readonly top_k?: number; readonly min_p?: number }

const adapter = {
  id: ADAPTER,
  name: NAME,
  nativeTool: (native) => ProviderShared.validateWith(Schema.decodeUnknownEffect(NativeTool))(native.xai),
  lowerMedia: ({ part, media }) => {
    if (part.media.kind !== "video") return undefined
    const filename = part.filename ?? "file"
    const url = ProviderShared.mediaUrl(part.media)
    if (url) return { type: "input_file", filename, file_url: url }
    return media && { type: "input_file", filename, file_data: media.dataUrl }
  },
  restoreHostedToolItem: (item: unknown) => (Schema.is(XAIResponsesHostedToolItem)(item) ? item : undefined),
} satisfies OpenResponses.ProviderAdapter

const fromRequest = Effect.fn("XAIResponses.fromRequest")(function* (
  request: LLMRequest,
): Effect.fn.Return<Body, AIError> {
  if (request.native?.contextManagement !== undefined)
    return yield* ProviderShared.unsupportedOperation({
      operation: "in-band-compaction",
      provider: request.model.provider,
      route: request.model.api.name,
      message: "xAI requires explicit compaction through ai.compact; automatic context management is not supported",
    })
  const options = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(Options))(request.native ?? {})
  const body = yield* OpenResponses.fromRequestWithAdapter(request, adapter)
  // xAI Responses does not support penalties (they are ignored), but does support top_k.
  return {
    ...body,
    presence_penalty: undefined,
    frequency_penalty: undefined,
    top_k: request.topK,
    min_p: options.minP,
  }
})

// Grok speaks the standard Responses reasoning dialect (`reasoning_summary_text.*`,
// handled by the baseline); only its hosted tool vocabulary differs.
const HOSTED_TOOLS = {
  ...ResponsesHostedTools.common,
  x_search_call: { name: "x_search", input: (item) => item.action ?? {} },
  image_generation_call: { name: "image_generation", input: () => ({}) },
} as const satisfies ResponsesHostedTools.Definitions

export const protocol = Protocol.extend(OpenResponses.protocol, {
  id: ADAPTER,
  nativeKeys: [...Object.keys(Options.fields), "contextManagement"],
  from: fromRequest,
  stream: ResponsesHostedTools.stream(adapter, HOSTED_TOOLS, (state, event) => {
    if (!isHostedXSearchCall(state, event.item)) return undefined
    if (event.type === "response.output_item.added") {
      const next =
        event.output_index !== undefined && event.item
          ? { ...state, outputItems: { ...state.outputItems, [event.output_index]: event.item.id } }
          : state
      return Effect.succeed([next, []] as const)
    }
    if (event.type === "response.output_item.done" && event.item)
      return ResponsesHostedTools.onDone(state, event.item, {
        custom_tool_call: { name: "x_search", input: (item) => ({ name: item.name, input: item.input }) },
      })
    return undefined
  }),
})

const compactFlat = ResponsesCompaction.make(adapter, (request) =>
  OpenResponses.lowerTools(ProviderShared.flattenTools(request.tools), adapter, OpenAIFreeform.tools(request)),
)

// /compact lowers the history itself, so flatten the whole request as `Protocol.make` does before every step's body:
// past calls to namespaced tools then carry the same names as on those steps, and /compact reads the prefix they cached.
export const compact: CompactOperation = (request, api, executor, options) =>
  compactFlat(ProviderShared.flattenRequest(request), api, executor, options)

export const transport = OpenResponsesChannel.transport<Body>({
  id: ADAPTER,
  name: NAME,
  rotateAfterMs: 24 * 60 * 1000,
  // xAI continues a chain only from stored responses: with `store: false` (the route default) `previous_response_id`
  // fails with "Response with id=… not found", so those steps are sent in full over the reused connection. It also
  // rejects `instructions` next to `previous_response_id` and keeps the instructions of the response it continues.
  continuation: ({ instructions: _instructions, ...request }) => (request.store === false ? undefined : request),
})

export const api = Api.http({
  name: "responses",
  kind: "language",
  protocol,
  path: OpenResponses.PATH,
  transport,
  compact: { endpoint: compact },
})

export * as XAIResponses from "./xai-responses.js"
