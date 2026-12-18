import { mkdir, mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { LocationWatcher } from "@opencode/core/filesystem/location-watcher"
import { Instance } from "@opencode/core/instance/service"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { Instructions } from "@opencode/core/instructions/index"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { LocationActivity } from "@opencode/core/location-activity"
import { LocationLifecycle } from "@opencode/core/location-lifecycle"
import { LocationServiceMap } from "@opencode/core/location-services"
import { Mcp } from "@opencode/core/mcp/index"
import { Model } from "@opencode/core/model"
import { PermissionSaved } from "@opencode/core/permission/saved"
import { Plugin } from "@opencode/core/plugin"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Provider } from "@opencode/core/provider"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEnvironment } from "@opencode/core/session/environment"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionMove } from "@opencode/core/session/move"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionStore } from "@opencode/core/session/store"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { Snapshot } from "@opencode/core/snapshot"
import { LocationEvent } from "@opencode/schema/location-event"
import { makeGlobalNode, makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Clock, Context, Deferred, Duration, Effect, Exit, Layer, ManagedRuntime } from "effect"
import { FetchHttpClient } from "effect/http"
import { languageModel } from "../../../ai/test/lib/model"
import { offlineModels } from "../../test/fixture/models"
import { refuseNetwork } from "../../test/lib/effect"
import { openPersistentDatabase, type PersistentDatabase } from "../compose"
import type { InteractionsServices } from "../interactions/app"
import {
  LOCATION_SLOTS,
  type BootGate,
  type BootRecord,
  type LocationLifecycleApp,
  type LocationLifecycleServices,
  type LocationSlot,
  type RefVariant,
} from "../location-lifecycle/app"

export const SH_DIRS = ["sh-dir-0", "sh-dir-1"] as const
export type ShDirSlot = (typeof SH_DIRS)[number]

export const SH_BASE_SLOTS = [0, 1, 2] as const
export type ShBaseSlot = (typeof SH_BASE_SLOTS)[number]

export function shBaseSessionId(slot: ShBaseSlot): SessionSchema.ID {
  return SessionSchema.ID.make(`ses_sh_${slot}`)
}

export type SessionHistoryServices =
  | LocationLifecycleServices
  | Session.Service
  | SessionInbox.Service
  | SessionMove.Service
  | CodeModeRepl.Service
  | SessionEnvironment.Service

export interface SessionHistoryApp extends LocationLifecycleApp {
  readonly runSessionHistory: <A, E>(effect: Effect.Effect<A, E, SessionHistoryServices>) => Promise<A>
  readonly shDir: (slot: ShDirSlot) => string
  readonly shRef: (slot: ShDirSlot) => Location.Ref
  readonly shMissingDir: () => AbsolutePath
  readonly shDirSlotFor: (directory: string) => ShDirSlot | undefined
}

const liveClock = Clock.Clock.defaultValue()

const testCompactionModel = languageModel({
  id: "sh-compaction-model",
  provider: "fake",
  api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
})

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

export class SessionHistoryHandle implements SessionHistoryApp {
  private runtime: ManagedRuntime.ManagedRuntime<SessionHistoryServices, never> | undefined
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
  private readonly shDirs: Record<ShDirSlot, string>
  private readonly dirToShSlot = new Map<string, ShDirSlot>()
  private readonly interactionsRef: Location.Ref
  readonly blobDataDir: string

  private constructor(
    private readonly db: PersistentDatabase,
    private readonly tempDir: string,
    slotDirs: Record<LocationSlot, string>,
    shDirs: Record<ShDirSlot, string>,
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
    this.shDirs = shDirs
    for (const slot of SH_DIRS) {
      const canonical = LocationServiceMap.canonical(Location.Ref.make({ directory: AbsolutePath.make(shDirs[slot]) }))
      this.dirToShSlot.set(canonical.directory, slot)
    }
    this.interactionsRef = Location.Ref.make({ directory: AbsolutePath.make(interactionsDir) })
  }

  static async open(): Promise<SessionHistoryHandle> {
    const db = await openPersistentDatabase()
    const tempDir = await mkdtemp(path.join(tmpdir(), "opencode-session-history-"))
    const slotDirs: Record<LocationSlot, string> = {
      "loc-0": path.join(tempDir, "loc-0"),
      "loc-1": path.join(tempDir, "loc-1"),
      "loc-2": path.join(tempDir, "loc-2"),
    }
    const shDirs: Record<ShDirSlot, string> = {
      "sh-dir-0": path.join(tempDir, "sh-dir-0"),
      "sh-dir-1": path.join(tempDir, "sh-dir-1"),
    }
    const interactionsDir = path.join(tempDir, "int-default")
    await Promise.all([
      mkdir(slotDirs["loc-0"], { recursive: true }),
      mkdir(slotDirs["loc-1"], { recursive: true }),
      mkdir(slotDirs["loc-2"], { recursive: true }),
      mkdir(shDirs["sh-dir-0"], { recursive: true }),
      mkdir(shDirs["sh-dir-1"], { recursive: true }),
      mkdir(interactionsDir, { recursive: true }),
    ])
    const handle = new SessionHistoryHandle(db, tempDir, slotDirs, shDirs, interactionsDir)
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
          const agents = yield* Agent.Service
          yield* agents.transform((editor) => {
            editor.update(Agent.ID.make("build"), (agent) => {
              agent.mode = "primary"
            })
          })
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
      deps: [Location.node, LocationLifecycle.node, Agent.node],
    })

    const shutdownWatcherNode = makeGlobalNode({
      name: "sh-loc-shutdown-watcher",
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

    const llm = TestLLM.layer({
      fallback: TestLLM.text("## Objective\n- Deterministic session summary.", "sh-summary"),
    })

    const runnerModels = Layer.mock(SessionRunnerModel.Service)({
      select: () =>
        Effect.succeed({
          info: Model.Info.default(
            Provider.ID.make(testCompactionModel.provider),
            Model.ID.make(testCompactionModel.id),
          ),
          variant: undefined,
        }),
      resolve: () =>
        Effect.succeed(
          SessionRunnerModel.resolved(testCompactionModel, {
            capabilities: { tools: true, input: ["text"], output: ["text"] },
            cost: [],
            limit: { context: 200_000, output: 32_000 },
          }),
        ),
    })

    const mcpStub = Layer.mock(Mcp.Service, {
      tools: () => Effect.succeed([]),
      instructions: () => Effect.succeed([]),
      awaitStartup: () => Effect.void,
      skills: () => Effect.succeed([]),
      prompts: () => Effect.succeed([]),
    })

    const transportStub = Layer.succeed(
      SessionModelTransport.Service,
      SessionModelTransport.Service.of({
        context: () => Context.empty(),
        close: () => Effect.void,
        closeAll: Effect.void,
      }),
    )

    const layer = AppNodeBuilder.build(
      LayerNode.group([
        Database.node,
        Bus.node,
        BlobStore.node,
        LocationServiceMap.node,
        Instance.node,
        SessionStore.node,
        SessionProjector.node,
        SessionInbox.node,
        SessionMove.node,
        Session.node,
        PermissionSaved.node,
        Job.node,
        SessionExecution.node,
        LocationActivity.node,
        CodeModeRepl.node,
        SessionEnvironment.node,
        shutdownWatcherNode,
      ]),
      [
        this.db.replacement,
        Bus.node.replace(Bus.configured({ persist: true })),
        offlineModels,
        LayerNodePlatform.aiClient.replace(llm),
        SessionRunnerModel.node.replace(runnerModels),
        SessionModelTransport.node.replace(transportStub),
        Snapshot.node.replace(Snapshot.noopLayer),
        Mcp.node.replace(mcpStub),
        SkillInstructions.node.replace(
          Layer.mock(SkillInstructions.Service, { load: () => Effect.succeed(Instructions.empty) }),
        ),
        ReferenceInstructions.node.replace(
          Layer.mock(ReferenceInstructions.Service, { load: () => Effect.succeed(Instructions.empty) }),
        ),
        Config.node.replace(Config.testLayer()),
        InstructionDiscovery.node.replace(InstructionDiscovery.configured({ project: false, global: false })),
        PluginSupervisor.node.replace(Layer.empty),
        Plugin.node.replace(Layer.mock(Plugin.Service, { awaitActivation: Effect.void })),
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
            home: this.tempDir,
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
    ).pipe(
      Layer.provideMerge(Layer.succeed(Clock.Clock, makeDeterministicClock(1_700_000_000_000))),
      Layer.provideMerge(Layer.succeed(FetchHttpClient.Fetch, refuseNetwork([]))),
    )

    this.runtime = ManagedRuntime.make(layer as Layer.Layer<SessionHistoryServices>)
  }

  private current(): ManagedRuntime.ManagedRuntime<SessionHistoryServices, never> {
    if (!this.runtime) throw new Error("SessionHistoryHandle is closed")
    return this.runtime
  }

  private async runOnCurrent<A, E>(effect: Effect.Effect<A, E, SessionHistoryServices>): Promise<A> {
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

  shDir(slot: ShDirSlot): string {
    return this.shDirs[slot]
  }

  shRef(slot: ShDirSlot): Location.Ref {
    return Location.Ref.make({ directory: AbsolutePath.make(this.shDirs[slot]) })
  }

  shMissingDir(): AbsolutePath {
    return AbsolutePath.make(path.join(this.tempDir, "sh-does-not-exist"))
  }

  shDirSlotFor(directory: string): ShDirSlot | undefined {
    const canonical = LocationServiceMap.canonical(Location.Ref.make({ directory: AbsolutePath.make(directory) }))
    return this.dirToShSlot.get(canonical.directory)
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

  runSessionHistory<A, E>(effect: Effect.Effect<A, E, SessionHistoryServices>): Promise<A> {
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

export function openSessionHistoryApp(): Promise<SessionHistoryHandle> {
  return SessionHistoryHandle.open()
}

export interface ShTracker {
  readonly forkAliasToId: Map<string, SessionSchema.ID>
  readonly idToForkAlias: Map<SessionSchema.ID, string>
  nextForkIndex: number
  nextPermSeq: number
  nextFormSeq: number
}

const shTrackers = new WeakMap<SessionHistoryApp, ShTracker>()

export function getShTracker(app: SessionHistoryApp): ShTracker {
  const existing = shTrackers.get(app)
  if (existing) return existing
  const fresh: ShTracker = {
    forkAliasToId: new Map(),
    idToForkAlias: new Map(),
    nextForkIndex: 0,
    nextPermSeq: 1,
    nextFormSeq: 1,
  }
  shTrackers.set(app, fresh)
  return fresh
}

export function resolveShSessionId(app: SessionHistoryApp, alias: string): SessionSchema.ID | undefined {
  if (alias.startsWith("ses_sh_")) {
    return SessionSchema.ID.make(alias)
  }
  return getShTracker(app).forkAliasToId.get(alias)
}
