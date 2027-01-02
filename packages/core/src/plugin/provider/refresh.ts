export * as ProviderRefresh from "./refresh.js"

import { Context, Duration, Effect, Equal, Fiber, FiberHandle, Latch, Layer, Option, Scope, Semaphore, Stream } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Bus } from "../../bus.js"
import { Credential } from "../../credential.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { SharedCache } from "../../shared-cache.js"

type Connection = Parameters<typeof IntegrationConnection.key>[0]

/** How a load asks `SharedCache.get` for its list. */
export type Options = { readonly interval?: Duration.Input; readonly force?: boolean }

/**
 * A provider config reload another part of the app can ask a plugin for, such as usage limits seeing a Go
 * subscription the cached Console config predates. A plugin registers it at activation; a caller never waits for one
 * to load.
 */
export interface Interface {
  readonly beginDiscovery: (providerID: string) => Effect.Effect<Effect.Effect<void>, never, Scope.Scope>
  readonly pendingDiscovery: (providerID: string) => Effect.Effect<Effect.Effect<void> | undefined>
  /** Registers how to reload `integrationID`'s provider config, until the scope closes. */
  readonly register: (integrationID: string, refresh: Effect.Effect<void>) => Effect.Effect<void, never, Scope.Scope>
  /** Runs the registered reload in the background, or does nothing while no plugin has registered one. */
  readonly request: (integrationID: string) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ProviderRefresh") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const scope = yield* Effect.scope
    const refreshes = new Map<string, Effect.Effect<void>>()
    const pending = new Map<string, Set<Latch.Latch>>()
    return Service.of({
      beginDiscovery: (providerID) =>
        Effect.acquireRelease(
          Effect.sync(() => {
            const latch = Latch.makeUnsafe()
            const latches = pending.get(providerID) ?? new Set()
            latches.add(latch)
            pending.set(providerID, latches)
            const ref = { released: false }
            return Effect.sync(() => {
              if (ref.released) return
              ref.released = true
              latches.delete(latch)
              if (latches.size === 0 && pending.get(providerID) === latches) pending.delete(providerID)
              latch.openUnsafe()
            })
          }),
          (done) => done,
        ),
      pendingDiscovery: (providerID) =>
        Effect.sync(() => {
          const latches = pending.get(providerID)
          return latches === undefined || latches.size === 0
            ? undefined
            : Effect.raceAll(Array.from(latches, (latch) => latch.await))
        }),
      register: (integrationID, refresh) =>
        Effect.acquireRelease(
          Effect.sync(() => {
            refreshes.set(integrationID, refresh)
          }),
          () =>
            Effect.sync(() => {
              if (refreshes.get(integrationID) === refresh) refreshes.delete(integrationID)
            }),
        ),
      // Forked: the caller answers its own request instead of waiting on a Console fetch it did not ask to complete.
      request: (integrationID) =>
        Effect.suspend(() => refreshes.get(integrationID) ?? Effect.void).pipe(Effect.forkIn(scope), Effect.asVoid),
    })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [] })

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
  readonly discoveryProviderID?: string
  readonly initial: A
  readonly interval?: Duration.Input
  readonly active: Effect.Effect<Connection>
  readonly load: (
    current: A,
    options: Options,
  ) => Effect.Effect<{ readonly connection: Connection; readonly value: A; readonly poll?: boolean }>
  readonly reload: Effect.Effect<void>
}): Effect.fn.Return<
  { readonly current: A; readonly refresh: Effect.Effect<void>; readonly settled: Effect.Effect<void> },
  never,
  Bus.Service | Scope.Scope | Service
> {
  const interval = input.interval ?? SharedCache.interval
  const lock = Semaphore.makeUnsafe(1)
  const loading = yield* FiberHandle.make<void, never>()
  const polling = yield* FiberHandle.make<void, never>()
  const state = { current: input.initial }
  const load = (options: Options) => Effect.suspend(() => input.load(state.current, { interval, ...options }))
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
          if (Equal.equals(next.value, state.current)) return
          state.current = next.value
          yield* input.reload
        }),
      )
      .pipe(Effect.uninterruptible)
  const refresh = load({}).pipe(Effect.flatMap(apply))
  yield* onSwitch(input.integrationID, FiberHandle.run(loading, switched(load, apply)))
  const refreshes = yield* Service
  const ready =
    input.discoveryProviderID === undefined ? undefined : yield* refreshes.beginDiscovery(input.discoveryProviderID)
  // Yield before running so callers can finish registering transforms, while keeping the fiber visible to `settled`.
  yield* FiberHandle.run(loading, Effect.yieldNow.pipe(Effect.andThen(refresh)), { onlyIfMissing: true })
  const settled: Effect.Effect<void> = Effect.suspend(() => {
    const fiber = FiberHandle.getUnsafe(loading)
    if (Option.isNone(fiber)) return Effect.void
    // A switch or manual refresh replaces the running fiber, so keep waiting until the handle is empty.
    return Fiber.await(fiber.value).pipe(Effect.andThen(settled))
  })
  if (ready !== undefined) yield* settled.pipe(Effect.andThen(ready), Effect.forkScoped)
  return {
    get current() {
      return state.current
    },
    refresh: FiberHandle.run(loading, refresh).pipe(Effect.asVoid),
    settled,
  }
})
