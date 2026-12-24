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
import { Effect, Stream } from "effect"
import { type HttpServerRequest, HttpServerResponse } from "effect/http"
import { ContentHeaders } from "../content-headers"
import { ByteRange } from "../range"
import { missingSession } from "./session-error"

/**
 * Serves bytes that never change for a given ETag: conditional requests, ranges and HEAD.
 * Shared by file-backed blobs and the session assets stored in the database.
 */
export const serveImmutableContent = Effect.fnUntraced(function* <E>(
  request: HttpServerRequest.HttpServerRequest,
  input: {
    readonly etag: string
    readonly mime: string
    readonly size: number
    readonly name?: string
    readonly immutable?: boolean
    readonly open: (range: {
      readonly offset: number
      readonly length: number
    }) => Effect.Effect<Stream.Stream<Uint8Array>, E>
  },
) {
  const immutable = input.immutable !== false
  const etag = immutable ? input.etag : input.etag.startsWith("W/") ? input.etag : `W/${input.etag}`
  const headers = {
    ...ContentHeaders.download({ path: input.name, mime: input.mime }),
    "cache-control": immutable
      ? "private, max-age=31536000, immutable"
      : "private, no-cache, no-transform",
    etag,
    "accept-ranges": "bytes",
  }
  if (
    request.headers["if-none-match"]
      ?.split(",")
      .some((tag) => tag.trim() === "*" || tag.trim().replace(/^w\//i, "") === etag.replace(/^w\//i, ""))
  )
    return HttpServerResponse.empty({ status: 304, headers })
  // Only GET takes a range, so HEAD keeps its 200 with the full content-length.
  const rangeHeader = request.method === "GET" ? request.headers["range"] : undefined
  // If-Range takes only a strong match (RFC 9110 13.1.5); anything else serves the whole body.
  const ifRange = request.headers["if-range"]
  const range =
    ifRange === undefined || (immutable && ifRange.trim() === etag)
      ? ByteRange.parse(rangeHeader, input.size)
      : undefined
  if (range === "unsatisfiable")
    return HttpServerResponse.empty({
      status: 416,
      // The range was refused, so a cached full body must not answer this response; same as `serveFile`.
      headers: { ...headers, "cache-control": "private, no-store", "content-range": `bytes */${input.size}` },
    })
  const offset = range?.start ?? 0
  const length = range === undefined ? input.size : range.end - range.start + 1
  const body = length === 0 ? Stream.empty : yield* input.open({ offset, length })
  return HttpServerResponse.stream(body, {
    status: range === undefined ? 200 : 206,
    contentType: headers["content-type"],
    contentLength: length,
    headers:
      range === undefined
        ? headers
        : { ...headers, "content-range": `bytes ${range.start}-${range.end}/${input.size}` },
  })
})

/** Serves a stored blob; its ID names one immutable sequence of bytes. */
export const serveBlobContent = Effect.fnUntraced(function* (
  blobs: BlobStore.Interface,
  id: BlobStore.ID,
  request: HttpServerRequest.HttpServerRequest,
  options?: { readonly name?: string; readonly mime?: string; readonly immutable?: boolean },
) {
  const blob = yield* blobs.get(id)
  return yield* serveImmutableContent(request, {
    etag: `"${id}"`,
    // A store that lost the upload's type keeps the caller's, which the asset recorded when it was created.
    mime: blob.mime === "application/octet-stream" && options?.mime ? options.mime : blob.mime,
    size: blob.bytes,
    name: options?.name,
    immutable: options?.immutable,
    open: (range) => blobs.content(id, range),
  })
})

/** Serves bytes already in memory under a caller-owned ETag. */
export function serveImmutableBytes(
  request: HttpServerRequest.HttpServerRequest,
  input: {
    readonly etag: string
    readonly mime: string
    readonly bytes: Uint8Array
    readonly name?: string
    readonly immutable?: boolean
  },
) {
  return serveImmutableContent(request, {
    etag: input.etag,
    mime: input.mime,
    size: input.bytes.byteLength,
    name: input.name,
    immutable: input.immutable,
    open: (range) => Effect.succeed(Stream.succeed(input.bytes.subarray(range.offset, range.offset + range.length))),
  })
}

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
      return yield* serveBlobContent(blobs, id, request).pipe(Effect.mapError(missing))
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
