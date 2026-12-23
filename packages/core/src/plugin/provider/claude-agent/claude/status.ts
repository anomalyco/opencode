export * as ClaudeStatus from "./status.js"

import { Effect, Queue, Semaphore, Stream, SubscriptionRef } from "effect"
import type { IntegrationConnection } from "../../../../integration/connection.js"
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

export type State = (
  | { readonly type: "checking" }
  | { readonly type: "missing" }
  | { readonly type: "failed"; readonly message: string }
  | Ready
) & { readonly credentialID?: string }

export interface Interface {
  readonly state: SubscriptionRef.SubscriptionRef<State>
  readonly updates: Stream.Stream<Ready | Switch>
  readonly refresh: (credentialID?: string) => Effect.Effect<void>
  readonly check: (credentialID: string) => Effect.Effect<void, Error>
  readonly configDir: () => Effect.Effect<string | undefined>
  // What a chat's own process found on startup or a model switch
  readonly report: (next: State | Switch) => Effect.Effect<void>
}

export const make = Effect.fn("ClaudeStatus.make")(function* (
  io: ClaudeIO.Interface,
  connection: () => Effect.Effect<Record<string, string>>,
  configDirs: () => Effect.Effect<readonly string[]> = () => Effect.succeed([]),
) {
  const state = yield* SubscriptionRef.make<State>({ type: "checking" })
  const lock = yield* Semaphore.make(1)
  // Login has a current state, but the catalog needs every measurement in order.
  const updates = yield* Queue.unbounded<Ready | Switch>()
  const publish = Effect.fn(function* (next: State | Switch) {
    if (next.type !== "context") yield* SubscriptionRef.set(state, next)
    if (next.type === "ready" || next.type === "context") yield* Queue.offer(updates, next)
  })

  const environment = () => connection().pipe(Effect.map((env) => ClaudeQueryOptions.withoutDefaultFolder(env, io)))
  const configDir = () => environment().pipe(Effect.map((env) => env.CLAUDE_CONFIG_DIR ?? io.env().CLAUDE_CONFIG_DIR))
  const probe = Effect.fn("ClaudeStatus.probe")(function* () {
    const executable = io.which()
    if (!executable) return { type: "missing" } as const
    const env = yield* environment()
    const options = ClaudeQueryOptions.base({ executable, io, connection: env })
    return yield* ClaudeProbe.run(options).pipe(
      Effect.map((probe): Ready => ({ type: "ready", probe, configDir: options.env?.CLAUDE_CONFIG_DIR })),
      Effect.catch((error) =>
        Effect.logWarning("Claude Code login check failed", { cause: error.cause }).pipe(
          Effect.as({
            type: "failed",
            message: error.cause instanceof Error ? error.cause.message : String(error.cause),
          } as const),
        ),
      ),
    )
  })

  // A reconnect must wait for any startup probe. The switch event can arrive after another account is active.
  const refresh = Effect.fn("ClaudeStatus.refresh")(function* (credentialID?: string) {
    const next = yield* probe()
    yield* publish(credentialID ? { ...next, credentialID } : next)
  }, lock.withPermit)
  const check = Effect.fn("ClaudeStatus.check")(function* (credentialID: string) {
    const next = yield* probe()
    const issue = problem(next)
    if (issue) return yield* Effect.fail(new Error(issue.message))
    if (next.type === "ready") {
      const error = ClaudeProbe.versionError(next.probe.version)
      if (error) return yield* Effect.fail(error)
      yield* publish({ ...next, credentialID })
    }
  }, lock.withPermit)

  // A model with its own configDir runs another account, which must not replace the provider's login, prices and models.
  // Every folder in the provider's list is its own, so those follow the folder a chat last started on.
  const report = Effect.fn("ClaudeStatus.report")(function* (next: State | Switch) {
    if (next.type === "ready" || next.type === "context") {
      const own = [yield* connection(), ...(yield* configDirs()).map((dir) => ({ CLAUDE_CONFIG_DIR: dir }))].map(
        (env) => ClaudeQueryOptions.withoutDefaultFolder(env, io).CLAUDE_CONFIG_DIR,
      )
      if (!own.some((dir) => dir === next.configDir)) return
    }
    yield* publish(next)
  })

  return { state, updates: Stream.fromQueue(updates), refresh, check, configDir, report } satisfies Interface
})

export function problem(state: State): IntegrationConnection.Status | undefined {
  if (state.type === "missing")
    return {
      status: "needs_auth",
      message: "Claude Code is not installed. Install it, then run `claude auth login`.",
      url: "https://code.claude.com/docs/en/setup",
    }
  if (state.type === "failed") return { status: "needs_auth", message: state.message }
  if (state.type === "ready" && !ClaudeProbe.isLoggedIn(state.probe.account))
    return { status: "needs_auth", message: ClaudeProbe.loginMessage(state.configDir) }
  return undefined
}
