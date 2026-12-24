import { Schema } from "effect"
import { HttpApiEndpoint, HttpApiSchema, OpenApi } from "effect/http-api"
import {
  FileNotFoundError,
  InvalidRequestError,
  MediaVariantUnavailableError,
  ServiceUnavailableError,
} from "../errors.js"

export const MediaHash = Schema.String.check(Schema.isPattern(/^[0-9a-f]{64}$/u)).annotate({
  identifier: "MediaHash",
})

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const MediaGetEndpoint = HttpApiEndpoint.get("media.get", "/api/experimental/media/:hash", {
  params: { hash: MediaHash },
  success: Schema.Uint8Array.pipe(HttpApiSchema.asUint8Array()),
  error: [FileNotFoundError, InvalidRequestError],
}).annotateMerge(
  OpenApi.annotations({
    identifier: "experimental.media.get",
    summary: "Read media blob",
    description:
      "Read a content-addressed media blob by SHA-256 hash with immutable Cache-Control, ETag, 304 Not Modified, and single byte Range support. Only blobs a stored message or inbox item still references are served. Experimental: may change without compatibility guarantees.",
    // The route shares the `server.experimental` group with the persistent PTY prototype; tag it on its own.
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  }),
)

/** Named by their largest width in pixels, as in `srcset`. */
export const MediaVariant = Schema.Literals(["320w", "640w", "1280w"]).annotate({ identifier: "MediaVariant" })

/** A path rather than a query, which older servers would ignore and answer with the original. */
export const MediaVariantEndpoint = HttpApiEndpoint.get("media.variant", "/api/experimental/media/:hash/:variant", {
  params: { hash: MediaHash, variant: MediaVariant },
  success: Schema.Uint8Array.pipe(HttpApiSchema.asUint8Array()),
  error: [FileNotFoundError, InvalidRequestError, MediaVariantUnavailableError, ServiceUnavailableError],
}).annotateMerge(
  OpenApi.annotations({
    identifier: "experimental.media.variant",
    summary: "Read image variant",
    description:
      "Read a smaller WebP variant of a stored image, upright, without metadata, and in its original proportions: 320w is at most 320x1280 pixels and 16 KiB, 640w 640x2560 and 64 KiB, 1280w 1280x5120 and 192 KiB. An animated GIF gives its first frame; an animated WebP has no variant. Returns 422 with a reason when there is no variant, such as when the original is smaller, and 503 with Retry-After when too many are being made. Serves the same blobs as media.get. Behind the media_blob flag, read from the server's global configuration rather than a project's; 503 without Retry-After while it is off. Experimental: may change without compatibility guarantees.",
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  }),
)
