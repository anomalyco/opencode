import { Duration, Effect, Schema } from "effect"
import { Api } from "../api.js"
import { Media } from "../media.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { mergeJsonRecords, Usage } from "../schema/index.js"
import { type VideoModel, VideoResponse, type VideoRequest } from "../video.js"
import { JsonObject, ProviderShared, optionalNull } from "./shared.js"

// One async synthesis API served by Alibaba Model Studio (`dashscope*.aliyuncs.com`) and the Token Plan hosts
// (`token-plan.maas.qwencloudapi.com` / `token-plan.maas.qianwenaiapi.com`). The API's base URL is the host root;
// the version prefix is part of the path. Submitting requires `X-DashScope-Async: enable`, and it rides only on
// the submit POST: a task poll that carries it is refused (`403 AccessDenied` on Token Plan hosts).
export const PATH = "/api/v1/services/aigc/video-generation/video-synthesis"
export const TASK_PATH = "/api/v1/tasks"
export const ASYNC_HEADER = "X-DashScope-Async"
// The task ID and its video URL are documented as valid for 24 hours.
const OUTPUT_RETENTION = Duration.hours(24)

const route = MediaProtocol.identity({ id: "alibaba-video", name: "Alibaba Video", provider: "alibaba" })

// Added by `start.prepare` so the header reaches the submit POST and not the task GET.
const asyncHeaders = Effect.fn("AlibabaVideo.prepare")(function* (request: Request) {
  return {
    ...request,
    http: { ...request.http, headers: { ...request.http?.headers, [ASYNC_HEADER]: "enable" } },
  }
})

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/**
 * Provider-native options, merged into `parameters`. Common fields (`start`, `end`, `references`, `duration`,
 * `aspect`, `resolution`, `sound`) live on the request; `audio` overrides the model's soundtrack default directly.
 */
export type AlibabaVideoOptions = {
  readonly seed?: number
  readonly negativePrompt?: string
  readonly promptExtend?: boolean
  readonly watermark?: boolean
  readonly audio?: boolean
  readonly referenceTaskType?: "auto" | "reference" | "edit" | "extend" | (string & {})
} & Record<string, unknown>

export type Request = VideoRequest<VideoModel<AlibabaVideoOptions>>

// ---------------------------------------------------------------------------
// 2. Token and response schemas
// ---------------------------------------------------------------------------

/** The provider's job ID; it is all a later status, result or cancel call needs. */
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
        submit_time: optionalNull(Schema.String),
        scheduled_time: optionalNull(Schema.String),
        end_time: optionalNull(Schema.String),
        orig_prompt: optionalNull(Schema.String),
        code: optionalNull(Schema.String),
        message: optionalNull(Schema.String),
      }),
      [JsonObject],
    ),
  ),
  usage: optionalNull(
    Schema.StructWithRest(
      Schema.Struct({
        video_duration: optionalNull(Schema.Number),
        input_video_duration: optionalNull(Schema.Number),
        duration: optionalNull(Schema.Number),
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
} as const satisfies Record<string, MediaProtocol.State>

// ---------------------------------------------------------------------------
// 3. Failures
// ---------------------------------------------------------------------------

// DashScope error codes are dotted (`InvalidParameter.Duration`); the leading segment is the category. Unknown codes,
// like `InternalError.Algo` and `RequestTimeOut`, are provider-side.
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

const nativeOptions = (options: AlibabaVideoOptions | undefined) => {
  if (!options) return undefined
  const { negativePrompt, promptExtend, referenceTaskType, ...native } = options
  return {
    negative_prompt: negativePrompt,
    prompt_extend: promptExtend,
    reference_task_type: referenceTaskType,
    ...native,
  }
}

// `first_frame`/`last_frame` and the reference types cannot mix in one request; a request that mixes them is sent
// as written and rejected by the provider.
const fromRequest = Effect.fn("AlibabaVideo.fromRequest")(function* (request: Request) {
  const provider = request.model.provider
  const item = (asset: Media.Asset, type: string) =>
    ProviderShared.mediaReference(asset, provider, route.name).pipe(
      Effect.map((reference) => ({ type, url: reference.value })),
    )
  const media = [
    ...(request.start === undefined ? [] : [yield* item(request.start, "first_frame")]),
    ...(request.end === undefined ? [] : [yield* item(request.end, "last_frame")]),
    ...(yield* Effect.forEach(request.references ?? [], (asset) =>
      item(
        asset,
        asset.kind === "video"
          ? "reference_video"
          : asset.kind === "audio"
            ? "reference_audio"
            : "reference_image",
      ),
    )),
  ]
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        input: mergeJsonRecords(
          request.prompt === "" ? undefined : { prompt: request.prompt },
          media.length === 0 ? undefined : { media },
        ),
        parameters: mergeJsonRecords(
          {
            // The API spells resolutions with a capital `P`; other values pass through as written.
            resolution: request.resolution === undefined ? undefined : request.resolution.toUpperCase(),
            ratio: request.aspect === "auto" ? "adaptive" : request.aspect,
            duration: request.duration,
            audio: request.sound,
          },
          nativeOptions(request.native),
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

// Only billed seconds become meters: providers report zero for inputs the request did not use.
const toUsage = (usage: NonNullable<Schema.Schema.Type<typeof Task>["usage"]>) => {
  const positive = (value: number | null | undefined) =>
    value === undefined || value === null || value <= 0 ? undefined : value
  const inputSeconds = positive(usage.input_video_duration)
  const outputSeconds = positive(usage.video_duration ?? usage.duration)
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
  const billed = usage?.video_duration ?? usage?.duration
  const seconds = billed === undefined || billed === null || billed <= 0 ? undefined : billed
  return new VideoResponse({
    videos: [
      yield* MediaProtocol.expiringUrl(videoURL, OUTPUT_RETENTION, {
        mediaType: "video/mp4",
        info: seconds === undefined ? undefined : { durationSeconds: seconds },
      }),
    ],
    usage: usage === undefined ? undefined : toUsage(usage),
    native: {
      [context.model.provider]: {
        taskID: context.token,
        requestID: document.request_id ?? undefined,
        videoRatio: usage?.video_ratio ?? undefined,
        audio: usage?.audio ?? undefined,
        origPrompt: task?.orig_prompt ?? undefined,
        usage: document.usage ?? undefined,
      },
    },
  })
})

// ---------------------------------------------------------------------------
// 6. Protocol and route
// ---------------------------------------------------------------------------

const taskPath = (token: Token) => `${TASK_PATH}/${encodeURIComponent(token)}`

// DELETE cancels a task that has not finished; a completed task's record is removed.
export const protocol = MediaProtocol.queued<Request, VideoResponse, Token>(route, {
  token: Token,
  start: { prepare: asyncHeaders, body: { from: fromRequest }, decode: decodeStart },
  job: route.job({ path: taskPath, decode: decodeTask, status: jobStatus, result: decodeResult }),
  cancel: { method: "DELETE", path: taskPath },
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
