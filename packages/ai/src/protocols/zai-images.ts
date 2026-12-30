import { Duration, Effect, Schema } from "effect"
import type { HttpClientResponse } from "effect/http"
import { Api } from "../api.js"
import type { Model } from "../model.js"
import { ImageResponse, type ImageRequest } from "../image.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { mergeJsonRecords, type OpenString } from "../schema/index.js"
import { ImageSizing } from "./utils/image-sizing.js"

const route = MediaProtocol.identity({ id: "zai-images", name: "Z.ai Images", provider: "zai" })
export const DEFAULT_BASE_URL = "https://api.z.ai/api/paas/v4"
export const PATH = "/images/generations"
const OUTPUT_RETENTION = Duration.days(30)

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/** Provider-native options. Common `aspect` and `resolution` lower to `size`. */
export type ZAIImageOptions = {
  /** Exact `WIDTHxHEIGHT`; it wins over `aspect` and `resolution`. */
  readonly size?: string
  readonly quality?: OpenString<"hd" | "standard">
  readonly userID?: string
} & Record<string, unknown>

export type Request = ImageRequest<Model<"image", ZAIImageOptions>>

// ---------------------------------------------------------------------------
// 2. Response schema
// ---------------------------------------------------------------------------

const ZAIImageResponse = Schema.Struct({
  created: Schema.optional(Schema.Int),
  id: Schema.optional(Schema.String),
  request_id: Schema.optional(Schema.String),
  data: Schema.Array(Schema.Struct({ url: Schema.String })),
  content_filter: Schema.optional(
    Schema.Array(
      Schema.Struct({
        role: Schema.optional(Schema.String),
        level: Schema.optional(Schema.Number),
      }),
    ),
  ),
})

// ---------------------------------------------------------------------------
// 5. Request body construction
// ---------------------------------------------------------------------------

const nativeOptions = (options: ZAIImageOptions | undefined) => {
  if (!options) return undefined
  const { userID, ...native } = options
  return { user_id: userID, ...native }
}

/** GLM-Image takes 1024–2048 px edges in steps of 32; CogView takes 512–2048 px in steps of 16. */
const limits = (model: string) =>
  model.startsWith("glm-image")
    ? { multiple: 32, minEdge: 1024, maxEdge: 2048, maxPixels: 2 ** 22 }
    : { multiple: 16, minEdge: 512, maxEdge: 2048, maxPixels: 2 ** 21 }

const fromRequest = Effect.fn("ZAIImages.fromRequest")(function* (request: Request) {
  // Z.ai has no n on the wire and returns one image, so n=1 asks for exactly what the route already does.
  if (request.n !== undefined && request.n !== 1)
    return yield* route.unsupported(
      "media.n",
      `${route.name} returns one image per request; call it once per image instead of n=${request.n}`,
    )
  const size = yield* ImageSizing.exact(route, request, limits(request.model.id))
  return MediaProtocol.json(
    mergeJsonRecords(
      {
        model: request.model.id,
        prompt: request.prompt,
        size: size === undefined ? undefined : `${size.width}x${size.height}`,
      },
      nativeOptions(request.native),
      request.http?.body,
    ) ?? {},
  )
})

// ---------------------------------------------------------------------------
// 6. Response decoding
// ---------------------------------------------------------------------------

const decodeDocument = route.decodeJson(ZAIImageResponse)

const decodeResponse = Effect.fn("ZAIImages.decodeResponse")(function* (
  response: HttpClientResponse.HttpClientResponse,
) {
  const output = yield* decodeDocument(response)
  const decoded = output.value
  if (decoded.data.length === 0) return yield* output.invalid(`${route.name} returned no images`)
  return new ImageResponse({
    // Z.ai returns only URLs and no content type; the media type resolves when the asset is materialized.
    images: yield* Effect.forEach(decoded.data, (item) => MediaProtocol.expiringUrl(item.url, OUTPUT_RETENTION)),
    native: {
      zai: {
        created: decoded.created,
        id: decoded.id,
        requestID: decoded.request_id,
        contentFilter: decoded.content_filter,
      },
    },
  })
})

// ---------------------------------------------------------------------------
// 7. Protocol and route
// ---------------------------------------------------------------------------

export const protocol = MediaProtocol.inline<Request, ImageResponse>(route, {
  unsupported: ["images"],
  body: { from: fromRequest },
  response: { decode: decodeResponse },
})

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "zai-images",
  kind: "image",
  protocol,
  path: PATH,
})

export const ZAIImages = {
  protocol,
  api,
} as const
