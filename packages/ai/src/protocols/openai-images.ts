import { Effect, Schema, SchemaGetter, Stream } from "effect"
import { ImageFinishEvent, ImageOutputEvent, ImagePartialEvent, type ImageEvent, type ImageRequest } from "../image.js"
import { Api } from "../api.js"
import type { Model } from "../model.js"
import { Media } from "../media.js"
import { classifyProviderFailure } from "../provider-error.js"
import { Framing } from "../route/framing.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { AIError, mergeJsonRecords, ProviderID, Usage, type OpenString } from "../schema/index.js"
import { JsonObject, lenient, optionalNull, ProviderShared } from "./shared.js"
import { ImageSizing } from "./utils/image-sizing.js"
import { MediaInput } from "./utils/media-input.js"

const route = MediaProtocol.identity({ id: "openai-images", name: "OpenAI Images", provider: "openai" })
export const DEFAULT_BASE_URL = "https://api.openai.com/v1"
export const PATH = "/images/generations"
export const EDIT_PATH = "/images/edits"

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/** Provider-native options. Common fields (`n`, `aspect`, `resolution`, `images`) live on the request. */
export type OpenAIImageOptions = {
  /** Exact `WIDTHxHEIGHT` or `auto`; it replaces `aspect` and `resolution`, so setting both fails. */
  readonly size?: OpenString<"auto" | "1024x1024" | "1536x1024" | "1024x1536">
  readonly outputFormat?: OpenString<"png" | "jpeg" | "webp" | "svg">
  /** Inpainting mask for the first input image. */
  readonly mask?: Media.Asset
  readonly quality?: OpenString<"auto" | "low" | "medium" | "high" | "standard" | "hd">
  readonly background?: OpenString<"auto" | "opaque" | "transparent">
  readonly moderation?: OpenString<"auto" | "low">
  readonly outputCompression?: number
  /** Previews sent before the final image when streaming (default 2); ignored by `Image.generate`. */
  readonly partialImages?: number
} & Record<string, unknown>

export type Request = ImageRequest<Model<"image", OpenAIImageOptions>>

// ---------------------------------------------------------------------------
// 2. Response schema
// ---------------------------------------------------------------------------

const TokenDetails = Schema.StructWithRest(Schema.Struct({ image_tokens: lenient(Schema.Number) }), [
  Schema.Record(Schema.String, Schema.Unknown),
])

const NativeUsage = Schema.StructWithRest(
  Schema.Struct({
    input_tokens: Schema.optional(Schema.Number),
    output_tokens: Schema.optional(Schema.Number),
    total_tokens: Schema.optional(Schema.Number),
    input_tokens_details: Schema.optional(TokenDetails),
    output_tokens_details: Schema.optional(TokenDetails),
  }),
  [JsonObject],
)

const NativeSvgUsage = Schema.StructWithRest(
  Schema.Struct({
    model: Schema.optional(Schema.String),
    input_tokens: Schema.optional(Schema.Number),
    output_tokens: Schema.optional(Schema.Number),
    reasoning_tokens: Schema.optional(Schema.Number),
    total_tokens: Schema.optional(Schema.Number),
  }),
  [JsonObject],
)

/** What the provider actually rendered; it can differ from the request when `auto` or a default applied. */
const Settings = {
  output_format: Schema.optional(Schema.String),
  size: Schema.optional(Schema.String),
  quality: Schema.optional(Schema.String),
  background: Schema.optional(Schema.String),
}

const OpenAIImageResponse = Schema.Struct({
  // GPT Image models always return `b64_json`; compatible hosts that default to `url` can return either.
  data: Schema.Array(Schema.Struct({ b64_json: optionalNull(Schema.String), url: optionalNull(Schema.String) })),
  ...Settings,
  usage: Schema.optional(NativeUsage),
  svg_usage: optionalNull(NativeSvgUsage),
})

// ---------------------------------------------------------------------------
// 3. Streaming event schema
// ---------------------------------------------------------------------------

const EVENT_TYPES = new Set([
  "image_generation.partial_image",
  "image_edit.partial_image",
  "image_generation.completed",
  "image_edit.completed",
  "error",
])
/** OpenAI may add stream event types; frames outside `EVENT_TYPES` are ignored, while a malformed known type still fails decoding. */
const UnknownEvent = Schema.Struct({
  type: Schema.String.check(Schema.makeFilter((type) => !EVENT_TYPES.has(type))),
}).pipe(
  Schema.decodeTo(Schema.Struct({ type: Schema.Literal("unknown"), rawType: Schema.String }), {
    decode: SchemaGetter.transform((event) => ({ type: "unknown" as const, rawType: event.type })),
    encode: SchemaGetter.forbidden(() => "Unknown OpenAI Images stream events are decode-only"),
  }),
)
const StreamEvent = Schema.Union([
  Schema.Struct({
    type: Schema.Literals(["image_generation.partial_image", "image_edit.partial_image"]),
    b64_json: Schema.String,
    partial_image_index: Schema.Number,
    ...Settings,
    output_format: Schema.String,
  }),
  Schema.Struct({
    type: Schema.Literals(["image_generation.completed", "image_edit.completed"]),
    b64_json: Schema.String,
    ...Settings,
    output_format: Schema.String,
    usage: Schema.optional(NativeUsage),
  }),
  Schema.Struct({
    type: Schema.Literal("error"),
    error: Schema.optional(Schema.Struct({ message: Schema.optional(Schema.String) })),
  }),
  UnknownEvent,
])

const decodeEvent = route.decodeFrame(StreamEvent)
const decodeDocument = Schema.decodeUnknownEffect(Schema.fromJsonString(OpenAIImageResponse))

/** `generate` reads the whole JSON response as one frame. */
type Frame = string | { readonly document: string }

// ---------------------------------------------------------------------------
// 4. Parser state
// ---------------------------------------------------------------------------

interface State {
  readonly completed: number
  readonly format?: string
  readonly size?: string
  readonly quality?: string
  readonly background?: string
  readonly usage?: Schema.Schema.Type<typeof NativeUsage>
  readonly svgUsage?: Schema.Schema.Type<typeof NativeSvgUsage>
}

// ---------------------------------------------------------------------------
// 5. Request body construction
// ---------------------------------------------------------------------------

/** Multipart field names the route owns; `http.body` overlays cannot smuggle replacements for them. */
const RESERVED_FORM_FIELDS = new Set(["model", "prompt", "image", "image[]", "images", "mask"])

const nativeOptions = (options: OpenAIImageOptions | undefined) => {
  if (!options) return undefined
  const { outputCompression, outputFormat, partialImages: _, mask: __, ...native } = options
  // `response_format: null` drops a provider's default, for hosts that reject the field.
  return {
    output_compression: outputCompression,
    output_format: outputFormat,
    ...native,
    response_format: native.response_format ?? undefined,
  }
}

/**
 * `gpt-image-1`, `chatgpt-image` and DALL·E take a fixed list, `gpt-image-2` and later any size within limits. Other
 * models are gateway-hosted (`bfl/flux-2-pro`); the gateway passes `size` through to them as is.
 */
const sizes = (model: string): ImageSizing.Limits | ReadonlyArray<ImageSizing.Size> => {
  const id = model.slice(model.lastIndexOf("/") + 1)
  if (id.startsWith("dall-e-2")) return [256, 512, 1024].map((edge) => ({ width: edge, height: edge }))
  if (id.startsWith("dall-e-3"))
    return [
      { width: 1024, height: 1024 },
      { width: 1792, height: 1024 },
      { width: 1024, height: 1792 },
    ]
  if (/^(gpt-image-1|chatgpt-image)/.test(id))
    return [
      { width: 1024, height: 1024 },
      { width: 1536, height: 1024 },
      { width: 1024, height: 1536 },
    ]
  if (id.startsWith("gpt-image-"))
    return { multiple: 16, maxEdge: 3840, minPixels: 655_360, maxPixels: 8_294_400, maxRatio: 3 }
  return { multiple: 16 }
}

/** The body fields `aspect` and `resolution` lower to; gateways that read other fields than `size` pass their own. */
export type OpenAIImageSizing = (request: Request) => Record<string, unknown> | undefined

const pixelSize: OpenAIImageSizing = (request) => {
  if (!ImageSizing.isRequested(request)) return undefined
  const options = sizes(request.model.id)
  const size = "multiple" in options ? ImageSizing.fit(request, options) : ImageSizing.nearest(request, options)
  return { size: `${size.width}x${size.height}` }
}

const streamOptions = (request: MediaProtocol.Addressed<Request>) => {
  if (request.mode !== "stream") return Effect.succeed(undefined)
  if (request.n !== undefined && request.n > 1)
    return Effect.fail(
      route.unsupported("media.n", `${route.name} streams one image; use Image.generate for n=${request.n}`),
    )
  return Effect.succeed({ stream: true, partial_images: request.native?.partialImages ?? 2 })
}

const isEdit = (request: Request) => (request.images?.length ?? 0) > 0

const isInline = (asset: Media.Asset) => asset.source.type === "bytes" || asset.source.type === "base64"

const reference = (asset: Media.Asset, provider: ProviderID) =>
  ProviderShared.mediaReference(asset, provider, route.name).pipe(
    Effect.map((item) => (item.type === "ref" ? { file_id: item.value } : { image_url: item.value })),
  )

/**
 * How input images travel. `edits` is OpenAI's `/images/edits`, uploading owned bytes as multipart; `json-edits` sends
 * every edit there as JSON with data URLs, for hosts that reject multipart (the ChatGPT backend); `references` keeps
 * every request on `/images/generations` and lists them as `input_references`, for gateways without an edits endpoint
 * (OpenRouter).
 */
export type OpenAIImageInput = "edits" | "json-edits" | "references"

/** The multipart field each uploaded edit image goes in: OpenAI's `image[]`, or `image` for hosts that take only that. */
export type OpenAIImageField = "image[]" | "image"

type Options = {
  readonly sizing: OpenAIImageSizing
  readonly imageInput: OpenAIImageInput
  readonly imageField: OpenAIImageField
}

const fromRequest = Effect.fn("OpenAIImages.fromRequest")(function* (
  request: MediaProtocol.Addressed<Request>,
  options: Options,
) {
  const images = request.images ?? []
  const mask = request.native?.mask
  if (options.imageInput === "references" && mask !== undefined)
    return yield* route.unsupported("media.mask", `${request.model.provider} image edits take no mask`)
  if (mask !== undefined && images.length === 0)
    return yield* ProviderShared.invalidRequest("An OpenAI image mask requires at least one input image")
  // A single upload field keeps only one of several images (FastAPI reads the last), so the rest would be dropped.
  if (options.imageField === "image" && images.length > 1)
    return yield* route.unsupported("media.images", `${request.model.provider} image edits take one input image`)
  if (request.native?.size !== undefined && ImageSizing.isRequested(request))
    return yield* ProviderShared.invalidRequest(
      "OpenAI native.size replaces aspect and resolution; set one or the other",
    )
  const fields = mergeJsonRecords(
    {
      n: request.n,
      ...options.sizing(request),
      ...(yield* streamOptions(request)),
    },
    nativeOptions(request.native),
    request.http?.body,
  )

  if (options.imageInput === "references") {
    const references = yield* Effect.forEach(images, (image) =>
      ProviderShared.mediaReference(image, undefined, route.name),
    )
    return MediaProtocol.json(
      mergeJsonRecords(
        {
          model: request.model.id,
          prompt: request.prompt,
          input_references:
            references.length === 0
              ? undefined
              : references.map((item) => ({ type: "image_url", image_url: { url: item.value } })),
        },
        fields,
      ) ?? {},
    )
  }

  // Owned bytes go through multipart edits; remote URLs, file IDs and `json-edits` hosts use the JSON edits body.
  if (
    options.imageInput === "edits" &&
    images.length > 0 &&
    images.every(isInline) &&
    (mask === undefined || isInline(mask))
  ) {
    const form = new FormData()
    MediaInput.appendFields(
      form,
      { model: request.model.id, prompt: request.prompt },
      { overlay: fields, reserved: RESERVED_FORM_FIELDS },
    )
    const uploads = yield* Effect.forEach(images, (image) => MediaInput.inlineBytes(route.id, image))
    uploads.forEach((data, index) =>
      form.append(options.imageField, MediaInput.blob(data, images[index].mediaType), `image-${index}`),
    )
    if (mask !== undefined)
      form.append("mask", MediaInput.blob(yield* MediaInput.inlineBytes(route.id, mask), mask.mediaType), "mask")
    return MediaProtocol.multipart(form)
  }

  const references = yield* Effect.forEach(images, (image) => reference(image, request.model.provider))
  const maskReference = mask === undefined ? undefined : yield* reference(mask, request.model.provider)
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        prompt: request.prompt,
        images: references.length === 0 ? undefined : references,
        mask: maskReference,
      },
      fields,
    ) ?? {},
  )
})

// ---------------------------------------------------------------------------
// 6. Stream parsing
// ---------------------------------------------------------------------------

// A usage object without any count is no usage. `svg_usage` tracks a separate SVG-authoring model, so keep it in `native`.
const usage = (
  value: Schema.Schema.Type<typeof NativeUsage> | undefined,
  svgUsage: Schema.Schema.Type<typeof NativeSvgUsage> | undefined,
  provider: ProviderID,
) => {
  const counts =
    value !== undefined &&
    (value.input_tokens !== undefined || value.output_tokens !== undefined || value.total_tokens !== undefined)
      ? value
      : undefined
  if (counts === undefined && svgUsage === undefined) return undefined
  const native = svgUsage === undefined ? counts : { ...counts, svg_usage: svgUsage }
  return new Usage({
    inputTokens: counts?.input_tokens,
    outputTokens: counts?.output_tokens,
    totalTokens: counts?.total_tokens,
    image: ProviderShared.tokenFlow(
      counts?.input_tokens_details?.image_tokens,
      counts?.output_tokens_details?.image_tokens,
    ),
    native: native === undefined ? undefined : { [provider]: native },
  })
}

const formatMediaType = (format: string) => (format === "svg" ? "image/svg+xml" : `image/${format}`)

/** `size` echoes the rendered `WIDTHxHEIGHT`; `auto` or any other value leaves the dimensions unknown. */
const info = (format: string | undefined, size: string | undefined): Media.Info => {
  const match = size?.match(/^(\d+)x(\d+)$/)
  return match ? { format, width: Number(match[1]), height: Number(match[2]) } : { format }
}

const eventImage = (frame: string, label: string, data: string, format: string, size: string | undefined) =>
  MediaInput.decodedAsset(
    (message, cause) => route.frameError(message, frame, cause),
    label,
    data,
    formatMediaType(format),
    { info: info(format, size) },
  )

const onEvent = Effect.fnUntraced(function* (state: State, frame: string) {
  const event = yield* decodeEvent(frame)
  if (event.type === "unknown") return [state, []] as const
  if (event.type === "error")
    return yield* new AIError({
      reason: classifyProviderFailure({
        message: `${route.name} stream failed: ${event.error?.message ?? "unknown error"}`,
        rawBody: frame,
      }),
    })
  const format = event.output_format
  if ("partial_image_index" in event) {
    const image = yield* eventImage(frame, `${route.name} partial image`, event.b64_json, format, event.size)
    return [state, [ImagePartialEvent.make({ index: event.partial_image_index, image })]] as const
  }
  const image = yield* eventImage(frame, `${route.name} result ${state.completed}`, event.b64_json, format, event.size)
  return [
    {
      completed: state.completed + 1,
      format,
      size: event.size,
      quality: event.quality,
      background: event.background,
      usage: event.usage,
    },
    [ImageOutputEvent.make({ index: state.completed, image })],
  ] as const
})

const onDocument = Effect.fnUntraced(function* (frame: Exclude<Frame, string>) {
  const invalid = (message: string, cause?: unknown) => route.frameError(message, frame.document, cause)
  const decoded = yield* decodeDocument(frame.document).pipe(
    Effect.mapError((cause) => invalid(`${route.name} returned an invalid response`, cause)),
  )
  // Compatible hosts may omit `output_format` and ignore the requested one, so the bytes decide unreported types.
  const format = decoded.output_format
  const mediaType = format === undefined ? undefined : formatMediaType(format)
  const images = yield* Effect.forEach(decoded.data, (item, index) =>
    MediaInput.imageOutput(invalid, `${route.name} result ${index}`, item, mediaType, {
      info: info(format, decoded.size),
    }),
  )
  if (images.length === 0) return yield* invalid(`${route.name} returned no images`)
  const state: State = {
    completed: images.length,
    format,
    size: decoded.size,
    quality: decoded.quality,
    background: decoded.background,
    usage: decoded.usage,
    svgUsage: decoded.svg_usage ?? undefined,
  }
  return [state, images.map((image, index) => ImageOutputEvent.make({ index, image }))] as const
})

const step = (state: State, frame: Frame) => (typeof frame === "string" ? onEvent(state, frame) : onDocument(frame))

const finish = (state: State, context: MediaProtocol.ResponseContext<Request>) => {
  if (state.completed === 0) return Effect.fail(route.incomplete())
  const provider = context.request.model.provider
  return Effect.succeed([
    ImageFinishEvent.make({
      usage: usage(state.usage, state.svgUsage, provider),
      native: {
        [provider]: {
          outputFormat: state.format,
          size: state.size,
          quality: state.quality,
          background: state.background,
        },
      },
    }),
  ])
}

// ---------------------------------------------------------------------------
// 7. Protocol and route
// ---------------------------------------------------------------------------

const makeProtocol = (options: Options) =>
  MediaProtocol.stream<Request, ImageEvent, Frame, State>(route, {
    body: { from: (request) => fromRequest(request, options) },
    frames: (bytes, context) =>
      context.request.mode === "stream"
        ? Framing.sse.frame(bytes)
        : Framing.document.frame(bytes).pipe(Stream.map((document) => ({ document }))),
    initial: () => ({ completed: 0 }),
    step,
    finish,
  })

export const protocol = makeProtocol({ sizing: pixelSize, imageInput: "edits", imageField: "image[]" })

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "openai-images",
  kind: "image",
  protocol,
  path: ({ request }) => (isEdit(request) ? EDIT_PATH : PATH),
})

const OPENROUTER_IMAGE_RESOLUTIONS = new Set(["512", "768", "1K", "1.5K", "2K", "4K"])

/**
 * OpenRouter image sizing: a pixel `size` renders at the upstream's own tier (Gemini 2K comes back as 4K) and FLUX 3
 * rejects it, so sizing goes out as an aspect ratio and a resolution tier. Values OpenRouter doesn't list are left out.
 */
export const openRouterSizing: OpenAIImageSizing = (request) => {
  const resolution = request.resolution
    ?.toUpperCase()
    .replace(/^0\.5K$/, "512")
    .replace(/^0\.75K$/, "768")
  return {
    aspect_ratio: request.aspect,
    resolution: resolution !== undefined && OPENROUTER_IMAGE_RESOLUTIONS.has(resolution) ? resolution : undefined,
  }
}

/**
 * OpenAI Images as a host that differs from OpenAI serves it: `name` overrides the API name when a provider serves more
 * than one OpenAI Images endpoint, `sizing` replaces the `size` that `aspect` and `resolution` lower to, `imageInput`
 * how input images are sent and `imageField` the multipart field they upload in.
 */
export const variant = <const Name extends string = "openai-images">(input: {
  readonly name?: Name
  readonly sizing?: OpenAIImageSizing
  readonly imageInput?: OpenAIImageInput
  readonly imageField?: OpenAIImageField
}): Api.Media<Name, "image", Request> => {
  const imageInput = input.imageInput ?? "edits"
  return Api.http({
    name: (input.name ?? "openai-images") as Name,
    kind: "image",
    protocol: makeProtocol({
      sizing: input.sizing ?? pixelSize,
      imageInput,
      imageField: input.imageField ?? "image[]",
    }),
    path: ({ request }) => (imageInput !== "references" && isEdit(request) ? EDIT_PATH : PATH),
  })
}

export const OpenAIImages = {
  protocol,
  pixelSize,
  api,
  variant,
} as const
