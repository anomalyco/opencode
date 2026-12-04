import { Schema } from "effect"
import { HttpApiEndpoint, HttpApiSchema, OpenApi } from "effect/http-api"
import { FileNotFoundError, ForbiddenError, InvalidRequestError } from "../errors.js"

/** Query parameter carrying a stateless media read ticket. */
export const MEDIA_TICKET_QUERY = "ticket"
/** Header the caller must send to mint a ticket; a custom header keeps a cross-origin page from minting one with a simple form post. */
export const MEDIA_TICKET_HEADER = "x-opencode-ticket"
export const MEDIA_TICKET_HEADER_VALUE = "1"
export const MEDIA_TICKET_PATH = "/api/experimental/media/ticket"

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
      "Read a content-addressed media blob by SHA-256 hash with immutable Cache-Control, ETag, and 304 Not Modified support. Only blobs a stored message or inbox item still references are served. Experimental: may change without compatibility guarantees.",
    // The route shares the `server.experimental` group with the persistent PTY prototype; tag it on its own.
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  }),
)

export const MediaTicketPayload = Schema.Struct({
  url: Schema.String.annotate({
    description:
      "Relative API path and query for one media read route (/api/fs/read/*?location[directory]=..., /api/experimental/blob/:id/content, or /api/experimental/media/:hash).",
  }),
}).annotate({ identifier: "Media.TicketPayload" })
export type MediaTicketPayload = typeof MediaTicketPayload.Type

export const MediaTicketResponse = Schema.Struct({
  data: Schema.Struct({
    ticket: Schema.optionalKey(Schema.String),
    expiresAt: Schema.optionalKey(Schema.Int),
  }),
}).annotate({ identifier: "Media.TicketResponse" })
export type MediaTicketResponse = typeof MediaTicketResponse.Type

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const MediaTicketEndpoint = HttpApiEndpoint.post("media.ticket", MEDIA_TICKET_PATH, {
  headers: Schema.Struct({
    [MEDIA_TICKET_HEADER]: Schema.optional(Schema.String).annotateKey({
      description: `Must be ${MEDIA_TICKET_HEADER_VALUE}; requests without it are refused.`,
    }),
  }),
  payload: MediaTicketPayload,
  success: MediaTicketResponse,
  error: [ForbiddenError, InvalidRequestError],
}).annotateMerge(
  OpenApi.annotations({
    identifier: "experimental.media.ticket",
    summary: "Create media read ticket",
    description:
      "Issue a short-lived, stateless ticket for one media read URL, so a browser media element can fetch it without credentials. Send the x-opencode-ticket: 1 header from the server's own origin. The ticket covers the exact route and arguments, expires after one hour, and stops working when the server password changes. Create a new one for each read. Experimental: may change without compatibility guarantees.",
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  }),
)

export const MediaEndpoints = [MediaGetEndpoint, MediaTicketEndpoint] as const
