export * as ClaudeStatus from "./status.js"

import { Effect, Queue, Semaphore, Stream, SubscriptionRef } from "effect"
import type { ClaudeIO } from "./io.js"
import { ClaudeProbe } from "./probe.js"
import { ClaudeQueryOptions } from "./query-options.js"

type ContextWindow = { readonly id: string; readonly window: number }
type Switch = { readonly type: "context"; readonly configDir?: string; readonly context: ContextWindow }
type Ready = {
  readonly type: "ready"
  readonly probe: ClaudeProbe.Result
  readonly configDir?: string
  readonly fromChat?: boolean
  readonly context?: ContextWindow
}

export type State =
  | { readonly type: "checking" }
  | { readonly type: "missing" }
  | { readonly type: "failed"; readonly message: string }
  | Ready

export interface Interface {
  readonly state: SubscriptionRef.SubscriptionRef<State>
  readonly updates: Stream.Stream<Ready | Switch>
  readonly refresh: () => Effect.Effect<void>
  // What a chat's own process found on startup or a model switch
  readonly report: (next: State | Switch) => Effect.Effect<void>
}

// Locations using the same Claude runtime share the saved model catalog, so their chats supersede in-flight probes.
const chatReports = new WeakMap<ClaudeIO.Interface, number>()

export const make = Effect.fn("ClaudeStatus.make")(function* (
  io: ClaudeIO.Interface,
  connection: () => Effect.Effect<Record<string, string>>,
  configDirs: () => Effect.Effect<readonly string[]> = () => Effect.succeed([]),
) {
  const state = yield* SubscriptionRef.make<State>({ type: "checking" })
  const lock = yield* Semaphore.make(1)
  const reported = () => chatReports.get(io) ?? 0
  // Login has a current state, but the catalog needs every measurement in order.
  const updates = yield* Queue.unbounded<Ready | Switch>()
  const publish = Effect.fn(function* (next: State | Switch) {
    if (next.type !== "context") yield* SubscriptionRef.set(state, next)
    if (next.type === "ready" || next.type === "context") yield* Queue.offer(updates, next)
  })

  // Serialized so a reconnect checks again after startup, rather than racing it with an older account snapshot.
  const refresh = Effect.fn("ClaudeStatus.refresh")(function* () {
    // Capture this before waiting so a queued refresh cannot overwrite a chat accepted in the meantime.
    const started = reported()
    yield* lock.withPermit(
      Effect.gen(function* () {
        const executable = io.which()
        if (!executable) {
          if (started === reported()) yield* SubscriptionRef.set(state, { type: "missing" })
          return
        }
        const env = ClaudeQueryOptions.withoutDefaultFolder(yield* connection(), io)
        const next = yield* ClaudeProbe.run(ClaudeQueryOptions.base({ executable, io, connection: env })).pipe(
          Effect.map((probe): State => ({ type: "ready", probe, configDir: env.CLAUDE_CONFIG_DIR })),
          Effect.catch((error) =>
            Effect.logWarning("Claude Code login check failed", { cause: error.cause }).pipe(
              Effect.as<State>({
                type: "failed",
                message: error.cause instanceof Error ? error.cause.message : String(error.cause),
              }),
            ),
          ),
        )
        // A chat that reported while this probe was running has newer account and model information.
        if (started === reported()) yield* publish(next)
      }),
    )
  })

  // A model with its own configDir runs another account, which must not replace the provider's login, prices and models.
  // Every folder in the provider's list is its own, so those follow the folder a chat last started on.
  const report = Effect.fn("ClaudeStatus.report")(function* (next: State | Switch) {
    if (next.type === "ready" || next.type === "context") {
      const own = [yield* connection(), ...(yield* configDirs()).map((dir) => ({ CLAUDE_CONFIG_DIR: dir }))].map(
        (env) => ClaudeQueryOptions.withoutDefaultFolder(env, io).CLAUDE_CONFIG_DIR,
      )
      if (!own.some((dir) => dir === next.configDir)) return
    }
    if (next.type === "ready") chatReports.set(io, reported() + 1)
    yield* publish(next)
  })

  return { state, updates: Stream.fromQueue(updates), refresh, report } satisfies Interface
})
