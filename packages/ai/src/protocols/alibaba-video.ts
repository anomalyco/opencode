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

const referenceType = (asset: Media.Asset) => {
  if (asset.kind === "video") return "reference_video"
  if (asset.kind === "audio") return "reference_audio"
  return "reference_image"
}

const mediaItem = (asset: Media.Asset, type: string) =>
  ProviderShared.mediaReference(asset, undefined, route.name).pipe(
    Effect.map((reference) => ({ type, url: reference.value })),
  )

// `first_frame`/`last_frame` and `reference_*` cannot mix in one request; mixing them is sent as-is and rejected by
// the provider.
const fromRequest = Effect.fn("AlibabaVideo.fromRequest")(function* (request: Request) {
  const media = [
    ...(request.start === undefined ? [] : [yield* mediaItem(request.start, "first_frame")]),
    ...(request.end === undefined ? [] : [yield* mediaItem(request.end, "last_frame")]),
    ...(yield* Effect.forEach(request.references ?? [], (asset) => mediaItem(asset, referenceType(asset)))),
  ]
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        input:
          mergeJsonRecords(
            request.prompt === "" ? undefined : { prompt: request.prompt },
            request.native?.negativePrompt === undefined ? undefined : { negative_prompt: request.native.negativePrompt },
            media.length === 0 ? undefined : { media },
          ) ?? {},
        parameters: mergeJsonRecords(
          {
            // DashScope spells resolution tiers in uppercase (`480P`, `720P`, `1080P`, `4K`).
            resolution: request.resolution?.toUpperCase(),
            // Omit `ratio` for `auto`: `happywan*` and `wan3.0-video*` default to `adaptive`, while `happyhorse-*`
            // and `wan2.7-*` do not accept `adaptive` (i2v follows the first frame when omitted).
            ratio: request.aspect === "auto" ? undefined : request.aspect,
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
