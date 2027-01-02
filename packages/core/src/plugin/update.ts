export * as PluginUpdate from "./update.js"

import { Context, Deferred, Effect, Exit, Layer, PubSub, Result, Scope, Stream } from "effect"
import { Npm } from "@opencode/util/npm"
import { EffectFlock } from "@opencode/util/effect-flock"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { KeyedMutex } from "../effect/keyed-mutex.js"

/** How often package plugins are checked for newer versions. */
export const interval = 24 * 60 * 60 * 1_000

interface Change {
  readonly target: string
  readonly outdated: boolean
  readonly updating: boolean
}

interface Check {
  /** Whether a newer version is available. A failed check keeps the previous result. */
  readonly outdated: boolean
  /** Why the check failed. */
  readonly error?: string
}

export interface Interface {
  readonly check: (target: string, options?: { readonly refresh?: boolean }) => Effect.Effect<Check>
  readonly update: (target: string) => Effect.Effect<void, Npm.InstallFailedError | EffectFlock.LockError>
  readonly changes: () => Stream.Stream<Change>
  /** Emits the number of each new check interval. Checks after it ask the registry or Git remote again. */
  readonly intervals: () => Stream.Stream<number>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/PluginUpdate") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const npm = yield* Npm.Service
    const scope = yield* Scope.Scope
    const locks = KeyedMutex.makeUnsafe<string>()
    const running = new Map<string, Deferred.Deferred<void, Npm.InstallFailedError | EffectFlock.LockError>>()
    // A result stays fresh until its interval ends, however late in the interval it was checked. A fixed age from the
    // check would still be fresh when the next interval starts, skipping that interval's check.
    const status = new Map<string, Check & { readonly cycle: number }>()
    const changes = yield* PubSub.unbounded<Change>()
    const intervals = yield* PubSub.unbounded<number>()
    let cycle = 0
    if (npm !== Npm.unsupportedService) {
      yield* Effect.sleep(interval).pipe(
        Effect.andThen(Effect.suspend(() => PubSub.publish(intervals, ++cycle))),
        Effect.forever,
        Effect.forkScoped,
      )
    }

    return Service.of({
      check: (target, options) =>
        locks.withLock(target)(
          Effect.gen(function* () {
            const checking = cycle
            const previous = status.get(target)
            if (!options?.refresh && previous?.cycle === checking) return previous
            const result = yield* npm.check(target).pipe(
              Effect.tapCause((cause) => Effect.logWarning("failed to check plugin update", { target, cause })),
              Effect.result,
            )
            const checked = Result.isSuccess(result)
              ? { outdated: result.success, cycle: checking }
              : { outdated: previous?.outdated ?? false, error: result.failure.message, cycle: checking }
            status.set(target, checked)
            if ((previous?.outdated ?? false) !== checked.outdated)
              yield* PubSub.publish(changes, { target, outdated: checked.outdated, updating: false })
            return checked
          }),
        ),
      // Callers that arrive while an update of the same target runs join it: every location sharing the target asks
      // for the same release, so running it again after the first finished would only reinstall it. The update runs in
      // the layer's scope, not in the fiber of whichever caller started it, so interrupting one caller only stops its
      // own wait.
      update: (target) =>
        Effect.suspend(() => {
          const pending = running.get(target)
          if (pending) return Deferred.await(pending)
          const done = Deferred.makeUnsafe<void, Npm.InstallFailedError | EffectFlock.LockError>()
          running.set(target, done)
          // Serialize per target so a concurrent check cannot interleave with the update.
          const run = locks
            .withLock(target)(
              Effect.gen(function* () {
                const outdated = status.get(target)?.outdated ?? false
                yield* PubSub.publish(changes, { target, outdated, updating: true })
                yield* npm.update(target).pipe(
                  Effect.tap(() => Effect.sync(() => status.delete(target))),
                  Effect.onExit((exit) =>
                    PubSub.publish(changes, {
                      target,
                      outdated: Exit.isSuccess(exit) ? false : outdated,
                      updating: false,
                    }),
                  ),
                )
              }),
            )
            .pipe(
              Effect.onExit((exit) =>
                Effect.sync(() => {
                  running.delete(target)
                  Deferred.doneUnsafe(done, exit)
                }),
              ),
            )
          return run.pipe(Effect.forkIn(scope, { startImmediately: true }), Effect.andThen(Deferred.await(done)))
        }),
      changes: () => Stream.fromPubSub(changes),
      intervals: () => Stream.fromPubSub(intervals),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [Npm.node] })
