import { Effect, Schema, Stream } from "effect"
import { ProgressEvent, type AwaitOptions, type Job, type JobOptions, type Status } from "./generation.js"
import { Media } from "./media.js"
import { requestParser } from "./media-model.js"
import { isModel, type Model } from "./model.js"
import {
  AIError,
  NativeMetadata,
  NativeOptions,
  Usage,
  type OpenString,
  type BaseRequest,
  type NativeOptionsOf,
} from "./schema/index.js"
import { AIService } from "./ai-service.js"
import type { RetryOptions } from "./retry.js"

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

export type VideoOptions = NativeOptions

export const VideoModelSchema = Schema.declare((value): value is Model<"video"> => isModel(value, "video"), {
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
  native: Schema.optional(NativeOptions),
})

/** A normalized video request, the plain object `ai.video.request(...)` returns. */
export type VideoRequest<M extends Model<"video"> = Model<"video">> = Omit<
  typeof VideoRequestSchema.Type,
  "model" | "native" | "resolution"
> &
  BaseRequest<M, NativeOptionsOf<M>> & { readonly resolution?: VideoResolution }

/** Input accepted by `ai.video.request`, `generate`, `stream` and `start`; a `VideoRequest` is also a valid input. */
export type VideoRequestInput<M extends Model<"video"> = Model<"video">> = Omit<
  VideoRequest<M>,
  "start" | "end" | "references" | "native"
> & {
  /** An image: `Media.image(...)`, or a URL, data URL, base64 string or bytes, which must not be a known non-image. */
  readonly start?: Media.ImageAsset | Media.Data
  readonly end?: Media.ImageAsset | Media.Data
  readonly references?: ReadonlyArray<Media.Input>
  /** Provider options. Keys the API types map to its own fields; any other key is sent as written. */
  readonly native?: NoInfer<NativeOptionsOf<M>>
}

// ---------------------------------------------------------------------------
// Job, status, response and events
// ---------------------------------------------------------------------------

/** A submitted generation. Store `id` with the model to read the job later, from any process. */
export type VideoJob = Job

export class VideoResponse extends Schema.Class<VideoResponse>("Video.Response")({
  videos: Schema.Array(Media.AssetSchema),
  usage: Schema.optional(Usage),
  native: Schema.optional(NativeMetadata),
}) {}

export const VideoOutputEvent = Schema.Struct({
  type: Schema.tag("video"),
  index: Schema.Number,
  video: Media.AssetSchema,
}).annotate({ identifier: "Video.Event.Video" })

export const VideoFinishEvent = Schema.Struct({
  type: Schema.tag("finish"),
  usage: Schema.optional(Usage),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "Video.Event.Finish" })

export const VideoEvent = Schema.Union([ProgressEvent, VideoOutputEvent, VideoFinishEvent]).pipe(
  Schema.toTaggedUnion("type"),
)
export type VideoEvent = Schema.Schema.Type<typeof VideoEvent>

// ---------------------------------------------------------------------------
// Call API
// ---------------------------------------------------------------------------

/** Normalize video request input into a plain `VideoRequest`. */
export const request = <const M extends Model<"video">>(input: VideoRequestInput<M>): VideoRequest<M> => ({
  ...input,
  start: input.start === undefined ? undefined : Media.image(input.start),
  end: input.end === undefined ? undefined : Media.image(input.end),
  references: input.references?.map((reference) => Media.make(reference)),
})

const parseRequest = requestParser(VideoRequestSchema)

const requestEffect = (input: VideoRequestInput) => parseRequest(() => request(input))

/** Submit a generation, poll it until it finishes, and return the videos. */
export function generate<const M extends Model<"video">>(
  input: VideoRequestInput<M>,
  options?: AwaitOptions & { readonly retry?: boolean | RetryOptions },
): Effect.Effect<VideoResponse, AIError, AIService>
export function generate(
  input: VideoRequestInput,
  options?: AwaitOptions & { readonly retry?: boolean | RetryOptions },
) {
  return requestEffect(input).pipe(
    Effect.flatMap((request) => AIService.use((ai) => ai.video.generate(request, options))),
  )
}

/** Submit a generation and stream its progress, then each video and `finish`. */
export function stream<const M extends Model<"video">>(
  input: VideoRequestInput<M>,
  options?: AwaitOptions & { readonly retry?: boolean | RetryOptions },
): Stream.Stream<VideoEvent, AIError, AIService>
export function stream(input: VideoRequestInput, options?: AwaitOptions & { readonly retry?: boolean | RetryOptions }) {
  return Stream.unwrap(
    requestEffect(input).pipe(
      Effect.flatMap((request) => AIService.useSync((ai) => ai.video.stream(request, options))),
    ),
  )
}

/** Submit a generation and return at once; nothing polls. */
export function start<const M extends Model<"video">>(
  input: VideoRequestInput<M>,
  options?: { readonly retry?: boolean | RetryOptions },
): Effect.Effect<VideoJob, AIError, AIService>
export function start(input: VideoRequestInput, options?: { readonly retry?: boolean | RetryOptions }) {
  return requestEffect(input).pipe(Effect.flatMap((request) => AIService.use((ai) => ai.video.start(request, options))))
}

/** One status read for a job ID. */
export const status = (
  model: Model<"video">,
  id: string,
  options?: JobOptions,
): Effect.Effect<Status, AIError, AIService> => AIService.use((ai) => ai.video.status(model, id, options))

/** The finished result; fails while the job is still running, or with the provider's reason when it failed. */
export const result = (
  model: Model<"video">,
  id: string,
  options?: JobOptions,
): Effect.Effect<VideoResponse, AIError, AIService> => AIService.use((ai) => ai.video.result(model, id, options))

/** Ask the provider to stop the job; fails with `Unsupported` when the provider has no cancel call. */
export const cancel = (
  model: Model<"video">,
  id: string,
  options?: JobOptions,
): Effect.Effect<void, AIError, AIService> => AIService.use((ai) => ai.video.cancel(model, id, options))

export const Video = {
  request,
  generate,
  stream,
  start,
  status,
  result,
  cancel,
} as const
