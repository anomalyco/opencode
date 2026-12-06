import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import { EmbeddingResponse, type EmbeddingRequest } from "../embedding.js"
import { EmbeddingRoute } from "../route/embedding.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { optionKeys, mergeJsonRecords, type OpenString } from "../schema/index.js"
import { GeminiEmbedContent } from "./utils/gemini-embed-content.js"

const ID = "google-embed-content"
const NAME = "Google embedContent"
export const DEFAULT_BASE_URL = "https://generativelanguage.googleapis.com/v1beta"
/** `batchEmbedContents` takes at most 100 requests. */
export const MAX_BATCH = 100

export type TaskType = OpenString<
  | "RETRIEVAL_QUERY"
  | "RETRIEVAL_DOCUMENT"
  | "SEMANTIC_SIMILARITY"
  | "CLASSIFICATION"
  | "CLUSTERING"
  | "QUESTION_ANSWERING"
  | "FACT_VERIFICATION"
  | "CODE_RETRIEVAL_QUERY"
>

/**
 * Per-value embedding fields, sent with each value. `taskType` replaces the one `inputType` maps to; Gemini Embedding 2
 * ignores task types and documents task prefixes in the text instead (`task: search result | query: …`).
 */
export interface OptionsInput {
  readonly [key: string]: unknown
  readonly taskType?: TaskType
  readonly title?: string
}

const BatchResponse = Schema.Struct({
  embeddings: Schema.Array(GeminiEmbedContent.Values),
  usageMetadata: Schema.optional(GeminiEmbedContent.UsageMetadata),
})

const decodeBatch = MediaProtocol.identity({ id: ID, name: NAME, provider: "google" }).decodeJson(BatchResponse)

/** Gemini API `batchEmbedContents`: one request per value, so every value gets its own vector. */
export const protocol = EmbeddingRoute.protocol({
  nativeKeys: optionKeys<OptionsInput>()("taskType title"),
  id: ID,
  name: NAME,
  body: {
    from: Effect.fn("GoogleEmbedContent.fromRequest")(function* (request: EmbeddingRequest) {
      const contents = yield* Effect.forEach(request.values, (value) => GeminiEmbedContent.content(NAME, value))
      const fields = GeminiEmbedContent.config(request)
      return (
        mergeJsonRecords(
          { requests: contents.map((item) => ({ model: `models/${request.model.id}`, content: item, ...fields })) },
          request.http?.body,
        ) ?? {}
      )
    }),
  },
  response: {
    decode: Effect.fn("GoogleEmbedContent.decodeResponse")(function* (response, context) {
      const output = yield* decodeBatch(response)
      return new EmbeddingResponse({
        embeddings: output.value.embeddings.map((item) => item.values),
        usage: GeminiEmbedContent.usage(output.value.usageMetadata),
        native: {
          [context.metadataKey]:
            output.value.usageMetadata === undefined ? {} : { usageMetadata: output.value.usageMetadata },
        },
      })
    }),
  },
})

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "google-embed-content",
  kind: "embedding",
  protocol,
  path: ({ request }) => `/models/${request.model.id}:batchEmbedContents`,
  maxValues: MAX_BATCH,
})

export const GoogleEmbedContent = {
  protocol,
  api,
} as const
