import { BlobStore } from "@opencode/core/blob-store"
import { Session } from "@opencode/core/session"
import {
  BlobNotFoundError,
  ConflictError,
  InvalidCursorError,
  InvalidRequestError,
  ServiceUnavailableError,
} from "@opencode/protocol/errors"
import type { CreateQuery, ListQuery, UpdatePayload } from "@opencode/protocol/groups/blob"
import { Effect } from "effect"
import { type HttpServerRequest, HttpServerResponse } from "effect/http"
import { ContentHeaders } from "../content-headers"
import { Immutable } from "../immutable"
import { missingSession } from "./session-error"

/** `blob.*` in the `server.experimental` group. */
export const makeBlob = Effect.gen(function* () {
  const blobs = yield* BlobStore.Service
  const sessions = yield* Session.Service
  const missing = (error: BlobStore.NotFoundError) =>
    new BlobNotFoundError({ blobID: error.id, message: error.message })

  return {
    list: Effect.fn("BlobHandler.list")(function* (query: ListQuery) {
      return yield* blobs
        .list(query)
        .pipe(Effect.mapError((error) => new InvalidCursorError({ message: error.message })))
    }),
    create: Effect.fn("BlobHandler.create")(function* (
      query: CreateQuery,
      request: HttpServerRequest.HttpServerRequest,
    ) {
      // Checked only here: a deleted session's blobs are kept and still listed by its ID.
      if (query.sessionID !== undefined)
        yield* sessions.get(query.sessionID).pipe(Effect.catchTag("Session.NotFoundError", missingSession))
      const info = yield* blobs.write(request.stream, { ...query, mime: request.headers["content-type"] }).pipe(
        Effect.mapError((error) =>
          error instanceof BlobStore.UnavailableError
            ? new ServiceUnavailableError({ message: error.message, service: "blob" })
            : // The body broke off before it ended, which is the client's doing; no blob was stored.
              new InvalidRequestError({ message: "The upload ended before its body was complete" }),
        ),
      )
      return HttpServerResponse.jsonUnsafe({ data: info })
    }),
    get: Effect.fn("BlobHandler.get")(function* (id: BlobStore.ID) {
      return { data: yield* blobs.get(id).pipe(Effect.mapError(missing)) }
    }),
    content: Effect.fn("BlobHandler.content")(function* (
      id: BlobStore.ID,
      request: HttpServerRequest.HttpServerRequest,
    ) {
      const blob = yield* blobs.get(id).pipe(Effect.mapError(missing))
      const { "content-type": contentType, ...headers } = ContentHeaders.download({ mime: blob.mime })
      return yield* Immutable.respond(request, {
        // The ID names one immutable sequence of bytes.
        etag: `"${id}"`,
        bytes: blob.bytes,
        contentType,
        headers,
        content: (range) => blobs.content(id, range).pipe(Effect.mapError(missing)),
      })
    }),
    update: Effect.fn("BlobHandler.update")(function* (id: BlobStore.ID, payload: UpdatePayload) {
      if (
        payload.metadata !== undefined &&
        new TextEncoder().encode(JSON.stringify(payload.metadata)).length > BlobStore.METADATA_LIMIT
      )
        return yield* new InvalidRequestError({
          message: `metadata must be at most ${BlobStore.METADATA_LIMIT} bytes as JSON`,
          field: "metadata",
        })
      return { data: yield* blobs.update(id, payload).pipe(Effect.mapError(missing)) }
    }),
    remove: Effect.fn("BlobHandler.remove")(function* (id: BlobStore.ID) {
      yield* blobs
        .remove(id)
        .pipe(
          Effect.mapError((error) =>
            error instanceof BlobStore.InUseError
              ? new ConflictError({ message: error.message, resource: error.id })
              : missing(error),
          ),
        )
    }),
  }
})
