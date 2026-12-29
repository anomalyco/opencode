import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import type { Model } from "../model.js"
import { ImageResponse, type ImageRequest } from "../image.js"
import type { Media } from "../media.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { mergeJsonRecords, type OpenString, type ProviderID } from "../schema/index.js"
import { isRecord } from "../utils/record.js"
import { GoogleInteractions } from "./google-interactions.js"
import { ProviderShared } from "./shared.js"
import { InteractionsJob } from "./utils/interactions-job.js"
import { MediaInput } from "./utils/media-input.js"

const route = MediaProtocol.identity({
  id: "google-interactions-images",
  name: "Google Interactions Images",
  provider: "google",
})
export const DEFAULT_BASE_URL = GoogleInteractions.DEFAULT_BASE_URL
export const PATH = "/interactions"

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/** Per-image annotation on an Interactions `image` input item (for example binary mask editing). */
export type GoogleInteractionsImageAnnotation = {
  readonly type: OpenString<"image_metadata">
  readonly reference_type?: OpenString<"base_image" | "mask">
} & Record<string, unknown>

/** `response_format` entry for image output on the Interactions API. */
export type GoogleInteractionsImageResponseFormat = {
  readonly type?: "image"
  readonly mime_type?: OpenString<"image/png" | "image/jpeg">
  readonly background?: OpenString<"auto" | "transparent" | "opaque">
  readonly delivery?: OpenString<"inline" | "uri">
  readonly aspect_ratio?: Media.AspectRatio
  readonly image_size?: OpenString<"512" | "1K" | "2K" | "4K" | "8K">
  readonly gcs_uri?: string
} & Record<string, unknown>

/**
 * Provider-native Interactions fields, merged into the top-level Interactions body. Common fields (`aspect`,
 * `resolution`, `images`) live on the request. Pass `mask` to tag `images[0]` as `base_image` and append the binary
 * PNG mask as `mask`, or supply `imageAnnotations` for per-input annotations. Chain stateful multi-turn edits with
 * `previous_interaction_id` and `store: true` (the default).
 */
export type GoogleInteractionsImageOptions = {
  /** Binary PNG inpainting mask for `images[0]` (or whichever input `imageAnnotations` marks as `base_image`). */
  readonly mask?: Media.Asset
  /** Per-input annotations parallel to `request.images`. */
  readonly imageAnnotations?: ReadonlyArray<ReadonlyArray<GoogleInteractionsImageAnnotation> | undefined>
  readonly previous_interaction_id?: string
  readonly store?: boolean
  readonly background?: boolean
  readonly system_instruction?: string
  readonly response_format?:
    | GoogleInteractionsImageResponseFormat
    | ReadonlyArray<GoogleInteractionsImageResponseFormat | ({ readonly type: string } & Record<string, unknown>)>
  readonly generation_config?: {
    readonly thinking_level?: OpenString<"minimal" | "low" | "medium" | "high" | "xhigh">
    readonly thinking_summaries?: OpenString<"auto" | "none">
    readonly seed?: number
    readonly image_config?: {
      readonly image_size?: string
      readonly task?: OpenString<"upscale" | "svg_layering">
      readonly person_generation?: OpenString<"allow_all" | "allow_adult" | "allow_none">
      readonly prominent_people?: OpenString<"allow" | "block">
    } & Record<string, unknown>
  } & Record<string, unknown>
  readonly service_tier?: OpenString<"flex" | "standard" | "priority">
  readonly webhook_config?: {
    readonly uris?: ReadonlyArray<string>
    readonly user_metadata?: Record<string, unknown>
  }
} & Record<string, unknown>

export type Request = ImageRequest<Model<"image", GoogleInteractionsImageOptions>>

// ---------------------------------------------------------------------------
// 2. Token and response schemas
// ---------------------------------------------------------------------------

/** The provider's interaction ID; it is all a later status, result or cancel call needs. */
export const Token = Schema.String
export type Token = Schema.Schema.Type<typeof Token>

const interaction = InteractionsJob.make(route, PATH)

// ---------------------------------------------------------------------------
// 5. Request body construction
// ---------------------------------------------------------------------------

const mediaContent = Effect.fnUntraced(function* (asset: Media.Asset, provider: ProviderID) {
  const uri = MediaInput.refID(asset, provider)
  if (uri !== undefined) return { type: "image" as const, uri, mime_type: asset.mediaType }
  return yield* GoogleInteractions.mediaContent(asset)
})

const buildResponseFormat = (request: Request, nativeFormat: GoogleInteractionsImageOptions["response_format"]) => {
  // Google names the half tier `512` and rejects `0.5K`.
  const imageSize = request.resolution?.toUpperCase() === "0.5K" ? "512" : request.resolution?.toUpperCase()
  const base = { type: "image", aspect_ratio: request.aspect, image_size: imageSize }
  if (Array.isArray(nativeFormat))
    return nativeFormat.map((entry) =>
      isRecord(entry) && entry.type === "image" ? (mergeJsonRecords(base, entry) ?? base) : entry,
    )
  return mergeJsonRecords(base, isRecord(nativeFormat) ? nativeFormat : undefined) ?? { type: "image" }
}

const buildMediaInputs = Effect.fnUntraced(function* (
  request: Request,
  mask: Media.Asset | undefined,
  annotations: GoogleInteractionsImageOptions["imageAnnotations"],
) {
  const images = request.images ?? []
  if (mask !== undefined && images.length === 0)
    return yield* ProviderShared.invalidRequest("A Google Interactions image mask requires at least one input image")
  const hasBaseTag = (annotations ?? []).some((list) =>
    (list ?? []).some((item) => item.reference_type === "base_image"),
  )
  const items = yield* Effect.forEach(images, (image, index) =>
    mediaContent(image, request.model.provider).pipe(
      Effect.map((content) => {
        const extra = annotations?.[index] ?? []
        const tagged =
          mask !== undefined && !hasBaseTag && index === 0
            ? [{ type: "image_metadata", reference_type: "base_image" }, ...extra]
            : extra
        return tagged.length === 0 ? content : { ...content, annotations: tagged }
      }),
    ),
  )
  if (mask === undefined) return items
  const maskContent = yield* mediaContent(mask, request.model.provider)
  return [...items, { ...maskContent, annotations: [{ type: "image_metadata", reference_type: "mask" }] }]
})

const fromRequest = Effect.fn("GoogleInteractionsImages.fromRequest")(function* (request: Request) {
  if (request.n !== undefined && request.n > 1)
    return yield* route.unsupported(
      "media.n",
      `${route.name} generates one image per request; call it once per image instead of n=${request.n}`,
    )
  const { mask, imageAnnotations, response_format: nativeFormat, ...native } = request.native ?? {}
  const media = yield* buildMediaInputs(request, mask, imageAnnotations)
  // Task modes such as `upscale` reject text parts with HTTP 400, so an empty prompt sends no text block.
  const input = [...media, ...(request.prompt === "" ? [] : [{ type: "text", text: request.prompt }])]
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        input: input.length === 0 ? undefined : input,
        // Background execution returns headers immediately and avoids the 300s HTTP headers timeout on 4K/8K or
        // multi-layer generations; `store: true` is required by Google for background interactions and chaining.
        background: true,
        store: true,
        response_format: buildResponseFormat(request, nativeFormat),
      },
      native,
      request.http?.body,
    ) ?? {},
  )
})

// ---------------------------------------------------------------------------
// 6. Response decoding
// ---------------------------------------------------------------------------

const decodeResult = Effect.fn("GoogleInteractionsImages.decodeResult")(function* (
  output: Effect.Success<ReturnType<typeof interaction.decode>>,
  context: MediaProtocol.PollContext<Token>,
) {
  const decoded = output.value
  const { codes, messages } = interaction.reported(output)
  // Only `model_output` steps hold final outputs (in z-order for layer decomposition); `thought` steps are excluded.
  const contents = InteractionsJob.modelOutputs(decoded)
  const images = yield* interaction.decodeAssets(output, contents, "image", context, context.model.provider)
  const text =
    contents
      .flatMap((content) => (content.type === "text" && content.text?.trim() ? [content.text.trim()] : []))
      .join("\n") || undefined
  if (images.length === 0) {
    if (InteractionsJob.blocked(codes))
      return yield* output.contentPolicy(
        `${route.name} withheld its images${messages.length === 0 ? "" : `: ${messages.join("\n")}`}`,
      )
    return yield* output.invalid(
      `${route.name} ${decoded.status} without an image${text === undefined ? "" : `: ${text}`}`,
    )
  }
  const key = MediaProtocol.metadataKey(context.model)
  const usage = decoded.usage ?? undefined
  return new ImageResponse({
    images,
    usage: usage === undefined ? undefined : InteractionsJob.toUsage(usage, key),
    native: {
      [key]: {
        interactionId: decoded.id,
        model: decoded.model ?? undefined,
        status: decoded.status,
        ...(text === undefined ? undefined : { text }),
      },
    },
  })
})

// ---------------------------------------------------------------------------
// 7. Protocol and route
// ---------------------------------------------------------------------------

export const protocol = MediaProtocol.queued<Request, ImageResponse, Token>(route, {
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
  name: "interactions-images",
  kind: "image",
  protocol,
  path: PATH,
})

export const GoogleInteractionsImages = {
  protocol,
  api,
} as const
