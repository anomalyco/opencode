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
      type: Schema.tag("image_generation_call"),
      id: Schema.String,
      status: Schema.optional(Schema.String),
      result: Schema.optional(Schema.Unknown),
      error: Schema.optional(Schema.Unknown),
    }),
    [JsonObject],
  ),
])

const Options = Schema.Struct({
  minP: Schema.optional(Schema.Number),
})
export type OptionsInput = typeof Options.Type

type Body = OpenResponses.OpenResponsesBody & { readonly top_k?: number; readonly min_p?: number }

const adapter = {
  id: ADAPTER,
  name: NAME,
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

export const protocol = Protocol.make({
  id: ADAPTER,
  body: {
    from: fromRequest,
  },
  nativeKeys: [...OpenResponses.nativeKeys, ...Object.keys(Options.fields), "contextManagement"],
  stream: ResponsesHostedTools.stream(adapter, HOSTED_TOOLS),
  supportsEffortUpdates: OpenResponses.protocol.supportsEffortUpdates,
  structuredOutput: OpenResponses.protocol.structuredOutput,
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
