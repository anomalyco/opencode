import { Effect, Schema, Stream } from "effect"
import { ProgressEvent, type AwaitOptions, type Job, type Status } from "./generation.js"
import { Media } from "./media.js"
import { MediaModel, composeQueuedRoute, tryRequest } from "./media-model.js"
import { MediaRoute } from "./route/media.js"
import {
  AIError,
  MediaUsage,
  ProviderMetadata,
  ProviderOptions,
  type OpenString,
  type BaseRequest,
} from "./schema/index.js"
import { AI } from "./ai.js"

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

export type VideoOptions = MediaModel.Options

/** Video generation is always a queued job: submit, then read its status and result by the provider's job ID. */
export type VideoRoute = MediaRoute.QueuedRoute<VideoRequest, VideoResponse>

export class VideoModel<Options extends VideoOptions = VideoOptions> extends MediaModel<VideoRoute, Options> {
  declare protected readonly _VideoModel: void

  /** A video route's token is the provider's job ID, so `VideoJob.id` is exactly what `status` and `result` take. */
  static fromRoute<Options extends VideoOptions>(
    route: MediaModel.QueuedRouteInput<VideoRequest<VideoModel<Options>>, VideoResponse, string>,
    input: MediaRoute.ModelInput,
  ) {
    return new VideoModel<Options>({
      id: input.id,
      provider: route.protocol.provider,
      transport: input.transport,
      providerOptions: input.providerOptions,
      route: composeQueuedRoute(route, input) as VideoRoute,
    })
  }
}

export const VideoModelSchema = Schema.declare((value): value is VideoModel => value instanceof VideoModel, {
  expected: "Video.Model",
})

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

/** A `width:height` ratio, or `auto` to follow the input image. */
export type VideoAspectRatio = Media.AspectRatio | "auto"
export const VideoAspectRatio = Schema.Union([Media.AspectRatio, Schema.Literal("auto")])

/** Common output resolutions; protocols convert them to their provider's spelling and pass other values through. */
export type VideoResolution = OpenString<"480p" | "720p" | "1080p" | "4k">

const VideoRequestSchema = Schema.Struct({
  model: VideoModelSchema,
  prompt: Schema.String,
  /** Image the video starts on exactly. */
  start: Schema.optional(Media.ImageAssetSchema),
  /** Image the video ends on exactly. */
  end: Schema.optional(Media.ImageAssetSchema),
  /** Images, videos or audio that guide the subject or style without pinning a frame. */
  references: Schema.optional(Schema.Array(Media.AssetSchema)),
  /** Output length in seconds, such as `8` or `2.5`. */
  duration: Schema.optional(Schema.Finite.check(Schema.isGreaterThan(0))),
  aspect: Schema.optional(VideoAspectRatio),
  resolution: Schema.optional(Schema.String),
  /** Whether the video has a generated soundtrack; unset leaves the model's default. */
  sound: Schema.optional(Schema.Boolean),
  providerOptions: Schema.optional(ProviderOptions),
})

/** A normalized video request, the plain object `ai.video.request(...)` returns. */
export type VideoRequest<Model extends VideoModel = VideoModel> = Omit<
  typeof VideoRequestSchema.Type,
  "model" | "providerOptions" | "resolution"
> &
  BaseRequest<Model, VideoModelOptions<Model>> & { readonly resolution?: VideoResolution }

export type VideoModelOptions<Model> = Model extends VideoModel<infer Options> ? Options : never

/** Input accepted by `ai.video.request`, `generate`, `stream` and `start`; a `VideoRequest` is also a valid input. */
export type VideoRequestInput<Model extends VideoModel = VideoModel> = Omit<
  VideoRequest<Model>,
  "start" | "end" | "references" | "providerOptions"
> & {
  /** An image: `Media.image(...)`, or a URL, data URL, base64 string or bytes, which must not be a known non-image. */
  readonly start?: Media.ImageAsset | Media.Data
  readonly end?: Media.ImageAsset | Media.Data
  readonly references?: ReadonlyArray<Media.Input>
  readonly providerOptions?: NoInfer<VideoModelOptions<Model>>
}

// ---------------------------------------------------------------------------
// Job, status, response and events
// ---------------------------------------------------------------------------

/** A submitted generation. Store `id` with the model to read the job later, from any process. */
export type VideoJob = Job

export type VideoStatus = Status

export class VideoResponse extends Schema.Class<VideoResponse>("Video.Response")({
  videos: Schema.Array(Media.AssetSchema),
  usage: Schema.optional(MediaUsage),
  providerMetadata: Schema.optional(ProviderMetadata),
}) {}

export const VideoOutputEvent = Schema.Struct({
  type: Schema.tag("video"),
  index: Schema.Number,
  video: Media.AssetSchema,
}).annotate({ identifier: "Video.Event.Video" })

export const VideoFinishEvent = Schema.Struct({
  type: Schema.tag("finish"),
  usage: Schema.optional(MediaUsage),
  providerMetadata: Schema.optional(ProviderMetadata),
}).annotate({ identifier: "Video.Event.Finish" })

export const VideoEvent = Schema.Union([ProgressEvent, VideoOutputEvent, VideoFinishEvent]).pipe(
  Schema.toTaggedUnion("type"),
)
export type VideoEvent = Schema.Schema.Type<typeof VideoEvent>

// ---------------------------------------------------------------------------
// Call API
// ---------------------------------------------------------------------------

/** Normalize video request input into a plain `VideoRequest`. */
export const request = <const Model extends VideoModel>(input: VideoRequestInput<Model>): VideoRequest<Model> => ({
  ...input,
  start: input.start === undefined ? undefined : Media.image(input.start),
  end: input.end === undefined ? undefined : Media.image(input.end),
  references: input.references?.map((reference) => Media.make(reference)),
})

const validate = Schema.decodeUnknownSync(VideoRequestSchema)

const requestEffect = (input: VideoRequestInput) =>
  tryRequest(() => {
    const normalized = request(input)
    validate(normalized)
    return normalized
  })

/** Submit a generation, poll it until it finishes, and return the videos. */
export function generate<const Model extends VideoModel>(
  input: VideoRequestInput<Model>,
  options?: AwaitOptions,
): Effect.Effect<VideoResponse, AIError, AI.Service>
export function generate(input: VideoRequestInput, options?: AwaitOptions) {
  return requestEffect(input).pipe(
    Effect.flatMap((request) => AI.Service.use((ai) => ai.video.generate(request, options))),
  )
}

/** Submit a generation and stream its progress, then each video and `finish`. */
export function stream<const Model extends VideoModel>(
  input: VideoRequestInput<Model>,
  options?: AwaitOptions,
): Stream.Stream<VideoEvent, AIError, AI.Service>
export function stream(input: VideoRequestInput, options?: AwaitOptions) {
  return Stream.unwrap(
    requestEffect(input).pipe(
      Effect.flatMap((request) => AI.Service.useSync((ai) => ai.video.stream(request, options))),
    ),
  )
}

/** Submit a generation and return at once; nothing polls. */
export function start<const Model extends VideoModel>(
  input: VideoRequestInput<Model>,
): Effect.Effect<VideoJob, AIError, AI.Service>
export function start(input: VideoRequestInput) {
  return requestEffect(input).pipe(Effect.flatMap((request) => AI.Service.use((ai) => ai.video.start(request))))
}

/** One status read for a job ID. */
export const status = (model: VideoModel, id: string): Effect.Effect<VideoStatus, AIError, AI.Service> =>
  AI.Service.use((ai) => ai.video.status(model, id))

/** The finished videos; fails while the job is still running, or with the provider's reason when it failed. */
export const result = (model: VideoModel, id: string): Effect.Effect<VideoResponse, AIError, AI.Service> =>
  AI.Service.use((ai) => ai.video.result(model, id))

/** Ask the provider to stop the job; fails with `UnsupportedOperation` when the provider has no cancel call. */
export const cancel = (model: VideoModel, id: string): Effect.Effect<void, AIError, AI.Service> =>
  AI.Service.use((ai) => ai.video.cancel(model, id))

export const Video = {
  request,
  generate,
  stream,
  start,
  status,
  result,
  cancel,
} as const
