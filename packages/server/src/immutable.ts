export * as Immutable from "./immutable"

import { Effect, type Stream } from "effect"
import { type HttpServerRequest, HttpServerResponse } from "effect/http"
import { ByteRange } from "./range"

const caching = (etag: string) => ({
  "cache-control": "private, max-age=31536000, immutable",
  etag,
  "accept-ranges": "bytes",
})

const known = (request: HttpServerRequest.HttpServerRequest) =>
  request.headers["if-none-match"]?.split(",").map((tag) => tag.trim().replace(/^w\//i, "")) ?? []

/** Whether `If-None-Match` names this very ETag. `*` matches only once there is something to serve. */
export const names = (request: HttpServerRequest.HttpServerRequest, etag: string) => known(request).includes(etag)

export const notModified = (etag: string, headers: Readonly<Record<string, string>>) =>
  HttpServerResponse.empty({ status: 304, headers: { ...headers, ...caching(etag) } })

/** Serves bytes that never change under their ETag, with `If-None-Match` and single `Range` support. */
export const respond = Effect.fnUntraced(function* <E, R>(
  request: HttpServerRequest.HttpServerRequest,
  input: {
    readonly etag: string
    readonly bytes: number
    readonly contentType: string
    readonly headers: Readonly<Record<string, string>>
    readonly content: (range: {
      readonly offset: number
      readonly length: number
    }) => Effect.Effect<Stream.Stream<Uint8Array>, E, R>
  },
) {
  const { etag, bytes, contentType } = input
  if (names(request, etag) || known(request).includes("*")) return notModified(etag, input.headers)
  const headers = { ...input.headers, ...caching(etag) }
  // If-Range takes only a strong match (RFC 9110 13.1.5); anything else serves the whole body.
  const ifRange = request.headers["if-range"]
  const range =
    ifRange === undefined || ifRange.trim() === etag ? ByteRange.parse(request.headers["range"], bytes) : undefined
  if (range === "unsatisfiable")
    return HttpServerResponse.empty({ status: 416, headers: { ...headers, "content-range": `bytes */${bytes}` } })
  const offset = range?.start ?? 0
  const length = range === undefined ? bytes : range.end - range.start + 1
  return HttpServerResponse.stream(yield* input.content({ offset, length }), {
    status: range === undefined ? 200 : 206,
    contentType,
    contentLength: length,
    headers:
      range === undefined ? headers : { ...headers, "content-range": `bytes ${range.start}-${range.end}/${bytes}` },
  })
})
