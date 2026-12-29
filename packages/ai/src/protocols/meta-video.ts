import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import type { Model } from "../model.js"
import { Media } from "../media.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { mergeJsonRecords, Usage } from "../schema/index.js"
import { VideoResponse, type VideoRequest } from "../video.js"
import { JsonObject, ProviderShared, lenient, optionalNull } from "./shared.js"

const route = MediaProtocol.identity({ id: "meta-video", name: "Meta Video", provider: "meta" })
export const DEFAULT_BASE_URL = "https://api.meta.ai/v1"
export const PATH = "/videos"

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

type VideoInput = { readonly video_url: string } | { readonly file_id: string } | { readonly video_id: string }

/**
 * Provider-native options. Common fields (`start`, `references`, `duration`, `aspect`, `resolution`) live on the
 * request. `previous_video` continues a clip from its last frame; a finished Muse Video job is `{ video_id }`.
 */
export type MetaVideoOptions = {
  readonly previous_video?: VideoInput
  readonly safety_identifier?: string
  readonly moderation?: "low" | "auto" | (string & {})
} & Record<string, unknown>

export type Request = VideoRequest<Model<"video", MetaVideoOptions>>

// ---------------------------------------------------------------------------
// 2. Token and response schemas
// ---------------------------------------------------------------------------

/** The provider's video ID; it is all a later status or result call needs. */
export const Token = Schema.String
export type Token = Schema.Schema.Type<typeof Token>

const StartResponse = Schema.Struct({ id: Schema.String, status: optionalNull(Schema.String) })

// OpenCode's inference serves the same job without `model`, `size` or `seconds`, and with its own billing in `usage`.
const Job = Schema.Struct({
  id: optionalNull(Schema.String),
  status: Schema.String,
  model: optionalNull(Schema.String),
  size: optionalNull(Schema.String),
  seconds: optionalNull(Schema.Union([Schema.String, Schema.Number])),
  completed_at: optionalNull(Schema.Number),
  error: optionalNull(
    Schema.Struct({
      code: optionalNull(Schema.String),
      message: optionalNull(Schema.String),
    }),
  ),
  usage: lenient(JsonObject),
})

const STATUS = {
  queued: "running",
  in_progress: "running",
  completed: "completed",
  failed: "failed",
} as const satisfies Record<string, MediaProtocol.State>

const FAILURE = {
  content_policy_violation: "ContentFilter",
  invalid_request: "InvalidRequest",
} as const satisfies Record<string, MediaProtocol.Failure>

// Meta keeps a finished video for 30 days after the job ends.
const RETENTION_MS = 30 * 24 * 60 * 60 * 1000

// ---------------------------------------------------------------------------
// 3. Body construction
// ---------------------------------------------------------------------------

// A Meta reference is a Files API `file_id`, except a finished Muse Video job (`video_...`), which is a `video_id`.
const input = Effect.fn("MetaVideo.input")(function* (asset: Media.Asset) {
  const reference = yield* ProviderShared.mediaReference(asset, route.provider, route.name)
  const kind = asset.kind === "video" || asset.kind === "audio" ? asset.kind : "image"
  if (reference.type !== "ref") return { [`${kind}_url`]: reference.value }
  if (kind === "video" && reference.value.startsWith("video_")) return { video_id: reference.value }
  return { file_id: reference.value }
})

const fromRequest = Effect.fn("MetaVideo.fromRequest")(function* (request: Request) {
  if (request.end !== undefined)
    return yield* route.unsupported("video.end", `${route.name} has no last-frame input; describe the ending instead`)
  if (request.sound === false)
    return yield* route.unsupported("video.sound", `${route.name} always generates a soundtrack`)
  const references = request.references ?? []
  // Meta has no first-frame field: the start image leads the reference images, as `@Image1`.
  const images = yield* Effect.forEach(
    [
      ...(request.start === undefined ? [] : [request.start]),
      ...references.filter((asset) => asset.kind !== "video" && asset.kind !== "audio"),
    ],
    input,
  )
  const videos = yield* Effect.forEach(
    references.filter((asset) => asset.kind === "video"),
    input,
  )
  const audios = yield* Effect.forEach(
    references.filter((asset) => asset.kind === "audio"),
    input,
  )
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        prompt: request.prompt,
        reference_images: images.length === 0 ? undefined : images,
        reference_videos: videos.length === 0 ? undefined : videos,
        reference_audios: audios.length === 0 ? undefined : audios,
        duration: request.duration,
        ratio: request.aspect,
        resolution: request.resolution,
      },
      request.native,
      request.http?.body,
    ) ?? {},
  )
})

// ---------------------------------------------------------------------------
// 4. Response decoding
// ---------------------------------------------------------------------------

const decodeStartResponse = route.decodeJson(StartResponse)

const decodeJob = route.decodeJson(Job)

const decodeStart = Effect.fn("MetaVideo.decodeStart")(function* (response: Parameters<typeof decodeStartResponse>[0]) {
  const output = yield* decodeStartResponse(response)
  const raw = output.value.status ?? "queued"
  if (!Object.hasOwn(STATUS, raw)) return { token: output.value.id, status: { status: "running" as const } }
  return {
    token: output.value.id,
    status: yield* output.status(STATUS, raw, () => output.failed(`${route.name} generation failed`)),
  }
})

const jobStatus = (output: Effect.Success<ReturnType<typeof decodeJob>>) =>
  output.status(STATUS, output.value.status, () => {
    const code = output.value.error?.code ?? undefined
    const message = output.value.error?.message ?? undefined
    return output.failed(
      `${route.name} generation failed${code === undefined ? "" : ` (${code})`}${message === undefined ? "" : `: ${message}`}`,
      MediaProtocol.failure(FAILURE, code),
    )
  })

const decodeResult = Effect.fn("MetaVideo.decodeResult")(function* (
  output: Effect.Success<ReturnType<typeof decodeJob>>,
  context: MediaProtocol.PollContext<Token>,
) {
  const job = output.value
  // The content endpoint answers the MP4 itself and only with the API key.
  const url = yield* context.url(`${PATH}/${encodeURIComponent(context.token)}/content`)
  const size = /^(\d+)x(\d+)$/.exec(job.size ?? "")
  const seconds = job.seconds === undefined || job.seconds === null ? undefined : Number(job.seconds)
  const info = {
    ...(size === null ? {} : { width: Number(size[1]), height: Number(size[2]) }),
    ...(seconds === undefined || !Number.isFinite(seconds) ? {} : { durationSeconds: seconds }),
  }
  return new VideoResponse({
    videos: [
      Media.url(url, {
        mediaType: "video/mp4",
        info: Object.keys(info).length === 0 ? undefined : info,
        expiresAt:
          job.completed_at === undefined || job.completed_at === null
            ? undefined
            : job.completed_at * 1000 + RETENTION_MS,
        ...(yield* context.credentials(url)),
      }),
    ],
    usage: job.usage === undefined ? undefined : toUsage(job.usage),
    native: {
      meta: {
        id: context.token,
        model: job.model ?? undefined,
        size: job.size ?? undefined,
        seconds,
        usage: job.usage,
      },
    },
  })
})

// Meta meters seconds of video in and out and the input images, reporting zero for inputs a request didn't use;
// OpenCode's inference reports the USD it charged as `cost` instead.
const toUsage = (usage: JsonObject) => {
  const positive = (key: string) => {
    const value = usage[key]
    return typeof value === "number" && value > 0 ? value : undefined
  }
  const inputSeconds = positive("input_video_seconds")
  const outputSeconds = positive("output_video_seconds")
  const images = positive("input_images")
  const billing = ProviderShared.reportedBilling(usage)
  if (inputSeconds === undefined && outputSeconds === undefined && images === undefined && billing.cost === undefined)
    return undefined
  return new Usage({
    video:
      inputSeconds === undefined && outputSeconds === undefined
        ? undefined
        : {
            input: inputSeconds === undefined ? undefined : { seconds: inputSeconds },
            output: outputSeconds === undefined ? undefined : { seconds: outputSeconds },
          },
    image: images === undefined ? undefined : { input: { images } },
    ...billing,
  })
}

// ---------------------------------------------------------------------------
// 5. Protocol and route
// ---------------------------------------------------------------------------

// Meta has no cancel or delete endpoint for video jobs.
export const protocol = MediaProtocol.queued<Request, VideoResponse, Token>(route, {
  token: Token,
  start: { body: { from: fromRequest }, decode: decodeStart },
  job: route.job({
    path: (token) => `${PATH}/${encodeURIComponent(token)}`,
    decode: decodeJob,
    status: jobStatus,
    result: decodeResult,
    unfinishedDetail: (job) => job.error?.message ?? undefined,
  }),
})

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "meta-video",
  kind: "video",
  protocol,
  path: PATH,
})

export const MetaVideo = {
  protocol,
  api,
} as const
