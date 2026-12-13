import { Effect, Schema } from "effect"
import { Base64 } from "effect/encoding"
import { Api } from "../api.js"
import { EmbeddingResponse, type EmbeddingRequest } from "../embedding.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { AIError, Usage, mergeJsonRecords, type OpenString } from "../schema/index.js"

const ID = "openai-embeddings"
const NAME = "OpenAI Embeddings"
export const DEFAULT_BASE_URL = "https://api.openai.com/v1"
export const PATH = "/embeddings"

/** Sent as given; anything else a host accepts (`input_type`, `truncate`, …) goes alongside. */
export interface OptionsInput {
  readonly [key: string]: unknown
  readonly user?: string
  readonly encoding_format?: OpenString<"float" | "base64">
}

const Response = Schema.Struct({
  data: Schema.Array(
    Schema.Struct({
      index: Schema.optional(Schema.Int),
      // `base64` encoding returns little-endian float32 bytes instead of a number list.
      embedding: Schema.Union([Schema.Array(Schema.Number), Schema.String]),
    }),
  ),
  model: Schema.optional(Schema.String),
  usage: Schema.optional(
    Schema.StructWithRest(
      Schema.Struct({ prompt_tokens: Schema.optional(Schema.Number), total_tokens: Schema.optional(Schema.Number) }),
      [Schema.Record(Schema.String, Schema.Unknown)],
    ),
  ),
})

// `inputType` has no field here; OpenAI's models embed queries and documents the same way.
const fromRequest = Effect.fn("OpenAIEmbeddings.fromRequest")(function* (request: EmbeddingRequest) {
  const input = request.values.filter((value) => typeof value === "string")
  if (input.length !== request.values.length)
    return yield* new AIError({
      reason: new AIError.Unsupported({
        operation: "embedding.media",
        provider: request.model.provider,
        route: request.model.api.name,
        message: `${NAME} embeds text only; pass media values to a host with a multimodal embedding API`,
      }),
    })
  return {
    ...mergeJsonRecords({ encoding_format: "float", ...request.native }, request.http?.body),
    model: request.model.id,
    input,
    ...(request.dimensions === undefined ? {} : { dimensions: request.dimensions }),
  }
})

const route = MediaProtocol.identity({ id: ID, name: NAME, provider: "openai" })
const decodeDocument = route.decodeJson(Response)

export const protocol: Api.Embedding["protocol"] = MediaProtocol.inline(route, {
  body: { from: (request) => fromRequest(request).pipe(Effect.map((body) => MediaProtocol.json(body))) },
  response: {
    decode: Effect.fn("OpenAIEmbeddings.decodeResponse")(function* (response, context) {
      const output = yield* decodeDocument(response)
      const embeddings = yield* Effect.forEach(
        output.value.data
          .map((item, position) => ({ index: item.index ?? position, embedding: item.embedding }))
          .toSorted((a, b) => a.index - b.index),
        (item) =>
          typeof item.embedding !== "string"
            ? Effect.succeed(item.embedding)
            : Effect.fromResult(Base64.decode(item.embedding)).pipe(
                Effect.mapError((cause) => output.invalid(`${NAME} returned an invalid base64 embedding`, cause)),
                Effect.flatMap((bytes) =>
                  bytes.byteLength % 4 === 0
                    ? Effect.succeed(Array.from(new Float32Array(bytes.slice().buffer)))
                    : Effect.fail(
                        output.invalid(
                          `${NAME} returned an invalid base64 embedding: byte length ${bytes.byteLength} is not a multiple of 4`,
                        ),
                      ),
                ),
              ),
      )
      const usage = output.value.usage
      return new EmbeddingResponse({
        embeddings,
        usage:
          usage?.prompt_tokens === undefined
            ? undefined
            : new Usage({ inputTokens: usage.prompt_tokens, totalTokens: usage.total_tokens }),
        native: {
          [MediaProtocol.metadataKey(context.request.model)]: {
            ...(output.value.model === undefined ? {} : { model: output.value.model }),
            ...(usage === undefined ? {} : { usage }),
          },
        },
      })
    }),
  },
})

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "openai-embeddings",
  kind: "embedding",
  protocol,
  path: PATH,
})

export const OpenAIEmbeddings = {
  protocol,
  api,
} as const
