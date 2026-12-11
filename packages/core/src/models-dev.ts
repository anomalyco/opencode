import { Cause, Clock, Context, Duration, Effect, Layer, Option, Schedule, Schema, Semaphore } from "effect"
import { HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import { ModelsDev } from "@opencode/schema/models-dev"
import { bytesToBase64 } from "@opencode/util/base64"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { httpClient } from "@opencode/util/effect/app-node-platform"
import { FSUtil } from "@opencode/util/fs-util"
import { Hash } from "@opencode/util/hash"
import { App } from "./app.js"
import { Bus } from "./bus.js"
import { KV } from "./kv.js"
import { bundled } from "./models-dev/bundled.js"
import { applyDateCosts, utcDay } from "./models-dev/cost.js"
import { normalizeCatalog, view, type Snapshot } from "./models-dev/normalize.js"
import {
  Catalog,
  DateCostSchema,
  OPENAI_SUBSCRIPTIONS,
  TYPES,
  decodeCatalog,
  type DateCost,
} from "./models-dev/schema.js"

export type { DateCost } from "./models-dev/schema.js"
export type { Snapshot, VoiceModel } from "./models-dev/normalize.js"
export { view } from "./models-dev/normalize.js"
export { Event } from "@opencode/schema/models-dev"

export type CompiledSnapshot = {
  /** Base64-encoded gzipped JSON of normalized snapshots. */
  readonly base: string
  readonly dateCosts: readonly DateCost[]
}

export interface Interface {
  /**
   * `speeds` also lists each of a model's service tiers as a model of its own, marked as a speed of it; `promotions`
   * keeps what models.dev says a model is on offer at.
   */
  readonly get: (speeds?: boolean, promotions?: boolean) => Effect.Effect<readonly Snapshot[]>
  readonly refresh: (force?: boolean) => Effect.Effect<void>
}

export const Options = Schema.Struct({
  url: Schema.optional(Schema.String),
  file: Schema.optional(Schema.String),
  fetch: Schema.optional(Schema.Boolean),
  snapshot: Schema.optional(Schema.Boolean),
})
export type Options = typeof Options.Type

export class Service extends Context.Service<Service, Interface>()("@opencode/ModelsDev") {}

const CacheMeta = Schema.Struct({
  updatedAt: Schema.Number,
  digest: Schema.optional(Schema.String),
  etag: Schema.optional(Schema.String),
  version: Schema.optional(Schema.String),
})
const Cache = Schema.Struct({
  ...CacheMeta.fields,
  version: Schema.String,
  base: Schema.String,
  dateCosts: Schema.Array(DateCostSchema),
})
const defaultSource = "https://models.opencode.ai"

// The experimental v2 API, limited to the model types opencode keeps, with the hidden OpenAI subscription lists included.
export const catalogPath = `/experimental/v2.0/api.json?type=${TYPES.join(",")}&include=${OPENAI_SUBSCRIPTIONS.join(",")}`

export const decodeSnapshot = (text: string) =>
  decodeCatalog(text).pipe(
    Effect.flatMap((catalog) => normalizeCatalog(catalog, false)),
    Effect.map((result) => result.snapshots),
  )

export const decodeSnapshotForCompile = (text: string) =>
  decodeCatalog(text).pipe(Effect.flatMap((catalog) => normalizeCatalog(catalog, true)))

export const decodeCompiledSnapshot = (compiled: CompiledSnapshot, today = utcDay()) =>
  Effect.promise(async () =>
    applyDateCosts((await gunzipJson(compiled.base)) as readonly Snapshot[], compiled.dateCosts, today),
  )

function decodeBase64(input: string) {
  return Buffer.from(input, "base64")
}

async function gzipJson(value: unknown): Promise<string> {
  const stream = new Blob([JSON.stringify(value)]).stream().pipeThrough(new CompressionStream("gzip"))
  return bytesToBase64(new Uint8Array(await new Response(stream).arrayBuffer()))
}

async function gunzipJson(input: string): Promise<unknown> {
  const stream = new Blob([decodeBase64(input)]).stream().pipeThrough(new DecompressionStream("gzip"))
  return new Response(stream).json()
}

const CachedSnapshotEntry = Schema.Struct({
  info: Schema.Struct({ id: Schema.String }),
  models: Schema.Array(Schema.Unknown),
})
const isSnapshotArray = Schema.is(Schema.Array(CachedSnapshotEntry))

// Bundled snapshot of the catalog at `catalogPath`, committed at
// packages/core/src/models-dev/snapshot.txt and refreshed via
// `bun run script/update-models-snapshot.ts`. Production builds pre-normalize
// and gzip it into `models-dev/bundled.ts`, while dev and tests decode the raw
// snapshot directly. Cached once per isolate (invalidated on UTC day rollover
// for date-scoped promo prices) because one isolate can host many runtimes
// (Cloudflare colocates Durable Object instances).
const bundledCache: { day?: string; value?: readonly Snapshot[] } = {}
const bundledSnapshot = Effect.suspend(() => {
  const day = utcDay()
  if (bundledCache.day !== day) {
    bundledCache.day = day
    bundledCache.value = undefined
  }
  if (bundledCache.value) return Effect.succeed(bundledCache.value)
  const load = typeof bundled === "string" ? decodeSnapshot(bundled) : decodeCompiledSnapshot(bundled, day)
  return load.pipe(Effect.tap((snapshot) => Effect.sync(() => (bundledCache.value = snapshot))))
})

// Versioned so an entry cached for another catalog query or format is never read: v1 was the v1 API, v2 had no
// realtime models, v3 no embedding or transcription models, v4 stored raw JSON bodies, v5 had no speeds, v6 no promotions.
const cacheKey = (source: string) =>
  source === defaultSource ? "models-dev:v7:catalog" : `models-dev:v7:catalog:${Hash.fast(source)}`

export const bodyDigest = (text: string) => Hash.sha256(text)

const metaEntry = (updatedAt: number, version: string, digest?: string, etag?: string): typeof CacheMeta.Type => ({
  updatedAt,
  version,
  ...(digest ? { digest } : {}),
  ...(etag ? { etag } : {}),
})

export const layer = (options?: Options) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const fs = yield* FSUtil.Service
      const bus = yield* Bus.Service
      const app = yield* App.Service
      const kv = yield* KV.Service
      const http = (yield* HttpClient.HttpClient).pipe(
        HttpClient.retryTransient({
          retryOn: "errors-and-responses",
          times: 2,
          schedule: Schedule.exponential(200).pipe(Schedule.jittered),
        }),
      )

      const source = options?.url || defaultSource
      const fetch = options?.fetch ?? true
      const useKV = !options?.file
      const userAgent = App.useragent(app)
      const key = cacheKey(source)
      const metaKey = `${key}:meta`
      const ttl = Duration.minutes(5)
      const lock = Semaphore.makeUnsafe(1)

      // Free the multi-MB rows cached under earlier keys.
      yield* Effect.forEach(
        ["models-dev:", "models-dev:v2:", "models-dev:v3:", "models-dev:v4:", "models-dev:v5:", "models-dev:v6:"].map(
          (prefix) => key.replace("models-dev:v7:", prefix),
        ),
        (old) => Effect.andThen(kv.remove(old), kv.remove(`${old}:meta`)),
        { discard: true },
      )

      // Hand a refreshed catalog straight to populate() without rereading KV or re-normalizing,
      // and keep working when KV rejects the payload (e.g. DO SQLite row limits).
      const memory: {
        pending?: {
          readonly snapshots: readonly Snapshot[]
          readonly dateCosts: readonly DateCost[]
        }
        meta?: typeof CacheMeta.Type
      } = {}

      const consumePending = () => {
        const pending = memory.pending
        if (!pending) return
        memory.pending = undefined
        return applyDateCosts(pending.snapshots, pending.dateCosts, utcDay())
      }

      const evictCache = () => Effect.andThen(kv.remove(key), kv.remove(metaKey))

      const loadFromCache = Effect.fnUntraced(function* () {
        if (!useKV) return
        const value = yield* kv.get(key)
        if (value === undefined) return
        const cached = Schema.decodeUnknownOption(Cache)(value)
        if (Option.isNone(cached) || cached.value.version !== app.version) {
          yield* evictCache()
          return
        }
        const parsed = yield* Effect.tryPromise(() => gunzipJson(cached.value.base)).pipe(
          Effect.orElseSucceed(() => undefined),
        )
        if (!isSnapshotArray(parsed)) {
          yield* evictCache()
          return
        }
        return applyDateCosts(parsed as readonly Snapshot[], cached.value.dateCosts, utcDay())
      })

      const fetchApi = Effect.fn("ModelsDev.fetchApi")(function* (etag?: string) {
        const request = (path: string) =>
          HttpClientRequest.get(`${source}${path}`).pipe(
            HttpClientRequest.setHeader("User-Agent", userAgent),
            HttpClientRequest.setHeaders(etag ? { "If-None-Match": etag } : {}),
            http.execute,
            Effect.flatMap((res) =>
              etag && res.status === 304
                ? Effect.undefined
                : HttpClientResponse.filterStatusOk(res).pipe(
                    Effect.flatMap((ok) => Effect.map(ok.text, (text) => ({ text, etag: ok.headers.etag }))),
                  ),
            ),
            Effect.timeout("10 seconds"),
          )
        return yield* request(catalogPath).pipe(
          // A custom mirror may only serve the v1 catalog, which is converted when decoded.
          Effect.catchIf(
            (error) =>
              source !== defaultSource && HttpClientError.isHttpClientError(error) && error.response?.status === 404,
            () => request("/api.json"),
          ),
        )
      })

      const tryKV = <A, E>(message: string, effect: Effect.Effect<A, E>) =>
        effect.pipe(
          Effect.as(true),
          Effect.catchCauseIf(
            (cause) => !Cause.hasInterruptsOnly(cause),
            (cause) => Effect.logWarning(message, { cause }).pipe(Effect.as(false)),
          ),
        )

      // Best-effort: a cache-write failure must never kill catalog population
      // (Durable Object SQLite caps values below the full catalog size); a boot
      // without a cache hit just refetches.
      const writeCache = Effect.fn("ModelsDev.writeCache")(function* (
        snapshots: readonly Snapshot[],
        dateCosts: readonly DateCost[],
        etag: string | undefined,
        digest: string,
      ) {
        const entry = metaEntry(yield* Clock.currentTimeMillis, app.version, digest, etag)
        const ok = yield* tryKV(
          "Failed to cache models.dev catalog",
          Effect.tryPromise(() => gzipJson(snapshots)).pipe(
            Effect.flatMap((base) =>
              kv.set(key, { updatedAt: entry.updatedAt, digest, version: app.version, base, dateCosts }),
            ),
            Effect.andThen(kv.set(metaKey, entry)),
          ),
        )
        memory.meta = ok ? undefined : entry
      })

      const populate = Effect.fn("ModelsDev.populate")(function* () {
        const fromFile = options?.file
          ? yield* fs.readJson(options.file).pipe(
              Effect.flatMap(Schema.decodeUnknownEffect(Catalog)),
              Effect.orElseSucceed(() => undefined),
            )
          : undefined
        if (fromFile) return (yield* normalizeCatalog(fromFile, false)).snapshots
        const pending = useKV ? consumePending() : undefined
        if (pending) return pending
        const cached = yield* loadFromCache()
        if (cached) return cached
        const bundled = options?.snapshot === false ? undefined : yield* bundledSnapshot
        if (bundled) return bundled
        if (!fetch) return []
        return yield* lock.withPermit(
          Effect.gen(function* () {
            const stored = (useKV ? consumePending() : undefined) ?? (yield* loadFromCache())
            if (stored) return stored
            const response = yield* fetchApi()
            if (!response) return []
            const catalog = yield* decodeCatalog(response.text)
            if (Object.keys(catalog).length === 0) return []
            const { snapshots, dateCosts } = yield* normalizeCatalog(catalog, true)
            yield* writeCache(snapshots, dateCosts, response.etag, bodyDigest(response.text))
            return applyDateCosts(snapshots, dateCosts, utcDay())
          }),
        )
      }, Effect.orDie)

      const [cached, invalidate] = yield* Effect.cachedInvalidateWithTTL(populate(), Duration.infinity)
      const get = (speeds = false, promotions = false) =>
        cached.pipe(Effect.map((snapshots) => view(snapshots, speeds, promotions)))

      const refresh = Effect.fn("ModelsDev.refresh")(function* (force = false) {
        yield* lock
          .withPermit(
            Effect.gen(function* () {
              const kvMeta = memory.meta
                ? undefined
                : Option.getOrUndefined(
                    Schema.decodeUnknownOption(CacheMeta)((yield* kv.get(metaKey)) ?? (yield* kv.get(key))),
                  )
              const stored = memory.meta ?? (kvMeta?.version === app.version ? kvMeta : undefined)
              if (!force && stored && (yield* Clock.currentTimeMillis) - stored.updatedAt < Duration.toMillis(ttl))
                return
              // Only revalidate with ETag when a digest backs the cached body, so a 304 can't preserve an empty cache.
              const response = yield* fetchApi(!force && stored?.digest ? stored.etag : undefined)
              const digest = response ? bodyDigest(response.text) : undefined
              // Skip invalidation and Refreshed for a byte-identical or 304 response.
              if (!force && stored && (!response || stored.digest === digest)) {
                memory.pending = undefined
                const entry = metaEntry(
                  yield* Clock.currentTimeMillis,
                  app.version,
                  stored.digest,
                  response?.etag ?? stored.etag,
                )
                if (memory.meta) {
                  memory.meta = entry
                  return
                }
                yield* tryKV("Failed to cache models.dev metadata", kv.set(metaKey, entry))
                return
              }
              if (!response || !digest) return
              const catalog = yield* decodeCatalog(response.text)
              if (Object.keys(catalog).length === 0) {
                yield* Effect.logWarning("Ignored empty models.dev catalog")
                return
              }
              const { snapshots, dateCosts } = yield* normalizeCatalog(catalog, true)
              yield* writeCache(snapshots, dateCosts, response.etag, digest)
              memory.pending = { snapshots, dateCosts }
              yield* invalidate
              yield* bus.publish(ModelsDev.Event.Refreshed, {}, { global: true })
            }),
          )
          .pipe(
            Effect.tapCause((cause) => Effect.logError("Failed to fetch models.dev", { cause })),
            Effect.ignore,
          )
      })

      if (fetch && !process.argv.includes("--get-yargs-completions"))
        yield* Effect.forkScoped(refresh().pipe(Effect.repeat(Schedule.spaced(ttl)), Effect.ignore))

      return Service.of({ get, refresh })
    }),
  )

export function configured(options?: Options) {
  return makeGlobalNode({
    service: Service,
    layer: layer(options),
    deps: [FSUtil.node, Bus.node, App.node, KV.node, httpClient],
  })
}

export const node = configured()

export * as ModelsDev from "./models-dev.js"