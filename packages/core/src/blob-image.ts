export * as BlobImage from "./blob-image.js"

import { randomUUID } from "node:crypto"
import { mkdir, readdir, readFile, rename, rm, stat, utimes, writeFile } from "node:fs/promises"
import path from "node:path"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Global } from "@opencode/util/global"
import { eq, inArray, sql } from "drizzle-orm"
import { Cause, Clock, Context, Deferred, Effect, Layer, Schema, Semaphore } from "effect"
import { BlobImageCodec } from "#blob-image-codec"
import { BlobStore } from "./blob-store.js"
import { BlobV2Table } from "./blob-store/sql.js"
import { DatabaseBatch } from "./database/batch.js"
import { Database } from "./database/database.js"
import { LegacyBlobTable } from "./session/sql.js"

/**
 * Smaller WebP variants of stored images, made on request and kept in the cache directory. Callers check first that
 * the image may be served.
 *
 * Bun decodes and encodes on its thread pool. Other runtimes make no variants.
 */

/** The largest a variant may be: `width` pixels wide, four times that high, and `bytes` on disk. */
export const Variants = {
  "320w": { width: 320, bytes: 16 * 1024 },
  "640w": { width: 640, bytes: 64 * 1024 },
  "1280w": { width: 1280, bytes: 192 * 1024 },
} as const
export type Variant = keyof typeof Variants

/** Part of each variant's ETag and cache name. Raise it when the same image would encode differently. */
export const Version = 1

/** WebP qualities to try in turn until a variant fits its byte cap. */
const Qualities = [75, 60, 45]
/** A decoded pixel takes four bytes. */
const MaxPixels = 50_000_000
const MaxBytes = 64 * 1024 * 1024
/** Images encoded at a time. Bun shares these threads with file reads, so some must stay free. */
const Encoding = 2
/** Variants being made or queued at a time. */
const Waiting = 64

const DIRECTORY = "blob-image"
const CacheBytes = 256 * 1024 * 1024
const SweepEvery = 60 * 60 * 1000
/** Roughly what a file takes on disk beyond its bytes. */
const Overhead = 2048

/** Whether this runtime can make variants at all. */
export const supported = BlobImageCodec.supported

/** Too many variants are being made. Ask again shortly. */
export class BusyError extends Schema.TaggedError<BusyError>()("BlobImage.BusyError", {}) {}

/**
 * - `original_smaller`: a variant would take at least as many bytes as the original.
 * - `too_large`: the image is too large to decode, or stays above the variant's byte cap.
 * - `undecodable`: not an image this server reads, such as SVG or an animated WebP.
 * - `unsupported`: this server makes no variants.
 */
export const Reason = Schema.Literals(["original_smaller", "too_large", "undecodable", "unsupported"])
export type Reason = typeof Reason.Type
const isReason = Schema.is(Reason)
const isHash = Schema.is(BlobStore.Hash)

export interface Interface {
  /** The WebP bytes, upright and without metadata, or why there are none. An animated GIF gives its first frame. */
  readonly variant: (hash: BlobStore.Hash, variant: Variant) => Effect.Effect<Uint8Array | Reason, BusyError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/BlobImage") {}

type Source = { readonly input: string | Uint8Array; readonly bytes: number }

const layerWith = (options: { readonly cacheBytes?: number } = {}) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const store = yield* BlobStore.Service
      const scope = yield* Effect.scope
      const directory = path.join((yield* Global.Service).cache, DIRECTORY)
      const limit = options.cacheBytes ?? CacheBytes

      const find = Effect.fnUntraced(function* (
        hash: BlobStore.Hash,
      ): Effect.fn.Return<Source | "too_large" | undefined> {
        if (store.supported) {
          const file = store.path(hash)
          const info = yield* attempt(() => stat(file))
          if (info) return info.size > MaxBytes ? "too_large" : { input: file, bytes: info.size }
        }
        const legacy = yield* db
          .select({ bytes: sql<number>`length(${LegacyBlobTable.data})` })
          .from(LegacyBlobTable)
          .where(eq(LegacyBlobTable.hash, hash))
          .get()
          .pipe(Effect.orDie)
        if (!legacy) return undefined
        if (legacy.bytes > MaxBytes) return "too_large"
        const row = yield* db
          .select({ data: LegacyBlobTable.data })
          .from(LegacyBlobTable)
          .where(eq(LegacyBlobTable.hash, hash))
          .get()
          .pipe(Effect.orDie)
        return row && { input: row.data, bytes: row.data.length }
      })

      const stored = Effect.fnUntraced(function* (hashes: ReadonlyArray<BlobStore.Hash>) {
        const found = new Set<string>()
        for (const batch of DatabaseBatch.batches(hashes, 1))
          for (const table of [BlobV2Table, LegacyBlobTable] as const)
            for (const { hash } of yield* db
              .selectDistinct({ hash: table.hash })
              .from(table)
              .where(inArray(table.hash, batch))
              .all()
              .pipe(Effect.orDie))
              found.add(hash)
        return found
      })

      /** Removes variants of images that are gone, then the least recently used ones above the limit. */
      const sweep = Effect.gen(function* () {
        const names = (yield* attempt(() => readdir(directory))) ?? []
        const files = yield* Effect.forEach(
          names,
          (name) => attempt(async () => ({ name, info: await stat(path.join(directory, name)) })),
          { concurrency: 8 },
        ).pipe(Effect.map((all) => all.flatMap((file) => file ?? [])))
        const used = yield* stored([...new Set(names.map((name) => name.slice(0, 64)).filter(isHash))])
        const now = yield* Clock.currentTimeMillis
        let total = 0
        const stale = files
          .toSorted((a, b) => b.info.mtimeMs - a.info.mtimeMs)
          .filter(({ name, info }) => {
            // Still being written, unless its process is long gone.
            if (!isHash(name.slice(0, 64))) return false
            if (name.endsWith(".tmp")) return now - info.mtimeMs > SweepEvery
            if (!used.has(name.slice(0, 64))) return true
            total += info.size + Overhead
            return total > limit * 0.8
          })
        yield* Effect.forEach(stale, (file) => attempt(() => rm(path.join(directory, file.name), { force: true })), {
          concurrency: 8,
          discard: true,
        })
      })

      const swept = { at: 0, written: 0 }
      const sweepIfDue = Effect.gen(function* () {
        const now = yield* Clock.currentTimeMillis
        if (now - swept.at < SweepEvery && swept.written < limit * 0.2) return
        Object.assign(swept, { at: now, written: 0 })
        yield* sweep.pipe(
          Effect.catchCauseIf(
            (cause) => !Cause.hasInterrupts(cause),
            (cause) => Effect.logWarning("failed to sweep image variants", cause),
          ),
          Effect.forkIn(scope),
        )
      })

      const cached = Effect.fnUntraced(function* (file: string) {
        const kept = yield* attempt(() => readFile(file))
        if (!kept) return undefined
        // A refusal is kept as its reason, which is shorter than any WebP.
        const text = kept.length < 32 ? kept.toString() : undefined
        // Ignore truncated or empty files (e.g. an un-fsynced write before a crash) so they are never served as WebP.
        const value = isReason(text)
          ? text
          : kept.toString("ascii", 0, 4) === "RIFF" && kept.toString("ascii", 8, 12) === "WEBP"
            ? kept
            : undefined
        if (value === undefined) return undefined
        const now = new Date(yield* Clock.currentTimeMillis)
        yield* attempt(() => utimes(file, now, now))
        return value
      })

      const encoding = Semaphore.makeUnsafe(Encoding)
      const make = Effect.fnUntraced(function* (hash: BlobStore.Hash, variant: Variant, file: string) {
        // It may have been made since the caller looked.
        const kept = yield* cached(file)
        if (kept) return kept
        const made = yield* encoding.withPermit(
          Effect.gen(function* () {
            const source = yield* find(hash)
            if (source === undefined || source === "too_large") return source
            return yield* Effect.promise(() => encode(source, Variants[variant]))
          }),
        )
        if (made === undefined) return "undecodable"
        const written = yield* attempt(async () => {
          const temporary = `${file}.${randomUUID()}.tmp`
          await mkdir(directory, { recursive: true, mode: 0o700 })
          try {
            await writeFile(temporary, made, { mode: 0o600 })
            await rename(temporary, file)
          } catch (error) {
            await rm(temporary, { force: true })
            throw error
          }
          return true
        })
        if (written) swept.written += made.length + Overhead
        return made
      })

      const wanted = new Map<string, Deferred.Deferred<Uint8Array | Reason>>()
      const variant = Effect.fn("BlobImage.variant")(function* (hash: BlobStore.Hash, variant: Variant) {
        if (!supported) return "unsupported"
        yield* sweepIfDue
        const name = `${hash}-${variant}-${Version}`
        const file = path.join(directory, name)
        // Before the limit, which is only for those still to be made.
        const kept = yield* cached(file)
        if (kept) return kept
        return yield* Effect.uninterruptibleMask((restore) =>
          Effect.gen(function* () {
            const known = wanted.get(name)
            if (known) return yield* restore(Deferred.await(known))
            if (wanted.size >= Waiting) return yield* new BusyError()
            const result = Deferred.makeUnsafe<Uint8Array | Reason>()
            wanted.set(name, result)
            // In the service's scope, since the first caller can leave while others wait.
            const fiber = yield* make(hash, variant, file).pipe(Effect.forkIn(scope))
            // Unlike `onExit`, also runs for a fiber interrupted before it started, as in a closed scope.
            fiber.addObserver((exit) => {
              wanted.delete(name)
              Deferred.doneUnsafe(result, exit)
            })
            return yield* restore(Deferred.await(result))
          }),
        )
      })

      return Service.of({ variant })
    }),
  )

const attempt = <A>(run: () => Promise<A>) => Effect.promise(() => run().catch(() => undefined))

/** The decoder's own errors never change for a file. Others can pass, such as too many open files. */
const decoderCode = (error: unknown) => {
  const code = String((error as { code?: unknown } | undefined)?.code)
  return code.startsWith("ERR_IMAGE_") ? code : undefined
}

async function encode(source: Source, { width, bytes }: (typeof Variants)[Variant]): Promise<Uint8Array | Reason> {
  // Bun.Image throws ERR_INVALID_STATE (not ERR_IMAGE_*) on an empty Uint8Array, such as a 0-byte legacy blob.
  if (source.bytes === 0) return "undecodable"
  try {
    for (const scale of [1, 0.7, 0.5]) {
      const side = Math.round(width * scale)
      for (const quality of scale === 1 ? Qualities : Qualities.slice(-1)) {
        const made = await BlobImageCodec.toWebp(source.input, {
          maxPixels: MaxPixels,
          width: side,
          height: side * 4,
          quality,
        })
        if (made.length <= bytes) return made.length < source.bytes ? made : "original_smaller"
      }
    }
    return "too_large"
  } catch (error) {
    const code = decoderCode(error)
    if (!code) throw error
    return code === "ERR_IMAGE_TOO_MANY_PIXELS" ? "too_large" : "undecodable"
  }
}

export const configured = (options?: { readonly cacheBytes?: number }) =>
  makeGlobalNode({
    service: Service,
    layer: layerWith(options),
    deps: [Database.node, BlobStore.node, Global.node],
  })

export const node = configured()
