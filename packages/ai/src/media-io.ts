export * as MediaIO from "./media-io.js"

import { Effect, FileSystem, Stream } from "effect"
import { Base64 } from "effect/encoding"
import { HttpClientRequest } from "effect/http"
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

const MAX_DOWNLOAD_REDIRECTS = 10
const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308])

/**
 * Downloads `url`, following redirects by hand while the asset has download headers or middleware, so they only reach
 * the origin they were issued for. A hop to any other origin goes out without them and follows redirects as usual.
 */
const download = Effect.fn("Media.download")(function* (url: string, state: AssetState) {
  const executor = yield* RequestExecutor.current
  const origin = URL.parse(url)?.origin
  const hop = (current: string, redirects: number): ReturnType<typeof executor.execute> =>
    Effect.gen(function* () {
      if ((state.headers === undefined && state.middleware === undefined) || URL.parse(current)?.origin !== origin)
        return yield* executor
          .execute(HttpClientRequest.get(current))
          .pipe(Effect.provideService(RequestExecutor.CurrentMiddleware, undefined))
      const response = yield* executor
        .execute(HttpClientRequest.get(current).pipe(HttpClientRequest.setHeaders(state.headers ?? {})))
        .pipe(
          Effect.provideService(RequestExecutor.CurrentMiddleware, state.middleware),
          RequestExecutor.withoutRedirects,
        )
      const location = REDIRECT_STATUSES.has(response.status) ? response.headers["location"] : undefined
      if (location === undefined) return response
      if (redirects === MAX_DOWNLOAD_REDIRECTS)
        return yield* Effect.fail(invalid(`Media download from ${url} exceeded ${MAX_DOWNLOAD_REDIRECTS} redirects`))
      const next = URL.parse(location, current)
      if (next === null)
        return yield* Effect.fail(invalid(`Media download from ${url} redirected to invalid location ${location}`))
      return yield* hop(next.href, redirects + 1)
    })
  return yield* hop(url, 0)
})

const invalid = (message: string, cause?: unknown) =>
  new AIError({ reason: new AIError.InvalidRequest({ message, cause }) })
