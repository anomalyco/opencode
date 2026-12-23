import { Clock, Duration, Effect, Option, Stream } from "effect"
import { incompleteStreamError } from "./executor-service.js"
import * as ProviderShared from "../protocols/shared.js"
import { parseTimeouts } from "../schema/options.js"
import { AIError, type HttpContext, type LLMRequest, type StreamEvent } from "../schema/index.js"

export interface TimeoutBudget {
  readonly snapshot: () => {
    readonly pending: number
    readonly version: number
    readonly generation: number
    readonly changedAt: number
  }
  readonly version: () => number
  readonly suspend: Effect.Effect<void>
  readonly release: (reset?: boolean) => Effect.Effect<void>
  readonly waitForChange: (version: number) => Effect.Effect<void>
}

/** Tracks phases that must not consume the semantic idle budget, such as waits for response headers. */
export const makeTimeoutBudget = (options?: { readonly suspended?: boolean }): TimeoutBudget => {
  let pending = options?.suspended ? 1 : 0
  let version = 0
  let generation = 0
  let changedAt = 0
  const waiters = new Set<() => void>()
  const notify = () => {
    version++
    const current = Array.from(waiters)
    waiters.clear()
    for (const waiter of current) waiter()
  }
  return {
    snapshot: () => ({ pending, version, generation, changedAt }),
    version: () => version,
    suspend: Effect.gen(function* () {
      changedAt = yield* Clock.currentTimeMillis
      pending++
      notify()
    }),
    release: (reset = true) =>
      Effect.gen(function* () {
        changedAt = yield* Clock.currentTimeMillis
        pending = Math.max(0, pending - 1)
        if (reset) generation++
        notify()
      }),
    waitForChange: (seen) =>
      Effect.suspend(() =>
        seen !== version
          ? Effect.void
          : Effect.callback<void>((resume) => {
              const waiter = () => resume(Effect.void)
              waiters.add(waiter)
              return Effect.sync(() => {
                waiters.delete(waiter)
              })
            }),
      ),
  }
}

export const requireTerminalEvent = (route: string) => (events: Stream.Stream<StreamEvent, AIError>) =>
  Stream.suspend(() => {
    let terminal = false
    return events.pipe(
      Stream.mapEffect((event) => {
        // Raw events carry provider frames that may trail the terminal event.
        if (terminal && event.type !== "raw")
          return Effect.fail(
            ProviderShared.eventError(route, `Provider emitted ${event.type} after the terminal event`),
          )
        if (event.type === "finish") terminal = true
        return Effect.succeed(event)
      }),
      Stream.onEnd(Effect.suspend(() => (terminal ? Effect.void : Effect.fail(incompleteStreamError())))),
    )
  })

export interface SemanticTimeoutOptions {
  readonly getIdleTimeout?: () => Duration.Duration | undefined
  readonly getHttp?: () => HttpContext | undefined
  readonly getBudget?: () => TimeoutBudget | undefined
}

// Only semantic events prove the model is making progress; keepalives, pings and lifecycle frames leave the timer running.
export const semanticChunkTimeout =
  (route: string, request: LLMRequest, options: SemanticTimeoutOptions = {}) =>
  (events: Stream.Stream<StreamEvent, AIError>) =>
    Stream.transformPull(events, (pull) =>
      Effect.gen(function* () {
        const budget = options.getBudget?.()
        let idleMs = 0
        let seenProgress = false
        let lastEvent = "none"
        let seenGeneration = budget?.snapshot().generation ?? 0
        let pullSpent = 0
        let activeSince: number | undefined

        const syncBudget = (now: number) => {
          if (!budget) {
            if (activeSince === undefined) activeSince = now
            return
          }
          const state = budget.snapshot()
          if (state.generation !== seenGeneration) {
            seenGeneration = state.generation
            idleMs = 0
            pullSpent = 0
            activeSince = state.pending > 0 ? undefined : Math.min(state.changedAt, now)
          }
          if (state.pending > 0) {
            if (activeSince !== undefined) {
              const until = Math.min(state.changedAt, now)
              pullSpent += Math.max(0, until - activeSince)
              activeSince = undefined
            }
          } else if (activeSince === undefined) {
            activeSince = now
          }
        }

        const resolveLimit = () =>
          options.getIdleTimeout?.() ?? Option.getOrUndefined(parseTimeouts(request.http?.timeout))?.chunk

        const fail = (timeoutMs: number) =>
          Effect.gen(function* () {
            const http = options.getHttp?.()
            yield* Effect.logWarning("model stream idle timeout", {
              route,
              model: `${request.model.provider}/${request.model.id}`,
              timeoutMs,
              phase: seenProgress ? "idle" : "ttft",
              lastEvent,
              ...(http ? { url: http.url, status: http.status } : {}),
            })
            return yield* Effect.fail(
              new AIError({
                reason: new AIError.Timeout({
                  message: seenProgress
                    ? "Timed out waiting for model output"
                    : "Timed out waiting for first model output",
                  operation: "read",
                  scope: "chunk",
                  timeoutMs,
                  url: http?.url,
                  http,
                }),
              }),
            )
          })

        return Effect.gen(function* () {
          const pullStart = yield* Clock.currentTimeMillis
          pullSpent = 0
          activeSince = budget?.snapshot().pending ? undefined : pullStart
          syncBudget(pullStart)

          if (!budget || budget.snapshot().pending === 0) {
            const limit = resolveLimit()
            if (limit !== undefined && Duration.isFinite(limit)) {
              const rawTimeoutMs = Math.max(0, Duration.toMillis(limit))
              const timeoutMs = Math.min(Number.MAX_SAFE_INTEGER, Math.ceil(rawTimeoutMs))
              if (idleMs >= rawTimeoutMs) return yield* fail(timeoutMs)
            }
          }

          const watchdog: Effect.Effect<never, AIError> = Effect.gen(function* () {
            while (true) {
              const now = yield* Clock.currentTimeMillis
              syncBudget(now)
              if (budget && budget.snapshot().pending > 0) {
                const seenVersion = budget.snapshot().version
                yield* budget.waitForChange(seenVersion)
                continue
              }
              const limit = resolveLimit()
              if (limit === undefined || !Duration.isFinite(limit)) {
                if (budget) {
                  const seenVersion = budget.snapshot().version
                  yield* budget.waitForChange(seenVersion)
                  continue
                }
                return yield* Effect.never
              }
              const rawTimeoutMs = Math.max(0, Duration.toMillis(limit))
              const timeoutMs = Math.min(Number.MAX_SAFE_INTEGER, Math.ceil(rawTimeoutMs))
              const spent = idleMs + pullSpent + (activeSince !== undefined ? Math.max(0, now - activeSince) : 0)
              if (spent >= rawTimeoutMs) return yield* fail(timeoutMs)
              const remaining = rawTimeoutMs - spent
              const sleep = Effect.sleep(Duration.millis(remaining))
              if (budget) {
                const seenVersion = budget.snapshot().version
                yield* Effect.raceFirst(sleep, budget.waitForChange(seenVersion))
              } else {
                yield* sleep
              }
            }
          })

          const chunk = yield* Effect.raceFirst(pull, watchdog)

          const now = yield* Clock.currentTimeMillis
          syncBudget(now)
          idleMs += pullSpent + (activeSince !== undefined ? Math.max(0, now - activeSince) : 0)
          pullSpent = 0
          activeSince = now
          for (const event of chunk) {
            lastEvent = event.type
            if (event.type === "raw") continue
            seenProgress = true
            idleMs = 0
          }
          return chunk
        })
      }),
    )
