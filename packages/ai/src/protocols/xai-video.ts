import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import type { Model } from "../model.js"
import { Media } from "../media.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { mergeJsonRecords } from "../schema/index.js"
import { VideoResponse, type VideoRequest } from "../video.js"
import { JsonObject, ProviderShared, lenient, optionalNull } from "./shared.js"

// Shared wire protocol: keep user-facing messages neutral so hosted/custom models aren't attributed to xAI.
const route = MediaProtocol.identity({ id: "xai-video", name: "Video", provider: "xai" })
export const DEFAULT_BASE_URL = "https://api.x.ai/v1"
export const PATH = "/videos/generations"
export const EDIT_PATH = "/videos/edits"
export const EXTEND_PATH = "/videos/extensions"
export const STATUS_PATH = "/videos"

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/**
 * Provider-native options. Common fields (`start`, `end`, `references`, `duration`, `aspect`, `resolution`,
 * `sound`) live on the request. `mode` sends the request to the edit or extension endpoint with a native
 * `video: { url }` source; `reference_audios` takes preset `voice_id`s.
 */
export type XAIVideoOptions = {
  readonly mode?: "edit" | "extend"
  readonly video?: { readonly url: string } | { readonly file_id: string }
  readonly reference_audios?: ReadonlyArray<{ readonly voice_id: string }>
} & Record<string, unknown>

export type Request = VideoRequest<Model<"video", XAIVideoOptions>>

// ---------------------------------------------------------------------------
// 2. Token and response schemas
// ---------------------------------------------------------------------------

/** The provider's job ID; it is all a later status, result or cancel call needs. */
export const Token = Schema.String
export type Token = Schema.Schema.Type<typeof Token>

const StartResponse = Schema.Struct({ request_id: Schema.String })

const VideoStatus = Schema.Struct({
  status: Schema.String,
  progress: optionalNull(Schema.Number),
  queue_position: optionalNull(Schema.Number),
  queue_wait_s: optionalNull(Schema.Number),
  step: optionalNull(Schema.Number),
  total_steps: optionalNull(Schema.Number),
  window: optionalNull(Schema.Number),
  total_windows: optionalNull(Schema.Number),
  rendered_s: optionalNull(Schema.Number),
  eta_s: optionalNull(Schema.Number),
  phase: optionalNull(Schema.String),
  refine_step: optionalNull(Schema.Number),
  refine_total: optionalNull(Schema.Number),
  preview_urls: optionalNull(Schema.Array(Schema.String)),
  video: optionalNull(
    Schema.Struct({
      url: optionalNull(Schema.String),
      duration: optionalNull(Schema.Number),
      width: optionalNull(Schema.Number),
      height: optionalNull(Schema.Number),
      respect_moderation: optionalNull(Schema.Boolean),
    }),
  ),
  error: optionalNull(
    Schema.Struct({
      code: optionalNull(Schema.String),
      message: optionalNull(Schema.String),
    }),
  ),
  model: optionalNull(Schema.String),
  usage: lenient(JsonObject),
})

const STATUS = {
  pending: "running",
  queued: "running",
  running: "running",
  processing: "running",
  in_progress: "running",
  done: "completed",
  completed: "completed",
  cancelled: "cancelled",
  canceled: "cancelled",
  failed: "failed",
  expired: "expired",
} as const satisfies Record<string, MediaProtocol.State>

// Documented video error codes; `service_unavailable`, `internal_error`, and unknown codes are provider-side.
const FAILURE = {
  invalid_argument: "InvalidRequest",
  failed_precondition: "InvalidRequest",
  permission_denied: "Authentication",
  "imagine:content-moderated": "ContentFilter",
} as const satisfies Record<string, MediaProtocol.Failure>

// ---------------------------------------------------------------------------
// 5. Request body construction
// ---------------------------------------------------------------------------

const mediaInput = (asset: Media.Asset, label: string) =>
  ProviderShared.mediaReference(asset, route.provider, label).pipe(
    Effect.map((reference) => (reference.type === "ref" ? { file_id: reference.value } : { url: reference.value })),
  )

const nativeOptions = (options: XAIVideoOptions | undefined) => {
  if (!options) return undefined
  const { mode: _mode, ...native } = options
  return native
}

const fromRequest = Effect.fn("XAIVideo.fromRequest")(function* (request: Request) {
  const label = request.model.id || "This video model"
  const references = request.references ?? []
  if (references.some((asset) => asset.kind === "video"))
    return yield* route.unsupported("video.references", `${label} does not support reference video input`)
  const image = request.start === undefined ? undefined : yield* mediaInput(request.start, label)
  const lastFrame = request.end === undefined ? undefined : yield* mediaInput(request.end, label)
  const images = yield* Effect.forEach(
    references.filter((asset) => asset.kind !== "audio"),
    (asset) => mediaInput(asset, label),
  )
  const audios = yield* Effect.forEach(
    references.filter((asset) => asset.kind === "audio"),
    (asset) =>
      ProviderShared.mediaReference(asset, route.provider, label).pipe(
        Effect.map((reference) => ({ url: reference.value })),
      ),
  )
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        prompt: request.prompt,
        image,
        last_frame: lastFrame,
        reference_images: images.length === 0 ? undefined : images,
        reference_audios: audios.length === 0 ? undefined : audios,
        duration: request.duration,
        // xAI follows the input image's shape when a start frame is set, which is what `auto` asks for.
        aspect_ratio: request.aspect === "auto" && request.start !== undefined ? undefined : request.aspect,
        resolution: request.resolution,
        generate_audio: request.sound,
      },
      nativeOptions(request.native),
      request.http?.body,
    ) ?? {},
  )
})

// ---------------------------------------------------------------------------
// 6. Response decoding
// ---------------------------------------------------------------------------

const decodeStart = route.decodeStarted(StartResponse, (value) => ({
  token: value.request_id,
  status: { status: "running" },
}))

// `progress` is undocumented but observed live as a 0..100 percentage (recorded cassette: 1 → 10 → 37 → 100).
const fraction = (progress: number | null | undefined) =>
  progress !== undefined && progress !== null && progress >= 0 && progress <= 100 ? progress / 100 : undefined

const decodeVideoStatus = route.decodeJson(VideoStatus)

const jobStatus = (output: Effect.Success<ReturnType<typeof decodeVideoStatus>>) => {
  const phase = output.value.phase?.toLowerCase()
  if (output.value.status === "expired" && (phase === "cancelled" || phase === "canceled"))
    return Effect.succeed({ status: "cancelled" as const })
  return output.status(STATUS, output.value.status, () => {
    const code = output.value.error?.code ?? undefined
    const message = output.value.error?.message ?? undefined
    return output.failed(
      `${route.name} generation failed${code === undefined ? "" : ` (${code})`}${message === undefined ? "" : `: ${message}`}`,
      MediaProtocol.failure(FAILURE, code),
    )
  })
}

const decodeStatus = Effect.fn("XAIVideo.decodeStatus")(function* (
  output: Effect.Success<ReturnType<typeof decodeVideoStatus>>,
) {
  const status = yield* jobStatus(output)
  if (status.status !== "running") return status
  const progress = fraction(output.value.progress)
  const queuePosition = output.value.queue_position ?? undefined
  const queueWaitSeconds = output.value.queue_wait_s ?? undefined
  const step = output.value.step ?? undefined
  const totalSteps = output.value.total_steps ?? undefined
  const window = output.value.window ?? undefined
  const totalWindows = output.value.total_windows ?? undefined
  const renderedSeconds = output.value.rendered_s ?? undefined
  const etaSeconds = output.value.eta_s ?? undefined
  const phase = output.value.phase ?? undefined
  const refineStep = output.value.refine_step ?? undefined
  const refineTotal = output.value.refine_total ?? undefined
  const previewUrls = output.value.preview_urls ?? undefined
  return {
    status: "running" as const,
    ...(progress === undefined ? {} : { progress }),
    ...(queuePosition === undefined ? {} : { queuePosition }),
    ...(queueWaitSeconds === undefined ? {} : { queueWaitSeconds }),
    ...(step === undefined ? {} : { step }),
    ...(totalSteps === undefined ? {} : { totalSteps }),
    ...(window === undefined ? {} : { window }),
    ...(totalWindows === undefined ? {} : { totalWindows }),
    ...(renderedSeconds === undefined ? {} : { renderedSeconds }),
    ...(etaSeconds === undefined ? {} : { etaSeconds }),
    ...(phase === undefined ? {} : { phase }),
    ...(refineStep === undefined ? {} : { refineStep }),
    ...(refineTotal === undefined ? {} : { refineTotal }),
    ...(previewUrls === undefined ? {} : { previewUrls }),
  }
})

const decodeResult = Effect.fn("XAIVideo.decodeResult")(function* (
  output: Effect.Success<ReturnType<typeof decodeVideoStatus>>,
  context: MediaProtocol.PollContext<Token>,
) {
  const decoded = output.value
  // `respect_moderation: false` marks a filtered result; a URL may still be present, so only a missing one fails.
  const moderated = decoded.video?.respect_moderation === false
  const url = decoded.video?.url || undefined
  if (url === undefined && moderated) return yield* output.contentPolicy("Video was withheld for moderation")
  if (url === undefined) return yield* output.invalid("Video generation completed without a video URL")
  const duration = decoded.video?.duration ?? undefined
  const width = decoded.video?.width ?? undefined
  const height = decoded.video?.height ?? undefined
  const info =
    duration === undefined && width === undefined && height === undefined
      ? undefined
      : { durationSeconds: duration, width, height }
  return new VideoResponse({
    videos: [
      Media.url(url, {
        mediaType: "video/mp4",
        info,
      }),
    ],
    // xAI reports a USD cost (`cost_in_usd_ticks`) rather than tokens or seconds.
    usage: ProviderShared.xaiUsage(decoded.usage),
    native: {
      xai: {
        requestId: context.token,
        model: decoded.model ?? undefined,
        respectModeration: decoded.video?.respect_moderation ?? undefined,
        usage: decoded.usage,
      },
    },
  })
})

// ---------------------------------------------------------------------------
// 7. Protocol and route
// ---------------------------------------------------------------------------

const statusPath = (token: Token) => `${STATUS_PATH}/${encodeURIComponent(token)}`

export const protocol = MediaProtocol.queued<Request, VideoResponse, Token>(route, {
  token: Token,
  start: { body: { from: fromRequest }, decode: decodeStart },
  job: route.job({ path: statusPath, decode: decodeVideoStatus, status: decodeStatus, result: decodeResult }),
  cancel: { method: "DELETE", path: statusPath },
})

// `native.mode` sends the native `video` source to the edit or extension endpoint.
const startPath = (request: Request) => {
  if (request.native?.mode === "edit") return EDIT_PATH
  if (request.native?.mode === "extend") return EXTEND_PATH
  return PATH
}

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "xai-video",
  kind: "video",
  protocol,
  path: ({ request }) => startPath(request),
})

export const XAIVideo = {
  protocol,
  api,
} as const
