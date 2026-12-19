import { describe, expect } from "bun:test"
import { Cause, Context, Deferred, Effect, Exit, Fiber, Layer, Option, Scope, Tracer } from "effect"
import { TestClock } from "effect/testing"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Bus } from "@opencode/core/bus"

import { Document, Info } from "@opencode/schema/config"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { Config } from "@opencode/core/config"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Instance } from "@opencode/core/instance"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { LocationActivity } from "@opencode/core/location-activity"
import { LocationLifecycle } from "@opencode/core/location-lifecycle"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionStore } from "@opencode/core/session/store"
import { AbsolutePath } from "@opencode/core/schema"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"

// Counts every instance the map opens and closes, default and private alike.
function host() {
  const state = { opened: 0, closed: 0 }
  const replacements = [
    Global.node.replace(tempGlobalLayer),
    Watcher.node.replace(Watcher.configured({ enabled: false })),
    offlineModels,
    LocationLifecycle.node.replace(
      LocationLifecycle.node.mapLayer((layer) =>
        layer.pipe(
          Layer.tap(() =>
            Effect.acquireRelease(
              Effect.sync(() => state.opened++),
              () => Effect.sync(() => state.closed++),
            ),
          ),
        ),
      ),
    ),
  ]
  return { state, layer: AppNodeBuilder.build(LocationServiceMap.node, replacements) }
}

const locationAt = Effect.fn(function* () {
  const dir = yield* tmpdirScoped()
  return Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
})

const register = (locations: LocationServiceMap.Interface, build: LocationServiceMap.PrivateBuild) =>
  locations.instances ? locations.instances(build) : Effect.die(new Error("no private instances"))

const plain: LocationServiceMap.PrivateBuild = (ref, _key, resolved) => Instance.layer(ref, { host: resolved })

const boot = (layer: Layer.Layer<Instance.Services, Instance.Error>) => Effect.scoped(Layer.build(layer))

describe("location services", () => {
  it.live("closes a Location invalidated while borrowed when the host closes", () =>
    Effect.gen(function* () {
      // Created before the host so its cleanup runs after the host closes.
      const ref = yield* locationAt()
      const fixture = host()
      const owner = yield* Scope.make()
      const locations = Context.get(yield* Layer.buildWithScope(fixture.layer, owner), LocationServiceMap.Service)
      const borrower = yield* Scope.make()
      yield* locations.contextEffect(ref).pipe(Scope.provide(borrower))

      yield* locations.invalidate(ref)
      expect(yield* locations.has(ref)).toBe(false)
      expect(fixture.state).toEqual({ opened: 1, closed: 0 })

      yield* Scope.close(owner, Exit.void)
      expect(fixture.state).toEqual({ opened: 1, closed: 1 })
      yield* Scope.close(borrower, Exit.void)
      expect(fixture.state).toEqual({ opened: 1, closed: 1 })
    }),
  )

  it.live("invalidates and reloads the default and every private instance at a Location", () =>
    Effect.gen(function* () {
      const ref = yield* locationAt()
      const fixture = host()
      const locations = Context.get(yield* Layer.build(fixture.layer), LocationServiceMap.Service)
      const privates = yield* register(locations, plain)
      yield* boot(locations.get(ref))
      yield* boot(privates.get(ref, "a"))
      yield* boot(privates.get(ref, "b"))
      expect(fixture.state).toEqual({ opened: 3, closed: 0 })

      yield* locations.reload
      expect(fixture.state).toEqual({ opened: 6, closed: 3 })
      expect(yield* locations.keys).toEqual([LocationServiceMap.canonical(ref)])
      expect(yield* privates.has(ref, "a")).toBe(true)
      expect(yield* privates.has(ref, "b")).toBe(true)

      yield* locations.invalidate(ref)
      expect(fixture.state).toEqual({ opened: 6, closed: 6 })
      expect(yield* locations.has(ref)).toBe(false)
      expect(yield* privates.has(ref, "a")).toBe(false)
      expect(yield* privates.has(ref, "b")).toBe(false)
      expect(yield* locations.keys).toEqual([])
    }),
  )

  it.live("detaches a private build invalidated while it is still configuring", () =>
    Effect.gen(function* () {
      const ref = yield* locationAt()
      const fixture = host()
      const locations = Context.get(yield* Layer.build(fixture.layer), LocationServiceMap.Service)
      const started = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const state = { attempts: 0 }
      const privates = yield* register(locations, (at, _key, resolved) =>
        Layer.unwrap(
          Effect.gen(function* () {
            state.attempts++
            if (state.attempts === 1) {
              yield* Deferred.succeed(started, undefined)
              yield* Deferred.await(release)
            }
            return Instance.layer(at, { host: resolved })
          }),
        ),
      )
      const lifecycle = (context: Context.Context<Instance.Services>) => Context.get(context, LocationLifecycle.Service)
      const borrower = yield* Scope.make()
      const stale = yield* Layer.buildWithScope(privates.get(ref, "k"), borrower).pipe(Effect.forkChild)
      yield* Deferred.await(started)

      yield* locations.invalidate(ref)
      expect(yield* privates.has(ref, "k")).toBe(false)
      const fresh = lifecycle(yield* boot(privates.get(ref, "k")))
      yield* Deferred.succeed(release, undefined)
      const detached = lifecycle(yield* Fiber.join(stale))

      expect(state.attempts).toBe(2)
      expect(detached.isClosed()).toBe(true)
      expect(fresh.isClosed()).toBe(false)
      expect(yield* privates.has(ref, "k")).toBe(true)
      yield* Scope.close(borrower, Exit.void)
      expect(yield* privates.has(ref, "k")).toBe(true)
      expect(fixture.state).toEqual({ opened: 2, closed: 1 })
    }),
  )

  it.live("reports each cached Location once by its canonical ref", () =>
    Effect.gen(function* () {
      const [shared, privateOnly] = [yield* locationAt(), yield* locationAt()]
      const fixture = host()
      const locations = Context.get(yield* Layer.build(fixture.layer), LocationServiceMap.Service)
      const privates = yield* register(locations, plain)
      const trailing = Location.Ref.make({ directory: AbsolutePath.make(`${shared.directory}/`) })
      yield* boot(locations.get(trailing))
      yield* boot(privates.get(shared, "a"))
      yield* boot(privates.get(privateOnly, "a"))

      const keys = yield* locations.keys
      expect(keys).toHaveLength(2)
      expect(keys).toContainEqual(LocationServiceMap.canonical(shared))
      expect(keys).toContainEqual(LocationServiceMap.canonical(privateOnly))
      expect(yield* locations.has(trailing)).toBe(true)
      expect(yield* locations.has(privateOnly)).toBe(true)
      expect(yield* privates.has(privateOnly, "b")).toBe(false)
      // Location lookups answer with the default instance only.
      expect(Option.isNone(yield* Effect.scoped(locations.contextEffectOption(privateOnly)))).toBe(true)
    }),
  )

  it.live("interrupts a detached in-flight configure build when the host closes", () =>
    Effect.gen(function* () {
      const ref = yield* locationAt()
      const fixture = host()
      const owner = yield* Scope.make()
      const locations = Context.get(yield* Layer.buildWithScope(fixture.layer, owner), LocationServiceMap.Service)
      const started = yield* Deferred.make<void>()
      let finalized = false
      const privates = yield* register(locations, (at, _key, resolved) =>
        Layer.unwrap(
          Effect.gen(function* () {
            yield* Effect.addFinalizer(() => Effect.sync(() => void (finalized = true)))
            yield* Deferred.succeed(started, undefined)
            return yield* Effect.never
          }).pipe(Effect.as(Instance.layer(at, { host: resolved }))),
        ),
      )
      const borrower = yield* Scope.make()
      const inflight = yield* Layer.buildWithScope(privates.get(ref, "stuck"), borrower).pipe(Effect.forkChild)
      yield* Deferred.await(started)

      // Detach while configure is still blocked, then close the host before the borrower releases.
      yield* locations.invalidate(ref)
      yield* Scope.close(owner, Exit.void)
      const exit = yield* Fiber.await(inflight)
      expect(Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)).toBe(true)
      expect(finalized).toBe(true)
      yield* Scope.close(borrower, Exit.void)
    }),
  )

  it.effect("honors retention and idle-timeout opt-out on private-only Locations during idle sweeps", () =>
    Effect.gen(function* () {
      const [retainedRef, optOutRef] = [yield* locationAt(), yield* locationAt()]
      const replacements = [
        Global.node.replace(tempGlobalLayer),
        Watcher.node.replace(Watcher.configured({ enabled: false })),
        offlineModels,
        LocationActivity.node.replace(
          makeGlobalNode({
            service: LocationActivity.Service,
            layer: LocationActivity.layer({ sweepInterval: "1 minute", timeToLive: "5 minutes" }),
            deps: [Bus.node, Job.node, LocationServiceMap.node, SessionExecution.node, SessionStore.node],
          }),
        ),
      ]
      const context = yield* Layer.build(
        AppNodeBuilder.build(LayerNode.group([LocationServiceMap.node, LocationActivity.node]), replacements),
      )
      const locations = Context.get(context, LocationServiceMap.Service)
      const privates = yield* register(locations, (ref, key, resolved) =>
        Instance.layer(ref, {
          host: resolved,
          replacements:
            key === "no-timeout"
              ? [
                  Config.node.replace(
                    Config.testLayer([
                      new Document({
                        type: "document",
                        info: new Info({
                          experimental: new ConfigExperimental.Info({ location_idle_timeout: false }),
                        }),
                      }),
                    ]),
                  ),
                ]
              : [],
        }),
      )

      const hold = yield* Scope.make()
      const retainedCtx = yield* boot(privates.get(retainedRef, "retained"))
      yield* Context.get(retainedCtx, LocationLifecycle.Service).retain.pipe(Scope.provide(hold))
      yield* boot(privates.get(optOutRef, "no-timeout"))

      // Advance well past the 5m TTL: neither private-only Location should be evicted.
      yield* TestClock.adjust("10 minutes")
      expect(yield* privates.has(retainedRef, "retained")).toBe(true)
      expect(yield* privates.has(optOutRef, "no-timeout")).toBe(true)

      // Once retention drops, the retained Location sweeps cleanly while the opt-out Location stays cached.
      yield* Scope.close(hold, Exit.void)
      yield* TestClock.adjust("10 minutes")
      expect(yield* privates.has(retainedRef, "retained")).toBe(false)
      expect(yield* privates.has(optOutRef, "no-timeout")).toBe(true)
    }),
  )

  it.effect("isolates a dying sibling build so it neither kills the idle sweep nor hides a healthy sibling", () =>
    Effect.gen(function* () {
      const [sharedRef, idleRef] = [yield* locationAt(), yield* locationAt()]
      const started = yield* Deferred.make<void>()
      const fail = yield* Deferred.make<void>()
      const replacements = [
        Global.node.replace(tempGlobalLayer),
        Watcher.node.replace(Watcher.configured({ enabled: false })),
        offlineModels,
        LocationActivity.node.replace(
          makeGlobalNode({
            service: LocationActivity.Service,
            layer: LocationActivity.layer({ sweepInterval: "1 minute", timeToLive: "5 minutes" }),
            deps: [Bus.node, Job.node, LocationServiceMap.node, SessionExecution.node, SessionStore.node],
          }),
        ),
      ]
      const context = yield* Layer.build(
        AppNodeBuilder.build(LayerNode.group([LocationServiceMap.node, LocationActivity.node]), replacements),
      )
      const locations = Context.get(context, LocationServiceMap.Service)
      const privates = yield* register(locations, (ref, key, resolved) =>
        key === "broken"
          ? Layer.unwrap(
              Effect.gen(function* () {
                yield* Deferred.succeed(started, undefined)
                yield* Deferred.await(fail)
                return yield* Effect.die(new Error("configure crashed"))
              }),
            )
          : Instance.layer(ref, { host: resolved }),
      )

      const hold = yield* Scope.make()
      const retainedCtx = yield* boot(privates.get(sharedRef, "healthy"))
      yield* Context.get(retainedCtx, LocationLifecycle.Service).retain.pipe(Scope.provide(hold))
      yield* boot(locations.get(idleRef))

      // Kick off a broken sibling at the same Location; let it die during the sweep.
      const broken = yield* boot(privates.get(sharedRef, "broken")).pipe(Effect.exit, Effect.forkChild)
      yield* Deferred.await(started)
      const sweep = yield* TestClock.adjust("1 minute").pipe(Effect.forkChild)
      yield* Deferred.succeed(fail, undefined)
      const brokenExit = yield* Fiber.join(broken)
      expect(Exit.isFailure(brokenExit)).toBe(true)
      yield* Fiber.join(sweep)

      // Sweep fiber must still be alive: advance past TTL and verify idleRef evicts while healthy retained sibling stays.
      yield* TestClock.adjust("10 minutes")
      expect(yield* locations.has(idleRef)).toBe(false)
      expect(yield* locations.has(sharedRef)).toBe(true)
      expect(yield* privates.has(sharedRef, "healthy")).toBe(true)
      yield* Scope.close(hold, Exit.void)
    }),
  )

  it.effect("clears the caller's parent span when lazily booting a location", () =>
    Effect.gen(function* () {
      let seen: Option.Option<Tracer.AnySpan> = Option.none()
      const ref = yield* locationAt()
      const context = yield* Layer.build(
        AppNodeBuilder.build(LocationServiceMap.node, [
          Global.node.replace(tempGlobalLayer),
          Watcher.node.replace(Watcher.configured({ enabled: false })),
          offlineModels,
          LocationLifecycle.node.replace(
            LocationLifecycle.node.mapLayer((layer) =>
              layer.pipe(
                Layer.tap(() =>
                  Effect.gen(function* () {
                    seen = yield* Effect.serviceOption(Tracer.ParentSpan)
                  }),
                ),
              ),
            ),
          ),
        ]),
      )
      const locations = Context.get(context, LocationServiceMap.Service)
      yield* boot(locations.get(ref)).pipe(Effect.withSpan("first-request"))
      expect(Option.isNone(seen)).toBe(true)
    }),
  )

  it.live("clears active refcount in has() after a sole private build fails", () =>
    Effect.gen(function* () {
      const ref = yield* locationAt()
      const fixture = host()
      const locations = Context.get(yield* Layer.build(fixture.layer), LocationServiceMap.Service)
      const privates = yield* register(locations, () => Layer.unwrap(Effect.die(new Error("boom"))))
      const exit = yield* Effect.exit(boot(privates.get(ref, "broken")))
      expect(Exit.isFailure(exit)).toBe(true)
      expect(yield* locations.has(ref)).toBe(false)
      expect(yield* privates.has(ref, "broken")).toBe(false)
    }),
  )

  it.live("shares one Bus listener across loaded Locations and unsubscribes once all close", () =>
    Effect.gen(function* () {
      const [first, second] = [yield* locationAt(), yield* locationAt()]
      const counts = { active: 0, subscribed: 0 }
      const trackedBus = Bus.node.mapLayer((layer) =>
        Layer.effect(
          Bus.Service,
          Effect.gen(function* () {
            const inner = yield* Bus.Service
            return Bus.Service.of({
              ...inner,
              listen: (listener) =>
                Effect.map(inner.listen(listener), (unsubscribe) => {
                  counts.active++
                  counts.subscribed++
                  return Effect.tap(unsubscribe, () =>
                    Effect.sync(() => {
                      counts.active--
                    }),
                  )
                }),
            })
          }),
        ).pipe(Layer.provide(layer)),
      )
      const context = yield* Layer.build(
        AppNodeBuilder.build(LocationServiceMap.node, [
          Global.node.replace(tempGlobalLayer),
          Watcher.node.replace(Watcher.configured({ enabled: false })),
          offlineModels,
          Bus.node.replace(trackedBus),
        ]),
      )
      const locations = Context.get(context, LocationServiceMap.Service)
      const privates = yield* register(locations, plain)
      yield* boot(locations.get(first))
      const afterFirst = counts.active
      yield* boot(privates.get(first, "p"))
      yield* boot(locations.get(second))
      expect(counts.active).toBe(afterFirst)

      yield* locations.invalidate(first)
      expect(counts.active).toBe(afterFirst)
      yield* locations.invalidate(second)
      expect(counts.active).toBe(afterFirst - 1)

      // Booting a fresh Location re-subscribes the shared dispatcher cleanly.
      const beforeReopen = counts.subscribed
      yield* boot(locations.get(first))
      expect(counts.subscribed).toBe(beforeReopen + 1)
      expect(counts.active).toBe(afterFirst)
    }),
  )

  it.live("unsubscribes duplicate Bus listener when Locations subscribe concurrently", () =>
    Effect.gen(function* () {
      const [first, second] = [yield* locationAt(), yield* locationAt()]
      const counts = { active: 0, subscribed: 0, unsubscribed: 0 }
      let gate: { readonly both: Deferred.Deferred<void>; readonly release: Deferred.Deferred<void>; waiting: number } | undefined
      const trackedBus = Bus.node.mapLayer((layer) =>
        Layer.effect(
          Bus.Service,
          Effect.gen(function* () {
            const inner = yield* Bus.Service
            return Bus.Service.of({
              ...inner,
              listen: (listener) =>
                Effect.gen(function* () {
                  if (gate) {
                    const current = gate
                    current.waiting++
                    if (current.waiting === 2) yield* Deferred.succeed(current.both, undefined)
                    yield* Deferred.await(current.release)
                  }
                  const unsubscribe = yield* inner.listen(listener)
                  counts.active++
                  counts.subscribed++
                  return Effect.tap(unsubscribe, () =>
                    Effect.sync(() => {
                      counts.active--
                      counts.unsubscribed++
                    }),
                  )
                }),
            })
          }),
        ).pipe(Layer.provide(layer)),
      )
      const context = yield* Layer.build(
        AppNodeBuilder.build(LocationServiceMap.node, [
          Global.node.replace(tempGlobalLayer),
          Watcher.node.replace(Watcher.configured({ enabled: false })),
          offlineModels,
          Bus.node.replace(trackedBus),
        ]),
      )
      const locations = Context.get(context, LocationServiceMap.Service)
      // Establish baseline and release the shared dispatcher so both concurrent boots race to subscribe.
      yield* boot(locations.get(first))
      const afterFirst = counts.active
      yield* locations.invalidate(first)
      expect(counts.active).toBe(afterFirst - 1)

      const both = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      gate = { both, release, waiting: 0 }
      const beforeSub = counts.subscribed
      const beforeUnsub = counts.unsubscribed

      const fiberA = yield* Effect.forkChild(boot(locations.get(first)))
      const fiberB = yield* Effect.forkChild(boot(locations.get(second)))
      yield* Deferred.await(both)
      gate = undefined
      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(fiberA)
      yield* Fiber.join(fiberB)

      expect(counts.subscribed).toBe(beforeSub + 2)
      expect(counts.unsubscribed).toBe(beforeUnsub + 1)
      expect(counts.active).toBe(afterFirst)

      yield* locations.invalidate(first)
      expect(counts.active).toBe(afterFirst)
      yield* locations.invalidate(second)
      expect(counts.active).toBe(afterFirst - 1)
    }),
  )
})
