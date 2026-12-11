export * as ProviderRefresh from "./refresh.js"

import { Cause, Duration, Effect, Equal, Exit, Fiber, FiberHandle, Scope, Semaphore, Stream } from "effect"
import { Bus } from "../../bus.js"
import { Credential } from "../../credential.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"

type Connection = Parameters<typeof IntegrationConnection.key>[0]

/** How a load asks `SharedCache.get` for its list. */
export type Options = Pick<SharedCache.Input<unknown, unknown>, "interval" | "force" | "onRetry">

/** Runs `effect` each time the active credential of `integrationID` switches, until the scope closes. */
export const onSwitch = <E, R>(integrationID: string, effect: Effect.Effect<unknown, E, R>) =>
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    yield* bus.subscribe(Credential.Event.Switched).pipe(
      Stream.filter((event) => event.data.integrationID === integrationID),
      Stream.runForEach(() => effect),
      Effect.forkScoped({ startImmediately: true }),
    )
  })

/** Runs `reload` when `load` reports that the derived state changed. */
export const reloadIfChanged = <E, R>(load: Effect.Effect<boolean, E, R>, reload: Effect.Effect<void>) =>
  load.pipe(Effect.flatMap((changed) => (changed ? reload : Effect.void)))

/**
 * After an account switch, applies the account's list from the cache at once, however old, while a forced load runs
 * alongside and is applied when it finishes. With nothing cached the first step joins the forced load, so one request
 * serves both; after a failed load the forced load is the retry.
 */
export const switched = <A>(load: (options: Options) => Effect.Effect<A>, apply: (next: A) => Effect.Effect<void>) =>
  Effect.gen(function* () {
    const fresh = yield* load({ force: true }).pipe(Effect.forkChild({ startImmediately: true }))
    yield* load({ interval: Duration.infinity }).pipe(Effect.flatMap(apply))
    yield* Fiber.join(fresh).pipe(Effect.flatMap(apply))
  })

/**
 * Keeps a Location's copy of a provider's shared list current: loads in the background at startup, on an account
 * switch (see `switched`) and every `interval`, and reloads providers only when the value changed. `load` passes the
 * options it gets to `SharedCache.get`. A switch replaces a waiting load. A value loaded for a connection that is no
 * longer active is dropped.
 */
export const start = Effect.fnUntraced(function* <A>(input: {
  readonly integrationID: string
  readonly initial: A
  readonly interval?: Duration.Input
  readonly active: Effect.Effect<Connection>
  readonly load: (
    current: A,
    options: Options,
  ) => Effect.Effect<{ readonly connection: Connection; readonly value: A; readonly poll?: boolean }>
  readonly reload: Effect.Effect<void>
}): Effect.fn.Return<
  { readonly current: A; readonly refresh: Effect.Effect<void> },
  never,
  Bus.Service | Provider.Service | Scope.Scope
> {
  const providers = yield* Provider.Service
  const releaseDiscovery = yield* providers.beginDiscovery
  const interval = input.interval ?? SharedCache.interval
  const lock = Semaphore.makeUnsafe(1)
  const loading = yield* FiberHandle.make<void, never>()
  const polling = yield* FiberHandle.make<void, never>()
  const state = { current: input.initial, discovering: true }
  const finishDiscovery = releaseDiscovery.pipe(
    Effect.andThen(
      Effect.sync(() => {
        state.discovering = false
      }),
    ),
  )
  const load = (options: Options) =>
    Effect.suspend(() =>
      input.load(state.current, { interval, ...options, onRetry: state.discovering ? finishDiscovery : undefined }),
    )
  const apply = (next: {
    readonly connection: Connection
    readonly value: A
    readonly poll?: boolean
  }): Effect.Effect<void> =>
    lock
      .withPermit(
        Effect.gen(function* () {
          if (IntegrationConnection.key(next.connection) !== IntegrationConnection.key(yield* input.active)) return
          yield* (next.poll ?? next.connection !== undefined)
            ? FiberHandle.run(
                polling,
                Effect.sleep(interval).pipe(
                  Effect.andThen(FiberHandle.run(loading, refresh, { onlyIfMissing: true })),
                  Effect.flatMap(Fiber.await),
                  Effect.forever,
                ),
                { onlyIfMissing: true },
              )
            : FiberHandle.clear(polling)
          if (!Equal.equals(next.value, state.current)) {
            state.current = next.value
            yield* input.reload
          }
          yield* finishDiscovery
        }),
      )
      .pipe(Effect.uninterruptible)
  // An interrupted load may have been replaced by an account switch or explicit refresh.
  const finishOnFailure = (exit: Exit.Exit<void>) =>
    Exit.isFailure(exit) && !Cause.hasInterruptsOnly(exit.cause) ? finishDiscovery : Effect.void
  const refresh = load({}).pipe(Effect.flatMap(apply), Effect.onExit(finishOnFailure))
  yield* onSwitch(
    input.integrationID,
    FiberHandle.run(loading, switched(load, apply).pipe(Effect.onExit(finishOnFailure))),
  )
  yield* FiberHandle.run(loading, refresh, { onlyIfMissing: true }).pipe(Effect.forkScoped)
  return {
    get current() {
      return state.current
    },
    refresh: FiberHandle.run(loading, refresh).pipe(Effect.asVoid),
  }
})
