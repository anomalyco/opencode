import { Effect, Schema } from "effect"
import type { HttpClientResponse } from "effect/http"
import { Api } from "../api.js"
import { Media } from "../media.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { AIError, Usage, mergeJsonRecords, type OpenString } from "../schema/index.js"
import { type VideoModel, VideoResponse, type VideoRequest } from "../video.js"
import { ProviderShared, lenient, optionalNull } from "./shared.js"
import { reportedCode } from "../utils/provider-codes.js"

const route = MediaProtocol.identity({ id: "minimax-video", name: "MiniMax Video", provider: "minimax" })
/** The API host without a version; video is served under `/v2`. */
export const DEFAULT_BASE_URL = "https://api.minimax.io"
export const PATH = "/v2/video_generation"
export const STATUS_PATH = "/v2/query/video_generation"

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/**
 * Provider-native options, merged into the body. Common fields (`start`, `end`, `references`, `duration`, `aspect`,
 * `resolution`, `sound`) live on the request.
 */
export type MiniMaxVideoOptions = {
  readonly extra?: { readonly prompt_expansion_mode?: OpenString<"disabled" | "balanced" | "quality"> }
  readonly response_format?: OpenString<"task" | "flat">
  readonly callback_url?: string
} & Record<string, unknown>

export type Request = VideoRequest<VideoModel<MiniMaxVideoOptions>>

// ---------------------------------------------------------------------------
// 2. Token and response schemas
// ---------------------------------------------------------------------------

/** The provider's job ID; it is all a later status, result or cancel call needs. */
export const Token = Schema.String
export type Token = Schema.Schema.Type<typeof Token>

const StartResponse = Schema.Struct({ task_id: Schema.String })

const Task = Schema.Struct({
  id: optionalNull(Schema.String),
  model: optionalNull(Schema.String),
  status: optionalNull(Schema.String),
  error: optionalNull(
    Schema.Struct({
      code: optionalNull(Schema.Union([Schema.String, Schema.Number])),
      message: optionalNull(Schema.String),
    }),
  ),
  content: optionalNull(Schema.Struct({ url: optionalNull(Schema.String) })),
  resolution: optionalNull(Schema.String),
  duration: optionalNull(Schema.Number),
  ratio: optionalNull(Schema.String),
  usage: optionalNull(
    Schema.StructWithRest(
      Schema.Struct({
        input_seconds: lenient(Schema.Number),
        output_seconds: lenient(Schema.Number),
        input_image_count: lenient(Schema.Number),
        prompt_tokens: lenient(Schema.Number),
        completion_tokens: lenient(Schema.Number),
        total_tokens: lenient(Schema.Number),
      }),
      [Schema.Record(Schema.String, Schema.Unknown)],
    ),
  ),
})

// `response_format: "flat"` moves the task fields from `task` to the top level.
const TaskResponse = Schema.Struct({ ...Task.fields, task: optionalNull(Task) })

const STATUS = {
  queued: "running",
  running: "running",
  succeeded: "completed",
  failed: "failed",
  cancelled: "cancelled",
  expired: "expired",
} as const satisfies Record<string, MediaProtocol.State>

// ---------------------------------------------------------------------------
// 3. Failures
// ---------------------------------------------------------------------------

// Error codes from https://platform.minimax.io/docs/api-reference/errorcode; unknown codes are provider-side.
const FAILURE: Readonly<Record<string, MediaProtocol.Failure>> = {
  1002: "RateLimit",
  1004: "Authentication",
  1039: "RateLimit",
  2013: "InvalidRequest",
  2049: "Authentication",
}
const INSUFFICIENT_BALANCE = 1008
// 1026 flags the input and 1027 the generated video.
const CONTENT_POLICY = new Set(["1026", "1027"])

type Output = Effect.Success<ReturnType<typeof route.text>>

const failed = (output: Output, name: string, code: string | number | undefined, detail: string | undefined) => {
  const message = `${name} generation failed${code === undefined ? "" : ` (${code})`}${detail === undefined ? "" : `: ${detail}`}`
  if (code !== undefined && CONTENT_POLICY.has(String(code))) return output.contentPolicy(message)
  if (code !== undefined && Number(code) === INSUFFICIENT_BALANCE)
    return new AIError({
      reason: new AIError.QuotaExceeded({
        message,
        body: output.body,
        http: output.http,
        code: reportedCode(output.body, output.http),
      }),
    })
  return output.failed(message, MediaProtocol.failure(FAILURE, code))
}

// ---------------------------------------------------------------------------
// 5. Request body construction
// ---------------------------------------------------------------------------

/** H3 takes URLs, data URIs and `mm_file://{file_id}` references to MiniMax files. */
const mediaUrl = (asset: Media.Asset) =>
  ProviderShared.mediaReference(asset, route.provider, route.name).pipe(
    Effect.map((reference) => (reference.type === "ref" ? `mm_file://${reference.value}` : reference.value)),
  )

const ROLES = { image: "reference_image", video: "reference_video", audio: "reference_audio" } as const

const item = (asset: Media.Asset, role: string) =>
  mediaUrl(asset).pipe(
    Effect.map((url) => {
      const type = asset.kind === "video" ? "video_url" : asset.kind === "audio" ? "audio_url" : "image_url"
      return { type, [type]: { url }, role }
    }),
  )

const reference = (asset: Media.Asset) =>
  item(asset, asset.kind === "video" || asset.kind === "audio" ? ROLES[asset.kind] : ROLES.image)

/** MiniMax spells resolutions in uppercase (`480P`, `768P`, `2K`). */
const resolution = (request: Request) => request.resolution?.toUpperCase()

const fromRequest = Effect.fn("MiniMaxVideo.fromRequest")(function* (request: Request) {
  // H3 always generates a soundtrack and has no field for `sound`, so it isn't sent.
  const content = [
    { type: "text", text: request.prompt },
    ...(request.start === undefined ? [] : [yield* item(request.start, "first_frame")]),
    ...(request.end === undefined ? [] : [yield* item(request.end, "last_frame")]),
    ...(yield* Effect.forEach(request.references ?? [], reference)),
  ]
  // H3 rejects a t2va (text-only) request without a concrete `ratio`, so `auto` and unset default to `16:9`.
  const ratio =
    content.length === 1 && (request.aspect === undefined || request.aspect === "auto")
      ? "16:9"
      : request.aspect === "auto"
        ? "adaptive"
        : request.aspect
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        content,
        resolution: resolution(request),
        duration: request.duration,
        ratio,
      },
      request.native,
      request.http?.body,
    ) ?? {},
  )
})

// ---------------------------------------------------------------------------
// 6. Response decoding
// ---------------------------------------------------------------------------

const decodeStart = route.decodeStarted(StartResponse, (value) => ({
  token: value.task_id,
  status: { status: "running" },
}))

const decodeTask = route.decodeJson(TaskResponse)

const jobStatus = (output: Output, task: Schema.Schema.Type<typeof Task>) =>
  task.status === undefined || task.status === null
    ? Effect.fail(output.invalid(`${route.name} returned a task without a status`))
    : output.status(STATUS, task.status, () =>
        failed(output, route.name, task.error?.code ?? undefined, task.error?.message ?? undefined),
      )

const decodeStatus = Effect.fn("MiniMaxVideo.decodeStatus")(function* (
  response: HttpClientResponse.HttpClientResponse,
) {
  const output = yield* decodeTask(response)
  return yield* jobStatus(output, output.value.task ?? output.value)
})

const decodeResult = Effect.fn("MiniMaxVideo.decodeResult")(function* (
  response: HttpClientResponse.HttpClientResponse,
  context: MediaProtocol.PollContext<Token>,
) {
  const output = yield* decodeTask(response)
  const task = output.value.task ?? output.value
  const status = yield* jobStatus(output, task)
  if (status.status !== "completed") return yield* output.unfinished(status, context.token)
  const url = task.content?.url ?? undefined
  if (url === undefined) return yield* output.invalid(`${route.name} completed without a video URL`)
  const duration = task.duration ?? undefined
  return new VideoResponse({
    // The URL is time-limited without a documented window; reading the result again returns a fresh one.
    videos: [
      Media.url(url, {
        mediaType: "video/mp4",
        info: duration === undefined ? undefined : { durationSeconds: duration },
      }),
    ],
    usage: task.usage === undefined || task.usage === null ? undefined : toUsage(task.usage),
    native: {
      minimax: {
        taskId: context.token,
        model: task.model ?? undefined,
        resolution: task.resolution ?? undefined,
        ratio: task.ratio ?? undefined,
        usage: task.usage ?? undefined,
      },
    },
  })
})

// MiniMax reports zero for inputs a request didn't use, so only positive seconds and image counts become meters.
const toUsage = (usage: NonNullable<Schema.Schema.Type<typeof Task>["usage"]>) => {
  const positive = (value: number | undefined) => (value === undefined || value <= 0 ? undefined : value)
  const inputSeconds = positive(usage.input_seconds)
  const outputSeconds = positive(usage.output_seconds)
  const videoTokens = positive(usage.completion_tokens)
  const images = positive(usage.input_image_count)
  const counts = [usage.prompt_tokens, usage.completion_tokens, usage.total_tokens, inputSeconds, outputSeconds, images]
  if (counts.every((count) => count === undefined)) return undefined
  return new Usage({
    inputTokens: usage.prompt_tokens,
    outputTokens: usage.completion_tokens,
    totalTokens: usage.total_tokens,
    video:
      inputSeconds === undefined && outputSeconds === undefined && videoTokens === undefined
        ? undefined
        : {
            input: inputSeconds === undefined ? undefined : { seconds: inputSeconds },
            output:
              outputSeconds === undefined && videoTokens === undefined
                ? undefined
                : { seconds: outputSeconds, tokens: videoTokens },
          },
    image: images === undefined ? undefined : { input: { images } },
  })
}

// ---------------------------------------------------------------------------
// 7. Protocol and route
// ---------------------------------------------------------------------------

export const protocol = MediaProtocol.queued<Request, VideoResponse, Token>(route, {
  token: Token,
  start: { body: { from: fromRequest }, decode: decodeStart },
  status: { path: (token) => `${STATUS_PATH}/${encodeURIComponent(token)}`, decode: decodeStatus },
  result: { path: (token) => `${STATUS_PATH}/${encodeURIComponent(token)}`, decode: decodeResult },
  // Cancels a queued task; MiniMax rejects it once the task is running.
  cancel: { method: "DELETE", path: (token) => `${PATH}/${encodeURIComponent(token)}` },
})

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "minimax-video",
  kind: "video",
  protocol,
  path: PATH,
})

export const MiniMaxVideo = {
  protocol,
  api,
} as const
