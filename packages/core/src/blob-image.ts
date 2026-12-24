export * as BlobImage from "./blob-image.js"

import { randomUUID } from "node:crypto"
import { mkdir, readdir, readFile, rename, rm, stat, utimes, writeFile } from "node:fs/promises"
import path from "node:path"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Global } from "@opencode/util/global"
import { eq, inArray } from "drizzle-orm"
import { Cause, Clock, Context, Deferred, Effect, Layer, Schema, Semaphore } from "effect"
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

const Native = typeof Bun === "undefined" ? undefined : (Bun.Image as typeof Bun.Image | undefined)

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
  /** The WebP bytes, upright and without metadata, or why there are none. Animations give their first frame. */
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

      const find = Effect.fnUntraced(function* (hash: BlobStore.Hash): Effect.fn.Return<Source | undefined> {
        if (store.supported) {
          const file = store.path(hash)
          const info = yield* attempt(() => stat(file))
          if (info) return { input: file, bytes: info.size }
        }
        const legacy = yield* db
          .select({ data: LegacyBlobTable.data })
          .from(LegacyBlobTable)
          .where(eq(LegacyBlobTable.hash, hash))
          .limit(1)
          .get()
          .pipe(Effect.orDie)
        return legacy && { input: legacy.data, bytes: legacy.data.length }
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

      const encoding = Semaphore.makeUnsafe(Encoding)
      const make = Effect.fnUntraced(function* (hash: BlobStore.Hash, variant: Variant) {
        const file = path.join(directory, `${hash}-${variant}-${Version}`)
        const kept = yield* attempt(() => readFile(file))
        if (kept) {
          const now = new Date(yield* Clock.currentTimeMillis)
          yield* attempt(() => utimes(file, now, now))
          // A refusal is kept as its reason, which is shorter than any WebP.
          const text = kept.length < 32 ? kept.toString() : undefined
          return isReason(text) ? text : kept
        }
        const source = yield* find(hash)
        if (!source) return "undecodable"
        const made = yield* encoding.withPermit(Effect.promise(() => encode(source, Variants[variant])))
        yield* attempt(async () => {
          const temporary = `${file}.${randomUUID()}.tmp`
          await mkdir(directory, { recursive: true, mode: 0o700 })
          await writeFile(temporary, made, { mode: 0o600 })
          await rename(temporary, file)
        })
        swept.written += made.length + Overhead
        return made
      })

      const wanted = new Map<string, Deferred.Deferred<Uint8Array | Reason>>()
      const variant = Effect.fn("BlobImage.variant")(function* (hash: BlobStore.Hash, variant: Variant) {
        if (!Native) return "unsupported"
        yield* sweepIfDue
        const name = `${hash}-${variant}`
        const known = wanted.get(name)
        if (known) return yield* Deferred.await(known)
        if (wanted.size >= Waiting) return yield* new BusyError()
        const result = Deferred.makeUnsafe<Uint8Array | Reason>()
        wanted.set(name, result)
        // In the service's scope, since the first caller can leave while others wait.
        yield* make(hash, variant).pipe(
          Effect.onExit((exit) => {
            wanted.delete(name)
            return Deferred.done(result, exit)
          }),
          Effect.forkIn(scope),
        )
        return yield* Deferred.await(result)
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
  if (source.bytes > MaxBytes) return "too_large"
  try {
    for (const scale of [1, 0.7, 0.5]) {
      const side = Math.round(width * scale)
      for (const quality of scale === 1 ? Qualities : Qualities.slice(-1)) {
        const made = await new Native!(source.input, { maxPixels: MaxPixels })
          .resize(side, side * 4, { fit: "inside", withoutEnlargement: true })
          .webp({ quality })
          .bytes()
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
