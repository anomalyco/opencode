import { Effect, Schema } from "effect"
import type { HttpClientResponse } from "effect/http"
import { Api } from "../api.js"
import { Media } from "../media.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { mergeJsonRecords, Usage } from "../schema/index.js"
import { type VideoModel, VideoResponse, type VideoRequest } from "../video.js"
import { ProviderShared, optionalNull } from "./shared.js"

const route = MediaProtocol.identity({ id: "openrouter-video", name: "OpenRouter Video", provider: "openrouter" })
export const DEFAULT_BASE_URL = "https://openrouter.ai/api/v1"
export const PATH = "/videos"

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/**
 * Provider-native options. Common fields (`start`, `end`, `references`, `duration`, `aspect`, `resolution`, `sound`)
 * live on the request. `provider` routes the request and forwards the upstream provider's own parameters under
 * `provider.options.<slug>` (see each model's `allowed_passthrough_parameters`); `previous_job_id` edits or extends a
 * finished OpenRouter job on the same model.
 */
export type OpenRouterVideoOptions = {
  readonly provider?: {
    readonly order?: ReadonlyArray<string>
    readonly only?: ReadonlyArray<string>
    readonly ignore?: ReadonlyArray<string>
    readonly options?: Readonly<Record<string, Record<string, unknown>>>
  } & Record<string, unknown>
  readonly previous_job_id?: string
  readonly seed?: number
  readonly size?: string
  readonly callback_url?: string
  readonly user?: string
  readonly session_id?: string
} & Record<string, unknown>

export type Request = VideoRequest<VideoModel<OpenRouterVideoOptions>>

// ---------------------------------------------------------------------------
// 2. Token and response schemas
// ---------------------------------------------------------------------------

/** The provider's job ID; it is all a later status, result or cancel call needs. */
export const Token = Schema.String
export type Token = Schema.Schema.Type<typeof Token>

const StartResponse = Schema.Struct({ id: Schema.String, status: optionalNull(Schema.String) })

const Job = Schema.Struct({
  id: optionalNull(Schema.String),
  generation_id: optionalNull(Schema.String),
  status: Schema.String,
  unsigned_urls: optionalNull(Schema.Array(Schema.String)),
  expires_at: optionalNull(Schema.Number),
  error: optionalNull(Schema.String),
  usage: optionalNull(
    Schema.Struct({
      cost: optionalNull(Schema.Number),
      is_byok: optionalNull(Schema.Boolean),
    }),
  ),
})

// ---------------------------------------------------------------------------
// 3. Status
// ---------------------------------------------------------------------------

const STATUS = {
  pending: "running",
  in_progress: "running",
  completed: "completed",
  failed: "failed",
  cancelled: "cancelled",
  expired: "expired",
} as const satisfies Record<string, MediaProtocol.State>

// ---------------------------------------------------------------------------
// 4. Body construction
// ---------------------------------------------------------------------------

const imagePart = (asset: Media.Asset) =>
  ProviderShared.mediaReference(asset, undefined, route.name).pipe(
    Effect.map((reference) => ({ type: "image_url", image_url: { url: reference.value } })),
  )

const referencePart = Effect.fn("OpenRouterVideo.referencePart")(function* (asset: Media.Asset) {
  // OpenRouter rejects inline video and audio ("Only HTTPS URLs are allowed", verified live); inline images work.
  if ((asset.kind === "video" || asset.kind === "audio") && asset.source.type !== "url")
    return yield* route.unsupported(
      "video.references",
      `${route.name} only takes reference ${asset.kind} as http(s) URLs`,
    )
  const reference = yield* ProviderShared.mediaReference(asset, undefined, route.name)
  if (asset.kind === "video") return { type: "video_url", video_url: { url: reference.value } }
  if (asset.kind === "audio") return { type: "audio_url", audio_url: { url: reference.value } }
  return { type: "image_url", image_url: { url: reference.value } }
})

const fromRequest = Effect.fn("OpenRouterVideo.fromRequest")(function* (request: Request) {
  const frames = [
    ...(request.start === undefined
      ? []
      : [{ ...(yield* imagePart(request.start)), frame_type: "first_frame" as const }]),
    ...(request.end === undefined ? [] : [{ ...(yield* imagePart(request.end)), frame_type: "last_frame" as const }]),
  ]
  const inputReferences = yield* Effect.forEach(request.references ?? [], referencePart)
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        prompt: request.prompt,
        frame_images: frames.length === 0 ? undefined : frames,
        input_references: inputReferences.length === 0 ? undefined : inputReferences,
        duration: request.duration,
        // Leaving the aspect ratio out is how OpenRouter follows the input image on models that can.
        aspect_ratio: request.aspect === "auto" ? undefined : request.aspect,
        resolution: request.resolution === undefined ? undefined : resolution(request.resolution),
        generate_audio: request.sound,
      },
      request.native,
      request.http?.body,
    ) ?? {},
  )
})

// OpenRouter spells the K resolutions in upper case (`1K`, `2K`, `4K`).
const resolution = (value: string) => (/^\dk$/.test(value) ? value.toUpperCase() : value)

// ---------------------------------------------------------------------------
// 5. Response decoding
// ---------------------------------------------------------------------------

const decodeStartResponse = route.decodeJson(StartResponse)

const decodeJob = route.decodeJson(Job)

const failed = (output: Effect.Success<ReturnType<typeof route.text>>, error: string | null | undefined) => {
  const message = `${route.name} generation failed${error ? `: ${error}` : ""}`
  if (error && /content policy|moderat/i.test(error)) return output.contentPolicy(message)
  return output.failed(message)
}

const decodeStart = Effect.fn("OpenRouterVideo.decodeStart")(function* (
  response: HttpClientResponse.HttpClientResponse,
) {
  const output = yield* decodeStartResponse(response)
  return {
    token: output.value.id,
    status: yield* output.status(STATUS, output.value.status ?? "pending", () => failed(output, undefined)),
  }
})

const jobStatus = (output: Effect.Success<ReturnType<typeof decodeJob>>) =>
  output.status(STATUS, output.value.status, () => failed(output, output.value.error))

const decodeStatus = Effect.fn("OpenRouterVideo.decodeStatus")(function* (
  response: HttpClientResponse.HttpClientResponse,
) {
  return yield* jobStatus(yield* decodeJob(response))
})

const decodeResult = Effect.fn("OpenRouterVideo.decodeResult")(function* (
  response: HttpClientResponse.HttpClientResponse,
  context: MediaProtocol.PollContext<Token>,
) {
  const output = yield* decodeJob(response)
  const job = output.value
  const status = yield* jobStatus(output)
  if (status.status !== "completed") return yield* output.unfinished(status, context.token, job.error || undefined)
  const urls = job.unsigned_urls ?? []
  if (urls.length === 0) return yield* output.invalid(`${route.name} completed without a video URL`)
  // The content URLs are OpenRouter's own and only download with the API key.
  const videos = yield* Effect.forEach(urls, (url) =>
    context.credentials(url).pipe(
      Effect.map((credentials) =>
        Media.url(url, {
          mediaType: "video/mp4",
          expiresAt: job.expires_at === undefined || job.expires_at === null ? undefined : job.expires_at * 1000,
          ...credentials,
        }),
      ),
    ),
  )
  const cost = job.usage?.cost ?? undefined
  return new VideoResponse({
    videos,
    usage: cost === undefined ? undefined : new Usage({ cost: ProviderShared.charged(cost) }),
    native: {
      openrouter: {
        id: context.token,
        generationId: job.generation_id ?? undefined,
        cost,
        isByok: job.usage?.is_byok ?? undefined,
      },
    },
  })
})

// ---------------------------------------------------------------------------
// 6. Protocol and route
// ---------------------------------------------------------------------------

const jobPath = (token: Token) => `${PATH}/${encodeURIComponent(token)}`

// OpenRouter has no cancel endpoint; `cancelled` only appears when it stops a job itself.
export const protocol = MediaProtocol.queued<Request, VideoResponse, Token>(route, {
  token: Token,
  start: { body: { from: fromRequest }, decode: decodeStart },
  status: { path: jobPath, decode: decodeStatus },
  result: { path: jobPath, decode: decodeResult },
})

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "openrouter-video",
  kind: "video",
  protocol,
  path: PATH,
})

export const OpenRouterVideo = {
  protocol,
  api,
} as const
