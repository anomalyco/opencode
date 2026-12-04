import { Effect, Schema } from "effect"
import type { EmbeddingRequest } from "../../embedding.js"
import { Usage, type AIError } from "../../schema/index.js"
import { GeminiGenerateContent } from "./gemini-generate-content.js"

// What Gemini `batchEmbedContents` and Vertex `embedContent` share: content parts, option fields and usage.

export const Values = Schema.Struct({ values: Schema.Array(Schema.Number) })

export const UsageMetadata = Schema.StructWithRest(
  Schema.Struct({
    promptTokenCount: Schema.optional(Schema.Number),
    promptTokenDetails: GeminiGenerateContent.ModalityTokenCounts,
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)

const TASK_TYPES = { query: "RETRIEVAL_QUERY", document: "RETRIEVAL_DOCUMENT" } as const

/** Each value is its own content: several parts in one content embed into one aggregated vector. */
export const content = (
  name: string,
  value: EmbeddingRequest["values"][number],
): Effect.Effect<{ readonly parts: [unknown] }, AIError> =>
  typeof value === "string"
    ? Effect.succeed({ parts: [{ text: value }] })
    : GeminiGenerateContent.mediaPart(name, value).pipe(Effect.map((part) => ({ parts: [part] })))

export const config = (request: EmbeddingRequest) => ({
  ...(request.inputType === undefined ? {} : { taskType: TASK_TYPES[request.inputType] }),
  ...(request.dimensions === undefined ? {} : { outputDimensionality: request.dimensions }),
  ...request.providerOptions,
})

export const usage = (metadata: Schema.Schema.Type<typeof UsageMetadata> | undefined) =>
  metadata?.promptTokenCount === undefined
    ? undefined
    : new Usage({
        inputTokens: metadata.promptTokenCount,
        ...GeminiGenerateContent.modalityUsage(metadata.promptTokenDetails, undefined),
      })

export * as GeminiEmbedContent from "./gemini-embed-content.js"
