import { Effect, Schema } from "effect"
import type { HttpClientResponse } from "effect/http"
import { Api } from "../api.js"
import { Media } from "../media.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { mergeJsonRecords, Usage, type OpenString } from "../schema/index.js"
import { type VideoModel, VideoResponse, type VideoRequest } from "../video.js"
import { GoogleInteractions } from "./google-interactions.js"
import { lenient, optionalNull, ProviderShared } from "./shared.js"
import { GeminiGenerateContent } from "./utils/gemini-generate-content.js"
import { MediaInput } from "./utils/media-input.js"

const route = MediaProtocol.identity({
  id: "google-interactions-video",
  name: "Google Interactions Video",
  provider: "google",
})
export const DEFAULT_BASE_URL = GoogleInteractions.DEFAULT_BASE_URL
export const PATH = "/interactions"

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/**
 * Provider-native Interactions fields, merged into the body. Common fields (`start`, `end`, `references`,
 * `duration`, `aspect`, `resolution`) live on the request. Edit or extend a video by passing it as a reference with
 * `generation_config.video_config.task`, or continue a generated one with `previous_interaction_id`.
 */
export type GoogleVideoOptions = {
  readonly previous_interaction_id?: string
  readonly generation_config?: {
    readonly video_config?: {
      readonly task?: OpenString<"text_to_video" | "image_to_video" | "reference_to_video" | "edit" | "extend">
    } & Record<string, unknown>
  } & Record<string, unknown>
  readonly response_format?: { readonly delivery?: OpenString<"inline" | "uri"> } & Record<string, unknown>
  readonly service_tier?: OpenString<"flex" | "standard" | "priority">
  readonly webhook_config?: {
    readonly uris?: ReadonlyArray<string>
    readonly user_metadata?: Record<string, unknown>
  }
} & Record<string, unknown>

export type Request = VideoRequest<VideoModel<GoogleVideoOptions>>

// ---------------------------------------------------------------------------
// 2. Token and response schemas
// ---------------------------------------------------------------------------

/** The provider's job ID; it is all a later status, result or cancel call needs. */
export const Token = Schema.String
export type Token = Schema.Schema.Type<typeof Token>

const Content = Schema.Struct({
  type: Schema.String,
  data: optionalNull(Schema.String),
  uri: optionalNull(Schema.String),
  mime_type: optionalNull(Schema.String),
  text: optionalNull(Schema.String),
})

const ModalityTokens = lenient(
  Schema.Array(Schema.Struct({ modality: Schema.String, tokens: optionalNull(Schema.Number) })),
)

const NativeUsage = Schema.StructWithRest(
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

const Interaction = Schema.Struct({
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

// `incomplete` is terminal ("completed, but contains incomplete results"), as are `idle` (all processing done), the
// deprecated `requires_action` it replaces, and the deprecated `budget_exceeded` (now sent as `incomplete`); the
// result read decides whether a video came back. `queued` waits for off-peak capacity (the flex tier).
// `requires_continuation` is not documented for video and stays running.
const STATUS = {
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

// ---------------------------------------------------------------------------
// 3. Failures
// ---------------------------------------------------------------------------

// Interaction error codes are documented only as "a URI that identifies the error type"; the last segment carries the
// canonical Google status name.
const FAILURE = {
  INVALID_ARGUMENT: "InvalidRequest",
  FAILED_PRECONDITION: "InvalidRequest",
  OUT_OF_RANGE: "InvalidRequest",
  PERMISSION_DENIED: "Authentication",
  UNAUTHENTICATED: "Authentication",
  RESOURCE_EXHAUSTED: "RateLimit",
} as const satisfies Record<string, MediaProtocol.Failure>

const errorCode = (code: string | null | undefined) =>
  code?.split("/").at(-1)?.trim().toUpperCase().replaceAll("-", "_") || undefined

// ---------------------------------------------------------------------------
// 5. Request body construction
// ---------------------------------------------------------------------------

// Omni has no role field for media: it reads one image as the start frame and two as start and end. The task hint
// pins that reading when only frames, or only references, are sent; with both, the prompt decides.
const task = (request: Request) => {
  const frames = request.start !== undefined || request.end !== undefined
  const references = (request.references ?? []).length > 0
  if (frames && !references) return "image_to_video"
  if (references && !frames) return "reference_to_video"
  return undefined
}

const fromRequest = Effect.fn("GoogleInteractionsVideo.fromRequest")(function* (request: Request) {
  if (request.end !== undefined && request.start === undefined)
    return yield* route.unsupported("video.end", `${route.name} reads a lone image as the start frame; send start too`)
  const media = yield* Effect.forEach(
    [request.start, request.end, ...(request.references ?? [])].filter(
      (asset): asset is Media.Asset => asset !== undefined,
    ),
    GoogleInteractions.mediaContent,
  )
  const responseFormat = {
    // `auto` follows the input image, which Omni expresses by leaving the ratio out.
    aspect_ratio: request.aspect === "auto" ? undefined : request.aspect,
    resolution: request.resolution?.toLowerCase(),
    duration: request.duration === undefined ? undefined : `${request.duration}s`,
  }
  const videoTask = task(request)
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        input: [...media, { type: "text", text: request.prompt }],
        background: true,
        response_format: Object.values(responseFormat).some((value) => value !== undefined)
          ? { type: "video", ...responseFormat }
          : undefined,
        generation_config: videoTask === undefined ? undefined : { video_config: { task: videoTask } },
      },
      request.native,
      request.http?.body,
    ) ?? {},
  )
})

// ---------------------------------------------------------------------------
// 6. Response decoding
// ---------------------------------------------------------------------------

const decodeInteraction = route.decodeJson(Interaction)

type Output = Effect.Success<ReturnType<typeof decodeInteraction>>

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

const blocked = (codes: ReadonlyArray<string>) =>
  codes.some((code) => code === "CONTENT_BLOCKED" || GeminiGenerateContent.contentFiltered(code))

const jobStatus = (output: Output) =>
  output.status(STATUS, output.value.status, () => {
    const { codes, messages } = reported(output)
    const message = `${route.name} generation failed${codes.length === 0 ? "" : ` (${codes.join(", ")})`}${messages.length === 0 ? "" : `: ${messages.join("\n")}`}`
    if (blocked(codes)) return output.contentPolicy(message)
    return output.failed(message, MediaProtocol.failure(FAILURE, codes[0]))
  })

const decodeStart = Effect.fn("GoogleInteractionsVideo.decodeStart")(function* (
  response: HttpClientResponse.HttpClientResponse,
) {
  const output = yield* decodeInteraction(response)
  // Google has already started (and charges for) a job it gave an ID, so a status this table doesn't know yet reads as
  // running: the ID is kept, and the next status read decides.
  if (!Object.hasOwn(STATUS, output.value.status))
    return { token: output.value.id, status: { status: "running" as const } }
  return { token: output.value.id, status: yield* jobStatus(output) }
})

const decodeStatus = Effect.fn("GoogleInteractionsVideo.decodeStatus")(function* (
  response: HttpClientResponse.HttpClientResponse,
) {
  return yield* jobStatus(yield* decodeInteraction(response))
})

const decodeResult = Effect.fn("GoogleInteractionsVideo.decodeResult")(function* (
  response: HttpClientResponse.HttpClientResponse,
  context: MediaProtocol.PollContext<Token>,
) {
  const output = yield* decodeInteraction(response)
  const decoded = output.value
  const status = yield* jobStatus(output)
  if (status.status !== "completed") return yield* output.unfinished(status, context.token)
  const { codes, messages } = reported(output)
  const contents = (decoded.steps ?? []).flatMap((step) => (step.type === "model_output" ? (step.content ?? []) : []))
  const videos = yield* Effect.forEach(
    contents.filter((content) => content.type === "video"),
    (content, index) => {
      const mediaType = content.mime_type ?? undefined
      if (content.data)
        return MediaInput.decodedAsset(output.invalid, `${route.name} video ${index}`, content.data, mediaType)
      // `GET /interactions/{id}` documents inline data even for `delivery: "uri"`. A URI that does come back is the
      // Files API's `files/{id}:download?alt=media`, which downloads only with the route's own credentials; a video
      // URL asset still goes back to Google as a `uri` input. Anything else stays a Google reference.
      if (content.uri && /^https?:\/\//i.test(content.uri)) {
        const uri = content.uri
        return context.credentials(uri).pipe(Effect.map((credentials) => Media.url(uri, { mediaType, ...credentials })))
      }
      if (content.uri) return Effect.succeed(Media.ref(route.provider, content.uri, mediaType))
      return Effect.fail(output.invalid(`${route.name} returned a video without data or a URI`))
    },
  )
  if (videos.length === 0) {
    if (blocked(codes))
      return yield* output.contentPolicy(
        `${route.name} withheld the video${messages.length === 0 ? "" : `: ${messages.join("\n")}`}`,
      )
    return yield* output.invalid(`${route.name} ${decoded.status} without a video`)
  }
  const usage = decoded.usage ?? undefined
  return new VideoResponse({
    videos,
    usage: usage === undefined ? undefined : toUsage(usage),
    native: {
      google: {
        interactionId: decoded.id,
        model: decoded.model ?? undefined,
        status: decoded.status,
      },
    },
  })
})

// `total_output_tokens` leaves out thinking, so `outputTokens` adds it back to match `Usage`'s inclusive contract.
const toUsage = (usage: Schema.Schema.Type<typeof NativeUsage>) => {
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
    native: { google: usage },
  })
}

// ---------------------------------------------------------------------------
// 7. Protocol and route
// ---------------------------------------------------------------------------

const interactionPath = (token: Token) => `${PATH}/${encodeURIComponent(token)}`

export const protocol = MediaProtocol.queued<Request, VideoResponse, Token>(route, {
  token: Token,
  start: { body: { from: fromRequest }, decode: decodeStart },
  status: { path: interactionPath, decode: decodeStatus },
  result: { path: interactionPath, decode: decodeResult },
  cancel: { method: "POST", path: (token) => `${interactionPath(token)}/cancel` },
})

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "google-interactions-video",
  kind: "video",
  protocol,
  path: PATH,
})

export const GoogleInteractionsVideo = {
  protocol,
  api,
} as const
