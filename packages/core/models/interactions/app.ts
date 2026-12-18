import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { Agent } from "@opencode/core/agent"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Form } from "@opencode/core/form"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { PermissionSaved } from "@opencode/core/permission/saved"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Rpc } from "@opencode/core/rpc"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Cause, Clock, Deferred, Duration, Effect, Exit, Fiber, Layer, ManagedRuntime, Scope } from "effect"
import { openPersistentDatabase, type PersistentDatabase } from "../compose"
import type { EventBusApp } from "../event-bus/app"

export type InteractionsServices =
  | Database.Service
  | Bus.Service
  | BlobStore.Service
  | Location.Service
  | Agent.Service
  | SessionStore.Service
  | PermissionSaved.Service
  | Permission.Service
  | Form.Service
  | Rpc.Service

export interface InteractionsApp extends EventBusApp {
  /** Run an Effect against the active location's interaction services. */
  readonly runInteractions: <A, E>(effect: Effect.Effect<A, E, InteractionsServices>) => Promise<A>
  /** Monotonic counter incremented whenever the active location is invalidated/closed/restarted. */
  readonly locationGeneration?: () => number
}

export type PermFiberOutcome =
  | "pending"
  | "allowed"
  | "blocked"
  | "declined"
  | "corrected"
  | "cancelled"
  | "session_not_found"
  | "defect"

export type FormFiberOutcome = "pending" | "answered" | "cancelled" | "error"

export type RpcFiberOutcome = "pending" | "ok" | "unavailable" | "error"

export interface TrackedPermFiber {
  readonly id: string
  readonly session: string
  readonly fiber: Fiber.Fiber<void, unknown>
  outcome: PermFiberOutcome
  feedback?: string
}

export interface TrackedFormFiber {
  readonly id: string
  readonly session: string
  readonly fiber: Fiber.Fiber<Form.TerminalState, unknown>
  outcome: FormFiberOutcome
}

export interface TrackedRpcFiber {
  readonly id: string
  readonly fiber: Fiber.Fiber<unknown, unknown>
  readonly unblock: Deferred.Deferred<string>
  outcome: RpcFiberOutcome
  value?: string
  errorType?: string
}

export interface LocationTracker {
  readonly instanceId: number
  readonly scope: Scope.Closeable
  readonly perms: Map<string, TrackedPermFiber>
  readonly forms: Map<string, TrackedFormFiber>
  readonly rpcs: Map<string, TrackedRpcFiber>
}

let nextLocationInstanceId = 1
const trackersByPermission = new WeakMap<Permission.Interface, LocationTracker>()

export function getLocationTracker(permission: Permission.Interface): LocationTracker {
  const existing = trackersByPermission.get(permission)
  if (existing) return existing
  const tracker: LocationTracker = {
    instanceId: nextLocationInstanceId,
    scope: Effect.runSync(Scope.make()),
    perms: new Map(),
    forms: new Map(),
    rpcs: new Map(),
  }
  nextLocationInstanceId += 1
  trackersByPermission.set(permission, tracker)
  return tracker
}

export function classifyPermExit(exit: Exit.Exit<void, unknown>): {
  readonly outcome: Exclude<PermFiberOutcome, "pending">
  readonly feedback?: string
} {
  if (Exit.isSuccess(exit)) return { outcome: "allowed" }
  const err = Cause.squash(exit.cause)
  if (typeof err === "object" && err !== null && "_tag" in err) {
    const tag = (err as { readonly _tag: unknown })._tag
    if (tag === "Permission.BlockedError") return { outcome: "blocked" }
    if (tag === "Permission.DeclinedError") return { outcome: "declined" }
    if (tag === "Permission.CancelledError") return { outcome: "cancelled" }
    if (tag === "Permission.CorrectedError") {
      const feedback = (err as { readonly feedback?: unknown }).feedback
      return { outcome: "corrected", feedback: typeof feedback === "string" ? feedback : undefined }
    }
    if (tag === "Session.NotFoundError") return { outcome: "session_not_found" }
  }
  return { outcome: "defect" }
}

export function classifyFormExit(exit: Exit.Exit<Form.TerminalState, unknown>): Exclude<FormFiberOutcome, "pending"> {
  if (Exit.isSuccess(exit)) {
    return exit.value.status === "answered" ? "answered" : "cancelled"
  }
  return "error"
}

/**
 * Ensures the active Location's project, test sessions, and agent permission rules exist.
 * Idempotent and safe to call from any slice on any `InteractionsApp` implementation.
 */
export function ensureInteractionsSeed(input: {
  readonly sessions: readonly SessionSchema.ID[]
  readonly agentID: Agent.ID
  readonly rules: Permission.Ruleset
}): Effect.Effect<void, never, Database.Service | Location.Service | Agent.Service | Permission.Service> {
  return Effect.gen(function* () {
    const { db } = yield* Database.Service
    const location = yield* Location.Service
    const agents = yield* Agent.Service
    const permission = yield* Permission.Service
    const tracker = getLocationTracker(permission)

    yield* db
      .insert(ProjectTable)
      .values({ id: location.project.id, worktree: location.project.directory, sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)

    for (const sessionID of input.sessions) {
      yield* db
        .insert(SessionTable)
        .values({
          id: sessionID,
          project_id: location.project.id,
          slug: `int-${sessionID}`,
          directory: location.directory,
          title: `Interactions ${sessionID}`,
          version: "test",
          agent: input.agentID,
        })
        .onConflictDoNothing()
        .run()
        .pipe(Effect.orDie)
    }

    const existing = yield* agents.get(input.agentID)
    if (!existing) {
      yield* agents
        .transform((editor) => {
          editor.update(input.agentID, (agent) => {
            agent.permissions = [...input.rules]
          })
        })
        .pipe(Scope.provide(tracker.scope))
    }
  })
}

/**
 * Starts `permission.assert` in a detached fiber so `act` returns immediately once the request
 * is either pending (observed via `Permission.Event.Asked`) or already settled (allow/deny/closed).
 */
export function startPermissionAssert(input: {
  readonly request: Permission.AssertInput
  readonly id: Permission.ID
  readonly session: string
}): Effect.Effect<
  { readonly outcome: PermFiberOutcome; readonly instanceId: number },
  never,
  Bus.Service | Permission.Service
> {
  return Effect.gen(function* () {
    const bus = yield* Bus.Service
    const permission = yield* Permission.Service
    const tracker = getLocationTracker(permission)

    const asked = yield* Deferred.make<void>()
    const settled = yield* Deferred.make<PermFiberOutcome>()

    const unsub = yield* bus.listen((event) => {
      if (event.type !== Permission.Event.Asked.type) return Effect.void
      const data = event.data as { readonly id?: string }
      if (data.id !== input.id) return Effect.void
      return Deferred.succeed(asked, undefined).pipe(Effect.asVoid)
    })

    const record: TrackedPermFiber = {
      id: input.id,
      session: input.session,
      fiber: undefined as unknown as Fiber.Fiber<void, unknown>,
      outcome: "pending",
    }

    const fiber = yield* permission.assert({ ...input.request, id: input.id }).pipe(
      Effect.onExit((exit) =>
        Effect.gen(function* () {
          const classified = classifyPermExit(exit)
          record.outcome = classified.outcome
          if (classified.feedback !== undefined) record.feedback = classified.feedback
          yield* Deferred.succeed(settled, classified.outcome).pipe(Effect.ignore)
        }),
      ),
      Effect.forkDetach({ startImmediately: true }),
    )

    const tracked: TrackedPermFiber = Object.assign(record, { fiber })
    tracker.perms.set(input.id, tracked)

    const immediate = yield* Effect.raceFirst(
      Deferred.await(asked).pipe(Effect.as("pending" as const)),
      Deferred.await(settled),
    ).pipe(Effect.timeoutOption(Duration.seconds(2)), Effect.ensuring(unsub))

    const outcome = immediate._tag === "Some" ? immediate.value : tracked.outcome
    return { outcome, instanceId: tracker.instanceId }
  })
}

/**
 * Starts `form.ask` in a detached fiber so `act` returns immediately once the form
 * is either pending (observed via `Form.Event.Created`) or already settled.
 */
export function startFormAsk(input: {
  readonly form: Form.CreateInput
  readonly id: Form.ID
  readonly session: string
}): Effect.Effect<
  { readonly outcome: FormFiberOutcome; readonly instanceId: number },
  never,
  Bus.Service | Permission.Service | Form.Service
> {
  return Effect.gen(function* () {
    const bus = yield* Bus.Service
    const permission = yield* Permission.Service
    const form = yield* Form.Service
    const tracker = getLocationTracker(permission)

    const created = yield* Deferred.make<void>()
    const settled = yield* Deferred.make<FormFiberOutcome>()

    const unsub = yield* bus.listen((event) => {
      if (event.type !== Form.Event.Created.type) return Effect.void
      const data = event.data as { readonly form?: { readonly id?: string } }
      if (data.form?.id !== input.id) return Effect.void
      return Deferred.succeed(created, undefined).pipe(Effect.asVoid)
    })

    const record: TrackedFormFiber = {
      id: input.id,
      session: input.session,
      fiber: undefined as unknown as Fiber.Fiber<Form.TerminalState, unknown>,
      outcome: "pending",
    }

    const fiber = yield* form.ask({ ...input.form, id: input.id }).pipe(
      Effect.onExit((exit) =>
        Effect.gen(function* () {
          const outcome = classifyFormExit(exit)
          record.outcome = outcome
          yield* Deferred.succeed(settled, outcome).pipe(Effect.ignore)
        }),
      ),
      Effect.forkDetach({ startImmediately: true }),
    )

    const tracked: TrackedFormFiber = Object.assign(record, { fiber })
    tracker.forms.set(input.id, tracked)

    const immediate = yield* Effect.raceFirst(
      Deferred.await(created).pipe(Effect.as("pending" as const)),
      Deferred.await(settled),
    ).pipe(Effect.timeoutOption(Duration.seconds(2)), Effect.ensuring(unsub))

    const outcome = immediate._tag === "Some" ? immediate.value : tracked.outcome
    return { outcome, instanceId: tracker.instanceId }
  })
}

/** Waits briefly for a set of tracked fibers to reach a terminal state; returns count of hung fibers. */
export function awaitSettledFibers(fibers: readonly Fiber.Fiber<unknown, unknown>[]): Effect.Effect<number> {
  if (fibers.length === 0) return Effect.succeed(0)
  return Effect.forEach(fibers, (fiber) =>
    Fiber.await(fiber).pipe(
      Effect.timeoutOption(Duration.seconds(1)),
      Effect.map((opt) => (opt._tag === "Some" ? 0 : 1)),
    ),
  ).pipe(Effect.map((counts) => counts.reduce<number>((a, b) => a + b, 0)))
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

const FIXED_PROJECT_DIR = AbsolutePath.make("/int-project")

export class InteractionsHandle implements InteractionsApp {
  private runtime: ManagedRuntime.ManagedRuntime<InteractionsServices, never> | undefined
  private restarting: Promise<void> | undefined
  private readonly inFlight = new Set<Promise<unknown>>()
  private generation = 0
  readonly blobDataDir: string

  private constructor(
    private readonly db: PersistentDatabase,
    private readonly tempDir: string,
  ) {
    this.blobDataDir = path.join(tempDir, "data")
  }

  static async open(): Promise<InteractionsHandle> {
    const db = await openPersistentDatabase()
    const tempDir = await mkdtemp(path.join(tmpdir(), "opencode-interactions-"))
    const handle = new InteractionsHandle(db, tempDir)
    handle.start()
    return handle
  }

  private start() {
    const locationService = Location.Service.of({
      directory: FIXED_PROJECT_DIR,
      workspaceID: undefined,
      project: { id: Project.ID.global, directory: FIXED_PROJECT_DIR, canonical: FIXED_PROJECT_DIR },
      vcs: undefined,
    })

    const layer = AppNodeBuilder.build(
      LayerNode.group([
        Database.node,
        Bus.node,
        BlobStore.node,
        FSUtil.node,
        Location.node,
        SessionStore.node,
        PermissionSaved.node,
        Agent.node,
        PluginHooks.node,
        Permission.node,
        Form.node,
        Rpc.node,
      ]),
      [
        this.db.replacement,
        Bus.node.replace(Bus.configured({ persist: true })),
        Location.node.replace(Layer.succeed(Location.Service, locationService)),
        Config.node.replace(Config.testLayer()),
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

    this.runtime = ManagedRuntime.make(layer as Layer.Layer<InteractionsServices>)
  }

  private current(): ManagedRuntime.ManagedRuntime<InteractionsServices, never> {
    if (!this.runtime) throw new Error("InteractionsHandle is closed")
    return this.runtime
  }

  private async runOnCurrent<A, E>(effect: Effect.Effect<A, E, InteractionsServices>): Promise<A> {
    while (this.restarting) await this.restarting
    const promise = this.current().runPromise(effect)
    this.inFlight.add(promise)
    try {
      return await promise
    } finally {
      this.inFlight.delete(promise)
    }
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
    return this.runOnCurrent(effect)
  }

  async restart(): Promise<void> {
    while (this.restarting) await this.restarting
    const task = (async () => {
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
    const current = this.runtime
    this.runtime = undefined
    if (current) await current.dispose()
    await this.db.close()
    await rm(this.tempDir, { recursive: true, force: true })
  }
}

export function openInteractionsApp(): Promise<InteractionsHandle> {
  return InteractionsHandle.open()
}
