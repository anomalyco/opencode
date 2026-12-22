import { Effect, Schema } from "effect"
import type { HttpClientResponse } from "effect/http"
import { Media } from "../../media.js"
import { MediaProtocol } from "../../route/media-protocol.js"
import { Usage, type ProviderID } from "../../schema/index.js"
import { lenient, optionalNull, ProviderShared } from "../shared.js"
import { GeminiGenerateContent } from "./gemini-generate-content.js"
import { MediaInput } from "./media-input.js"

export const Content = Schema.Struct({
  type: Schema.String,
  data: optionalNull(Schema.String),
  uri: optionalNull(Schema.String),
  mime_type: optionalNull(Schema.String),
  text: optionalNull(Schema.String),
})

const ModalityTokens = lenient(
  Schema.Array(Schema.Struct({ modality: Schema.String, tokens: optionalNull(Schema.Number) })),
)

export const NativeUsage = Schema.StructWithRest(
  Schema.Struct({
    total_input_tokens: optionalNull(Schema.Number),
    total_output_tokens: optionalNull(Schema.Number),
    total_thought_tokens: optionalNull(Schema.Number),
    total_cached_tokens: optionalNull(Schema.Number),
    total_tokens: optionalNull(Schema.Number),
    input_tokens_by_modality: ModalityTokens,
    output_tokens_by_modality: ModalityTokens,
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)

export const Interaction = Schema.Struct({
  id: Schema.String,
  status: Schema.String,
  model: optionalNull(Schema.String),
  steps: optionalNull(
    Schema.Array(Schema.Struct({ type: Schema.String, content: optionalNull(Schema.Array(Content)) })),
  ),
  usage: optionalNull(NativeUsage),
  errors: optionalNull(
    Schema.Array(Schema.Struct({ code: optionalNull(Schema.String), message: optionalNull(Schema.String) })),
  ),
})

// `incomplete`, `idle`, `requires_action` and `budget_exceeded` are terminal; the result read decides whether media
// came back. `queued` waits for off-peak capacity (flex tier). `requires_continuation` stays running.
export const STATUS = {
  queued: "running",
  in_progress: "running",
  requires_continuation: "running",
  requires_action: "completed",
  completed: "completed",
  incomplete: "completed",
  idle: "completed",
  budget_exceeded: "completed",
  failed: "failed",
  cancelled: "cancelled",
} as const satisfies Record<string, MediaProtocol.State>

// Interaction error codes are documented as a URI or status name; the last segment carries the canonical Google status.
export const FAILURE = {
  INVALID_ARGUMENT: "InvalidRequest",
  FAILED_PRECONDITION: "InvalidRequest",
  OUT_OF_RANGE: "InvalidRequest",
  PERMISSION_DENIED: "Authentication",
  UNAUTHENTICATED: "Authentication",
  RESOURCE_EXHAUSTED: "RateLimit",
} as const satisfies Record<string, MediaProtocol.Failure>

const errorCode = (code: string | null | undefined) =>
  code?.split("/").at(-1)?.trim().toUpperCase().replaceAll("-", "_") || undefined

export const blocked = (codes: ReadonlyArray<string>) =>
  codes.some((code) => code === "CONTENT_BLOCKED" || GeminiGenerateContent.contentFiltered(code))

/** `total_output_tokens` leaves out thinking, so `outputTokens` adds it back to match `Usage`'s inclusive contract. */
export const toUsage = (usage: Schema.Schema.Type<typeof NativeUsage>, key: string) => {
  const input = usage.total_input_tokens ?? undefined
  const thoughts = usage.total_thought_tokens ?? undefined
  const output = ProviderShared.sumTokens(usage.total_output_tokens ?? undefined, thoughts)
  const modality = (items: typeof usage.input_tokens_by_modality) =>
    items?.map((item) => ({ modality: item.modality, tokens: item.tokens ?? undefined }))
  return new Usage({
    inputTokens: input,
    nonCachedInputTokens: ProviderShared.subtractTokens(input, usage.total_cached_tokens ?? undefined),
    cacheReadInputTokens: usage.total_cached_tokens ?? undefined,
    outputTokens: output,
    reasoningTokens: thoughts,
    totalTokens: ProviderShared.totalTokens(input, output, usage.total_tokens ?? undefined),
    ...ProviderShared.modalityUsage(
      modality(usage.input_tokens_by_modality),
      modality(usage.output_tokens_by_modality),
    ),
    native: { [key]: usage },
  })
}

export const modelOutputs = (interaction: Schema.Schema.Type<typeof Interaction>) =>
  (interaction.steps ?? []).flatMap((step) => (step.type === "model_output" ? (step.content ?? []) : []))

export const make = (route: MediaProtocol.Identity, path: string) => {
  const decode = route.decodeJson(Interaction)
  type Output = Effect.Success<ReturnType<typeof decode>>

  const reported = (output: Output) => {
    const errors = output.value.errors ?? []
    return {
      codes: errors.flatMap((error) => {
        const code = errorCode(error.code)
        return code === undefined ? [] : [code]
      }),
      messages: errors.flatMap((error) => (error.message?.trim() ? [error.message.trim()] : [])),
    }
  }

  const jobStatus = (output: Output) =>
    output.status(STATUS, output.value.status, () => {
      const { codes, messages } = reported(output)
      const message = `${route.name} generation failed${codes.length === 0 ? "" : ` (${codes.join(", ")})`}${messages.length === 0 ? "" : `: ${messages.join("\n")}`}`
      if (blocked(codes)) return output.contentPolicy(message)
      return output.failed(message, MediaProtocol.failure(FAILURE, codes[0]))
    })

  const decodeStart = Effect.fn(`${route.id}.decodeStart`)(function* (response: HttpClientResponse.HttpClientResponse) {
    const output = yield* decode(response)
    // Google has already started (and charges for) a job it gave an ID, so a status this table doesn't know yet reads
    // as running: the ID is kept, and the next status read decides.
    if (!Object.hasOwn(STATUS, output.value.status))
      return { token: output.value.id, status: { status: "running" as const } }
    return { token: output.value.id, status: yield* jobStatus(output) }
  })

  const decodeAssets = (
    output: Output,
    contents: ReadonlyArray<Schema.Schema.Type<typeof Content>>,
    kind: "image" | "video",
    context: MediaProtocol.PollContext<string>,
    refProvider: ProviderID,
  ) =>
    Effect.forEach(
      contents.filter((content) => content.type === kind),
      (content, index) => {
        const mediaType = content.mime_type ?? undefined
        if (content.data)
          return MediaInput.decodedAsset(output.invalid, `${route.name} ${kind} ${index}`, content.data, mediaType)
        if (content.uri && /^https?:\/\//i.test(content.uri)) {
          const uri = content.uri
          return context
            .credentials(uri)
            .pipe(Effect.map((credentials) => Media.url(uri, { mediaType, ...credentials })))
        }
        if (content.uri) return Effect.succeed(Media.ref(refProvider, content.uri, mediaType))
        return Effect.fail(
          output.invalid(`${route.name} returned ${kind === "image" ? "an image" : "a video"} without data or a URI`),
        )
      },
    )

  const itemPath = (token: string) => `${path}/${encodeURIComponent(token)}`

  return {
    decode,
    reported,
    jobStatus,
    decodeStart,
    decodeAssets,
    path: itemPath,
    cancel: { method: "POST" as const, path: (token: string) => `${itemPath(token)}/cancel` },
  }
}

export * as InteractionsJob from "./interactions-job.js"
