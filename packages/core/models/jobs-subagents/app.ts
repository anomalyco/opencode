import { mkdir, mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { ChatCompletions } from "@opencode/ai/apis"
import { AI, AIError } from "@opencode/ai/effect"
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
import { Flag } from "@opencode/core/flag"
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
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Provider } from "@opencode/core/provider"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEnvironment } from "@opencode/core/session/environment"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionMove } from "@opencode/core/session/move"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { Snapshot } from "@opencode/core/snapshot"
import { Tool } from "@opencode/core/tool"
import { LocationEvent } from "@opencode/schema/location-event"
import { makeGlobalNode, makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Clock, Context, Deferred, Duration, Effect, Exit, Layer, ManagedRuntime, Schema, Scope, Stream } from "effect"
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
  type LocationLifecycleServices,
  type LocationSlot,
  type RefVariant,
} from "../location-lifecycle/app"
import {
  SE_SLOTS,
  seSessionId,
  type LlmOutcome,
  type MidRunSteerConfig,
  type SeDirSlot,
  type SessionExecutionApp,
  type SessionExecutionServices,
} from "../session-execution/app"
import { SH_DIRS, type SessionHistoryServices, type ShDirSlot } from "../session-history/app"

export const JS_DIRS = ["js-dir-0", "js-dir-1"] as const
export type JsDirSlot = (typeof JS_DIRS)[number]

export const JS_JOB_SLOTS = [0, 1, 2] as const
export type JsJobSlot = (typeof JS_JOB_SLOTS)[number]

export const JS_PARENT_ID = SessionSchema.ID.make("ses_js_p0")
export const JS_CHILD_0_ID = SessionSchema.ID.make("ses_js_c0")
export const JS_CHILD_1_ID = SessionSchema.ID.make("ses_js_c1")
export const JS_GRANDCHILD_0_ID = SessionSchema.ID.make("ses_js_gc0")

export const JS_ALL_SESSION_IDS = [JS_PARENT_ID, JS_CHILD_0_ID, JS_CHILD_1_ID, JS_GRANDCHILD_0_ID] as const

export function jsJobId(slot: JsJobSlot): string {
  return `job_js_${slot}`
}

export function jsNotifId(tag: string): SessionMessage.ID {
  return SessionMessage.ID.make(`msg_js_${tag}`)
}

export type JobsSubagentsServices = SessionExecutionServices | SubagentJob.Service

export interface ControlledJobInput {
  readonly id: string
  readonly sessionID: SessionSchema.ID
  readonly notificationID: SessionMessage.ID
  readonly title: string
}

export interface JobsSubagentsApp extends SessionExecutionApp {
  readonly runJobsSubagents: <A, E>(effect: Effect.Effect<A, E, JobsSubagentsServices>) => Promise<A>
  readonly jsDir: (slot: JsDirSlot) => string
  readonly jsRef: (slot: JsDirSlot) => Location.Ref
  readonly createControlledJob: (input: ControlledJobInput) => Promise<Job.Info>
  readonly resolveControlledJob: (id: string, output: string) => Promise<boolean>
  readonly failControlledJob: (id: string, message: string) => Promise<boolean>
  readonly hasControlledJob: (id: string) => boolean
  readonly nextNonce: () => number
  readonly setHangPromptMarker: (marker: string | undefined) => void
  readonly setErrorPromptMarker: (marker: string | undefined) => void
  readonly suspendSubagentAndRestart: (
    childSessionID: SessionSchema.ID,
    promptID: SessionMessage.ID,
    notificationID: SessionMessage.ID,
    description: string,
    promptMarker: string,
  ) => Promise<{
    readonly jobWasRunningBeforeRestart: boolean
    readonly claimedBeforeRestart: boolean
    readonly restarted: true
  }>
}

export interface OpenJobsSubagentsOptions {
  readonly subagentJoin?: boolean
}

interface JobControl {
  readonly deferred: Deferred.Deferred<string, Error>
  readonly notificationID: SessionMessage.ID
}

const liveClock = Clock.Clock.defaultValue()

const testExecutionModel = languageModel({
  id: "js-model",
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

function makeRateLimitError(): AIError {
  return new AIError({
    reason: new AIError.RateLimit({
      message: "Simulated 429 rate limit",
      retryAfterMs: 1,
      http: { url: "https://api.openai.com/v1/chat/completions", status: 429, headers: {} },
    }),
  })
}

function makeAuthError(): AIError {
  return new AIError({
    reason: new AIError.Authentication({
      message: "Simulated 401 authentication failure",
      http: { url: "https://api.openai.com/v1/chat/completions", status: 401, headers: {} },
    }),
  })
}

function makeNonRetryableError(): AIError {
  return new AIError({
    reason: new AIError.InvalidRequest({
      message: "Simulated 400 invalid request",
      http: { url: "https://api.openai.com/v1/chat/completions", status: 400, headers: {} },
    }),
  })
}

export class JobsSubagentsHandle implements JobsSubagentsApp {
  private runtime: ManagedRuntime.ManagedRuntime<JobsSubagentsServices, never> | undefined
  private restarting: Promise<void> | undefined
  private llmLock: Promise<void> = Promise.resolve()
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
  private readonly controlledJobs = new Map<string, JobControl>()
  private readonly slotDirs: Record<LocationSlot, string>
  private readonly dirToSlot = new Map<string, LocationSlot>()
  private readonly shDirs: Record<ShDirSlot, string>
  private readonly dirToShSlot = new Map<string, ShDirSlot>()
  private readonly seDirs: Record<SeDirSlot, string>
  private readonly jsDirs: Record<JsDirSlot, string>
  private readonly interactionsRef: Location.Ref
  private readonly llmScope: Scope.Closeable
  private readonly llmContext: Context.Context<AI.Service | TestLLM.Test>
  private readonly subagentJoin: boolean
  private llmOutcome: LlmOutcome = "ok"
  private retryArmed = false
  private toolArmed = false
  private toolCallSeq = 0
  private toolCallCount = 0
  private retryHookCount = 0
  private midRunSteer: MidRunSteerConfig | undefined
  private midRunSteerAdmitted = false
  private hangEntered: Deferred.Deferred<void> | undefined
  private hangPromptMarker: string | undefined
  private errorPromptMarker: string | undefined
  private nonceCounter = 0
  readonly blobDataDir: string

  private constructor(
    private readonly db: PersistentDatabase,
    private readonly tempDir: string,
    slotDirs: Record<LocationSlot, string>,
    shDirs: Record<ShDirSlot, string>,
    seDirs: Record<SeDirSlot, string>,
    jsDirs: Record<JsDirSlot, string>,
    interactionsDir: string,
    llmScope: Scope.Closeable,
    llmContext: Context.Context<AI.Service | TestLLM.Test>,
    subagentJoin: boolean,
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
    this.seDirs = seDirs
    this.jsDirs = jsDirs
    this.interactionsRef = Location.Ref.make({ directory: AbsolutePath.make(interactionsDir) })
    this.llmScope = llmScope
    this.llmContext = llmContext
    this.subagentJoin = subagentJoin
  }

  static async open(options?: OpenJobsSubagentsOptions): Promise<JobsSubagentsHandle> {
    const db = await openPersistentDatabase()
    const tempDir = await mkdtemp(path.join(tmpdir(), "opencode-jobs-subagents-"))
    const slotDirs: Record<LocationSlot, string> = {
      "loc-0": path.join(tempDir, "loc-0"),
      "loc-1": path.join(tempDir, "loc-1"),
      "loc-2": path.join(tempDir, "loc-2"),
    }
    const shDirs: Record<ShDirSlot, string> = {
      "sh-dir-0": path.join(tempDir, "sh-dir-0"),
      "sh-dir-1": path.join(tempDir, "sh-dir-1"),
    }
    const seDirs: Record<SeDirSlot, string> = {
      "se-dir-0": path.join(tempDir, "se-dir-0"),
      "se-dir-1": path.join(tempDir, "se-dir-1"),
    }
    const jsDirs: Record<JsDirSlot, string> = {
      "js-dir-0": path.join(tempDir, "js-dir-0"),
      "js-dir-1": path.join(tempDir, "js-dir-1"),
    }
    const interactionsDir = path.join(tempDir, "int-default")
    await Promise.all([
      mkdir(slotDirs["loc-0"], { recursive: true }),
      mkdir(slotDirs["loc-1"], { recursive: true }),
      mkdir(slotDirs["loc-2"], { recursive: true }),
      mkdir(shDirs["sh-dir-0"], { recursive: true }),
      mkdir(shDirs["sh-dir-1"], { recursive: true }),
      mkdir(seDirs["se-dir-0"], { recursive: true }),
      mkdir(seDirs["se-dir-1"], { recursive: true }),
      mkdir(jsDirs["js-dir-0"], { recursive: true }),
      mkdir(jsDirs["js-dir-1"], { recursive: true }),
      mkdir(interactionsDir, { recursive: true }),
    ])
    const llmScope = Effect.runSync(Scope.make())
    const llmContext = await Effect.runPromise(
      Layer.buildWithScope(TestLLM.layer({ fallback: TestLLM.text("js-ok", "js-reply") }), llmScope),
    )
    const handle = new JobsSubagentsHandle(
      db,
      tempDir,
      slotDirs,
      shDirs,
      seDirs,
      jsDirs,
      interactionsDir,
      llmScope,
      llmContext,
      options?.subagentJoin === true,
    )
    await handle.configureLlm()
    handle.start()
    return handle
  }

  private async configureLlm(): Promise<void> {
    const llmTest = Context.get(this.llmContext, TestLLM.Test)
    const handle = this
    await Effect.runPromise(
      llmTest.serve((request) => {
        const serialized = handle.hangPromptMarker || handle.errorPromptMarker ? JSON.stringify(request.messages) : ""
        if (handle.hangPromptMarker && serialized.includes(handle.hangPromptMarker)) {
          return Stream.unwrap(
            Effect.gen(function* () {
              if (handle.hangEntered) {
                yield* Deferred.succeed(handle.hangEntered, undefined).pipe(Effect.ignore)
              }
              return Stream.never
            }),
          )
        }
        if (handle.errorPromptMarker && serialized.includes(handle.errorPromptMarker)) {
          return Stream.fail(makeNonRetryableError())
        }
        if (handle.llmOutcome === "hang") {
          return Stream.unwrap(
            Effect.gen(function* () {
              if (handle.hangEntered) {
                yield* Deferred.succeed(handle.hangEntered, undefined).pipe(Effect.ignore)
              }
              return Stream.never
            }),
          )
        }
        if (handle.llmOutcome === "retryableThenOk") {
          if (handle.retryArmed) {
            handle.retryArmed = false
            return Stream.fail(makeRateLimitError())
          }
          return TestLLM.text("js-retried-ok", "js-retried-ok")
        }
        if (handle.llmOutcome === "authError") {
          return Stream.fail(makeAuthError())
        }
        if (handle.llmOutcome === "nonRetryableError") {
          return Stream.fail(makeNonRetryableError())
        }
        if (handle.llmOutcome === "toolThenText") {
          if (handle.toolArmed) {
            handle.toolArmed = false
            handle.toolCallSeq += 1
            return TestLLM.toolCall(`se-call-${handle.toolCallSeq}`, "se_ping", {
              tag: `ping-${handle.toolCallSeq}`,
            })
          }
          return TestLLM.text("se-tool-done", "se-tool-done")
        }
        return TestLLM.text("js-ok", "js-reply")
      }),
    )
  }

  private start() {
    this.failNext.clear()
    this.gates.clear()
    this.boots.clear()
    this.latestBootBySlot.clear()
    this.shutdownCounts.clear()
    this.controlledJobs.clear()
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
          const tools = yield* Tool.Service
          const hooks = yield* PluginHooks.Service

          yield* agents.transform((editor) => {
            editor.update(Agent.ID.make("build"), (agent) => {
              agent.mode = "primary"
              agent.permissions.push({ action: "se_ping", resource: "*", effect: "allow" })
            })
          })

          yield* tools.transform((editor) => {
            editor.add({
              name: "se_ping",
              description: "Deterministic test ping tool for session-execution model.",
              input: Schema.Struct({ tag: Schema.String }),
              output: Schema.Struct({ ok: Schema.Boolean, tag: Schema.String }),
              options: { codemode: false },
              execute: ({ tag }, ctx) =>
                Effect.gen(function* () {
                  handle.toolCallCount += 1
                  const steer = handle.midRunSteer
                  if (steer && steer.sessionID === ctx.sessionID) {
                    handle.midRunSteer = undefined
                    yield* Effect.promise(() => handle.admitSteerOnCurrent(steer.sessionID, steer.id, steer.text))
                    handle.midRunSteerAdmitted = true
                  }
                  return { output: { ok: true, tag } }
                }),
            })
          })

          yield* hooks.register("session", "retry", (event) => {
            handle.retryHookCount += 1
            if (event.attempt > 2) {
              event.decision = { retry: false }
            } else if (event.decision.retry) {
              event.decision = { retry: true, delay: 1 }
            }
            return Effect.void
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
      deps: [Location.node, LocationLifecycle.node, Agent.node, Tool.node, PluginHooks.node],
    })

    const shutdownWatcherNode = makeGlobalNode({
      name: "js-loc-shutdown-watcher",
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

    const runnerModels = Layer.mock(SessionRunnerModel.Service)({
      select: () =>
        Effect.succeed({
          info: Model.Info.default(Provider.ID.make(testExecutionModel.provider), Model.ID.make(testExecutionModel.id)),
          variant: undefined,
        }),
      resolve: () =>
        Effect.succeed(
          SessionRunnerModel.resolved(testExecutionModel, {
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

    const aiLayer = Layer.succeedContext(Context.pick(AI.Service)(this.llmContext))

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
        SubagentJob.node,
        SessionExecution.node,
        SessionRestart.node,
        LocationActivity.node,
        CodeModeRepl.node,
        SessionEnvironment.node,
        shutdownWatcherNode,
      ]),
      [
        this.db.replacement,
        Bus.node.replace(Bus.configured({ persist: true })),
        offlineModels,
        LayerNodePlatform.aiClient.replace(aiLayer),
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
      Layer.provideMerge(Layer.succeed(Flag.Overrides, this.subagentJoin ? "subagent_join" : "-subagent_join")),
      Layer.provideMerge(Layer.succeed(Clock.Clock, makeDeterministicClock(1_700_000_000_000))),
      Layer.provideMerge(Layer.succeed(FetchHttpClient.Fetch, refuseNetwork([]))),
    )

    this.runtime = ManagedRuntime.make(layer as Layer.Layer<JobsSubagentsServices>)
  }

  private async admitSteerOnCurrent(sessionID: SessionSchema.ID, id: SessionMessage.ID, text: string): Promise<void> {
    const rt = this.runtime
    if (!rt) return
    await rt.runPromise(
      Session.Service.use((sessions) =>
        sessions.prompt({
          sessionID,
          id,
          text,
          delivery: "steer",
          resume: false,
        }),
      ).pipe(Effect.asVoid),
    )
  }

  private current(): ManagedRuntime.ManagedRuntime<JobsSubagentsServices, never> {
    if (!this.runtime) throw new Error("JobsSubagentsHandle is closed")
    return this.runtime
  }

  private async runOnCurrent<A, E>(effect: Effect.Effect<A, E, JobsSubagentsServices>): Promise<A> {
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

  async withLlmLock<A>(fn: () => Promise<A>): Promise<A> {
    const previous = this.llmLock
    let release!: () => void
    this.llmLock = new Promise<void>((resolve) => {
      release = resolve
    })
    await previous
    try {
      return await fn()
    } finally {
      release()
    }
  }

  setLlmOutcome(outcome: LlmOutcome): void {
    this.llmOutcome = outcome
    this.retryArmed = outcome === "retryableThenOk"
    this.toolArmed = outcome === "toolThenText"
  }

  armMidRunSteer(config: MidRunSteerConfig | undefined): void {
    this.midRunSteer = config
    this.midRunSteerAdmitted = false
  }

  takeMidRunSteerAdmitted(): boolean {
    const value = this.midRunSteerAdmitted
    this.midRunSteerAdmitted = false
    return value
  }

  getToolCallCount(): number {
    return this.toolCallCount
  }

  resetToolCallCount(): void {
    this.toolCallCount = 0
  }

  getRetryHookCount(): number {
    return this.retryHookCount
  }

  resetRetryHookCount(): void {
    this.retryHookCount = 0
  }

  jsDir(slot: JsDirSlot): string {
    return this.jsDirs[slot]
  }

  jsRef(slot: JsDirSlot): Location.Ref {
    return Location.Ref.make({ directory: AbsolutePath.make(this.jsDirs[slot]) })
  }

  seDir(slot: SeDirSlot): string {
    return this.seDirs[slot]
  }

  seRef(slot: SeDirSlot): Location.Ref {
    return Location.Ref.make({ directory: AbsolutePath.make(this.seDirs[slot]) })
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

  runSessionExecution<A, E>(effect: Effect.Effect<A, E, SessionExecutionServices>): Promise<A> {
    return this.runOnCurrent(effect)
  }

  runJobsSubagents<A, E>(effect: Effect.Effect<A, E, JobsSubagentsServices>): Promise<A> {
    return this.runOnCurrent(effect)
  }

  async createControlledJob(input: ControlledJobInput): Promise<Job.Info> {
    const deferred = Deferred.makeUnsafe<string, Error>()
    const info = await this.runOnCurrent(
      Job.Service.use((jobs) =>
        jobs.start({
          id: input.id,
          type: "image",
          title: input.title,
          notificationID: input.notificationID,
          background: true,
          recovery: {
            kind: "image",
            sessionID: input.sessionID,
            path: `/tmp/${input.id}.png`,
            model: "js-test-image",
          },
          run: Deferred.await(deferred),
        }),
      ),
    )
    if (info.status === "running" && info.notificationID === input.notificationID) {
      this.controlledJobs.set(input.id, { deferred, notificationID: input.notificationID })
    }
    return info
  }

  async resolveControlledJob(id: string, output: string): Promise<boolean> {
    const control = this.controlledJobs.get(id)
    if (!control) return false
    Deferred.doneUnsafe(control.deferred, Exit.succeed(output))
    this.controlledJobs.delete(id)
    await this.runOnCurrent(Job.Service.use((jobs) => jobs.wait({ id, timeout: 5_000 }).pipe(Effect.asVoid)))
    return true
  }

  async failControlledJob(id: string, message: string): Promise<boolean> {
    const control = this.controlledJobs.get(id)
    if (!control) return false
    Deferred.doneUnsafe(control.deferred, Exit.fail(new Error(message)))
    this.controlledJobs.delete(id)
    await this.runOnCurrent(Job.Service.use((jobs) => jobs.wait({ id, timeout: 5_000 }).pipe(Effect.asVoid)))
    return true
  }

  hasControlledJob(id: string): boolean {
    return this.controlledJobs.has(id)
  }

  nextNonce(): number {
    this.nonceCounter += 1
    return this.nonceCounter
  }

  setHangPromptMarker(marker: string | undefined): void {
    this.hangPromptMarker = marker
  }

  setErrorPromptMarker(marker: string | undefined): void {
    this.errorPromptMarker = marker
  }

  private async awaitAllSessionsIdle(
    rt: ManagedRuntime.ManagedRuntime<JobsSubagentsServices, never>,
    sessionIDs: ReadonlyArray<SessionSchema.ID>,
  ): Promise<void> {
    await rt.runPromise(
      Effect.gen(function* () {
        const exec = yield* SessionExecution.Service
        const store = yield* SessionStore.Service
        for (const id of sessionIDs) {
          for (let attempt = 0; attempt < 50; attempt += 1) {
            if (yield* exec.isActive(id)) break
            const stillSuspended = yield* store.listSuspended()
            if (!stillSuspended.includes(id)) break
            yield* Effect.sleep(Duration.millis(5))
          }
          yield* exec.awaitIdle(id)
        }
      }),
    )
  }

  async suspendAndRestart(
    sessionID: SessionSchema.ID,
  ): Promise<{ readonly claimedBeforeRestart: boolean; readonly restarted: true }> {
    return this.withLlmLock(async () => {
      while (this.restarting) await this.restarting
      let claimedBeforeRestart = false
      const task = (async () => {
        this.releaseAllGates()
        if (this.inFlight.size > 0) {
          await Promise.allSettled([...this.inFlight])
        }
        const current = this.runtime
        if (!current) throw new Error("JobsSubagentsHandle is closed")

        this.setLlmOutcome("hang")
        const entered = Deferred.makeUnsafe<void>()
        this.hangEntered = entered

        const hungPromise = current
          .runPromise(SessionExecution.Service.use((exec) => exec.resume(sessionID)))
          .catch(() => undefined)

        await current.runPromise(Deferred.await(entered).pipe(Effect.timeoutOption(Duration.seconds(5))))
        this.hangEntered = undefined

        const suspended = await current.runPromise(SessionStore.Service.use((store) => store.listSuspended()))
        claimedBeforeRestart = suspended.includes(sessionID)

        this.runtime = undefined
        await current.dispose()
        await hungPromise

        this.setLlmOutcome("ok")
        this.generation += 1
        this.start()

        const next = this.current()
        await next.runPromise(SessionRestart.Service.use((restart) => restart.resumeSuspendedSessions))
        await this.awaitAllSessionsIdle(next, [sessionID, ...JS_ALL_SESSION_IDS])
      })()
      this.restarting = task
      try {
        await task
      } finally {
        if (this.restarting === task) this.restarting = undefined
      }
      return { claimedBeforeRestart, restarted: true as const }
    })
  }

  async suspendSubagentAndRestart(
    childSessionID: SessionSchema.ID,
    promptID: SessionMessage.ID,
    notificationID: SessionMessage.ID,
    description: string,
    promptMarker: string,
  ): Promise<{
    readonly jobWasRunningBeforeRestart: boolean
    readonly claimedBeforeRestart: boolean
    readonly restarted: true
  }> {
    return this.withLlmLock(async () => {
      while (this.restarting) await this.restarting
      let jobWasRunningBeforeRestart = false
      let claimedBeforeRestart = false
      const task = (async () => {
        this.releaseAllGates()
        if (this.inFlight.size > 0) {
          await Promise.allSettled([...this.inFlight])
        }
        const current = this.runtime
        if (!current) throw new Error("JobsSubagentsHandle is closed")

        this.setHangPromptMarker(promptMarker)
        const entered = Deferred.makeUnsafe<void>()
        this.hangEntered = entered

        await current.runPromise(
          Effect.gen(function* () {
            const sessions = yield* Session.Service
            const jobs = yield* Job.Service
            const exec = yield* SessionExecution.Service
            const store = yield* SessionStore.Service
            yield* sessions.prompt({
              sessionID: childSessionID,
              id: promptID,
              text: promptMarker,
              delivery: "steer",
              resume: false,
            })
            const child = yield* store.get(childSessionID)
            const parentSessionID = child?.parentID ?? JS_PARENT_ID
            yield* SubagentJob.start(
              jobs,
              exec,
              {
                kind: "subagent",
                parentSessionID,
                childSessionID,
                agent: "build",
                description,
              },
              { notificationID },
            )
          }),
        )

        await current.runPromise(Deferred.await(entered).pipe(Effect.timeoutOption(Duration.seconds(5))))
        this.hangEntered = undefined

        const [liveJob, suspended] = await current.runPromise(
          Effect.all([
            Job.Service.use((jobs) => jobs.get(childSessionID)),
            SessionStore.Service.use((store) => store.listSuspended()),
          ]),
        )
        jobWasRunningBeforeRestart = liveJob?.status === "running"
        claimedBeforeRestart = suspended.includes(childSessionID)

        this.runtime = undefined
        await current.dispose()

        this.setHangPromptMarker(undefined)
        this.setErrorPromptMarker(undefined)
        this.setLlmOutcome("ok")
        this.generation += 1
        this.start()

        const next = this.current()
        await next.runPromise(SessionRestart.Service.use((restart) => restart.resumeSuspendedSessions))
        await this.awaitAllSessionsIdle(next, [childSessionID, JS_PARENT_ID, ...JS_ALL_SESSION_IDS])
      })()
      this.restarting = task
      try {
        await task
      } finally {
        if (this.restarting === task) this.restarting = undefined
      }
      return { jobWasRunningBeforeRestart, claimedBeforeRestart, restarted: true as const }
    })
  }

  async restart(): Promise<void> {
    return this.withLlmLock(async () => {
      while (this.restarting) await this.restarting
      const task = (async () => {
        this.releaseAllGates()
        if (this.inFlight.size > 0) {
          await Promise.allSettled([...this.inFlight])
        }
        const current = this.runtime
        this.runtime = undefined
        if (current) await current.dispose()
        this.setHangPromptMarker(undefined)
        this.setErrorPromptMarker(undefined)
        this.setLlmOutcome("ok")
        this.generation += 1
        this.start()
        const next = this.current()
        await next.runPromise(SessionRestart.Service.use((restart) => restart.resumeSuspendedSessions))
        await this.awaitAllSessionsIdle(next, [...SE_SLOTS.map((slot) => seSessionId(slot)), ...JS_ALL_SESSION_IDS])
      })()
      this.restarting = task
      try {
        await task
      } finally {
        if (this.restarting === task) this.restarting = undefined
      }
    })
  }

  async close(): Promise<void> {
    this.releaseAllGates()
    const current = this.runtime
    this.runtime = undefined
    if (current) await current.dispose()
    await Effect.runPromise(Scope.close(this.llmScope, Exit.void))
    await this.db.close()
    await rm(this.tempDir, { recursive: true, force: true })
  }
}

export function openJobsSubagentsApp(options?: OpenJobsSubagentsOptions): Promise<JobsSubagentsHandle> {
  return JobsSubagentsHandle.open(options)
}
