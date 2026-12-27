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

type ChunkOptions = { readonly limit?: number; readonly skip?: boolean }

const retryOnBusy = <A, E>(effect: Effect.Effect<A, E>): Effect.Effect<A, E> =>
  effect.pipe(
    Effect.catchCause((cause) =>
      SessionSearchIndex.isBusy(cause)
        ? Effect.sleep(BUSY).pipe(Effect.andThen(() => retryOnBusy(effect)))
        : Effect.failCause(cause),
    ),
  )

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const database = yield* Database.Service
    const db = database.db
    const started = yield* Latch.make()

    const pump = Effect.fnUntraced(function* (
      label: "build" | "drain",
      step: (options?: ChunkOptions) => Effect.Effect<{ readonly done: boolean }>,
    ) {
      const stats = { chunks: 0, slowest: 0, single: 0, failures: 0 }
      const chunk = (options?: ChunkOptions) =>
        retryOnBusy(
          Effect.gen(function* () {
            const now = yield* Clock.currentTimeMillis
            const result = yield* step(options)
            return { ...result, ms: (yield* Clock.currentTimeMillis) - now }
          }),
        )
      while (true) {
        // A row that fails on its own is retried alone, so one bad row only skips itself.
        const exit = yield* chunk({ limit: stats.single > 0 ? 1 : undefined }).pipe(Effect.exit)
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
        if (SessionSearchIndex.isTransientStorage(exit.cause)) {
          yield* Effect.logWarning(`session search ${label} deferred due to storage error`, { cause: exit.cause })
          return { status: "deferred" as const, chunks: stats.chunks, slowest: stats.slowest }
        }
        if (stats.single === 0) {
          stats.single = SessionSearchIndex.ChunkLimit
          continue
        }
        stats.failures++
        if (stats.failures >= MAX_FAILURES) {
          yield* retryOnBusy(SessionSearchIndex.fail(db, Cause.pretty(exit.cause)))
          yield* Effect.logError(`session search ${label} failed`, { cause: exit.cause })
          return { status: "failed" as const, chunks: stats.chunks, slowest: stats.slowest }
        }
        const skipped = yield* chunk({ limit: 1, skip: true }).pipe(Effect.exit)
        if (Exit.isFailure(skipped)) {
          if (Cause.hasInterrupts(skipped.cause)) return yield* Effect.failCause(skipped.cause)
          if (SessionSearchIndex.isTransientStorage(skipped.cause)) {
            yield* Effect.logWarning(`session search ${label} deferred due to storage error`, { cause: skipped.cause })
            return { status: "deferred" as const, chunks: stats.chunks, slowest: stats.slowest }
          }
          return yield* Effect.failCause(skipped.cause)
        }
        yield* Effect.logWarning("session search skipped a row it could not index", { cause: exit.cause })
      }
    })

    const build = Effect.gen(function* () {
      const began = yield* Clock.currentTimeMillis
      const totals = { chunks: 0, slowest: 0 }
      yield* Effect.logInfo("session search build started")
      while (true) {
        const result = yield* pump("build", (options) => SessionSearchIndex.buildChunk(db, options))
        totals.chunks += result.chunks
        totals.slowest = Math.max(totals.slowest, result.slowest)
        if (result.status === "failed") return "failed" as const
        if (result.status === "deferred") {
          yield* Effect.sleep(DRAIN_INTERVAL)
          const state = yield* retryOnBusy(SessionSearchIndex.state(db))
          if (!SessionSearchIndex.current(state) || state.status === "failed") return "failed" as const
          if (state.status === "done") return "done" as const
          continue
        }
        const state = yield* retryOnBusy(SessionSearchIndex.state(db))
        yield* Effect.logInfo("session search build finished", {
          ms: (yield* Clock.currentTimeMillis) - began,
          chunks: totals.chunks,
          slowestChunkMs: totals.slowest,
          skipped: state && "skipped" in state ? state.skipped : 0,
        })
        return "done" as const
      }
    })

    const run = Effect.gen(function* () {
      yield* started.await
      const ensured = yield* retryOnBusy(SessionSearchIndex.ensure(db))
      if (ensured.status === "unsupported") {
        yield* Effect.logWarning("session search is not supported by this SQLite", { reason: ensured.reason })
        return
      }
      if (ensured.status !== "ready") return
      if (ensured.state.status === "failed") yield* retryOnBusy(SessionSearchIndex.retry(db))
      if (ensured.state.status !== "done" && (yield* build) === "failed") return
      while (true) {
        const drained = yield* pump("drain", (options) => SessionSearchIndex.drainChunk(db, options))
        if (drained.status === "failed") return
        const state = yield* retryOnBusy(SessionSearchIndex.state(db))
        if (!SessionSearchIndex.current(state) || state.status === "failed") return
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
