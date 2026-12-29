import { Effect, Schema } from "effect"
import type { HttpClientResponse } from "effect/http"
import { Api } from "../api.js"
import type { Model } from "../model.js"
import { ImageResponse, type ImageRequest } from "../image.js"
import { Media } from "../media.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { mergeJsonRecords, type OpenString } from "../schema/index.js"
import { JsonObject, ProviderShared, lenient, optionalNull } from "./shared.js"
import { ImageSizing } from "./utils/image-sizing.js"
import { MediaInput } from "./utils/media-input.js"

const route = MediaProtocol.identity({ id: "xai-images", name: "xAI Images", provider: "xai" })
export const DEFAULT_BASE_URL = "https://api.x.ai/v1"
export const PATH = "/images/generations"
export const EDIT_PATH = "/images/edits"

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/** Provider-native options. Common fields (`n`, `aspect`, `resolution`, `images`) live on the request. */
export type XAIImageOptions = {
  /** Defaults to `b64_json`; `url` returns a short-lived hosted URL instead. */
  readonly responseFormat?: OpenString<"url" | "b64_json">
  readonly response_format?: OpenString<"url" | "b64_json">
} & Record<string, unknown>

export type Request = ImageRequest<Model<"image", XAIImageOptions>>

// ---------------------------------------------------------------------------
// 2. Response schema
// ---------------------------------------------------------------------------

const XAIImageResponse = Schema.Struct({
  data: Schema.Array(
    Schema.Struct({
      b64_json: optionalNull(Schema.String),
      url: optionalNull(Schema.String),
      revised_prompt: optionalNull(Schema.String),
      mime_type: optionalNull(Schema.String),
      respect_moderation: optionalNull(Schema.Boolean),
    }),
  ),
  usage: lenient(JsonObject),
})

// ---------------------------------------------------------------------------
// 5. Request body construction
// ---------------------------------------------------------------------------

const nativeOptions = (options: XAIImageOptions | undefined) => {
  const { responseFormat, ...native } = options ?? {}
  return { response_format: responseFormat ?? "b64_json", ...native }
}

/** xAI renders `1k` or `2k`; other tiers use the nearest one. */
export const resolution = (request: { readonly resolution?: string }) => {
  if (request.resolution === undefined) return undefined
  return (ImageSizing.tier(request.resolution) ?? 1) < 1.5 ? "1k" : "2k"
}

const isEdit = (request: Request) => (request.images?.length ?? 0) > 0

const reference = (asset: Media.Asset) =>
  ProviderShared.mediaReference(asset, route.provider, route.name).pipe(
    Effect.map((item) =>
      item.type === "ref" ? { file_id: item.value } : { url: item.value, type: "image_url" as const },
    ),
  )

const fromRequest = Effect.fn("XAIImages.fromRequest")(function* (request: Request) {
  const references = yield* Effect.forEach(request.images ?? [], reference)
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        prompt: request.prompt,
        // xAI takes one edit source as `image` and several as `images`.
        image: references.length === 1 ? references[0] : undefined,
        images: references.length > 1 ? references : undefined,
        n: request.n,
        aspect_ratio: request.aspect,
        resolution: resolution(request),
      },
      nativeOptions(request.native),
      request.http?.body,
    ) ?? {},
  )
})

// ---------------------------------------------------------------------------
// 6. Response decoding
// ---------------------------------------------------------------------------

const decodeDocument = route.decodeJson(XAIImageResponse)

const list = (items: ReadonlyArray<number>) =>
  items.length === 1 ? String(items[0]) : `${items.slice(0, -1).join(", ")} and ${items.at(-1)}`

const decodeResponse = Effect.fn("XAIImages.decodeResponse")(function* (
  response: HttpClientResponse.HttpClientResponse,
) {
  const output = yield* decodeDocument(response)
  const decoded = output.value
  // xAI marks an image it withheld for moderation with `respect_moderation: false`. The rest of the batch is returned,
  // with a warning naming the withheld ones.
  const withheld = decoded.data.flatMap((item, index) => (item.respect_moderation === false ? [index + 1] : []))
  if (decoded.data.length > 0 && withheld.length === decoded.data.length)
    return yield* output.contentPolicy(`${route.name} withheld every image for content moderation`)
  const delivered = decoded.data.flatMap((item, index) => (item.respect_moderation === false ? [] : [{ item, index }]))
  const images = yield* Effect.forEach(delivered, ({ item, index }) =>
    MediaInput.imageOutput(output.invalid, `${route.name} result ${index}`, item, item.mime_type ?? undefined, {
      native:
        item.revised_prompt === undefined || item.revised_prompt === null
          ? undefined
          : { xai: { revisedPrompt: item.revised_prompt } },
    }),
  )
  if (images.length === 0) return yield* output.invalid(`${route.name} returned no images`)
  // xAI reports a USD cost (`cost_in_usd_ticks`) rather than tokens or seconds; the raw record stays in provider
  // metadata.
  return new ImageResponse({
    images,
    usage: ProviderShared.xaiUsage(decoded.usage),
    native: decoded.usage === undefined ? undefined : { xai: { usage: decoded.usage } },
    warnings:
      withheld.length === 0
        ? undefined
        : [
            `${withheld.length === 1 ? "Image" : "Images"} ${list(withheld)} of ${decoded.data.length} ${withheld.length === 1 ? "was" : "were"} withheld by xAI moderation`,
          ],
  })
})

// ---------------------------------------------------------------------------
// 7. Protocol and route
// ---------------------------------------------------------------------------

export const protocol = MediaProtocol.inline<Request, ImageResponse>(route, {
  body: { from: fromRequest },
  response: { decode: decodeResponse },
})

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "xai-images",
  kind: "image",
  protocol,
  path: ({ request }) => (isEdit(request) ? EDIT_PATH : PATH),
})

export const XAIImages = {
  protocol,
  resolution,
  api,
} as const
