import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import type { Model } from "../model.js"
import type { Media } from "../media.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { mergeJsonRecords, type OpenString } from "../schema/index.js"
import { VideoResponse, type VideoRequest } from "../video.js"
import { GoogleInteractions } from "./google-interactions.js"
import { InteractionsJob } from "./utils/interactions-job.js"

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

export type Request = VideoRequest<Model<"video", GoogleVideoOptions>>

// ---------------------------------------------------------------------------
// 2. Token and response schemas
// ---------------------------------------------------------------------------

/** The provider's job ID; it is all a later status, result or cancel call needs. */
export const Token = Schema.String
export type Token = Schema.Schema.Type<typeof Token>

const interaction = InteractionsJob.make(route, PATH)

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

const decodeResult = Effect.fn("GoogleInteractionsVideo.decodeResult")(function* (
  output: Effect.Success<ReturnType<typeof interaction.decode>>,
  context: MediaProtocol.PollContext<Token>,
) {
  const decoded = output.value
  const { codes, messages } = interaction.reported(output)
  const contents = InteractionsJob.modelOutputs(decoded)
  const videos = yield* interaction.decodeAssets(output, contents, "video", context, route.provider)
  if (videos.length === 0) {
    if (InteractionsJob.blocked(codes))
      return yield* output.contentPolicy(
        `${route.name} withheld the video${messages.length === 0 ? "" : `: ${messages.join("\n")}`}`,
      )
    return yield* output.invalid(`${route.name} ${decoded.status} without a video`)
  }
  const usage = decoded.usage ?? undefined
  return new VideoResponse({
    videos,
    usage: usage === undefined ? undefined : InteractionsJob.toUsage(usage, "google"),
    native: {
      google: {
        interactionId: decoded.id,
        model: decoded.model ?? undefined,
        status: decoded.status,
      },
    },
  })
})

// ---------------------------------------------------------------------------
// 7. Protocol and route
// ---------------------------------------------------------------------------

export const protocol = MediaProtocol.queued<Request, VideoResponse, Token>(route, {
  token: Token,
  start: { body: { from: fromRequest }, decode: interaction.decodeStart },
  job: route.job({
    path: interaction.path,
    decode: interaction.decode,
    status: interaction.jobStatus,
    result: decodeResult,
  }),
  cancel: interaction.cancel,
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
