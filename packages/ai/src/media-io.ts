export * as MediaIO from "./media-io.js"

import { Effect, FileSystem, Option, Stream } from "effect"
import { Base64 } from "effect/encoding"
import { FetchHttpClient, HttpClientRequest } from "effect/http"
import { Media } from "./media.js"
import { stateOf, type AssetState } from "./media-state.js"
import { RequestExecutor } from "./route/executor.js"
import { AIError } from "./schema/errors.js"
import { fileMediaType } from "./utils/media-type.js"

// What `ai` reads and writes assets with, in both APIs: an asset is plain data, so its payload is read here.

/** Decoded payload; downloads `url` sources through the `HttpClient` in context and caches the result. */
export const bytes = (asset: Media.Asset): Effect.Effect<Uint8Array, AIError, RequestExecutor.Http> =>
  Effect.suspend(() => {
    const source = asset.source
    if (source.type === "bytes") return Effect.succeed(source.data)
    const state = stateOf(asset)
    if (state.bytes !== undefined) return Effect.succeed(state.bytes)
    if (source.type === "ref")
      return Effect.fail(invalid(`Cannot materialize provider ref ${source.provider}:${source.id}`))
    const decoded =
      source.type === "base64"
        ? Effect.fromResult(Base64.decode(source.data)).pipe(
            Effect.mapError((cause) => invalid(`Media asset contains invalid base64 data`, cause)),
          )
        : download(source.url, state).pipe(Effect.flatMap(RequestExecutor.responseBytes))
    return decoded.pipe(Effect.tap((data) => Effect.sync(() => (state.bytes = data))))
  })

export const base64 = (asset: Media.Asset): Effect.Effect<string, AIError, RequestExecutor.Http> =>
  Effect.suspend(() => {
    const source = asset.source
    if (source.type === "base64") return Effect.succeed(source.data)
    const state = stateOf(asset)
    if (state.base64 !== undefined) return Effect.succeed(state.base64)
    return bytes(asset).pipe(Effect.map((data) => (state.base64 = Base64.encode(data))))
  })

/** The asset as a `data:<mediaType>;base64,` URL. */
export const dataUrl = (asset: Media.Asset) =>
  base64(asset).pipe(Effect.map((data) => `data:${asset.mediaType};base64,${data}`))

/** The payload as a byte stream; `url` sources stream from the network without being buffered or cached. */
export const chunks = (asset: Media.Asset): Stream.Stream<Uint8Array, AIError, RequestExecutor.Http> => {
  const source = asset.source
  const state = stateOf(asset)
  if (source.type !== "url" || state.bytes !== undefined) return Stream.fromEffect(bytes(asset))
  return Stream.unwrap(download(source.url, state).pipe(Effect.map(RequestExecutor.responseStream)))
}

/** Pull `url` sources into owned bytes before the URL expires. Inline sources return themselves. */
export const materialize = (asset: Media.Asset): Effect.Effect<Media.Asset, AIError, RequestExecutor.Http> => {
  if (asset.source.type === "bytes" || asset.source.type === "base64") return Effect.succeed(asset)
  return bytes(asset).pipe(
    Effect.map((data) => Media.bytes(data, asset.source.mediaType, { info: asset.info, native: asset.native })),
  )
}

/** Read a file through `FileSystem` and sniff its media type from magic bytes, then the extension. */
export const file = (
  path: string,
  options?: Media.AssetOptions,
): Effect.Effect<Media.Asset, AIError, FileSystem.FileSystem> =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem
    const data = yield* fs
      .readFile(path)
      .pipe(Effect.mapError((cause) => invalid(`Failed to read media file ${path}`, cause)))
    return Media.bytes(data, fileMediaType(data, path), options)
  })

/**
 * Stream an asset's bytes into a file through `FileSystem` without buffering `url` downloads. The bytes go to a temporary
 * file next to `path` that replaces it only once the download finished, so a failed download leaves an existing file as
 * it was.
 */
export const write = (
  asset: Media.Asset,
  path: string,
): Effect.Effect<void, AIError, FileSystem.FileSystem | RequestExecutor.Http> =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem
    const temporary = `${path}.${crypto.randomUUID()}.tmp`
    yield* chunks(asset).pipe(
      Stream.run(fs.sink(temporary)),
      Effect.andThen(fs.rename(temporary, path)),
      Effect.onError(() => fs.remove(temporary).pipe(Effect.ignore)),
      Effect.mapError((cause) =>
        cause instanceof AIError ? cause : invalid(`Failed to write media file ${path}`, cause),
      ),
    )
  })

const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308])
const MAX_REDIRECTS = 20

const originOf = (url: string) => (URL.canParse(url) ? new URL(url).origin : undefined)

/**
 * Browsers answer `redirect: "manual"` with an opaque response (status 0, no `Location`) that can't be followed. Fail it
 * here, where the raw response arrives, rather than let it pass as an empty download.
 */
const rejectOpaqueRedirect: RequestExecutor.HttpMiddleware = (request, next) =>
  next(request).pipe(
    Effect.flatMap((response) =>
      response.status === 0
        ? Effect.fail(
            invalid("Media asset download was redirected, and the redirect can't be followed in this runtime"),
          )
        : Effect.succeed(response),
    ),
  )

/**
 * Follows redirects itself rather than letting `fetch` do it: `fetch` drops only `Authorization` on a cross-origin hop,
 * so a key header such as `x-goog-api-key` would reach whatever host the redirect names. The asset's headers and
 * middleware go only to hops on the origin of its own URL; any other hop is sent without them.
 */
const download = Effect.fn("Media.download")(function* (url: string, state: AssetState) {
  const executor = yield* RequestExecutor.current
  const init = Option.getOrElse(yield* Effect.serviceOption(FetchHttpClient.RequestInit), () => ({}))
  const origin = originOf(url)
  let current = url
  for (let redirects = 0; ; redirects++) {
    const trusted = origin !== undefined && originOf(current) === origin
    const response = yield* executor
      .execute(
        HttpClientRequest.get(current).pipe(HttpClientRequest.setHeaders(trusted ? (state.headers ?? {}) : {})),
        rejectOpaqueRedirect,
      )
      .pipe(
        Effect.provideService(RequestExecutor.CurrentMiddleware, trusted ? state.middleware : undefined),
        Effect.provideService(FetchHttpClient.RequestInit, { ...init, redirect: "manual" }),
      )
    const location = response.headers.location
    if (!REDIRECT_STATUSES.has(response.status) || location === undefined) return response
    if (redirects === MAX_REDIRECTS) return yield* invalid("Too many redirects downloading a media asset")
    if (!URL.canParse(location, current)) return yield* invalid("Invalid redirect location downloading a media asset")
    yield* response.text.pipe(Effect.ignore)
    current = new URL(location, current).href
  }
})

const invalid = (message: string, cause?: unknown) =>
  new AIError({ reason: new AIError.InvalidRequest({ message, cause }) })
