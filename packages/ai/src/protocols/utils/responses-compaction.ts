import { resolve } from "../../route/credential.js"
import { Effect, Schema } from "effect"
import {
  AIError,
  CompactionPart,
  CompactionResponse,
  type LLMRequest,
  Message,
  type MediaPart,
  type TextPart,
} from "../../schema/index.js"
import { endpoint, type CompactOperation } from "../../route/client.js"
import { Protocol } from "../../route/protocol.js"
import { stripEffortUpdates } from "../../effort-updates.js"
import { foldToolUpdates } from "../../tool-updates.js"
import { Endpoint } from "../../route/endpoint.js"
import { RequestExecutor } from "../../route/executor.js"
import { HttpTransport } from "../../route/transport/http.js"
import { OpenResponses } from "../open-responses.js"
import { JsonObject, optionalArray, optionalNull, ProviderShared } from "../shared.js"
import { requestTTL } from "../../cache-policy.js"
import { openAIRequestTTL } from "./cache.js"
import { OpenResponsesOptions } from "./open-responses-options.js"
import { Media } from "../../media.js"
import { reportedCode } from "../../utils/provider-codes.js"

// /compact has a smaller wire contract than /responses; keep the request controls it accepts.
const Body = Schema.Struct({
  model: Schema.String,
  input: Schema.Array(Schema.Unknown),
  instructions: optionalNull(Schema.String),
  previous_response_id: optionalNull(Schema.String),
  service_tier: optionalNull(Schema.String),
  reasoning: Schema.optional(JsonObject),
  text: Schema.optional(JsonObject),
  include: optionalArray(OpenResponsesOptions.ResponseIncludableSchema),
  parallel_tool_calls: Schema.optional(Schema.Boolean),
  tools: Schema.optional(Schema.Array(JsonObject)),
  prompt_cache_key: optionalNull(Schema.String),
  prompt_cache_retention: optionalNull(Schema.String),
  prompt_cache_options: optionalNull(
    Schema.Struct({ mode: Schema.optional(Schema.String), ttl: Schema.optional(Schema.String) }),
  ),
})

const Text = Schema.Union([OpenResponses.OpenResponsesInputText, OpenResponses.OpenResponsesOutputText])
const File = Schema.Union([
  Schema.Struct({
    ...OpenResponses.OpenResponsesInputFile.fields,
    file_url: Schema.String,
    file_data: Schema.optional(Schema.Never),
  }),
  Schema.Struct({
    ...OpenResponses.OpenResponsesInputFile.fields,
    file_data: Schema.String,
    file_url: Schema.optional(Schema.Never),
  }),
])
const MessageFields = {
  type: Schema.Literal("message"),
  id: Schema.optional(Schema.String),
  status: Schema.optional(Schema.String),
  // Intentionally strict: do not loosen without asking the owner.
  phase: Schema.optional(OpenResponses.MessagePhase),
}
const Response = Schema.Struct({
  object: Schema.Literal("response.compaction"),
  output: Schema.Array(
    Schema.Union([
      OpenResponses.CompactionItem,
      OpenResponses.OpenResponsesReasoningItem,
      Schema.Struct({
        ...MessageFields,
        role: Schema.Literal("user"),
        content: Schema.Array(Schema.Union([Text, OpenResponses.OpenResponsesInputImage, File])).check(
          Schema.isMinLength(1),
        ),
      }),
      Schema.Struct({
        ...MessageFields,
        role: Schema.Literal("assistant"),
        content: Schema.Array(Text).check(Schema.isMinLength(1)),
      }),
      // The system prompt sent as a developer message, echoed back; the next request leads with its own.
      Schema.Struct({ ...MessageFields, role: Schema.Literal("developer"), content: Schema.Unknown }),
    ]),
  ),
  usage: Schema.optional(Schema.StructWithRest(OpenResponses.OpenResponsesUsage, [JsonObject])),
})

export const make = (
  adapter: OpenResponses.ProviderAdapter,
  lowerTools: (request: LLMRequest) => Effect.Effect<ReadonlyArray<Record<string, unknown>>, AIError>,
): CompactOperation =>
  Effect.fn("ResponsesCompaction.execute")(function* (request, api, executor, options) {
    // The standalone compaction endpoint rejects effort updates (`configuration_update`). Every tool goes in
    // top-level `tools`: after compacting a history whose tools were only in `additional_tools`, small models lost
    // track of them more often.
    const folded = foldToolUpdates(stripEffortUpdates(request))
    // The system prompt leads `input` as a developer message, as every step's request does, so `/compact` reads the
    // prefix those requests cached.
    const native = yield* OpenResponses.lowerConversation(folded, adapter)
    const generation = OpenResponses.lowerGeneration(request)
    const tools = folded.tools.length === 0 ? undefined : yield* lowerTools(folded)
    const decoded = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(Body))({
      ...native,
      service_tier: generation.service_tier,
      reasoning: generation.reasoning,
      text: generation.text,
      include: generation.include,
      parallel_tool_calls: generation.parallel_tool_calls,
      tools,
      prompt_cache_key: generation.prompt_cache_key,
      ...openAIRequestTTL(requestTTL(request)),
    })
    const body = Protocol.withNative(api.protocol, request, decoded)
    const url = yield* Endpoint.render(endpoint(api), { request, body: native })
    url.pathname = `${url.pathname.replace(/\/$/, "")}/compact`
    const parts = yield* HttpTransport.jsonRequestParts({
      request: {
        ...request,
        http: request.http === undefined ? undefined : { ...request.http, body: compactOverlay(request.http.body) },
      },
      body,
      endpoint: Endpoint.path(url.toString()),
      auth: resolve(api.auth, request.model.auth, request.apiKey),
      encodeBody: ProviderShared.encodeJson,
    })
    const post = yield* ProviderShared.jsonPostEffect({
      url: parts.url,
      body: parts.bodyText,
      headers: parts.headers,
      encoding: request.http?.encoding,
    })
    const response = yield* RequestExecutor.withTimeout(
      RequestExecutor.withTls(executor.execute, request.http?.tls),
      request.http?.timeout,
    )(post, RequestExecutor.withFetch(request.http?.fetch, options?.http))
    const text = yield* RequestExecutor.responseText(response)
    const invalid = (message: string, cause?: unknown) =>
      new AIError({
        reason: new AIError.InvalidOutput({
          route: api.name,
          message,
          body: text,
          cause,
          http: RequestExecutor.responseHttp(response),
          code: reportedCode(text, RequestExecutor.responseHttp(response)),
        }),
      })
    const result = yield* Schema.decodeUnknownEffect(Schema.fromJsonString(Response))(text).pipe(
      Effect.mapError((cause) => invalid("Invalid compaction response", cause)),
    )
    if (!result.output.some((item) => item.type === "compaction"))
      return yield* invalid("Compaction response did not contain a checkpoint")
    return new CompactionResponse({
      replacement: result.output
        .filter((item): item is Output => item.type !== "message" || item.role !== "developer")
        .map((item) => toMessage(item, request.model)),
      usage: OpenResponses.mapUsage(result.usage, OpenResponses.metadataKey(request.model)),
    })
  })

// Shared generation/compaction requests often carry `stream` or `store` in `http.body`, which `/compact` rejects.
const compactOverlay = (body: Record<string, unknown> | undefined) => {
  if (body === undefined) return undefined
  const entries = Object.entries(body).filter(([key]) => key !== "stream" && key !== "store")
  return entries.length === 0 ? undefined : Object.fromEntries(entries)
}

type Output = Exclude<(typeof Response.Type.output)[number], { readonly role: "developer" }>

function toMessage(item: Output, model: LLMRequest["model"]): Message {
  if (item.type === "compaction")
    return Message.assistant(
      CompactionPart.make({ provider: model.provider, id: item.id ?? undefined, encrypted: item.encrypted_content }),
    )

  const key = OpenResponses.metadataKey(model)
  if (item.type === "reasoning") {
    const summary = item.summary.length ? item.summary : [{ text: "" }]
    return Message.assistant(
      summary.map((part) => ({
        type: "reasoning" as const,
        text: part.text,
        native: { [key]: { itemId: item.id, reasoningEncryptedContent: item.encrypted_content } },
      })),
    )
  }

  return Message.make({
    role: item.role,
    native: { [key]: { itemId: item.id, type: item.type, status: item.status, phase: item.phase } },
    content: item.content.map((part): TextPart | MediaPart => {
      if (part.type === "input_text" || part.type === "output_text") return { type: "text", text: part.text }
      if (part.type === "input_image")
        return {
          type: "media",
          media: replayMedia(part.image_url, "image/*"),
          native: part.detail === undefined ? undefined : { [key]: { detail: part.detail } },
        }
      return {
        type: "media",
        media: replayMedia(part.file_url === undefined ? part.file_data : part.file_url, "application/octet-stream"),
        filename: part.filename,
        native: part.detail === undefined ? undefined : { [key]: { detail: part.detail } },
      }
    }),
  })
}

/** Replayed compaction items carry either a data URL or a remote URL; the data URL's own type wins when present. */
const replayMedia = (value: string, fallbackType: string) =>
  Media.parseDataUrl(value) ??
  (/^https?:\/\//.test(value) ? Media.url(value, { mediaType: fallbackType }) : Media.base64(value, fallbackType))

export * as ResponsesCompaction from "./responses-compaction.js"
