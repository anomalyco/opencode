import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { Bus } from "@opencode/core/bus"
import { LocationWatcher } from "@opencode/core/filesystem/location-watcher"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { LocationActivity } from "@opencode/core/location-activity"
import { LocationLifecycle } from "@opencode/core/location-lifecycle"
import { LocationServiceMap } from "@opencode/core/location-services"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionStore } from "@opencode/core/session/store"
import { LocationEvent } from "@opencode/schema/location-event"
import { makeGlobalNode, makeLocationNode } from "@opencode/util/effect/app-node"
import { Clock, Context, Deferred, Duration, Effect, Exit, Fiber, Layer, Option, Scope } from "effect"
import { openCoreApp, type CoreApp } from "./harness"
import simple, {
  buildLocationLayer,
  getLocTracker,
  isLocationLifecycleAction,
  lifecycleIdOf,
  LOCATION_SLOTS,
  locationLifecycleAct,
  locationLifecycleCheck,
  locationLifecycleChoices,
  locationLifecycleObserve,
  locationLifecycleReply,
  locationLifecycleState,
  locationRef,
  type LocationLifecycleAction,
  type LocationLifecycleServices,
  type LocationLifecycleSnap,
  type LocationLifecycleState,
  type LocationSlot,
  type RefVariant,
} from "./location-lifecycle.simple.tear"

const VARIANTS: readonly RefVariant[] = ["trailing-slash", "explicit-undefined", "dot-segment"]
const liveClock = Clock.Clock.defaultValue()

interface BootGate {
  readonly entered: Deferred.Deferred<number>
  readonly release: Deferred.Deferred<void>
  readonly failOnRelease: boolean
}
interface BootRecord {
  readonly bootId: number
  readonly slot: LocationSlot
  finalized: boolean
}
interface DetControl {
  activityOffsetMs: number
  nextBootId: number
  sweepBusy: boolean
  readonly busySlots: Set<LocationSlot>
  readonly activeSlots: Record<LocationSlot, number>
  readonly dirToSlot: Map<string, LocationSlot>
  readonly failNext: Set<LocationSlot>
  readonly gates: Map<LocationSlot, BootGate>
  readonly boots: Map<number, BootRecord>
  readonly bootByLc: WeakMap<object, number>
  readonly attachedBuses: WeakSet<Bus.Interface>
  readonly shutdownCounts: Record<LocationSlot, number>
  readonly borrows: Map<
    string,
    {
      readonly slot: LocationSlot
      readonly lifecycleId: number
      readonly bootId: number | null
      readonly scope: Scope.Closeable
    }
  >
}

const controls = new WeakMap<CoreApp<LocationLifecycleServices>, DetControl>()
function getCtrl(app: CoreApp<LocationLifecycleServices>): DetControl {
  const c = controls.get(app)
  if (!c) throw new Error("missing DetControl")
  return c
}

function ensureShutdownListener(ctrl: DetControl) {
  return Effect.gen(function* () {
    const bus = yield* Bus.Service
    if (ctrl.attachedBuses.has(bus)) return
    ctrl.attachedBuses.add(bus)
    yield* bus.listen((ev) => {
      if (ev.type !== LocationEvent.Shutdown.type || !ev.location) return Effect.void
      const slot = ctrl.dirToSlot.get(LocationServiceMap.canonical(ev.location).directory)
      if (!slot) return Effect.void
      return Effect.sync(() => {
        ctrl.shutdownCounts[slot] += 1
      })
    })
  })
}

type DetailedAction =
  | LocationLifecycleAction
  | { readonly op: "locd:getVariant"; readonly slot: LocationSlot; readonly variant: RefVariant }
  | { readonly op: "locd:invalidateVariant"; readonly slot: LocationSlot; readonly variant: RefVariant }
  | { readonly op: "locd:borrow"; readonly slot: LocationSlot; readonly variant: RefVariant }
  | { readonly op: "locd:releaseBorrow"; readonly borrowId: string }
  | { readonly op: "locd:inflightRace"; readonly slot: LocationSlot; readonly mode: "invalidate" | "replace" }
  | { readonly op: "locd:failBoot"; readonly slot: LocationSlot; readonly mode: "retry" | "replace" }
  | { readonly op: "locd:multiRetain"; readonly slot: LocationSlot }
  | { readonly op: "locd:doubleShutdown"; readonly slot: LocationSlot }
  | { readonly op: "locd:idleSweep" }

interface DetailedState extends LocationLifecycleState {
  activeBorrows: Record<
    string,
    { readonly slot: LocationSlot; readonly lifecycleId: number; readonly bootId: number | null }
  >
  detachedBoots: Record<string, { readonly slot: LocationSlot; readonly lifecycleId: number }>
}
interface DetailedSnap extends LocationLifecycleSnap {
  readonly bootFinalized: Record<string, boolean>
}

function resetControl(ctrl: DetControl) {
  for (const g of ctrl.gates.values()) Deferred.doneUnsafe(g.release, Exit.void)
  ctrl.gates.clear()
  ctrl.failNext.clear()
  ctrl.busySlots.clear()
  ctrl.activeSlots["loc-0"] = 0
  ctrl.activeSlots["loc-1"] = 0
  ctrl.activeSlots["loc-2"] = 0
  ctrl.sweepBusy = false
  ctrl.activityOffsetMs = 0
  ctrl.boots.clear()
  ctrl.borrows.clear()
  ctrl.shutdownCounts["loc-0"] = 0
  ctrl.shutdownCounts["loc-1"] = 0
  ctrl.shutdownCounts["loc-2"] = 0
}

async function runDetailedAct(
  app: CoreApp<LocationLifecycleServices>,
  ctrl: DetControl,
  action: DetailedAction,
): Promise<unknown> {
  if (isLocationLifecycleAction(action)) return locationLifecycleAct(app, action)
  if (action.op === "locd:getVariant") {
    const ref = locationRef(app, action.slot, action.variant)
    if (ctrl.busySlots.has(action.slot)) return { op: action.op, skipped: true }
    return app.run(
      Effect.gen(function* () {
        const map = yield* LocationServiceMap.Service
        const tracker = getLocTracker(map)
        const epochBefore = tracker.epochs[action.slot]
        const ctx = yield* map.contextEffect(ref).pipe(Effect.scoped)
        const lc = Context.get(ctx, LocationLifecycle.Service)
        return {
          op: action.op,
          slot: action.slot,
          id: lifecycleIdOf(tracker, lc),
          closed: lc.isClosed(),
          canonicalMatches:
            LocationServiceMap.canonical(ref).directory ===
            LocationServiceMap.canonical(locationRef(app, action.slot)).directory,
          epochBefore,
          epochAfter: tracker.epochs[action.slot],
        }
      }),
    )
  }
  if (action.op === "locd:invalidateVariant") {
    if (ctrl.busySlots.has(action.slot)) return { op: action.op, skipped: true }
    return app.run(
      Effect.gen(function* () {
        const map = yield* LocationServiceMap.Service
        const tracker = getLocTracker(map)
        const prev = yield* map
          .contextEffectOption(locationRef(app, action.slot))
          .pipe(Effect.map(Option.map((c) => Context.get(c, LocationLifecycle.Service))), Effect.scoped)
        tracker.epochs[action.slot] += 1
        yield* map.invalidate(locationRef(app, action.slot, action.variant))
        if (Option.isNone(prev))
          return { op: action.op, slot: action.slot, prevId: null, prevBootId: null, prevClosed: null, awaitOk: true }
        const awaitOk = Option.isSome(yield* prev.value.awaitShutdown.pipe(Effect.timeoutOption(Duration.seconds(1))))
        return {
          op: action.op,
          slot: action.slot,
          prevId: lifecycleIdOf(tracker, prev.value),
          prevBootId: ctrl.bootByLc.get(prev.value) ?? null,
          prevClosed: prev.value.isClosed(),
          awaitOk,
        }
      }),
    )
  }
  if (action.op === "locd:borrow") {
    if (ctrl.busySlots.has(action.slot)) return { op: action.op, skipped: true }
    const borrowId = app.nextId("bor")
    return app.run(
      Effect.gen(function* () {
        const map = yield* LocationServiceMap.Service
        const tracker = getLocTracker(map)
        const epochBefore = tracker.epochs[action.slot]
        const scope = yield* Scope.make()
        const ctx = yield* map.contextEffect(locationRef(app, action.slot, action.variant)).pipe(Scope.provide(scope))
        const lc = Context.get(ctx, LocationLifecycle.Service)
        const id = lifecycleIdOf(tracker, lc)
        const bootId = ctrl.bootByLc.get(lc) ?? null
        ctrl.borrows.set(borrowId, { slot: action.slot, lifecycleId: id, bootId, scope })
        return {
          op: action.op,
          slot: action.slot,
          borrowId,
          id,
          bootId,
          closed: lc.isClosed(),
          raced: epochBefore !== tracker.epochs[action.slot],
        }
      }),
    )
  }
  if (action.op === "locd:releaseBorrow") {
    const entry = ctrl.borrows.get(action.borrowId)
    if (!entry) return { op: action.op, borrowId: action.borrowId, released: false }
    ctrl.borrows.delete(action.borrowId)
    await app.run(Scope.close(entry.scope, Exit.void))
    return { op: action.op, borrowId: action.borrowId, released: true, bootId: entry.bootId }
  }
  if (action.op === "locd:inflightRace") {
    if (ctrl.busySlots.has(action.slot) || ctrl.sweepBusy || ctrl.activeSlots[action.slot] > 0)
      return { op: action.op, skipped: true }
    ctrl.busySlots.add(action.slot)
    try {
      const ref = locationRef(app, action.slot)
      return await app.run(
        Effect.gen(function* () {
          const map = yield* LocationServiceMap.Service
          const tracker = getLocTracker(map)
          tracker.epochs[action.slot] += 1
          yield* map.invalidate(ref)
          const gate: BootGate = {
            entered: yield* Deferred.make<number>(),
            release: yield* Deferred.make<void>(),
            failOnRelease: false,
          }
          ctrl.gates.set(action.slot, gate)
          const detachedFiber = yield* map.contextEffect(ref).pipe(
            Effect.map((c) => Context.get(c, LocationLifecycle.Service)),
            Effect.scoped,
            Effect.exit,
            Effect.forkDetach({ startImmediately: true }),
          )
          const entered = yield* Deferred.await(gate.entered).pipe(Effect.timeoutOption(Duration.seconds(1)))
          if (Option.isNone(entered)) {
            ctrl.gates.delete(action.slot)
            yield* Deferred.succeed(gate.release, undefined).pipe(Effect.ignore)
            return { op: action.op, skipped: true }
          }
          tracker.epochs[action.slot] += 1
          yield* map.invalidate(ref)
          const replLc =
            action.mode === "replace"
              ? Context.get(yield* map.contextEffect(ref).pipe(Effect.scoped), LocationLifecycle.Service)
              : null
          const replId = replLc ? lifecycleIdOf(tracker, replLc) : null
          yield* Deferred.succeed(gate.release, undefined).pipe(Effect.ignore)
          const detachedExit = yield* Fiber.await(detachedFiber).pipe(Effect.timeoutOption(Duration.seconds(2)))
          if (
            Option.isNone(detachedExit) ||
            Exit.isFailure(detachedExit.value) ||
            Exit.isFailure(detachedExit.value.value)
          )
            return { op: action.op, skipped: false, mode: action.mode, detachedOk: false }
          const detachedLc = detachedExit.value.value.value
          const detachedId = lifecycleIdOf(tracker, detachedLc)
          const awaitOk = Option.isSome(yield* detachedLc.awaitShutdown.pipe(Effect.timeoutOption(Duration.seconds(1))))
          return {
            op: action.op,
            skipped: false,
            slot: action.slot,
            mode: action.mode,
            detachedOk: true,
            detachedId,
            detachedClosed: detachedLc.isClosed(),
            awaitOk,
            replId,
            replDistinct: replId === null || replId !== detachedId,
            replLive: replLc === null || !replLc.isClosed(),
            replCached: replLc ? yield* map.has(ref) : true,
            epoch: tracker.epochs[action.slot],
          }
        }),
      )
    } finally {
      ctrl.busySlots.delete(action.slot)
    }
  }
  if (action.op === "locd:failBoot") {
    if (ctrl.busySlots.has(action.slot) || ctrl.sweepBusy || ctrl.activeSlots[action.slot] > 0)
      return { op: action.op, skipped: true }
    ctrl.busySlots.add(action.slot)
    try {
      const ref = locationRef(app, action.slot)
      return await app.run(
        Effect.gen(function* () {
          const map = yield* LocationServiceMap.Service
          const tracker = getLocTracker(map)
          tracker.epochs[action.slot] += 1
          yield* map.invalidate(ref)
          if (action.mode === "retry") {
            ctrl.failNext.add(action.slot)
            const first = yield* map.contextEffect(ref).pipe(Effect.scoped, Effect.exit)
            yield* Effect.sleep("10 millis")
            const evicted = !(yield* map.has(ref))
            const second = yield* map.contextEffect(ref).pipe(
              Effect.map((c) => Context.get(c, LocationLifecycle.Service)),
              Effect.scoped,
              Effect.exit,
            )
            return {
              op: action.op,
              skipped: false,
              slot: action.slot,
              mode: action.mode,
              firstFailed: Exit.isFailure(first),
              evicted,
              retryOk: Exit.isSuccess(second) && !second.value.isClosed(),
              retryId: Exit.isSuccess(second) ? lifecycleIdOf(tracker, second.value) : null,
              epoch: tracker.epochs[action.slot],
            }
          }
          const gate: BootGate = {
            entered: yield* Deferred.make<number>(),
            release: yield* Deferred.make<void>(),
            failOnRelease: true,
          }
          ctrl.gates.set(action.slot, gate)
          const failFiber = yield* map
            .contextEffect(ref)
            .pipe(Effect.scoped, Effect.exit, Effect.forkDetach({ startImmediately: true }))
          const entered = yield* Deferred.await(gate.entered).pipe(Effect.timeoutOption(Duration.seconds(1)))
          if (Option.isNone(entered)) {
            ctrl.gates.delete(action.slot)
            yield* Deferred.succeed(gate.release, undefined).pipe(Effect.ignore)
            return { op: action.op, skipped: true }
          }
          tracker.epochs[action.slot] += 1
          yield* map.invalidate(ref)
          const replLc = Context.get(yield* map.contextEffect(ref).pipe(Effect.scoped), LocationLifecycle.Service)
          const replId = lifecycleIdOf(tracker, replLc)
          yield* Deferred.succeed(gate.release, undefined).pipe(Effect.ignore)
          const failExit = yield* Fiber.await(failFiber).pipe(Effect.timeoutOption(Duration.seconds(2)))
          yield* Effect.sleep("10 millis")
          const firstFailed =
            Option.isSome(failExit) && Exit.isSuccess(failExit.value) && Exit.isFailure(failExit.value.value)
          return {
            op: action.op,
            skipped: false,
            slot: action.slot,
            mode: action.mode,
            firstFailed,
            preserved: yield* map.has(ref),
            replLive: !replLc.isClosed(),
            replId,
            epoch: tracker.epochs[action.slot],
          }
        }),
      )
    } finally {
      ctrl.busySlots.delete(action.slot)
    }
  }
  if (action.op === "locd:multiRetain") {
    if (ctrl.busySlots.has(action.slot)) return { op: action.op, skipped: true }
    return app.run(
      Effect.gen(function* () {
        const map = yield* LocationServiceMap.Service
        const tracker = getLocTracker(map)
        const lc = Context.get(
          yield* map.contextEffect(locationRef(app, action.slot)).pipe(Effect.scoped),
          LocationLifecycle.Service,
        )
        const id = lifecycleIdOf(tracker, lc)
        const s1 = yield* Scope.make()
        const s2 = yield* Scope.make()
        yield* lc.retain.pipe(Scope.provide(s1))
        yield* lc.retain.pipe(Scope.provide(s2))
        const both = lc.isRetained()
        yield* Scope.close(s1, Exit.void)
        const afterOne = lc.isRetained()
        yield* Scope.close(s2, Exit.void)
        const afterTwo = lc.isRetained()
        const otherRetains = [...tracker.retains.values()].some((r) => r.lifecycleId === id)
        return { op: action.op, slot: action.slot, both, afterOne, afterTwo, otherRetains }
      }),
    )
  }
  if (action.op === "locd:doubleShutdown") {
    if (ctrl.busySlots.has(action.slot)) return { op: action.op, skipped: true }
    const ref = locationRef(app, action.slot)
    return app.run(
      Effect.gen(function* () {
        yield* ensureShutdownListener(ctrl)
        const map = yield* LocationServiceMap.Service
        const tracker = getLocTracker(map)
        const opt = yield* map
          .contextEffectOption(ref)
          .pipe(Effect.map(Option.map((c) => Context.get(c, LocationLifecycle.Service))), Effect.scoped)
        if (Option.isNone(opt)) return { op: action.op, skipped: true }
        const lc = opt.value
        const before = ctrl.shutdownCounts[action.slot]
        yield* Effect.all([lc.shutdown, lc.shutdown], { concurrency: 2 })
        const awaitOk = Option.isSome(yield* lc.awaitShutdown.pipe(Effect.timeoutOption(Duration.seconds(1))))
        const delta = ctrl.shutdownCounts[action.slot] - before
        tracker.epochs[action.slot] += 1
        yield* map.invalidate(ref)
        return {
          op: action.op,
          skipped: false,
          slot: action.slot,
          id: lifecycleIdOf(tracker, lc),
          closed: lc.isClosed(),
          awaitOk,
          delta,
        }
      }),
    )
  }
  if (ctrl.sweepBusy || ctrl.busySlots.size > 0 || LOCATION_SLOTS.some((s) => ctrl.activeSlots[s] > 0))
    return { op: action.op, skipped: true }
  ctrl.sweepBusy = true
  try {
    return await app.run(
      Effect.gen(function* () {
        const map = yield* LocationServiceMap.Service
        const tracker = getLocTracker(map)
        const before: {
          slot: LocationSlot
          lc: LocationLifecycle.Service["Service"]
          id: number
          retained: boolean
          epoch: number
        }[] = []
        for (const slot of LOCATION_SLOTS) {
          const opt = yield* map
            .contextEffectOption(locationRef(app, slot))
            .pipe(Effect.map(Option.map((c) => Context.get(c, LocationLifecycle.Service))), Effect.scoped)
          if (Option.isSome(opt))
            before.push({
              slot,
              lc: opt.value,
              id: lifecycleIdOf(tracker, opt.value),
              retained: opt.value.isRetained(),
              epoch: tracker.epochs[slot],
            })
        }
        if (before.length === 0) return { op: action.op, skipped: true }
        ctrl.activityOffsetMs += 2 * 3_600_000
        for (let i = 0; i < 25; i += 1) {
          yield* Effect.sleep("20 millis")
          if (before.every((b) => b.lc.isRetained() || b.lc.isClosed())) break
        }
        const evicted: { slot: LocationSlot; prevId: number }[] = []
        let retainedOk = true
        let idleOk = true
        for (const b of before) {
          const stillHas = yield* map.has(locationRef(app, b.slot))
          if (b.retained && b.lc.isRetained()) {
            if (tracker.epochs[b.slot] === b.epoch && (!stillHas || b.lc.isClosed())) retainedOk = false
            continue
          }
          if (!b.lc.isRetained()) {
            if (b.lc.isClosed()) {
              tracker.epochs[b.slot] += 1
              evicted.push({ slot: b.slot, prevId: b.id })
            } else idleOk = false
          }
        }
        return { op: action.op, skipped: false, retainedOk, idleOk, evicted }
      }),
    )
  } finally {
    ctrl.sweepBusy = false
  }
}

const detailedHost = host<CoreApp<LocationLifecycleServices>, DetailedAction, unknown, DetailedSnap>({
  open: async (_ctx: HostCtx) => {
    const ctrl: DetControl = {
      activityOffsetMs: 0,
      nextBootId: 1,
      sweepBusy: false,
      busySlots: new Set(),
      activeSlots: { "loc-0": 0, "loc-1": 0, "loc-2": 0 },
      dirToSlot: new Map(),
      failNext: new Set(),
      gates: new Map(),
      boots: new Map(),
      bootByLc: new WeakMap(),
      attachedBuses: new WeakSet(),
      shutdownCounts: { "loc-0": 0, "loc-1": 0, "loc-2": 0 },
      borrows: new Map(),
    }
    const activityClock: Clock.Clock = {
      currentTimeMillisUnsafe: () => liveClock.currentTimeMillisUnsafe() + ctrl.activityOffsetMs,
      currentTimeMillis: Effect.sync(() => liveClock.currentTimeMillisUnsafe() + ctrl.activityOffsetMs),
      currentTimeNanosUnsafe: () => liveClock.currentTimeNanosUnsafe() + BigInt(ctrl.activityOffsetMs) * 1_000_000n,
      currentTimeNanos: Effect.sync(
        () => liveClock.currentTimeNanosUnsafe() + BigInt(ctrl.activityOffsetMs) * 1_000_000n,
      ),
      monotonicTimeNanosUnsafe: () => liveClock.monotonicTimeNanosUnsafe(),
      monotonicTimeNanos: liveClock.monotonicTimeNanos,
      sleep: (d) => liveClock.sleep(d),
    }
    const app = await openCoreApp<LocationLifecycleServices>({
      prefix: "loc-lifecycle-det",
      buildLayer: (ctx) => {
        ctrl.dirToSlot.clear()
        for (const slot of LOCATION_SLOTS)
          ctrl.dirToSlot.set(
            LocationServiceMap.canonical(Location.Ref.make({ directory: AbsolutePath.make(ctx.dir(slot)) })).directory,
            slot,
          )
        const bootHookNode = makeLocationNode({
          service: LocationWatcher.Service,
          layer: Layer.effect(
            LocationWatcher.Service,
            Effect.gen(function* () {
              const loc = yield* Location.Service
              const lc = yield* LocationLifecycle.Service
              const slot = ctrl.dirToSlot.get(
                LocationServiceMap.canonical(Location.Ref.make({ directory: loc.directory })).directory,
              )
              if (!slot) return LocationWatcher.Service.of({})
              const bootId = ctrl.nextBootId++
              const rec: BootRecord = { bootId, slot, finalized: false }
              ctrl.boots.set(bootId, rec)
              ctrl.bootByLc.set(lc, bootId)
              yield* Effect.addFinalizer(() =>
                Effect.sync(() => {
                  rec.finalized = true
                }),
              )
              const gate = ctrl.gates.get(slot)
              if (gate) {
                ctrl.gates.delete(slot)
                yield* Deferred.succeed(gate.entered, bootId).pipe(Effect.ignore)
                yield* Deferred.await(gate.release)
                if (gate.failOnRelease) return yield* Effect.die(new Error(`gated boot fail ${slot}`))
              }
              if (ctrl.failNext.delete(slot)) return yield* Effect.die(new Error(`boot fail ${slot}`))
              return LocationWatcher.Service.of({})
            }),
          ),
          deps: [Location.node, LocationLifecycle.node],
        })
        const activityNode = makeGlobalNode({
          service: LocationActivity.Service,
          layer: LocationActivity.layer({ timeToLive: Duration.hours(1), sweepInterval: "20 millis" }).pipe(
            Layer.provide(Layer.succeed(Clock.Clock, activityClock)),
          ),
          deps: [Bus.node, Job.node, LocationServiceMap.node, SessionExecution.node, SessionStore.node],
        })
        return buildLocationLayer(ctx, [
          LocationWatcher.node.replace(bootHookNode),
          LocationActivity.node.replace(activityNode),
        ])
      },
      beforeStop: async () => {
        resetControl(ctrl)
      },
    })
    controls.set(app, ctrl)
    return app
  },
  close: (app) => app.close(),
  act: async (app, action) => {
    const ctrl = getCtrl(app)
    const slot =
      "slot" in action && typeof action.slot === "string" && (LOCATION_SLOTS as readonly string[]).includes(action.slot)
        ? (action.slot as LocationSlot)
        : undefined
    const isExclusive = action.op === "locd:inflightRace" || action.op === "locd:failBoot"
    // Reserve the slot synchronously before any await so a gated/failing boot or sweep never races
    // an already-started non-exclusive action on the same slot (and vice versa).
    if (!isExclusive && slot) {
      if (ctrl.busySlots.has(slot) || ctrl.sweepBusy) return { op: action.op, skipped: true }
      ctrl.activeSlots[slot] += 1
    }
    try {
      return await runDetailedAct(app, ctrl, action)
    } finally {
      if (!isExclusive && slot) ctrl.activeSlots[slot] = Math.max(0, ctrl.activeSlots[slot] - 1)
    }
  },

  observe: async (app) => {
    const ctrl = getCtrl(app)
    await app.run(ensureShutdownListener(ctrl))
    const base = await locationLifecycleObserve(app)
    return { ...base, bootFinalized: Object.fromEntries([...ctrl.boots].map(([id, b]) => [String(id), b.finalized])) }
  },
})

export default test({
  ...simple,
  id: "location-lifecycle-detailed",
  maxSteps: 28,
  concurrency: 2,
  hosts: { app: detailedHost },
  state: (): DetailedState => ({ ...locationLifecycleState(), activeBorrows: {}, detachedBoots: {} }),
  choices: (w): Choice<DetailedAction>[] => {
    const out: Choice<DetailedAction>[] = [...locationLifecycleChoices(w.state, w.snapshots.app, w.step)]
    const variant = VARIANTS[w.step % VARIANTS.length]
    for (const slot of LOCATION_SLOTS) {
      out.push(
        choice({ op: "locd:getVariant", slot, variant }, 2),
        choice({ op: "locd:invalidateVariant", slot, variant }, 2),
        choice({ op: "locd:borrow", slot, variant }, 2),
        choice({ op: "locd:inflightRace", slot, mode: w.step % 2 === 0 ? "invalidate" : "replace" }, 2),
        choice({ op: "locd:failBoot", slot, mode: w.step % 2 === 0 ? "retry" : "replace" }, 2),
        choice({ op: "locd:multiRetain", slot }, 2),
        choice({ op: "locd:doubleShutdown", slot }, 2),
      )
    }
    for (const borrowId of Object.keys(w.state.activeBorrows).slice(0, 3))
      out.push(choice({ op: "locd:releaseBorrow", borrowId }, 3))
    out.push(choice({ op: "locd:idleSweep" }, 2))
    return out
  },
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, sent, raw) => {
    const r = raw as Record<string, unknown>
    if (r.skipped) return
    if (String(r.op) === "core:restart") {
      locationLifecycleReply(w.state, raw)
      w.state.activeBorrows = {}
      w.state.detachedBoots = {}
      return
    }
    if (isLocationLifecycleAction(sent.action)) {
      locationLifecycleReply(w.state, raw)
      if (sent.action.op === "loc:invalidate" && r.prevId !== null) {
        for (const b of Object.values(w.state.activeBorrows)) {
          if (b.lifecycleId === r.prevId && b.bootId !== null)
            w.state.detachedBoots[String(b.bootId)] = { slot: b.slot, lifecycleId: b.lifecycleId }
        }
      }
      return
    }
    const op = String(r.op)
    if (op === "locd:getVariant") {
      assert(r.canonicalMatches === true, "locd.canonical-match", JSON.stringify(r))
      if (r.epochBefore !== r.epochAfter) return
      assert(r.closed === false, "locd.variant-live", JSON.stringify(r))
      const prev = w.state.locCached[r.slot as LocationSlot]
      if (prev && prev.epoch === r.epochBefore) {
        assert(prev.id === r.id, "locd.variant-same-identity", JSON.stringify({ prev, r }))
        return
      }
      w.state.locCached[r.slot as LocationSlot] = { id: r.id as number, epoch: r.epochBefore as number, retains: [] }
      return
    }
    if (op === "locd:invalidateVariant") {
      assert(r.awaitOk === true, "locd.inv-variant-await", JSON.stringify(r))
      if (r.prevId !== null) {
        assert(r.prevClosed === true, "locd.inv-variant-closed", JSON.stringify(r))
        w.state.locClosed[String(r.prevId)] = r.slot as LocationSlot
        if (r.prevBootId !== null)
          w.state.detachedBoots[String(r.prevBootId)] = {
            slot: r.slot as LocationSlot,
            lifecycleId: r.prevId as number,
          }
      }
      delete w.state.locCached[r.slot as LocationSlot]
      return
    }
    if (op === "locd:borrow") {
      if (!r.raced) assert(r.closed === false, "locd.borrow-live", JSON.stringify(r))
      w.state.activeBorrows[String(r.borrowId)] = {
        slot: r.slot as LocationSlot,
        lifecycleId: r.id as number,
        bootId: r.bootId as number | null,
      }
      return
    }
    if (op === "locd:releaseBorrow") {
      delete w.state.activeBorrows[String(r.borrowId)]
      return
    }
    if (op === "locd:inflightRace") {
      assert(
        r.detachedOk === true && r.detachedClosed === true && r.awaitOk === true,
        "locd.inflight-detached-closed",
        JSON.stringify(r),
      )
      assert(
        r.replDistinct === true && r.replLive === true && r.replCached === true,
        "locd.inflight-repl-live",
        JSON.stringify(r),
      )
      w.state.locClosed[String(r.detachedId)] = r.slot as LocationSlot
      if (r.replId !== null) {
        w.state.locCached[r.slot as LocationSlot] = { id: r.replId as number, epoch: r.epoch as number, retains: [] }
        return
      }
      delete w.state.locCached[r.slot as LocationSlot]
      return
    }
    if (op === "locd:failBoot") {
      assert(r.firstFailed === true, "locd.failboot-failed", JSON.stringify(r))
      if (r.mode === "retry") {
        assert(r.evicted === true && r.retryOk === true, "locd.failboot-retry-ok", JSON.stringify(r))
        if (r.retryId !== null)
          w.state.locCached[r.slot as LocationSlot] = { id: r.retryId as number, epoch: r.epoch as number, retains: [] }
        return
      }
      assert(r.preserved === true && r.replLive === true, "locd.failboot-preserves-repl", JSON.stringify(r))
      if (r.replId !== null)
        w.state.locCached[r.slot as LocationSlot] = { id: r.replId as number, epoch: r.epoch as number, retains: [] }
      return
    }
    if (op === "locd:multiRetain") {
      assert(r.both === true && r.afterOne === true, "locd.multi-retain-refcount", JSON.stringify(r))
      if (!r.otherRetains) assert(r.afterTwo === false, "locd.multi-retain-released", JSON.stringify(r))
      return
    }
    if (op === "locd:doubleShutdown") {
      assert(
        r.closed === true && r.awaitOk === true && (r.delta as number) <= 1,
        "locd.double-shutdown-idempotent",
        JSON.stringify(r),
      )
      w.state.locClosed[String(r.id)] = r.slot as LocationSlot
      delete w.state.locCached[r.slot as LocationSlot]
      return
    }
    if (op === "locd:idleSweep") {
      assert(r.retainedOk === true && r.idleOk === true, "locd.idle-sweep", JSON.stringify(r))
      for (const e of r.evicted as { slot: LocationSlot; prevId: number }[]) {
        w.state.locClosed[String(e.prevId)] = e.slot
        const cur = w.state.locCached[e.slot]
        if (cur && cur.id === e.prevId) delete w.state.locCached[e.slot]
      }
    }
  },
  check: (w) => {
    locationLifecycleCheck(w.state, w.snapshots.app)
    const borrowedBoots = new Set<string>()
    for (const b of Object.values(w.state.activeBorrows)) {
      if (b.bootId === null) continue
      borrowedBoots.add(String(b.bootId))
      const fin = w.snapshots.app.bootFinalized[String(b.bootId)]
      if (fin !== undefined) assert(fin === false, "locd.borrow-holds-graph", JSON.stringify(b))
    }
    for (const [bootId, info] of Object.entries(w.state.detachedBoots)) {
      if (borrowedBoots.has(bootId)) continue
      const fin = w.snapshots.app.bootFinalized[bootId]
      if (fin !== undefined && w.snapshots.app.locSlots[info.slot].lifecycleId !== info.lifecycleId)
        assert(fin === true, "locd.detached-boot-finalized", `${info.slot}:${bootId}`)
    }
  },
})
