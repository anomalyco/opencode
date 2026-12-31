import { Duration, Effect, Schema } from "effect"
import { Api } from "../api.js"
import { Media } from "../media.js"
import type { Model } from "../model.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { mergeJsonRecords, Usage } from "../schema/index.js"
import { VideoResponse, type VideoRequest } from "../video.js"
import { JsonObject, ProviderShared, optionalNull } from "./shared.js"

// DashScope async video-synthesis API served by Alibaba Model Studio (`dashscope*.aliyuncs.com`) and Token Plan hosts
// (`token-plan.maas.qwencloudapi.com` / `token-plan.maas.qianwenaiapi.com`). The base URL is the host root; `/api/v1`
// lives in the paths to match models.dev `api.videos.base_url`. `X-DashScope-Async: enable` is required on the submit
// POST only: Token Plan hosts reject task polls that carry it.
export const PATH = "/api/v1/services/aigc/video-generation/video-synthesis"
export const TASK_PATH = "/api/v1/tasks"
export const ASYNC_HEADER = "X-DashScope-Async"
// Task IDs and returned video URLs are documented as valid for 24 hours.
const OUTPUT_RETENTION = Duration.hours(24)

const route = MediaProtocol.identity({ id: "alibaba-video", name: "Alibaba Video", provider: "alibaba" })

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/**
 * Provider-native options for Alibaba Video. `negativePrompt` maps to `input.negative_prompt`; the remaining options
 * (and any unknown pass-through keys) merge into `parameters`. Common fields (`start`, `end`, `references`, `duration`,
 * `aspect`, `resolution`, `sound`) live on the request.
 */
export type AlibabaVideoOptions = {
  readonly seed?: number
  readonly negativePrompt?: string
  readonly promptExtend?: boolean
  readonly watermark?: boolean
  readonly audio?: boolean
  readonly referenceTaskType?: "auto" | "reference" | "edit" | "extend" | (string & {})
} & Record<string, unknown>

export type Request = VideoRequest<Model<"video", AlibabaVideoOptions>>

// ---------------------------------------------------------------------------
// 2. Token and response schemas
// ---------------------------------------------------------------------------

/** The provider's task ID; it is all a later status, result, or cancel call needs. */
export const Token = Schema.String
export type Token = Schema.Schema.Type<typeof Token>

const StartResponse = Schema.Struct({
  output: Schema.Struct({ task_id: Schema.String }),
})

const Task = Schema.Struct({
  output: optionalNull(
    Schema.StructWithRest(
      Schema.Struct({
        task_id: optionalNull(Schema.String),
        task_status: Schema.String,
        video_url: optionalNull(Schema.String),
        output_format: optionalNull(Schema.String),
        submit_time: optionalNull(Schema.String),
        scheduled_time: optionalNull(Schema.String),
        end_time: optionalNull(Schema.String),
        orig_prompt: optionalNull(Schema.String),
        actual_prompt: optionalNull(Schema.String),
        code: optionalNull(Schema.String),
        message: optionalNull(Schema.String),
      }),
      [JsonObject],
    ),
  ),
  usage: optionalNull(
    Schema.StructWithRest(
      Schema.Struct({
        output_video_duration: optionalNull(Schema.Number),
        input_video_duration: optionalNull(Schema.Number),
        video_duration: optionalNull(Schema.Number),
        duration: optionalNull(Schema.Number),
        ratio: optionalNull(Schema.String),
        video_ratio: optionalNull(Schema.String),
        audio: optionalNull(Schema.Boolean),
      }),
      [JsonObject],
    ),
  ),
  request_id: optionalNull(Schema.String),
  code: optionalNull(Schema.String),
  message: optionalNull(Schema.String),
})

const STATUS = {
  PENDING: "running",
  RUNNING: "running",
  SUCCEEDED: "completed",
  FAILED: "failed",
  CANCELED: "cancelled",
  // DashScope returns UNKNOWN once a task's 24-hour query window expires or when the task does not exist.
  UNKNOWN: "expired",
} as const satisfies Record<string, MediaProtocol.State>

// ---------------------------------------------------------------------------
// 3. Failures
// ---------------------------------------------------------------------------

// DashScope error codes are dotted (`InvalidParameter.Duration`); the leading segment is the category. Unknown codes,
// such as `InternalError.Algo` and `RequestTimeOut`, map to provider-side failures.
const FAILURE = {
  InvalidParameter: "InvalidRequest",
  InvalidURL: "InvalidRequest",
  InvalidFile: "InvalidRequest",
  BadRequest: "InvalidRequest",
  InvalidApiKey: "Authentication",
  Unauthorized: "Authentication",
  AccessDenied: "Authentication",
  Throttling: "RateLimit",
  RateLimit: "RateLimit",
  QuotaExceeded: "RateLimit",
} as const satisfies Record<string, MediaProtocol.Failure>

// Input and output review codes: `DataInspectionFailed`, `IPInfringementSuspect`, `...SensitiveContentDetected`.
const moderated = (code: string | undefined) =>
  code !== undefined &&
  (code.startsWith("DataInspection") || code.startsWith("IPInfringement") || code.includes("SensitiveContent"))

// ---------------------------------------------------------------------------
// 4. Request body construction
// ---------------------------------------------------------------------------

const nativeParameters = (options: AlibabaVideoOptions | undefined) => {
  if (!options) return undefined
  const { negativePrompt: _negativePrompt, promptExtend, referenceTaskType, ...native } = options
  return {
    prompt_extend: promptExtend,
    reference_task_type: referenceTaskType,
    ...native,
  }
}

type InputShape =
  | {
      readonly kind: "media"
      readonly video: "reference_video" | "video" | "first_clip"
      readonly audio: "reference_audio" | "driving_audio" | undefined
    }
  | { readonly kind: "audio-url" }
  | { readonly kind: "legacy-i2v" }
  | { readonly kind: "legacy-r2v" }

type Sizing = "resolution-ratio" | "resolution" | "size"

type WireShape = {
  readonly input: InputShape
  readonly sizing: Sizing
}

// Documented `parameters.size` values (`width*height`) for legacy Wan text-to-video and reference-to-video models
// (`wan2.6` and earlier). `wan2.6-t2v` and `wan2.6-r2v*` default to `1920*1080` (1080P, 16:9).
const LEGACY_SIZES: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  "480P": { "16:9": "832*480", "9:16": "480*832", "1:1": "624*624" },
  "720P": { "16:9": "1280*720", "9:16": "720*1280", "1:1": "960*960", "4:3": "1088*832", "3:4": "832*1088" },
  "1080P": { "16:9": "1920*1080", "9:16": "1080*1920", "1:1": "1440*1440", "4:3": "1632*1248", "3:4": "1248*1632" },
}

const isLegacyWan = (id: string) => {
  const match = /^wanx?(\d+)(?:\.(\d+))?(?=[.-]|$)/.exec(id)
  if (match === null) return false
  const major = Number(match[1])
  const minor = Number(match[2] ?? 0)
  return major < 2 || (major === 2 && minor < 7)
}

// Every DashScope video model shares `PATH` and `TASK_PATH`, but older families and edit/i2v models vary in `input`
// layout and `parameters` sizing. Unrecognized IDs default to the modern all-in-one `input.media` shape.
const wireShape = (id: string): WireShape => {
  if (isLegacyWan(id)) {
    if (id.includes("-i2v")) return { input: { kind: "legacy-i2v" }, sizing: "resolution" }
    if (id.includes("-r2v")) return { input: { kind: "legacy-r2v" }, sizing: "size" }
    return { input: { kind: "audio-url" }, sizing: "size" }
  }
  if (id.startsWith("wan2.7-i2v"))
    return { input: { kind: "media", video: "first_clip", audio: "driving_audio" }, sizing: "resolution" }
  if (id.startsWith("wan2.7-r2v"))
    return { input: { kind: "media", video: "reference_video", audio: undefined }, sizing: "resolution-ratio" }
  if (id.startsWith("wan2.7-t2v")) return { input: { kind: "audio-url" }, sizing: "resolution-ratio" }
  if (id.includes("video-edit") || id.includes("videoedit"))
    return {
      input: { kind: "media", video: "video", audio: "reference_audio" },
      sizing: id.startsWith("happyhorse-") ? "resolution" : "resolution-ratio",
    }
  if (id.startsWith("happyhorse-") && id.includes("-i2v"))
    return { input: { kind: "media", video: "reference_video", audio: "reference_audio" }, sizing: "resolution" }
  return { input: { kind: "media", video: "reference_video", audio: "reference_audio" }, sizing: "resolution-ratio" }
}

const mediaUrl = (asset: Media.Asset) =>
  ProviderShared.mediaReference(asset, undefined, route.name).pipe(Effect.map((reference) => reference.value))

const mediaItem = (asset: Media.Asset, type: string) => mediaUrl(asset).pipe(Effect.map((url) => ({ type, url })))

const encodeInputMedia = Effect.fn("AlibabaVideo.encodeInputMedia")(function* (shape: InputShape, request: Request) {
  const id = request.model.id
  const references = request.references ?? []
  if (shape.kind === "legacy-r2v") {
    if (request.start !== undefined)
      return yield* route.unsupported("video.start", `${id} does not support a start frame`)
    if (request.end !== undefined) return yield* route.unsupported("video.end", `${id} does not support an end frame`)
    if (references.some((asset) => asset.kind === "audio"))
      return yield* route.unsupported("video.references", `${id} only supports image and video references`)
    if (references.length === 0) return undefined
    return { reference_urls: yield* Effect.forEach(references, mediaUrl) }
  }
  if (shape.kind === "audio-url" || shape.kind === "legacy-i2v") {
    if (shape.kind === "audio-url" && request.start !== undefined)
      return yield* route.unsupported("video.start", `${id} does not support a start frame`)
    if (request.end !== undefined) return yield* route.unsupported("video.end", `${id} does not support an end frame`)
    if (references.some((asset) => asset.kind !== "audio"))
      return yield* route.unsupported("video.references", `${id} only supports a single audio reference`)
    if (references.length > 1)
      return yield* route.unsupported("video.references", `${id} supports at most one audio reference`)
    return mergeJsonRecords(
      shape.kind === "legacy-i2v" && request.start !== undefined ? { img_url: yield* mediaUrl(request.start) } : undefined,
      references[0] === undefined ? undefined : { audio_url: yield* mediaUrl(references[0]) },
    )
  }
  const refItems = yield* Effect.forEach(references, (asset) => {
    if (asset.kind === "video") return mediaItem(asset, shape.video)
    if (asset.kind === "audio") {
      if (shape.audio === undefined)
        return Effect.fail(
          route.unsupported(
            "video.references",
            `${id} does not support standalone audio references; set reference_voice via http.body`,
          ),
        )
      return mediaItem(asset, shape.audio)
    }
    return mediaItem(asset, "reference_image")
  })
  const media = [
    ...(request.start === undefined ? [] : [yield* mediaItem(request.start, "first_frame")]),
    ...(request.end === undefined ? [] : [yield* mediaItem(request.end, "last_frame")]),
    ...refItems,
  ]
  return media.length === 0 ? undefined : { media }
})

const encodeSizing = (sizing: Sizing, resolution: string | undefined, aspect: string | undefined) => {
  const ratio = aspect === "auto" ? undefined : aspect
  // DashScope spells resolution tiers in uppercase (`480P`, `720P`, `1080P`, `4K`).
  if (sizing === "resolution") return Effect.succeed({ resolution: resolution?.toUpperCase() })
  if (sizing === "resolution-ratio") {
    // Omit `ratio` for `auto`: `happywan*` and `wan3.0-video*` default to `adaptive`, while `happyhorse-*`
    // and `wan2.7-*` do not accept `adaptive`.
    return Effect.succeed({ resolution: resolution?.toUpperCase(), ratio })
  }
  if (resolution === undefined && ratio === undefined) return Effect.succeed({})
  if (resolution !== undefined && /^\d+[*xX]\d+$/.test(resolution))
    return Effect.succeed({ size: resolution.replace(/[xX]/, "*") })
  const tier = resolution?.toUpperCase() ?? "1080P"
  const targetRatio = ratio ?? "16:9"
  const size = Object.hasOwn(LEGACY_SIZES, tier) && Object.hasOwn(LEGACY_SIZES[tier], targetRatio)
    ? LEGACY_SIZES[tier][targetRatio]
    : undefined
  if (size === undefined)
    return Effect.fail(
      route.unsupported("media.resolution", `${route.name} has no legacy size for ${tier} at ${targetRatio}`),
    )
  return Effect.succeed({ size })
}

// `first_frame`/`last_frame` and `reference_*` cannot mix on modern all-in-one models; mixing them is sent as-is and
// rejected by the provider.
const fromRequest = Effect.fn("AlibabaVideo.fromRequest")(function* (request: Request) {
  const shape = wireShape(request.model.id)
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        input:
          mergeJsonRecords(
            request.prompt === "" ? undefined : { prompt: request.prompt },
            request.native?.negativePrompt === undefined ? undefined : { negative_prompt: request.native.negativePrompt },
            yield* encodeInputMedia(shape.input, request),
          ) ?? {},
        parameters: mergeJsonRecords(
          {
            ...(yield* encodeSizing(shape.sizing, request.resolution, request.aspect)),
            duration: request.duration,
            audio: request.sound,
          },
          nativeParameters(request.native),
        ),
      },
      request.http?.body,
    ) ?? {},
  )
})

// ---------------------------------------------------------------------------
// 5. Response decoding
// ---------------------------------------------------------------------------

const decodeStart = route.decodeStarted(StartResponse, (value) => ({
  token: value.output.task_id,
  status: { status: "running" },
}))

const decodeTask = route.decodeJson(Task)

const jobStatus = (output: Effect.Success<ReturnType<typeof decodeTask>>) => {
  const task = output.value.output
  if (task === undefined || task === null) return Effect.fail(output.invalid(`${route.name} returned no task output`))
  return output.status(STATUS, task.task_status, () => {
    const code = task.code ?? output.value.code ?? undefined
    const detail = task.message ?? output.value.message ?? undefined
    const message = `${route.name} generation failed (${code ?? task.task_status})${detail === undefined ? "" : `: ${detail}`}`
    if (moderated(code)) return output.contentPolicy(message)
    return output.failed(message, MediaProtocol.failure(FAILURE, code?.split(".")[0]))
  })
}

const positive = (value: number | null | undefined) =>
  value === undefined || value === null || value <= 0 ? undefined : value

// Prefer `output_video_duration` over `duration` so reference/edit tasks do not double-count `input_video_duration`.
const outputDuration = (usage: NonNullable<Schema.Schema.Type<typeof Task>["usage"]> | undefined) =>
  positive(usage?.output_video_duration ?? usage?.video_duration ?? usage?.duration)

const toUsage = (usage: NonNullable<Schema.Schema.Type<typeof Task>["usage"]>) => {
  const inputSeconds = positive(usage.input_video_duration)
  const outputSeconds = outputDuration(usage)
  if (inputSeconds === undefined && outputSeconds === undefined) return undefined
  return new Usage({
    video: {
      input: inputSeconds === undefined ? undefined : { seconds: inputSeconds },
      output: outputSeconds === undefined ? undefined : { seconds: outputSeconds },
    },
  })
}

const decodeResult = Effect.fn("AlibabaVideo.decodeResult")(function* (
  output: Effect.Success<ReturnType<typeof decodeTask>>,
  context: MediaProtocol.PollContext<Token>,
) {
  const document = output.value
  const task = document.output
  const videoURL = task?.video_url ?? undefined
  if (videoURL === undefined) return yield* output.invalid(`${route.name} completed without a video URL`)
  const usage = document.usage ?? undefined
  const seconds = outputDuration(usage)
  return new VideoResponse({
    videos: [
      yield* MediaProtocol.expiringUrl(videoURL, OUTPUT_RETENTION, {
        mediaType: task?.output_format === "mov" ? "video/quicktime" : "video/mp4",
        info: seconds === undefined ? undefined : { durationSeconds: seconds },
      }),
    ],
    usage: usage === undefined ? undefined : toUsage(usage),
    native: {
      [MediaProtocol.metadataKey(context.model)]: {
        taskID: context.token,
        requestID: document.request_id ?? undefined,
        ratio: usage?.ratio ?? usage?.video_ratio ?? undefined,
        audio: usage?.audio ?? undefined,
        origPrompt: task?.orig_prompt ?? undefined,
        actualPrompt: task?.actual_prompt ?? undefined,
        usage: document.usage ?? undefined,
      },
    },
  })
})

// ---------------------------------------------------------------------------
// 6. Protocol and route
// ---------------------------------------------------------------------------

const taskPath = (token: Token) => `${TASK_PATH}/${encodeURIComponent(token)}`

// DashScope cancels queued (`PENDING`) tasks via `POST /api/v1/tasks/{task_id}/cancel`.
export const protocol = MediaProtocol.queued<Request, VideoResponse, Token>(route, {
  token: Token,
  start: { headers: { [ASYNC_HEADER]: "enable" }, body: { from: fromRequest }, decode: decodeStart },
  job: route.job({ path: taskPath, decode: decodeTask, status: jobStatus, result: decodeResult }),
  cancel: { method: "POST", path: (token) => `${taskPath(token)}/cancel` },
})

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "alibaba-video",
  kind: "video",
  protocol,
  path: PATH,
})

export const AlibabaVideo = {
  protocol,
  api,
} as const
