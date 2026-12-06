import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import { EmbeddingResponse, type EmbeddingRequest } from "../embedding.js"
import { EmbeddingRoute } from "../route/embedding.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { optionKeys, mergeJsonRecords } from "../schema/index.js"
import type { OptionsInput } from "./google-embed-content.js"
import { GeminiEmbedContent } from "./utils/gemini-embed-content.js"

const ID = "google-vertex-embed-content"
const NAME = "Google Vertex embedContent"

/** Vertex `embedContentConfig` fields; Vertex alone takes `autoTruncate`, `documentOcr` and `audioTrackExtraction`. */
export interface VertexOptionsInput extends OptionsInput {
  readonly autoTruncate?: boolean
  readonly documentOcr?: boolean
  readonly audioTrackExtraction?: boolean
}

const Response = Schema.Struct({
  embedding: GeminiEmbedContent.Values,
  usageMetadata: Schema.optional(GeminiEmbedContent.UsageMetadata),
  truncated: Schema.optional(Schema.Boolean),
})

const decodeDocument = MediaProtocol.identity({ id: ID, name: NAME, provider: "google-vertex" }).decodeJson(Response)

/** Vertex `embedContent`: one content per request, with options under `embedContentConfig`. */
export const protocol = EmbeddingRoute.protocol({
  nativeKeys: optionKeys<VertexOptionsInput>()("taskType title autoTruncate documentOcr audioTrackExtraction"),
  id: ID,
  name: NAME,
  body: {
    from: Effect.fn("GoogleVertexEmbedContent.fromRequest")(function* (request: EmbeddingRequest) {
      const contents = yield* Effect.forEach(request.values, (value) => GeminiEmbedContent.content(NAME, value))
      const fields = GeminiEmbedContent.config(request)
      return (
        mergeJsonRecords(
          {
            content: contents[0],
            ...(Object.keys(fields).length === 0 ? {} : { embedContentConfig: fields }),
          },
          request.http?.body,
        ) ?? {}
      )
    }),
  },
  response: {
    decode: Effect.fn("GoogleVertexEmbedContent.decodeResponse")(function* (response, context) {
      const output = yield* decodeDocument(response)
      return new EmbeddingResponse({
        embeddings: [output.value.embedding.values],
        usage: GeminiEmbedContent.usage(output.value.usageMetadata),
        native: {
          [context.metadataKey]: {
            ...(output.value.usageMetadata === undefined ? {} : { usageMetadata: output.value.usageMetadata }),
            ...(output.value.truncated === undefined ? {} : { truncated: output.value.truncated }),
          },
        },
      })
    }),
  },
})

/** The API any host of this format binds with its own base URL and auth; it embeds one value per request. */
export const api = Api.http({
  name: "google-vertex-embed-content",
  kind: "embedding",
  protocol,
  path: ({ request }) => `/models/${request.model.id}:embedContent`,
  maxValues: 1,
})

export * as GoogleVertexEmbedContent from "./google-vertex-embed-content.js"
