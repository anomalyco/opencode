import { Effect, Schema, Stream } from "effect"
import { ProgressEvent, type AwaitOptions, type Job, type JobOptions, type Status } from "./generation.js"
import { Media } from "./media.js"
import { requestParser } from "./media-model.js"
import { isModel, type Model } from "./model.js"
import {
  AIError,
  InvalidProviderOutputError,
  NativeMetadata,
  NativeOptions,
  Usage,
  type OpenString,
  type BaseRequest,
} from "./schema/index.js"
import { AIService } from "./ai-service.js"

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

export type ImageOptions = NativeOptions

/** A model on an image API: the plain `Model` record of kind `image`. */
export type ImageModel<Options extends ImageOptions = ImageOptions> = Model<"image", Options>

export const ImageModelSchema = Schema.declare((value): value is ImageModel => isModel(value, "image"), {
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
  n: Schema.optional(Schema.Int),
  aspect: Schema.optional(ImageAspectRatio),
  resolution: Schema.optional(Schema.String),
  native: Schema.optional(NativeOptions),
})

/** A normalized image request, the plain object `ai.image.request(...)` returns. */
export interface ImageRequest<Model extends ImageModel = ImageModel>
  extends BaseRequest<Model, ImageModelOptions<Model>> {
  readonly prompt: string
  /** Edit sources or style/subject references, in order. */
  readonly images?: ReadonlyArray<Media.Asset>
  readonly n?: number
  readonly aspect?: ImageAspectRatio
  readonly resolution?: ImageResolution
}

export type ImageModelOptions<Model> = Model extends ImageModel<infer Options> ? Options : never

/** Input accepted by `ai.image.request`, `generate`, `stream` and `start`. An `ImageRequest` is also a valid input. */
export type ImageRequestInput<Model extends ImageModel = ImageModel> = Omit<
  ImageRequest<Model>,
  "images" | "native"
> & {
  /** Edit sources or style/subject references, in order: assets or plain data with a detectable type. */
  readonly images?: ReadonlyArray<Media.Input>
  readonly native?: NoInfer<ImageModelOptions<Model>>
}

// ---------------------------------------------------------------------------
// Job, status, response and events
// ---------------------------------------------------------------------------

/** A submitted generation on a queued route. Store `id` with the model to read the job later, from any process. */
export type ImageJob = Job

export type ImageStatus = Status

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
    return Effect.fail(
      new AIError({
        reason: new InvalidProviderOutputError({
          message: "The image stream completed without a finish event",
          classification: "incomplete-stream",
        }),
      }),
    )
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
export const request = <const Model extends ImageModel>(input: ImageRequestInput<Model>): ImageRequest<Model> => ({
  ...input,
  images: input.images?.map((image) => Media.make(image)),
})

const parseRequest = requestParser(ImageRequestSchema)

const requestEffect = (input: ImageRequestInput) => parseRequest(() => request(input))

export function generate<const Model extends ImageModel>(
  input: ImageRequestInput<Model>,
  options?: AwaitOptions,
): Effect.Effect<ImageResponse, AIError, AIService>
export function generate(input: ImageRequestInput, options?: AwaitOptions) {
  return requestEffect(input).pipe(
    Effect.flatMap((request) => AIService.use((ai) => ai.image.generate(request, options))),
  )
}

export function stream<const Model extends ImageModel>(
  input: ImageRequestInput<Model>,
  options?: AwaitOptions,
): Stream.Stream<ImageEvent, AIError, AIService>
export function stream(input: ImageRequestInput, options?: AwaitOptions) {
  return Stream.unwrap(
    requestEffect(input).pipe(
      Effect.flatMap((request) => AIService.useSync((ai) => ai.image.stream(request, options))),
    ),
  )
}

/** Submit a generation and return at once; nothing polls. Inline and stream routes fail with `UnsupportedOperation`. */
export function start<const Model extends ImageModel>(
  input: ImageRequestInput<Model>,
): Effect.Effect<ImageJob, AIError, AIService>
export function start(input: ImageRequestInput) {
  return requestEffect(input).pipe(Effect.flatMap((request) => AIService.use((ai) => ai.image.start(request))))
}

/** One status read for a job ID. */
export const status = (
  model: ImageModel,
  id: string,
  options?: JobOptions,
): Effect.Effect<ImageStatus, AIError, AIService> => AIService.use((ai) => ai.image.status(model, id, options))

/** The finished result; fails while the job is still running, or with the provider's reason when it failed. */
export const result = (
  model: ImageModel,
  id: string,
  options?: JobOptions,
): Effect.Effect<ImageResponse, AIError, AIService> => AIService.use((ai) => ai.image.result(model, id, options))

/** Ask the provider to stop the job; fails with `UnsupportedOperation` when the provider has no cancel call. */
export const cancel = (model: ImageModel, id: string, options?: JobOptions): Effect.Effect<void, AIError, AIService> =>
  AIService.use((ai) => ai.image.cancel(model, id, options))

export const Image = {
  request,
  generate,
  stream,
  start,
  status,
  result,
  cancel,
} as const
