export * as SessionSearchBuild from "./search-build.js"

import { Cause, Clock, Context, Effect, Exit, Latch, Layer } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Database } from "../database/database.js"
import { SessionSearchIndex } from "./search-index.js"

export interface Interface {
  /**
   * Waits for {@link start}, then runs the one-time build of existing history from its persisted cursor and
   * periodically drains `session_search_dirty` afterward. The server forks it, like `Automation.Service.run`, so it
   * runs once per server process and never in a Durable Object. A build that failed before is retried once.
   */
  readonly run: Effect.Effect<void>
  /** Lets {@link run} go, once a location has the `sqlite_fts` flag on. Later calls do nothing. */
  readonly start: Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionSearchBuild") {}

/** Pause between transactions so requests waiting on the JS thread or the write lock get a turn. */
const PAUSE = "5 millis"
const BUSY = "1 second"
/** Interval between background drains of `session_search_dirty`; searches also flush up to a small budget. */
const DRAIN_INTERVAL = "5 minutes"
/** Rows in a row that fail on their own before the failure is taken to be the database's, not the rows'. */
const MAX_FAILURES = 3

type ChunkOptions<T> = { readonly limit?: number; readonly skip?: T; readonly onTarget?: (target: T) => void }
type ChunkResult = { readonly done: boolean; readonly skipped?: boolean }

const retryOnBusy = <A, E>(effect: Effect.Effect<A, E>): Effect.Effect<A, E> =>
  effect.pipe(
    Effect.catchCause((cause) =>
      SessionSearchIndex.isBusy(cause)
        ? Effect.sleep(BUSY).pipe(Effect.andThen(() => retryOnBusy(effect)))
        : Effect.failCause(cause),
    ),
  )

const retryOnStorage = <A, E>(label: string, effect: Effect.Effect<A, E>): Effect.Effect<A, E> =>
  retryOnBusy(effect).pipe(
    Effect.catchCause((cause) =>
      !Cause.hasInterrupts(cause) && SessionSearchIndex.isTransientStorage(cause)
        ? Effect.logWarning(`session search ${label} deferred due to storage error`, { cause }).pipe(
            Effect.andThen(Effect.sleep(DRAIN_INTERVAL)),
            Effect.andThen(() => retryOnStorage(label, effect)),
          )
        : Effect.failCause(cause),
    ),
  )

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const database = yield* Database.Service
    const db = database.db
    const started = yield* Latch.make()

    const pump = <T>(label: "build" | "drain", step: (options?: ChunkOptions<T>) => Effect.Effect<ChunkResult>) =>
      Effect.gen(function* () {
        const stats = { chunks: 0, slowest: 0, single: 0, failures: 0 }
        const defer = (cause: Cause.Cause<unknown>) =>
          Effect.logWarning(`session search ${label} deferred due to storage error`, { cause }).pipe(
            Effect.as({ status: "deferred" as const, chunks: stats.chunks, slowest: stats.slowest }),
          )
        const chunk = (options?: ChunkOptions<T>) =>
          retryOnBusy(
            Effect.gen(function* () {
              const now = yield* Clock.currentTimeMillis
              const result = yield* step(options)
              return { ...result, ms: (yield* Clock.currentTimeMillis) - now }
            }),
          )
        while (true) {
          // A row that fails on its own is retried alone, so one bad row only skips itself.
          const seen: { target?: T } = {}
          const single = stats.single > 0
          const exit = yield* chunk(
            single
              ? {
                  limit: 1,
                  onTarget: (target) => {
                    seen.target = target
                  },
                }
              : undefined,
          ).pipe(Effect.exit)
          if (Exit.isSuccess(exit)) {
            stats.chunks++
            stats.slowest = Math.max(stats.slowest, exit.value.ms)
            stats.single = Math.max(0, stats.single - 1)
            stats.failures = 0
            if (exit.value.done) return { status: "done" as const, chunks: stats.chunks, slowest: stats.slowest }
            yield* Effect.sleep(PAUSE)
            continue
          }
          if (Cause.hasInterrupts(exit.cause)) return yield* Effect.failCause(exit.cause)
          if (SessionSearchIndex.isTransientStorage(exit.cause)) return yield* defer(exit.cause)
          if (!single) {
            stats.single = SessionSearchIndex.ChunkLimit
            continue
          }
          stats.failures++
          if (stats.failures >= MAX_FAILURES) {
            yield* retryOnBusy(SessionSearchIndex.fail(db, Cause.pretty(exit.cause)))
            yield* Effect.logError(`session search ${label} failed`, { cause: exit.cause })
            return { status: "failed" as const, chunks: stats.chunks, slowest: stats.slowest }
          }
          if (seen.target === undefined) continue
          const skipped = yield* chunk({ limit: 1, skip: seen.target }).pipe(Effect.exit)
          if (Exit.isFailure(skipped)) {
            if (!Cause.hasInterrupts(skipped.cause) && SessionSearchIndex.isTransientStorage(skipped.cause))
              return yield* defer(skipped.cause)
            return yield* Effect.failCause(skipped.cause)
          }
          if (skipped.value.skipped === true) {
            yield* Effect.logWarning("session search skipped a row it could not index", { cause: exit.cause })
            continue
          }
          if (skipped.value.skipped === false) stats.failures--
        }
      })

    const run = Effect.gen(function* () {
      yield* started.await
      const ensured = yield* retryOnStorage("ensure", SessionSearchIndex.ensure(db))
      if (ensured.status === "unsupported") {
        yield* Effect.logWarning("session search is not supported by this SQLite", { reason: ensured.reason })
        return
      }
      if (ensured.status !== "ready") return
      if (ensured.state.status === "failed") yield* retryOnStorage("retry", SessionSearchIndex.retry(db))
      while (true) {
        const state = yield* retryOnBusy(SessionSearchIndex.state(db))
        if (!SessionSearchIndex.current(state) || state.status === "failed") return
        if (state.status === "building") {
          const began = yield* Clock.currentTimeMillis
          yield* Effect.logInfo("session search build started")
          const built = yield* pump<SessionSearchIndex.BuildTarget>("build", (options) =>
            SessionSearchIndex.buildChunk(db, options),
          )
          if (built.status === "failed") return
          if (built.status === "deferred") {
            yield* Effect.sleep(DRAIN_INTERVAL)
            continue
          }
          const finished = yield* retryOnBusy(SessionSearchIndex.state(db))
          if (!SessionSearchIndex.current(finished) || finished.status === "failed") return
          yield* Effect.logInfo("session search build finished", {
            ms: (yield* Clock.currentTimeMillis) - began,
            chunks: built.chunks,
            slowestChunkMs: built.slowest,
            skipped: finished.skipped,
          })
        }
        const drained = yield* pump<SessionSearchIndex.DirtyTarget>("drain", (options) =>
          SessionSearchIndex.drainChunk(db, options),
        )
        if (drained.status === "failed") return
        yield* Effect.sleep(DRAIN_INTERVAL)
      }
    }).pipe(
      Effect.catchCauseIf(
        (cause) => !Cause.hasInterrupts(cause),
        (cause) => Effect.logError("session search build stopped", { cause }),
      ),
    )

    return Service.of({ run, start: started.open })
  }),
)

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [Database.node],
})
