import { Photon } from "@opencode/core/image/photon"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Global } from "@opencode/util/global"
import { MediaProbe } from "@opencode/util/media-probe"
import { Context, Deferred, Effect, Exit, Layer, Semaphore, Stream } from "effect"
import { type HttpServerRequest, HttpServerResponse } from "effect/http"
import { spawn } from "node:child_process"
import { createHash, randomUUID } from "node:crypto"
import { accessSync, constants } from "node:fs"
import { mkdir, open, readFile, readdir, rename, stat, unlink, utimes, writeFile } from "node:fs/promises"
import path from "node:path"
import { ContentHeaders } from "../content-headers"

/** The square widths a thumbnail may have; anything else snaps to one of them. */
export const THUMB_BUCKETS = [256, 512] as const
export type ThumbBucket = (typeof THUMB_BUCKETS)[number]
export type ThumbFit = "cover" | "contain"
type ThumbMime = ThumbResult["mime"]

export function snapWidth(width: number | undefined): ThumbBucket {
  return width === undefined || width <= 256 ? 256 : 512
}

export interface ThumbResult {
  readonly bytes: Uint8Array
  readonly mime: "image/jpeg" | "image/png"
}

/** Thumbnails are disposable, so the cache stays well under the size of the assets it describes. */
export const DEFAULT_CACHE_MAX_BYTES = 256 * 1024 * 1024
/** A source image larger than this is not worth decoding for a 512px thumbnail. */
export const MAX_IMAGE_SOURCE_BYTES = 50 * 1024 * 1024
/** A source image that would decode to more than this many pixels is refused before the WASM decoder sees it. */
export const MAX_IMAGE_PIXELS = 64_000_000
/** A streamed video larger than this is not worth buffering for a poster. */
export const MAX_VIDEO_STREAM_BYTES = 256 * 1024 * 1024

/** One file in the cache directory, as a prune sees it. */
type CacheEntry = {
  readonly path: string
  readonly size: number
  readonly mtimeMs: number
}

/** On-disk LRU thumbnail cache with per-key single-flight generation. */
export function makeThumbCache(input: { readonly directory: string; readonly maxBytes?: number }) {
  const maxBytes = input.maxBytes ?? DEFAULT_CACHE_MAX_BYTES
  // A prune scans the whole directory, so it is charged to the writes that fill the cache: every write when the budget
  // is small, once per few megabytes otherwise.
  const pruneEvery = Math.min(maxBytes, 4 * 1024 * 1024)
  const sincePrune = { bytes: 0 }
  const inFlight = new Map<string, Deferred.Deferred<ThumbResult | undefined>>()

  const keyHash = (cacheKey: string) => createHash("sha256").update(cacheKey).digest("hex").slice(0, 32)
  const filePath = (hash: string, mime: ThumbMime) =>
    path.join(input.directory, `${hash}${mime === "image/png" ? ".png" : ".jpg"}`)

  const readEntry = async (entry: string, mime: ThumbMime) => {
    const bytes = await readFile(entry).catch(() => undefined)
    if (bytes === undefined) return undefined
    // LRU is the file's mtime, so a hit refreshes its place in the prune order.
    const now = new Date()
    await utimes(entry, now, now).catch(() => {})
    return { bytes, mime }
  }

  const read = (hash: string) =>
    Effect.tryPromise({
      try: async () => {
        const jpeg = await readEntry(filePath(hash, "image/jpeg"), "image/jpeg")
        if (jpeg !== undefined) return jpeg
        return await readEntry(filePath(hash, "image/png"), "image/png")
      },
      catch: () => undefined,
    }).pipe(Effect.orElseSucceed(() => undefined))

  const write = (hash: string, result: ThumbResult) =>
    Effect.tryPromise({
      try: async () => {
        await mkdir(input.directory, { recursive: true })
        const target = filePath(hash, result.mime)
        const temp = `${target}.${randomUUID()}.tmp`
        await writeFile(temp, result.bytes, { mode: 0o600 })
        await rename(temp, target).catch(async (cause) => {
          await unlink(temp).catch(() => {})
          throw cause
        })
        // A mime change lands under the other extension, which would otherwise keep answering for the same key.
        await unlink(filePath(hash, result.mime === "image/png" ? "image/jpeg" : "image/png")).catch(() => {})
      },
      catch: () => undefined,
    }).pipe(Effect.ignore)

  // Sorted by mtime, oldest first; the cache shrinks to 80% so it does not prune on every write.
  const prune = Effect.tryPromise({
    try: async () => {
      const names = await readdir(input.directory)
      const files = await Promise.all(
        names.map(async (name) => {
          // A temporary file is a write in flight, or what a failed one left behind, which its writer removes.
          if (name.endsWith(".tmp")) return undefined
          const entry = path.join(input.directory, name)
          const info = await stat(entry).catch(() => undefined)
          if (info === undefined || !info.isFile()) return undefined
          return { path: entry, size: info.size, mtimeMs: info.mtimeMs }
        }),
      )
      const present = files.filter((file): file is CacheEntry => file !== undefined)
      const total = present.reduce((sum, file) => sum + file.size, 0)
      if (total <= maxBytes) return
      const target = Math.floor(maxBytes * 0.8)
      // The newest files are kept up to the target, so everything older than them goes.
      const newestFirst = present.toSorted((left, right) => right.mtimeMs - left.mtimeMs)
      const kept = newestFirst.reduce(
        (state, file) =>
          state.bytes + file.size > target ? state : { count: state.count + 1, bytes: state.bytes + file.size },
        { count: 0, bytes: 0 },
      ).count
      await Promise.all(newestFirst.slice(kept).map((file) => unlink(file.path).catch(() => {})))
    },
    catch: () => undefined,
  }).pipe(Effect.ignore)

  const getOrCreate = (cacheKey: string, produce: Effect.Effect<ThumbResult | undefined>) =>
    Effect.gen(function* () {
      const hash = keyHash(cacheKey)
      const cached = yield* read(hash)
      if (cached !== undefined) return cached
      const existing = inFlight.get(cacheKey)
      if (existing !== undefined) return yield* Deferred.await(existing)

      const deferred = Deferred.makeUnsafe<ThumbResult | undefined>()
      inFlight.set(cacheKey, deferred)
      // Completing on every exit releases waiters on failure and interruption instead of leaving them suspended,
      // and clearing the entry here means the next request retries the generation.
      const settle = Effect.onExit((exit: Exit.Exit<ThumbResult | undefined>) =>
        Effect.sync(() => {
          inFlight.delete(cacheKey)
          Deferred.doneUnsafe(
            deferred,
            Exit.isSuccess(exit) ? Effect.succeed(exit.value) : Effect.failCause(exit.cause),
          )
        }),
      )
      const result = yield* produce.pipe(settle)
      if (result === undefined) return undefined
      yield* write(hash, result)
      sincePrune.bytes += result.bytes.byteLength
      if (sincePrune.bytes < pruneEvery) return result
      sincePrune.bytes = 0
      yield* prune
      return result
    })

  return { getOrCreate }
}

/** Finds an executable `ffmpeg` along `PATH`, or `undefined` when the host has none. */
function resolveFfmpeg(): string | undefined {
  const name = process.platform === "win32" ? "ffmpeg.exe" : "ffmpeg"
  return (process.env.PATH ?? "")
    .split(path.delimiter)
    .filter((directory) => directory !== "")
    .map((directory) => path.join(directory, name))
    .find((candidate) => {
      try {
        accessSync(candidate, constants.X_OK)
        return true
      } catch {
        return false
      }
    })
}

/** Extracts a JPEG poster frame from a video with the host `ffmpeg`, when it has one. */
export function makeVideoPoster() {
  const resolved = { path: undefined as string | null | undefined }
  const ffmpeg = () => {
    if (resolved.path === undefined) resolved.path = resolveFfmpeg() ?? null
    return resolved.path ?? undefined
  }
  // Two encoders at a time: a grid of video assets must not swamp the host.
  const permit = Semaphore.makeUnsafe(2)

  const run = (binary: string, args: ReadonlyArray<string>) =>
    Effect.tryPromise({
      try: (signal) =>
        new Promise<{ readonly bytes: Uint8Array; readonly code: number | null }>((resolve, reject) => {
          if (signal.aborted) {
            reject(new Error("aborted"))
            return
          }
          const child = spawn(binary, [...args], {
            stdio: ["ignore", "pipe", "ignore"],
          })
          const chunks: Array<Uint8Array> = []
          const settled = { value: false }
          const kill = () => {
            if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL")
          }
          const cleanup = () => {
            clearTimeout(timer)
            signal.removeEventListener("abort", onAbort)
          }
          const settle = (action: () => void) => {
            if (settled.value) return
            settled.value = true
            cleanup()
            action()
          }
          const onAbort = () => {
            kill()
            settle(() => reject(new Error("aborted")))
          }
          const timer = setTimeout(kill, 5_000)
          signal.addEventListener("abort", onAbort, { once: true })
          child.stdout.on("data", (chunk: Uint8Array) => {
            chunks.push(chunk)
          })
          child.once("error", (error) => settle(() => reject(error)))
          child.once("close", (code) => settle(() => resolve({ bytes: Buffer.concat(chunks), code })))
        }),
      catch: () => undefined,
    }).pipe(Effect.orElseSucceed(() => undefined))

  const poster = (binary: string, source: string, filter: string, seek: string) =>
    run(binary, [
      "-nostdin",
      "-hide_banner",
      "-loglevel",
      "error",
      // The file is the only input it may open; `file:` keeps a name from being read as another protocol.
      "-protocol_whitelist",
      "file,pipe",
      "-ss",
      seek,
      "-i",
      `file:${source}`,
      "-frames:v",
      "1",
      "-vf",
      filter,
      "-f",
      "image2",
      "-vcodec",
      "mjpeg",
      "-q:v",
      "4",
      "pipe:1",
    ]).pipe(
      Effect.map((frame) =>
        frame !== undefined && frame.code === 0 && frame.bytes.byteLength > 0 ? frame.bytes : undefined,
      ),
    )

  const filterFor = (width: ThumbBucket, fit: ThumbFit) =>
    fit === "cover"
      ? `scale=${width}:${width}:force_original_aspect_ratio=increase,crop=${width}:${width}`
      : `scale='min(${width},iw)':'min(${width},ih)':force_original_aspect_ratio=decrease`

  const posterFromFile = (
    binary: string,
    source: string,
    width: ThumbBucket,
    fit: ThumbFit,
  ): Effect.Effect<ThumbResult | undefined> =>
    Effect.gen(function* () {
      const filter = filterFor(width, fit)
      // A frame at 0.5s shows a title card's content; a shorter clip falls back to its first frame.
      const bytes = yield* poster(binary, source, filter, "0.5").pipe(
        Effect.flatMap((frame) =>
          frame !== undefined ? Effect.succeed(frame) : poster(binary, source, filter, "0"),
        ),
      )
      if (bytes === undefined) return undefined
      return { bytes, mime: "image/jpeg" }
    })

  const extract = (
    source: string,
    width: ThumbBucket,
    fit: ThumbFit,
  ): Effect.Effect<ThumbResult | undefined> =>
    Effect.gen(function* () {
      const binary = ffmpeg()
      // A relative or scheme-like name could resolve elsewhere, so only a rooted path is opened.
      if (binary === undefined || !/^(?:\/|[a-z]:[\\/])/i.test(source)) return undefined
      return yield* permit.withPermits(1)(posterFromFile(binary, source, width, fit))
    })

  const writeStreamToFile = (directory: string, target: string, stream: Stream.Stream<Uint8Array>) =>
    Effect.gen(function* () {
      yield* Effect.tryPromise({
        try: () => mkdir(directory, { recursive: true }),
        catch: () => undefined,
      }).pipe(Effect.orElseSucceed(() => undefined))
      const handle = yield* Effect.tryPromise({
        try: () => open(target, "w", 0o600),
        catch: () => undefined,
      }).pipe(Effect.orElseSucceed(() => undefined))
      if (handle === undefined) return false
      const written = { bytes: 0 }
      return yield* Stream.runForEach(stream, (chunk) =>
        Effect.gen(function* () {
          const total = written.bytes + chunk.byteLength
          if (total > MAX_VIDEO_STREAM_BYTES) return yield* Effect.fail("overflow" as const)
          written.bytes = total
          yield* Effect.tryPromise({
            try: () => handle.write(chunk),
            catch: () => "write" as const,
          })
        }),
      ).pipe(
        Effect.as(true),
        Effect.orElseSucceed(() => false),
        Effect.ensuring(
          Effect.tryPromise({
            try: () => handle.close(),
            catch: () => undefined,
          }).pipe(Effect.orElseSucceed(() => undefined), Effect.asVoid),
        ),
      )
    })

  const extractStream = (
    directory: string,
    openStream: Effect.Effect<Stream.Stream<Uint8Array> | undefined>,
    width: ThumbBucket,
    fit: ThumbFit,
  ): Effect.Effect<ThumbResult | undefined> =>
    // The permit is taken before the stream is opened, so a burst of uploads cannot open more sources than encoders.
    permit.withPermits(1)(
      Effect.gen(function* () {
        const binary = ffmpeg()
        if (binary === undefined) return undefined
        const stream = yield* openStream
        if (stream === undefined) return undefined
        const source = path.join(directory, `poster-${randomUUID()}.tmp`)
        const remove = Effect.tryPromise({
          try: () => unlink(source),
          catch: () => undefined,
        }).pipe(Effect.orElseSucceed(() => undefined), Effect.asVoid)
        return yield* Effect.gen(function* () {
          const written = yield* writeStreamToFile(directory, source, stream)
          if (!written) return undefined
          return yield* posterFromFile(binary, source, width, fit)
        }).pipe(Effect.ensuring(remove))
      }),
    )

  return { extract, extractStream }
}

/** Decodes and resizes an image source, or `undefined` when this runtime cannot. */
export function imageThumb(
  resource: string,
  bytes: Uint8Array,
  width: ThumbBucket,
  fit: ThumbFit,
): Effect.Effect<ThumbResult | undefined> {
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_IMAGE_SOURCE_BYTES) return Effect.succeed(undefined)
  const probed = MediaProbe.probe(bytes)
  if (probed?.width && probed?.height && probed.width * probed.height > MAX_IMAGE_PIXELS)
    return Effect.succeed(undefined)
  return Photon.thumb(resource, bytes, { width, fit }).pipe(
    Effect.map((thumb) => ({ bytes: thumb.bytes, mime: thumb.mime })),
    Effect.catchTags({
      "Image.DecodeError": () => Effect.succeed(undefined),
      "Image.ResizerUnavailableError": () => Effect.succeed(undefined),
    }),
  )
}

/**
 * Session asset thumbnails: an on-disk LRU cache over Photon for images and the host `ffmpeg` for video posters.
 * Runtimes without either replace this with `unsupportedLayer`.
 */
export namespace AssetThumb {
  export interface Interface {
    readonly supported: boolean
    readonly image: (input: {
      readonly cacheKey: string
      readonly resource: string
      readonly width: ThumbBucket
      readonly fit: ThumbFit
      readonly read: Effect.Effect<Uint8Array | undefined>
    }) => Effect.Effect<ThumbResult | undefined>
    readonly videoFromFile: (input: {
      readonly cacheKey: string
      readonly filePath: string
      readonly width: ThumbBucket
      readonly fit: ThumbFit
    }) => Effect.Effect<ThumbResult | undefined>
    readonly videoFromStream: (input: {
      readonly cacheKey: string
      readonly width: ThumbBucket
      readonly fit: ThumbFit
      readonly open: Effect.Effect<Stream.Stream<Uint8Array> | undefined>
    }) => Effect.Effect<ThumbResult | undefined>
  }

  export class Service extends Context.Service<Service, Interface>()("@opencode/AssetThumb") {}

  export const unsupportedLayer = Layer.succeed(
    Service,
    Service.of({
      supported: false,
      image: () => Effect.succeed(undefined),
      videoFromFile: () => Effect.succeed(undefined),
      videoFromStream: () => Effect.succeed(undefined),
    }),
  )

  export const node = makeGlobalNode({
    service: Service,
    layer: Layer.effect(
      Service,
      Effect.gen(function* () {
        const global = yield* Global.Service
        const directory = path.join(global.cache, "asset-thumbs")
        const cache = makeThumbCache({ directory })
        const videoPoster = makeVideoPoster()
        const imagePermit = Semaphore.makeUnsafe(2)
        return Service.of({
          supported: true,
          image: (input) =>
            cache.getOrCreate(
              input.cacheKey,
              imagePermit.withPermits(1)(
                Effect.gen(function* () {
                  const bytes = yield* input.read
                  if (!bytes) return undefined
                  return yield* imageThumb(input.resource, bytes, input.width, input.fit)
                }),
              ),
            ),
          videoFromFile: (input) =>
            cache.getOrCreate(input.cacheKey, videoPoster.extract(input.filePath, input.width, input.fit)),
          videoFromStream: (input) =>
            cache.getOrCreate(
              input.cacheKey,
              videoPoster.extractStream(directory, input.open, input.width, input.fit),
            ),
        })
      }),
    ),
    deps: [Global.node],
  })
}

/** Serves a thumbnail of a file that can still change, so clients always revalidate. */
export function serveLiveThumb(
  request: HttpServerRequest.HttpServerRequest,
  input: {
    readonly etag: string
    readonly lastModified?: string
    readonly name?: string
    readonly result: ThumbResult
  },
) {
  const headers = {
    ...ContentHeaders.download({ path: thumbFileName(input.name, input.result.mime), mime: input.result.mime }),
    "cache-control": "private, no-cache, no-transform",
    etag: input.etag,
  }
  const validators =
    input.lastModified === undefined ? headers : { ...headers, "last-modified": input.lastModified }
  // The bytes exist by now, so `If-None-Match: *` matches them even though no tag was compared.
  if (matchesAnyIfNoneMatch(request) || matchesWeakIfNoneMatch(request, input.etag))
    return HttpServerResponse.empty({ status: 304, headers: validators })
  return HttpServerResponse.uint8Array(input.result.bytes, { status: 200, headers: validators })
}

/**
 * Weak comparison for `If-None-Match`, so a revalidation is answered before any bytes are decoded. A wildcard is not
 * matched here: nothing exists yet, and a source that cannot be thumbnailed must answer 404 rather than 304.
 */
export function matchesWeakIfNoneMatch(request: HttpServerRequest.HttpServerRequest, etag: string): boolean {
  const ifNoneMatch = request.headers["if-none-match"]
  if (ifNoneMatch === undefined) return false
  const expected = etag.trim().replace(/^w\//i, "")
  return ifNoneMatch.split(",").some((tag) => tag.trim().replace(/^w\//i, "") === expected)
}

/** Whether `If-None-Match: *` matches, which is every representation that exists. */
export function matchesAnyIfNoneMatch(request: HttpServerRequest.HttpServerRequest): boolean {
  const ifNoneMatch = request.headers["if-none-match"]
  return ifNoneMatch !== undefined && ifNoneMatch.split(",").some((tag) => tag.trim() === "*")
}

/** `photo.png` becomes `photo.jpg`: the name a thumbnail is offered under. */
export function thumbFileName(name: string | undefined, mime: "image/jpeg" | "image/png"): string {
  const extension = mime === "image/png" ? ".png" : ".jpg"
  if (name === undefined) return `thumb${extension}`
  const base = path.basename(name, path.extname(name))
  return `${base === "" ? "thumb" : base}${extension}`
}
