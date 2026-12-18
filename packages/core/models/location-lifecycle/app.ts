import { mkdir, mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LocationWatcher } from "@opencode/core/filesystem/location-watcher"
import { Instance } from "@opencode/core/instance/service"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { LocationActivity } from "@opencode/core/location-activity"
import { LocationLifecycle } from "@opencode/core/location-lifecycle"
import { LocationServiceMap } from "@opencode/core/location-services"
import { PermissionSaved } from "@opencode/core/permission/saved"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionStore } from "@opencode/core/session/store"
import { LocationEvent } from "@opencode/schema/location-event"
import { makeGlobalNode, makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Clock, Deferred, Duration, Effect, Exit, Layer, ManagedRuntime, Scope } from "effect"
import { offlineModels } from "../../test/fixture/models"
import { openPersistentDatabase, type PersistentDatabase } from "../compose"
import type { InteractionsApp, InteractionsServices } from "../interactions/app"

export const LOCATION_SLOTS = ["loc-0", "loc-1", "loc-2"] as const
export type LocationSlot = (typeof LOCATION_SLOTS)[number]

export type RefVariant = "canonical" | "trailing-slash" | "explicit-undefined" | "dot-segment"

export type LocationLifecycleServices =
  | Database.Service
  | Bus.Service
  | BlobStore.Service
  | LocationServiceMap.Service
  | Instance.Service
  | SessionStore.Service
  | PermissionSaved.Service
  | Job.Service
  | SessionExecution.Service
  | LocationActivity.Service

export interface BootGate {
  readonly entered: Deferred.Deferred<number>
  readonly release: Deferred.Deferred<void>
  readonly failOnRelease: boolean
}

export interface BootRecord {
  readonly bootId: number
  readonly slot: LocationSlot
  finalized: boolean
}

export interface LocationLifecycleApp extends InteractionsApp {
  readonly runLocationLifecycle: <A, E>(effect: Effect.Effect<A, E, LocationLifecycleServices>) => Promise<A>
  readonly locationDir: (slot: LocationSlot) => string
  readonly locationRef: (slot: LocationSlot, variant?: RefVariant) => Location.Ref
  readonly slotForDirectory: (directory: string) => LocationSlot | undefined
  readonly armFailNext: (slot: LocationSlot) => void
  readonly clearFailNext: (slot: LocationSlot) => void
  readonly armBootGate: (slot: LocationSlot, options?: { readonly failOnRelease?: boolean }) => BootGate
  readonly clearBootGate: (slot: LocationSlot) => void
  readonly isBootFinalized: (bootId: number) => boolean
  readonly bootIdForLifecycle: (lifecycle: LocationLifecycle.Service["Service"]) => number | null
  readonly latestBootId: (slot: LocationSlot) => number | null
  readonly shutdownEventsFor: (slot: LocationSlot) => number
  readonly advanceActivityClock: (ms: number) => void
}

const liveClock = Clock.Clock.defaultValue()

function makeDeterministicClock(startMs: number): Clock.Clock {
  let now = startMs
  return {
    currentTimeMillisUnsafe: () => {
      now += 1
      return now
    },
    currentTimeMillis: Effect.sync(() => {
      now += 1
      return now
    }),
    currentTimeNanosUnsafe: () => {
      now += 1
      return BigInt(now) * 1_000_000n
    },
    currentTimeNanos: Effect.sync(() => {
      now += 1
      return BigInt(now) * 1_000_000n
    }),
    monotonicTimeNanosUnsafe: () => liveClock.monotonicTimeNanosUnsafe(),
    monotonicTimeNanos: liveClock.monotonicTimeNanos,
    sleep: (duration) => liveClock.sleep(duration),
  }
}

export class LocationLifecycleHandle implements LocationLifecycleApp {
  private runtime: ManagedRuntime.ManagedRuntime<LocationLifecycleServices, never> | undefined
  private restarting: Promise<void> | undefined
  private readonly inFlight = new Set<Promise<unknown>>()
  private generation = 0
  private activityOffsetMs = 0
  private nextBootId = 1
  private readonly failNext = new Set<LocationSlot>()
  private readonly gates = new Map<LocationSlot, BootGate>()
  private readonly boots = new Map<number, BootRecord>()
  private readonly bootIdByLifecycle = new WeakMap<object, number>()
  private readonly latestBootBySlot = new Map<LocationSlot, number>()
  private readonly shutdownCounts = new Map<LocationSlot, number>()
  private readonly slotDirs: Record<LocationSlot, string>
  private readonly dirToSlot = new Map<string, LocationSlot>()
  private readonly interactionsRef: Location.Ref
  readonly blobDataDir: string

  private constructor(
    private readonly db: PersistentDatabase,
    private readonly tempDir: string,
    slotDirs: Record<LocationSlot, string>,
    interactionsDir: string,
  ) {
    this.blobDataDir = path.join(tempDir, "data")
    this.slotDirs = slotDirs
    for (const slot of LOCATION_SLOTS) {
      const canonical = LocationServiceMap.canonical(
        Location.Ref.make({ directory: AbsolutePath.make(slotDirs[slot]) }),
      )
      this.dirToSlot.set(canonical.directory, slot)
    }
    this.interactionsRef = Location.Ref.make({ directory: AbsolutePath.make(interactionsDir) })
  }

  static async open(): Promise<LocationLifecycleHandle> {
    const db = await openPersistentDatabase()
    const tempDir = await mkdtemp(path.join(tmpdir(), "opencode-loc-lifecycle-"))
    const slotDirs: Record<LocationSlot, string> = {
      "loc-0": path.join(tempDir, "loc-0"),
      "loc-1": path.join(tempDir, "loc-1"),
      "loc-2": path.join(tempDir, "loc-2"),
    }
    const interactionsDir = path.join(tempDir, "int-default")
    await Promise.all([
      mkdir(slotDirs["loc-0"], { recursive: true }),
      mkdir(slotDirs["loc-1"], { recursive: true }),
      mkdir(slotDirs["loc-2"], { recursive: true }),
      mkdir(interactionsDir, { recursive: true }),
    ])
    const handle = new LocationLifecycleHandle(db, tempDir, slotDirs, interactionsDir)
    handle.start()
    return handle
  }

  private start() {
    this.failNext.clear()
    this.gates.clear()
    this.boots.clear()
    this.latestBootBySlot.clear()
    this.shutdownCounts.clear()
    this.activityOffsetMs = 0

    const activityClock: Clock.Clock = {
      currentTimeMillisUnsafe: () => liveClock.currentTimeMillisUnsafe() + this.activityOffsetMs,
      currentTimeMillis: Effect.sync(() => liveClock.currentTimeMillisUnsafe() + this.activityOffsetMs),
      currentTimeNanosUnsafe: () => liveClock.currentTimeNanosUnsafe() + BigInt(this.activityOffsetMs) * 1_000_000n,
      currentTimeNanos: Effect.sync(
        () => liveClock.currentTimeNanosUnsafe() + BigInt(this.activityOffsetMs) * 1_000_000n,
      ),
      monotonicTimeNanosUnsafe: () => liveClock.monotonicTimeNanosUnsafe(),
      monotonicTimeNanos: liveClock.monotonicTimeNanos,
      sleep: (duration) => liveClock.sleep(duration),
    }

    const handle = this
    const bootHookNode = makeLocationNode({
      service: LocationWatcher.Service,
      layer: Layer.effect(
        LocationWatcher.Service,
        Effect.gen(function* () {
          const location = yield* Location.Service
          const lifecycle = yield* LocationLifecycle.Service
          const slot = handle.slotForDirectory(location.directory)
          if (!slot) return LocationWatcher.Service.of({})

          const bootId = handle.nextBootId
          handle.nextBootId += 1
          const record: BootRecord = { bootId, slot, finalized: false }
          handle.boots.set(bootId, record)
          handle.bootIdByLifecycle.set(lifecycle, bootId)
          handle.latestBootBySlot.set(slot, bootId)

          yield* Effect.addFinalizer(() =>
            Effect.sync(() => {
              record.finalized = true
            }),
          )

          const gate = handle.gates.get(slot)
          if (gate) {
            handle.gates.delete(slot)
            yield* Deferred.succeed(gate.entered, bootId).pipe(Effect.ignore)
            yield* Deferred.await(gate.release)
            if (gate.failOnRelease) {
              return yield* Effect.die(new Error(`injected gated boot failure for ${slot}`))
            }
          }

          if (handle.failNext.has(slot)) {
            handle.failNext.delete(slot)
            return yield* Effect.die(new Error(`injected boot failure for ${slot}`))
          }

          return LocationWatcher.Service.of({})
        }),
      ),
      deps: [Location.node, LocationLifecycle.node],
    })

    const shutdownWatcherNode = makeGlobalNode({
      name: "loc-shutdown-watcher",
      layer: Layer.effectDiscard(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          const unsub = yield* bus.listen((event) => {
            if (event.type !== LocationEvent.Shutdown.type) return Effect.void
            if (!event.location) return Effect.void
            const slot = handle.slotForDirectory(event.location.directory)
            if (!slot) return Effect.void
            return Effect.sync(() => {
              handle.shutdownCounts.set(slot, (handle.shutdownCounts.get(slot) ?? 0) + 1)
            })
          })
          yield* Effect.addFinalizer(() => unsub)
        }),
      ),
      deps: [Bus.node],
    })

    const layer = AppNodeBuilder.build(
      LayerNode.group([
        Database.node,
        Bus.node,
        BlobStore.node,
        LocationServiceMap.node,
        Instance.node,
        SessionStore.node,
        PermissionSaved.node,
        Job.node,
        SessionExecution.node,
        LocationActivity.node,
        shutdownWatcherNode,
      ]),
      [
        this.db.replacement,
        Bus.node.replace(Bus.configured({ persist: true })),
        offlineModels,
        Config.node.replace(Config.testLayer()),
        InstructionDiscovery.node.replace(InstructionDiscovery.configured({ project: false, global: false })),
        PluginSupervisor.node.replace(Layer.empty),
        LocationWatcher.node.replace(bootHookNode),
        LocationActivity.node.replace(
          makeGlobalNode({
            service: LocationActivity.Service,
            layer: LocationActivity.layer({
              timeToLive: Duration.hours(1),
              sweepInterval: "20 millis",
            }).pipe(Layer.provide(Layer.succeed(Clock.Clock, activityClock))),
            deps: [Bus.node, Job.node, LocationServiceMap.node, SessionExecution.node, SessionStore.node],
          }),
        ),
        Global.node.replace(
          Global.layerWith({
            data: this.blobDataDir,
            config: path.join(this.tempDir, "config"),
            cache: path.join(this.tempDir, "cache"),
            state: path.join(this.tempDir, "state"),
            tmp: path.join(this.tempDir, "tmp"),
            bin: path.join(this.tempDir, "bin"),
            log: path.join(this.tempDir, "log"),
            repos: path.join(this.tempDir, "repos"),
          }),
        ),
      ],
    ).pipe(Layer.provideMerge(Layer.succeed(Clock.Clock, makeDeterministicClock(1_700_000_000_000))))

    this.runtime = ManagedRuntime.make(layer as Layer.Layer<LocationLifecycleServices>)
  }

  private current(): ManagedRuntime.ManagedRuntime<LocationLifecycleServices, never> {
    if (!this.runtime) throw new Error("LocationLifecycleHandle is closed")
    return this.runtime
  }

  private async runOnCurrent<A, E>(effect: Effect.Effect<A, E, LocationLifecycleServices>): Promise<A> {
    while (this.restarting) await this.restarting
    const promise = this.current().runPromise(effect)
    this.inFlight.add(promise)
    try {
      return await promise
    } finally {
      this.inFlight.delete(promise)
    }
  }

  private releaseAllGates() {
    for (const gate of this.gates.values()) {
      Deferred.doneUnsafe(gate.release, Exit.void)
    }
    this.gates.clear()
  }

  locationDir(slot: LocationSlot): string {
    return this.slotDirs[slot]
  }

  locationRef(slot: LocationSlot, variant: RefVariant = "canonical"): Location.Ref {
    const dir = this.slotDirs[slot]
    if (variant === "trailing-slash") {
      return Location.Ref.make({ directory: AbsolutePath.make(`${dir}/`) })
    }
    if (variant === "explicit-undefined") {
      return Location.Ref.make({ directory: AbsolutePath.make(dir), workspaceID: undefined })
    }
    if (variant === "dot-segment") {
      return Location.Ref.make({ directory: AbsolutePath.make(`${dir}/./sub/..`) })
    }
    return Location.Ref.make({ directory: AbsolutePath.make(dir) })
  }

  slotForDirectory(directory: string): LocationSlot | undefined {
    const canonical = LocationServiceMap.canonical(Location.Ref.make({ directory: AbsolutePath.make(directory) }))
    return this.dirToSlot.get(canonical.directory)
  }

  armFailNext(slot: LocationSlot): void {
    this.failNext.add(slot)
  }

  clearFailNext(slot: LocationSlot): void {
    this.failNext.delete(slot)
  }

  armBootGate(slot: LocationSlot, options?: { readonly failOnRelease?: boolean }): BootGate {
    const gate: BootGate = {
      entered: Deferred.makeUnsafe<number>(),
      release: Deferred.makeUnsafe<void>(),
      failOnRelease: options?.failOnRelease ?? false,
    }
    this.gates.set(slot, gate)
    return gate
  }

  clearBootGate(slot: LocationSlot): void {
    const gate = this.gates.get(slot)
    if (!gate) return
    this.gates.delete(slot)
    Deferred.doneUnsafe(gate.release, Exit.void)
  }

  isBootFinalized(bootId: number): boolean {
    return this.boots.get(bootId)?.finalized ?? false
  }

  bootIdForLifecycle(lifecycle: LocationLifecycle.Service["Service"]): number | null {
    return this.bootIdByLifecycle.get(lifecycle) ?? null
  }

  latestBootId(slot: LocationSlot): number | null {
    return this.latestBootBySlot.get(slot) ?? null
  }

  shutdownEventsFor(slot: LocationSlot): number {
    return this.shutdownCounts.get(slot) ?? 0
  }

  advanceActivityClock(ms: number): void {
    this.activityOffsetMs += ms
  }

  locationGeneration(): number {
    return this.generation
  }

  runEventBus<A, E>(effect: Effect.Effect<A, E, Database.Service | Bus.Service>): Promise<A> {
    return this.runOnCurrent(effect)
  }

  runBlobStore<A, E>(effect: Effect.Effect<A, E, Database.Service | BlobStore.Service>): Promise<A> {
    return this.runOnCurrent(effect)
  }

  runInteractions<A, E>(effect: Effect.Effect<A, E, InteractionsServices>): Promise<A> {
    const ref = this.interactionsRef
    return this.runOnCurrent(effect.pipe(Effect.provide(LocationServiceMap.Service.get(ref)), Effect.scoped))
  }

  runLocationLifecycle<A, E>(effect: Effect.Effect<A, E, LocationLifecycleServices>): Promise<A> {
    return this.runOnCurrent(effect)
  }

  async restart(): Promise<void> {
    while (this.restarting) await this.restarting
    const task = (async () => {
      this.releaseAllGates()
      if (this.inFlight.size > 0) {
        await Promise.allSettled([...this.inFlight])
      }
      const current = this.runtime
      this.runtime = undefined
      if (current) await current.dispose()
      this.generation += 1
      this.start()
    })()
    this.restarting = task
    try {
      await task
    } finally {
      if (this.restarting === task) this.restarting = undefined
    }
  }

  async close(): Promise<void> {
    this.releaseAllGates()
    const current = this.runtime
    this.runtime = undefined
    if (current) await current.dispose()
    await this.db.close()
    await rm(this.tempDir, { recursive: true, force: true })
  }
}

export function openLocationLifecycleApp(): Promise<LocationLifecycleHandle> {
  return LocationLifecycleHandle.open()
}

export interface LifecycleIdentityTracker {
  readonly lifecycles: WeakMap<object, number>
  readonly byId: Map<number, LocationLifecycle.Service["Service"]>
  readonly retainScopes: Map<
    string,
    { readonly slot: LocationSlot; readonly lifecycleId: number; readonly scope: Scope.Closeable }
  >
  readonly borrowScopes: Map<
    string,
    {
      readonly slot: LocationSlot
      readonly lifecycleId: number
      readonly bootId: number | null
      readonly scope: Scope.Closeable
    }
  >
  nextLifecycleId: number
  nextRetainId: number
  nextBorrowId: number
  nextPermId: number
  nextFormId: number
}

const trackers = new WeakMap<LocationLifecycleApp, LifecycleIdentityTracker>()

export function getLifecycleTracker(app: LocationLifecycleApp): LifecycleIdentityTracker {
  const existing = trackers.get(app)
  if (existing) return existing
  const fresh: LifecycleIdentityTracker = {
    lifecycles: new WeakMap(),
    byId: new Map(),
    retainScopes: new Map(),
    borrowScopes: new Map(),
    nextLifecycleId: 1,
    nextRetainId: 1,
    nextBorrowId: 1,
    nextPermId: 1,
    nextFormId: 1,
  }
  trackers.set(app, fresh)
  return fresh
}

export function idForLifecycle(
  tracker: LifecycleIdentityTracker,
  lifecycle: LocationLifecycle.Service["Service"],
): number {
  const existing = tracker.lifecycles.get(lifecycle)
  if (existing !== undefined) return existing
  const id = tracker.nextLifecycleId
  tracker.nextLifecycleId += 1
  tracker.lifecycles.set(lifecycle, id)
  tracker.byId.set(id, lifecycle)
  return id
}

export async function closeAllTrackerScopes(tracker: LifecycleIdentityTracker): Promise<void> {
  const scopes: Scope.Closeable[] = []
  for (const entry of tracker.retainScopes.values()) scopes.push(entry.scope)
  for (const entry of tracker.borrowScopes.values()) scopes.push(entry.scope)
  tracker.retainScopes.clear()
  tracker.borrowScopes.clear()
  tracker.byId.clear()
  await Promise.all(scopes.map((scope) => Effect.runPromise(Scope.close(scope, Exit.void)).catch(() => undefined)))
}
