import { incompleteStreamError } from "./route/executor-service.js"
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

export type ImageOptions = NativeOptions

export const ImageModelSchema = Schema.declare((value): value is Model<"image"> => isModel(value, "image"), {
  expected: "Image.Model",
})

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

export type ImageAspectRatio = Media.AspectRatio
export const ImageAspectRatio = Media.AspectRatio

/** Size tier: `1K` is about as many pixels as 1024×1024 at the requested aspect, `2K` as 2048×2048. */
export type ImageResolution = OpenString<"1K" | "2K" | "4K">

const ImageRequestSchema = Schema.Struct({
  model: ImageModelSchema,
  prompt: Schema.String,
  images: Schema.optional(Schema.Array(Media.AssetSchema)),
  n: Schema.optional(Schema.Int.check(Schema.isGreaterThan(0))),
  aspect: Schema.optional(ImageAspectRatio),
  resolution: Schema.optional(Schema.String),
  native: Schema.optional(NativeOptions),
})

/** A normalized image request, the plain object `ai.image.request(...)` returns. */
export interface ImageRequest<M extends Model<"image"> = Model<"image">> extends BaseRequest<M, NativeOptionsOf<M>> {
  readonly prompt: string
  /** Edit sources or style/subject references, in order. */
  readonly images?: ReadonlyArray<Media.Asset>
  readonly n?: number
  readonly aspect?: ImageAspectRatio
  readonly resolution?: ImageResolution
}

/** Input accepted by `ai.image.request`, `generate`, `stream` and `start`. An `ImageRequest` is also a valid input. */
export type ImageRequestInput<M extends Model<"image"> = Model<"image">> = Omit<
  ImageRequest<M>,
  "images" | "native"
> & {
  /** Edit sources or style/subject references, in order: assets or plain data with a detectable type. */
  readonly images?: ReadonlyArray<Media.Input>
  /** Provider options. Keys the API types map to its own fields; any other key is sent as written. */
  readonly native?: NoInfer<NativeOptionsOf<M>>
}

// ---------------------------------------------------------------------------
// Job, status, response and events
// ---------------------------------------------------------------------------

/** A submitted generation on a queued route. Store `id` with the model to read the job later, from any process. */
export type ImageJob = Job

export class ImageResponse extends Schema.Class<ImageResponse>("Image.Response")({
  images: Schema.Array(Media.AssetSchema),
  usage: Schema.optional(Usage),
  native: Schema.optional(NativeMetadata),
  /** What the caller should know about the result, such as images the provider withheld from a batch. */
  warnings: Schema.optional(Schema.Array(Schema.String)),
}) {}

/** The `index`-th lower-fidelity preview of an image still generating; the `image` event supersedes it. */
export const ImagePartialEvent = Schema.Struct({
  type: Schema.tag("image-partial"),
  index: Schema.Number,
  image: Media.AssetSchema,
}).annotate({ identifier: "Image.Event.Partial" })

export const ImageOutputEvent = Schema.Struct({
  type: Schema.tag("image"),
  index: Schema.Number,
  image: Media.AssetSchema,
}).annotate({ identifier: "Image.Event.Image" })

export const ImageFinishEvent = Schema.Struct({
  type: Schema.tag("finish"),
  usage: Schema.optional(Usage),
  native: Schema.optional(NativeMetadata),
  warnings: Schema.optional(Schema.Array(Schema.String)),
}).annotate({ identifier: "Image.Event.Finish" })

export const ImageEvent = Schema.Union([ProgressEvent, ImagePartialEvent, ImageOutputEvent, ImageFinishEvent]).pipe(
  Schema.toTaggedUnion("type"),
)
export type ImageEvent = Schema.Schema.Type<typeof ImageEvent>

/** Folds a finished image stream into its response. */
export const collectImageResponse = (events: ReadonlyArray<ImageEvent>): Effect.Effect<ImageResponse, AIError> => {
  const finish = events.find((event) => event.type === "finish")
  if (finish === undefined)
    return Effect.fail(incompleteStreamError("The image stream completed without a finish event"))
  return Effect.succeed(
    new ImageResponse({
      images: events.filter((event) => event.type === "image").map((event) => event.image),
      usage: finish.usage,
      native: finish.native,
      warnings: finish.warnings,
    }),
  )
}

// ---------------------------------------------------------------------------
// Request-shaped call API
// ---------------------------------------------------------------------------

/** Normalize image request input into a plain `ImageRequest`. */
export const request = <const M extends Model<"image">>(input: ImageRequestInput<M>): ImageRequest<M> => ({
  ...input,
  images: input.images?.map((image) => Media.make(image)),
})

const parseRequest = requestParser(ImageRequestSchema)

const requestEffect = (input: ImageRequestInput) => parseRequest(() => request(input))

export function generate<const M extends Model<"image">>(
  input: ImageRequestInput<M>,
  options?: AwaitOptions & { readonly retry?: boolean | RetryOptions },
): Effect.Effect<ImageResponse, AIError, AIService>
export function generate(
  input: ImageRequestInput,
  options?: AwaitOptions & { readonly retry?: boolean | RetryOptions },
) {
  return requestEffect(input).pipe(
    Effect.flatMap((request) => AIService.use((ai) => ai.image.generate(request, options))),
  )
}

export function stream<const M extends Model<"image">>(
  input: ImageRequestInput<M>,
  options?: AwaitOptions & { readonly retry?: boolean | RetryOptions },
): Stream.Stream<ImageEvent, AIError, AIService>
export function stream(input: ImageRequestInput, options?: AwaitOptions & { readonly retry?: boolean | RetryOptions }) {
  return Stream.unwrap(
    requestEffect(input).pipe(
      Effect.flatMap((request) => AIService.useSync((ai) => ai.image.stream(request, options))),
    ),
  )
}

/** Submit a generation and return at once; nothing polls. Inline and stream routes fail with `Unsupported`. */
export function start<const M extends Model<"image">>(
  input: ImageRequestInput<M>,
  options?: { readonly retry?: boolean | RetryOptions },
): Effect.Effect<ImageJob, AIError, AIService>
export function start(input: ImageRequestInput, options?: { readonly retry?: boolean | RetryOptions }) {
  return requestEffect(input).pipe(Effect.flatMap((request) => AIService.use((ai) => ai.image.start(request, options))))
}

/** One status read for a job ID. */
export const status = (
  model: Model<"image">,
  id: string,
  options?: JobOptions,
): Effect.Effect<Status, AIError, AIService> => AIService.use((ai) => ai.image.status(model, id, options))

/** The finished result; fails while the job is still running, or with the provider's reason when it failed. */
export const result = (
  model: Model<"image">,
  id: string,
  options?: JobOptions,
): Effect.Effect<ImageResponse, AIError, AIService> => AIService.use((ai) => ai.image.result(model, id, options))

/** Ask the provider to stop the job; fails with `Unsupported` when the provider has no cancel call. */
export const cancel = (
  model: Model<"image">,
  id: string,
  options?: JobOptions,
): Effect.Effect<void, AIError, AIService> => AIService.use((ai) => ai.image.cancel(model, id, options))

export const Image = {
  request,
  generate,
  stream,
  start,
  status,
  result,
  cancel,
} as const
