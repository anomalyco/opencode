// Model test of the subagent_join report contract. It drives the real Job, SessionExecution /
// SubagentReport, SessionStore and SessionInbox services over one SQLite database through seeded
// sequences of overlapping actions (concurrency: 2), including a process restart over the same
// database. See the proposal in phase4/proposal.md (PR 4).
import { assert, choice, host, test, type Choice } from "@anomaly/tear/mbt"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import type { FileSystem } from "@opencode/core/filesystem"
import { Instance } from "@opencode/core/instance/service"
import { Job } from "@opencode/core/job"
import { JobTable } from "@opencode/core/job/sql"
import { KV } from "@opencode/core/kv"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import type { LocationServices } from "@opencode/core/location-services"
import { Model } from "@opencode/core/model"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { VideoID } from "@opencode/schema/generate"
import { ShellPersistent } from "@opencode/schema/shell-persistent"
import { Shell as ShellSchema } from "@opencode/schema/shell"
import { Session } from "@opencode/core/session"
import { Shell } from "@opencode/core/shell"
import { SessionBackground } from "@opencode/core/session/background"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunner } from "@opencode/core/session/runner/index"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStopTree } from "@opencode/core/session/stop-tree"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentCompletion } from "@opencode/core/session/subagent-completion"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { SessionSynthetic } from "@opencode/core/session/synthetic"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Context, DateTime, Effect, Exit, Layer, Schema, Scope } from "effect"
import { makeLocationServiceMap } from "./fixture/location-service-map"
import { TestDatabase } from "./lib/database"

type SessionID = SessionSchema.ID
type Owner = "child" | "grandchild"
type Outcome = "completed" | "failed"
type Issue = { readonly name: string; readonly detail: string }
type AuditRequest = {
  readonly id: SessionMessage.ID
  readonly sessionID: SessionID
  readonly item: { readonly type: string; readonly payload?: unknown }
}

type Act =
  | { op: "startShell"; owner: Owner; persistent: boolean }
  | { op: "startCodeMode"; owner: Owner }
  | { op: "startImage"; owner: Owner }
  | { op: "startVideo"; owner: Owner }
  | { op: "startNested"; owner: Owner }
  | { op: "startSubagent" }
  | { op: "complete"; id: string; outcome: "succeeded" | "failed" }
  | { op: "cancel"; id: string; mode: "caller" | "quiet" }
  | { op: "teardown"; session: Owner }
  | { op: "wake"; session: "child" }
  | { op: "restart" }

type JobSnap = {
  readonly id: string
  readonly kind: string
  readonly status: string
  readonly owner?: string
  readonly persistent: boolean
  readonly controllable: boolean
  readonly childSessionID?: string
}

type ReportSnap = {
  readonly n: number
  readonly text: string
  readonly state: string
}

type Snap = {
  readonly issues: readonly Issue[]
  readonly jobs: readonly JobSnap[]
  readonly reports: readonly ReportSnap[]
  readonly jobRows: readonly {
    readonly id: string
    readonly kind: string
    readonly status: string
    readonly outstanding: number
  }[]
  readonly turns: readonly string[]
  readonly claims: Readonly<Record<string, boolean>>
  readonly held: boolean
}

const parent = SessionSchema.ID.make("ses_parent")
const child = SessionSchema.ID.make("ses_child")
const grandchild = SessionSchema.ID.make("ses_grandchild")

const sessionID = (value: Owner | "parent") => SessionSchema.ID.make("ses_" + value)

/** The intended definition of unfinished non-persistent owned work, independent of the bug under test. */
const descends = (
  store: SessionStore.Interface,
  cache: Map<SessionID, SessionID | null>,
  from: SessionID,
  ancestor: SessionID,
) =>
  Effect.gen(function* () {
    const seen = new Set<SessionID>()
    let current: SessionID | undefined = from
    while (current !== undefined && !seen.has(current)) {
      if (current === ancestor) return true
      seen.add(current)
      let next = cache.get(current)
      if (next === undefined) {
        next = (yield* store.get(current))?.parentID ?? null
        cache.set(current, next)
      }
      current = next ?? undefined
    }
    return false
  })

const intendedBlocking = (
  rawJobs: Job.Interface,
  store: SessionStore.Interface,
  db: Database.Interface["db"],
  sessionID: SessionID,
  active: ReadonlySet<SessionID>,
) =>
  Effect.gen(function* () {
    const cache = new Map<SessionID, SessionID | null>()
    const recoveries = yield* rawJobs.unacknowledgedBackground
    const jobs: Array<{ kind: string; owner: string; persistent: boolean }> = []
    for (const recovery of recoveries) {
      if (recovery.kind === "shell" && ShellPersistent.isMarked(recovery)) continue
      const owner = recovery.kind === "subagent" ? recovery.parentSessionID : recovery.sessionID
      if (yield* descends(store, cache, owner, sessionID))
        jobs.push({ kind: recovery.kind, owner, persistent: false })
    }
    const pending = yield* SessionBackground.pendingInbox(db, sessionID)
    const activeItems: string[] = []
    for (const id of active) {
      if (id === sessionID) continue
      if (yield* descends(store, cache, id, sessionID)) activeItems.push(id)
    }
    return {
      items: [
        ...jobs,
        ...pending.map((item) => ({ kind: "inbox", owner: item.sessionID, persistent: false })),
        ...activeItems.map((id) => ({ kind: "active", owner: id, persistent: false })),
      ],
      summary:
        jobs.map((job) => job.kind).join(",") +
        (pending.length > 0 ? ",inbox" : "") +
        (activeItems.length > 0 ? ",active" : ""),
    }
  })

function bodyOf(text: string) {
  const start = text.indexOf("\n")
  const end = text.lastIndexOf("\n</background-result>")
  return end >= 0 && start >= 0 ? text.slice(start + 1, end) : text
}

function assistantTexts(messages: ReadonlyArray<SessionMessage.Assistant>) {
  return messages
    .map((message) =>
      message.content
        .filter((part): part is SessionMessage.AssistantText => part.type === "text")
        .map((part) => part.text)
        .join(""),
    )
    .filter((text) => text.length > 0)
}

class App {
  readonly issues: Issue[] = []
  readonly gates = new Map<string, { promise: Promise<Outcome>; resolve: (outcome: Outcome) => void }>()
  readonly jobIds: string[] = []
  readonly jobOwners = new Map<string, string>()
  readonly jobPersistent = new Map<string, boolean>()
  readonly jobChildSession = new Map<string, string>()
  readonly shells = new Map<
    string,
    { id: string; owner: string; persistent: boolean; command: string; status: ShellSchema.Status; releaseCount: number }
  >()
  readonly shellResultCalled = new Set<string>()
  readonly reportIds = new Set<string>()
  readonly reportOrdinals = new Map<string, number>()
  readonly admittedIds = new Set<string>()
  readonly cursors = new Map<string, number>()
  readonly deliveredJobNotices = new Set<string>()
  private jobSeq = 0
  private reportSeq = 0
  private turnSeq = new Map<string, number>()
  private process!: Process
  private database!: Context.Context<Database.Service>
  private dbScope!: Scope.Closeable
  private databaseService!: Database.Interface

  private constructor(readonly bug: string | undefined) {}

  static async open(bug?: string) {
    const scope = Effect.runSync(Scope.make())
    const database = await Effect.runPromise(Layer.buildWithScope(TestDatabase.layer, scope))
    const app = new App(bug)
    app.database = database
    app.databaseService = Context.get(database, Database.Service)
    app.dbScope = scope
    await app.seedSessions()
    await app.startProcess()
    return app
  }

  private seedSessions() {
    return this.runInDatabase(
      Effect.gen(function* () {
        const database = yield* Database.Service
        yield* database.db
          .insert(ProjectTable)
          .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
          .onConflictDoNothing()
          .run()
          .pipe(Effect.orDie)
        yield* database.db
          .insert(SessionTable)
          .values([
            {
              id: parent,
              project_id: Project.ID.global,
              slug: "parent",
              directory: "/project",
              title: "Parent",
              version: "test",
            },
            {
              id: child,
              project_id: Project.ID.global,
              slug: "child",
              directory: "/project",
              title: "Child audit",
              version: "test",
              parent_id: parent,
              agent: Agent.ID.make("explore"),
            },
            {
              id: grandchild,
              project_id: Project.ID.global,
              slug: "grandchild",
              directory: "/project",
              title: "Grandchild",
              version: "test",
              parent_id: child,
              agent: Agent.ID.make("explore"),
            },
          ])
          .run()
          .pipe(Effect.orDie)
      }),
    )
  }

  private nextJobId(prefix: string) {
    return `${prefix}_${++this.jobSeq}`
  }

  private makeGate() {
    let resolve!: (outcome: Outcome) => void
    const promise = new Promise<Outcome>((done) => {
      resolve = done
    })
    return { promise, resolve }
  }

  async run<A, E>(effect: Effect.Effect<A, E, any>, process = this.process): Promise<A> {
    return Effect.runPromise(effect.pipe(Effect.provide(process.context)) as Effect.Effect<A, E, never>)
  }

  private runInDatabase<A, E>(effect: Effect.Effect<A, E, any>): Promise<A> {
    return Effect.runPromise(effect.pipe(Effect.provide(this.database)) as Effect.Effect<A, E, never>)
  }

  private async startProcess() {
    const scope = Effect.runSync(Scope.make())
    try {
      const baseLayer = AppNodeBuilder.build(
        LayerNode.group([
          Database.node,
          Bus.node,
          SessionStore.node,
          SessionInbox.node,
          SessionProjector.node,
          Job.node,
          KV.node,
          CodeModeRepl.node,
          CodeModeSnapshotFile.node,
        ]),
        [Database.node.replace(Layer.succeedContext(this.database))],
      )
      const base = await Effect.runPromise(Layer.buildWithScope(baseLayer, scope))
      const bus = Context.get(base, Bus.Service)
      const store = Context.get(base, SessionStore.Service)
      const baseInbox = Context.get(base, SessionInbox.Service)
      const rawJobs = Context.get(base, Job.Service)
      const repl = Context.get(base, CodeModeRepl.Service)
      const snapshots = Context.get(base, CodeModeSnapshots.Service)
      const app = this

      const jobs: Job.Interface =
        this.bug === "skip-blocking"
          ? { ...rawJobs, unacknowledgedBackground: Effect.succeed([]) }
          : rawJobs

      const holder: { execution?: SessionExecution.Interface } = {}
      const active = () => (holder.execution ? holder.execution.active : Effect.succeed(new Set<SessionID>()))
      const inbox = {
        ...baseInbox,
        admit: ((request: unknown) =>
          Effect.gen(function* () {
            yield* app.auditAdmit(request as AuditRequest, rawJobs, store, active)
            return yield* baseInbox.admit(request as Parameters<typeof baseInbox.admit>[0])
          })) as typeof baseInbox.admit,
      }

      const db = this.databaseService.db
      const runner = Layer.succeed(
        SessionRunner.Service,
        SessionRunner.Service.of({
          drain: (input) =>
            Effect.gen(function* () {
              if (input.sessionID === parent) return SessionRunner.DrainResult.Complete()
              yield* baseInbox.promote(input.sessionID, input.promotable ?? "input")
              const n = (app.turnSeq.get(input.sessionID) ?? 0) + 1
              app.turnSeq.set(input.sessionID, n)
              const seq = yield* Bus.latestSequence(db, input.sessionID)
              yield* app.seedAssistant(input.sessionID, seq + 1, `turn-${input.sessionID}-${n}`)
              return SessionRunner.DrainResult.Complete()
            }),
        }),
      )
      const flag = Flag.testLayer([], { overrides: "subagent_join" })
      const locations = Layer.effect(
        LocationServiceMap.Service,
        makeLocationServiceMap(
          () =>
            // The test drives only the runner, the subagent_join flag and a retained shell per location.
            Layer.mergeAll(runner, flag, Layer.succeed(Shell.Service, app.fakeShell(scope))) as unknown as Layer.Layer<
              LocationServices,
              FileSystem.DirectoryNotFoundError
            >,
        ),
      )
      const instanceLayer = AppNodeBuilder.build(Instance.node, [LocationServiceMap.node.replace(locations)]).pipe(
        Layer.fresh,
      )
      const instance = await Effect.runPromise(Layer.buildWithScope(instanceLayer, scope))
      const execContext = await Effect.runPromise(
        Layer.buildWithScope(
          SessionExecution.layer.pipe(
            Layer.provide(Layer.succeed(Database.Service, this.databaseService)),
            Layer.provide(Layer.succeed(Bus.Service, bus)),
            Layer.provide(Layer.succeed(SessionStore.Service, store)),
            Layer.provide(Layer.succeed(SessionInbox.Service, inbox)),
            Layer.provide(Layer.succeed(Job.Service, jobs)),
            Layer.provide(Layer.succeed(Instance.Service, Context.get(instance, Instance.Service))),
          ),
          scope,
        ),
      )
      const execution = Context.get(execContext, SessionExecution.Service)
      holder.execution = execution

      const synthetic = await Effect.runPromise(
        SessionSynthetic.make(execution.wake).pipe(
          Effect.provideService(Database.Service, this.databaseService),
          Effect.provideService(SessionStore.Service, store),
          Effect.provideService(SessionInbox.Service, inbox),
        ),
      )
      const sessionService = {
        list: (input?: { readonly parentID?: SessionID; readonly limit?: number }) =>
          Effect.gen(function* () {
            const rows = yield* db
              .select({ id: SessionTable.id, parent_id: SessionTable.parent_id })
              .from(SessionTable)
              .all()
              .pipe(Effect.orDie)
            const data = rows
              .filter((row) => input?.parentID === undefined || row.parent_id === input.parentID)
              .map((row) => ({ id: row.id, parentID: row.parent_id ?? undefined }))
            return { data, cursor: {} }
          }),
        inbox: (sessionID: SessionID) => inbox.list(sessionID),
        cancelInbox: (input: { readonly sessionID: SessionID; readonly inboxID: SessionMessage.ID }) =>
          inbox.cancel({ sessionID: input.sessionID, id: input.inboxID }),
        interrupt: (sessionID: SessionID, options?: { readonly resume?: boolean }) =>
          execution.interrupt(sessionID, options),
        wait: (sessionID: SessionID) => execution.awaitIdle(sessionID),
        active: execution.active,
        synthetic: (input: Parameters<typeof synthetic>[0]) => synthetic(input),
      } as unknown as Parameters<typeof SessionStopTree.make>[0]
      const { stopTree } = SessionStopTree.make(sessionService, jobs)

      const restartLayer = SessionRestart.layer().pipe(
        Layer.provide(Layer.succeed(Database.Service, this.databaseService)),
        Layer.provide(Layer.succeed(Bus.Service, bus)),
        Layer.provide(Layer.succeed(SessionStore.Service, store)),
        Layer.provide(Layer.succeed(SessionInbox.Service, inbox)),
        Layer.provide(Layer.succeed(Job.Service, jobs)),
        Layer.provide(Layer.succeed(CodeModeRepl.Service, repl)),
        Layer.provide(Layer.succeed(CodeModeSnapshots.Service, snapshots)),
        Layer.provide(Layer.succeed(Session.Service, sessionService as unknown as Session.Service["Service"])),
        Layer.provide(Layer.succeed(SessionExecution.Service, execution)),
        Layer.provide(Layer.succeed(Instance.Service, Context.get(instance, Instance.Service))),
      )
      const restartContext = await Effect.runPromise(Layer.buildWithScope(restartLayer, scope))
      const restart = Context.get(restartContext, SessionRestart.Service)

      let context: Context.Context<any> = Context.mergeAll(base, execContext, restartContext)
      context = Context.add(Job.Service, jobs)(context)
      context = Context.add(SessionInbox.Service, inbox)(context)
      context = Context.add(SessionExecution.Service, execution)(context)
      context = Context.add(SessionRestart.Service, restart)(context)
      context = Context.add(Session.Service, sessionService as unknown as Session.Service["Service"])(context)
      this.process = {
        scope,
        context,
        rawJobs,
        jobs,
        inbox,
        store,
        execution,
        restart,
        session: sessionService as unknown as Session.Service["Service"],
        stopTree,
      }
    } catch (error) {
      await Effect.runPromise(Scope.close(scope, Exit.void)).catch(() => {})
      throw error
    }
  }

  private async stopProcess() {
    await Effect.runPromise(Scope.close(this.process.scope, Exit.void)).catch(() => {})
  }

  private fakeShell(scope: Scope.Closeable): Shell.Interface {
    const app = this
    const info = (id: string): ShellSchema.Info | undefined => {
      const shell = app.shells.get(id)
      if (!shell) return undefined
      return {
        id: ShellSchema.ID.make(shell.id),
        status: shell.status,
        command: shell.command,
        cwd: "/project",
        shell: "/bin/sh",
        file: `/tmp/${shell.id}.out`,
        metadata: {
          sessionID: shell.owner,
          shellID: shell.id,
          ...(shell.persistent ? ShellPersistent.marked : {}),
        },
        time: { started: 0, ...(shell.status === "running" ? {} : { completed: 1 }) },
      }
    }
    const notFound = (id: string) => new Shell.NotFoundError({ id: ShellSchema.ID.make(id) })
    return {
      get: (id: ShellSchema.ID) =>
        Effect.suspend(() => {
          const current = info(id)
          return current ? Effect.succeed(current) : Effect.fail(notFound(id))
        }),
      result: (started: ShellSchema.Info) =>
        Effect.gen(function* () {
          app.shellResultCalled.add(started.id)
          const outcome = yield* Effect.promise(() => app.waitGate(started.id))
          const shell = app.shells.get(started.id)
          if (shell) {
            shell.status = "exited"
            shell.releaseCount += 1
          }
          if (outcome === "failed") return yield* Effect.fail(new Error(`shell ${started.id} failed`))
          const final = info(started.id) ?? started
          return { info: final, capture: { output: "", truncated: false } }
        }),
      watch: (effect: Effect.Effect<void, unknown>) =>
        effect.pipe(Effect.forkIn(scope, { startImmediately: true }), Effect.asVoid),
      release: (id: ShellSchema.ID) =>
        Effect.sync(() => {
          const shell = app.shells.get(id)
          if (shell) shell.status = "exited"
        }),
      stop: (id: ShellSchema.ID) =>
        Effect.gen(function* () {
          const shell = app.shells.get(id)
          if (!shell) return yield* Effect.fail(notFound(id))
          shell.status = "killed"
          app.resolveGate(id, "failed")
          return info(id)!
        }),
      list: () =>
        Effect.sync(() =>
          [...app.shells.values()].flatMap((shell) => {
            const current = info(shell.id)
            return current && current.status === "running" ? [current] : []
          }),
        ),
      wait: (id: ShellSchema.ID) =>
        Effect.suspend(() => {
          const current = info(id)
          return current ? Effect.succeed(current) : Effect.fail(notFound(id))
        }),
      timeout: (id: ShellSchema.ID) =>
        Effect.suspend(() => {
          const current = info(id)
          return current ? Effect.succeed(current) : Effect.fail(notFound(id))
        }),
      byToolCall: () => Effect.succeed(undefined),
      output: () => Effect.die("unused shell.output"),
      remove: () => Effect.void,
      handoffPrepared: () => false,
    } as unknown as Shell.Interface
  }

  private waitGate(id: string) {
    const gate = this.gates.get(id)
    if (!gate) return Promise.resolve<Outcome>("completed")
    return gate.promise
  }

  private resolveGate(id: string, outcome: Outcome) {
    const gate = this.gates.get(id)
    if (gate) gate.resolve(outcome)
  }

  private seedAssistant(sessionID: SessionID, seq: number, text: string) {
    const encodeMessage = Schema.encodeSync(SessionMessage.Info)
    const id = SessionMessage.ID.make(`msg_seed_${sessionID}_${seq}`)
    const {
      id: _,
      type,
      ...data
    } = encodeMessage(
      SessionMessage.Assistant.make({
        id,
        type: "assistant",
        agent: Agent.ID.make("build"),
        model: { id: Model.ID.make("model"), providerID: Provider.ID.make("provider") },
        content: [SessionMessage.AssistantText.make({ type: "text", text })],
        time: { created: DateTime.makeUnsafe(0), completed: DateTime.makeUnsafe(1) },
      }),
    )
    return this.databaseService.db
      .insert(SessionMessageTable)
      .values({ id, session_id: sessionID, type, seq, time_created: 0, data })
      .run()
      .pipe(Effect.orDie)
  }

  private auditAdmit(
    request: AuditRequest,
    rawJobs: Job.Interface,
    store: SessionStore.Interface,
    active: () => Effect.Effect<ReadonlySet<SessionID>>,
  ) {
    const app = this
    return Effect.gen(function* () {
      if (request.item.type !== "synthetic") return
      if (app.admittedIds.has(request.id)) {
        app.issues.push({
          name: "deliver-once",
          detail: `a completion or report was admitted more than once in ${request.sessionID}`,
        })
      }
      app.admittedIds.add(request.id)
      const payload = request.item.payload as unknown as {
        readonly text: string
        readonly metadata?: Record<string, unknown>
      }
      const metadata = payload.metadata ?? {}
      if (metadata.source !== "subagent") return
      const childID = String(metadata.childID ?? request.sessionID)
      const ordinal = ++app.reportSeq
      app.reportOrdinals.set(request.id, ordinal)
      if (app.reportIds.has(request.id)) {
        app.issues.push({ name: "deliver-once", detail: `report ${ordinal} was admitted twice` })
      }
      app.reportIds.add(request.id)
      const text = payload.text
      const state = String(metadata.state ?? "")
      if (
        text.includes("Background work still running:") ||
        text.includes("Persistent work running:") ||
        text.includes('state="running"') ||
        state === "running" ||
        !["completed", "error", "cancelled"].includes(state)
      ) {
        app.issues.push({
          name: "no-outstanding-list-under-join",
          detail: `report ${ordinal} for ${childID} carried a running list or non-terminal state: ${state}`,
        })
      }
      const assistants = yield* store
        .turnFinalAssistantsAfter({ sessionID: SessionSchema.ID.make(childID) })
        .pipe(Effect.catch(() => Effect.succeed([] as ReadonlyArray<SessionMessage.Assistant>)))
      const turns = assistantTexts(assistants)
      const cursor = app.cursors.get(childID) ?? 0
      if (state === "completed") {
        const expected = turns.slice(cursor).join("\n\n") || SubagentCompletion.NO_TEXT
        const actual = bodyOf(text)
        if (actual !== expected) {
          app.issues.push({
            name: "multi-turn-concat-no-repeat",
            detail: `report ${ordinal} body ${JSON.stringify(actual)} != turns[${cursor}..] ${JSON.stringify(expected)}`,
          })
        }
      }
      app.cursors.set(childID, turns.length)
      const activeSet = yield* active()
      const blocking = yield* intendedBlocking(
        rawJobs,
        store,
        app.databaseService.db,
        SessionSchema.ID.make(childID),
        activeSet,
      )
      if (blocking.items.length > 0) {
        app.issues.push({
          name: "report-only-when-quiescent",
          detail: `report ${ordinal} was delivered while non-persistent owned work was outstanding (${blocking.summary})`,
        })
      }
    })
  }

  async createJob(input: {
    kind: "shell" | "codemode" | "image" | "video" | "nested"
    owner: Owner
    persistent?: boolean
  }) {
    const prefix = input.kind === "shell" ? "sh" : input.kind === "codemode" ? "cm" : input.kind === "image" ? "im" : input.kind === "video" ? "vd" : "sub"
    const id = this.nextJobId(prefix)
    const owner = sessionID(input.owner)
    const persistent = input.kind === "shell" && input.persistent === true
    const gate = this.makeGate()
    this.gates.set(id, gate)
    this.jobIds.push(id)
    this.jobOwners.set(id, input.owner)
    this.jobPersistent.set(id, persistent)
    let type = input.kind === "nested" ? "subagent" : input.kind
    let recovery: Job.Recovery
    if (input.kind === "shell") {
      this.shells.set(id, {
        id,
        owner: input.owner,
        persistent,
        command: `cmd ${id}`,
        status: "running",
        releaseCount: 0,
      })
      recovery = {
        kind: "shell",
        sessionID: owner,
        shellID: id,
        command: `cmd ${id}`,
        ...(persistent ? ShellPersistent.marked : {}),
      }
    } else if (input.kind === "codemode") {
      recovery = { kind: "codemode", sessionID: owner, jobID: id }
    } else if (input.kind === "image") {
      recovery = { kind: "image", sessionID: owner, path: `/tmp/${id}.png`, model: "test/painter" }
    } else if (input.kind === "video") {
      recovery = {
        kind: "video",
        sessionID: owner,
        path: `/tmp/${id}.mp4`,
        videoID: VideoID.make(`video_${"0".repeat(12)}${String(++this.jobSeq).padStart(14, "0")}`),
      }
    } else {
      this.jobChildSession.set(id, "grandchild")
      recovery = {
        kind: "subagent",
        parentSessionID: owner,
        childSessionID: grandchild,
        agent: "explore",
        description: `Nested ${id}`,
      }
    }
    const cancel =
      input.kind === "shell"
        ? Effect.sync(() => {
            const shell = this.shells.get(id)
            if (shell) shell.status = "killed"
          })
        : undefined
    await this.run(
      Effect.gen(function* () {
        const jobs = yield* Job.Service
        yield* jobs.start({
          id,
          type,
          title: `job ${id}`,
          recovery,
          background: true,
          run: Effect.promise(() => gate.promise).pipe(
            Effect.flatMap((outcome) => (outcome === "failed" ? Effect.fail(new Error(`job ${id} failed`)) : Effect.succeed("ok"))),
          ),
          ...(cancel ? { cancel } : {}),
        })
      }),
    )
  }

  async startSubagent() {
    this.jobIds.push("child")
    this.jobOwners.set("child", "parent")
    const stopTree = this.process.stopTree
    await this.run(
      Effect.gen(function* () {
        const execution = yield* SessionExecution.Service
        const jobs = yield* Job.Service
        yield* SubagentJob.start(
          jobs,
          execution,
          {
            kind: "subagent",
            parentSessionID: parent,
            childSessionID: child,
            agent: "explore",
            description: "Child audit",
          },
          { stopTree },
        )
      }),
    )
  }

  private async deliverNotice(id: string, owner: string, state: string) {
    const noticeID = await this.run(
      Effect.flatMap(Job.Service, (jobs) => Effect.map(jobs.get(id), (info) => info?.notificationID)),
    )
    if (!noticeID) return
    await this.run(
      Effect.gen(function* () {
        const sessions = yield* Session.Service
        const jobs = yield* Job.Service
        yield* sessions
          .synthetic({
            id: noticeID,
            sessionID: sessionID(owner as Owner),
            text: `<background-result kind="job" id="${id}" state="${state}">\njob ${id} ${state}\n</background-result>`,
            description: `job ${id}`,
            metadata: { source: "job", jobID: id, state },
          })
          .pipe(Effect.catch(() => Effect.succeed(undefined)))
        yield* jobs.completeBackground(noticeID)
      }),
    )
  }

  async completeJob(id: string, outcome: "succeeded" | "failed") {
    const gate = this.gates.get(id)
    if (!gate) return
    gate.resolve(outcome === "succeeded" ? "completed" : "failed")
    const info = await this.run(
      Effect.flatMap(Job.Service, (jobs) =>
        jobs.wait({ id }).pipe(Effect.map((result) => result.info)),
      ),
    )
    if (info && info.status !== "running" && info.status !== "cancelled" && info.notificationID) {
      const attachedByShell = this.shellResultCalled.has(id) || this.jobOwners.get(id) === undefined
      if (!attachedByShell && !this.deliveredJobNotices.has(id)) {
        this.deliveredJobNotices.add(id)
        await this.deliverNotice(id, this.jobOwners.get(id) ?? "child", info.status)
      }
    }
  }

  async cancelJob(id: string, mode: "caller" | "quiet") {
    const info = await this.run(
      Effect.flatMap(Job.Service, (jobs) => jobs.cancel(id, mode === "quiet" ? { quiet: true } : undefined)),
    )
    if (id !== "child" && mode === "caller" && info && info.notificationID && !this.deliveredJobNotices.has(id)) {
      this.deliveredJobNotices.add(id)
      await this.deliverNotice(id, this.jobOwners.get(id) ?? "child", "cancelled")
    }
  }

  async teardown(session: Owner) {
    await this.run(Effect.flatMap(Job.Service, (jobs) => jobs.cancelSession(sessionID(session))))
  }

  async wake(session: "child") {
    await this.run(Effect.flatMap(SessionExecution.Service, (execution) => execution.wake(sessionID(session))))
  }

  async restart() {
    await this.stopProcess()
    await this.startProcess()
    await this.run(Effect.flatMap(SessionRestart.Service, (restart) => restart.resumeSuspendedSessions))
  }

  async awaitQuiet() {
    for (let round = 0; round < 12; round++) {
      await this.run(
        Effect.gen(function* () {
          const execution = yield* SessionExecution.Service
          const jobs = yield* Job.Service
          yield* execution.awaitIdle(parent)
          yield* execution.awaitIdle(child)
          yield* execution.awaitIdle(grandchild)
          const info = yield* jobs.get("child")
          const pending = yield* jobs.pendingBackground
          if (info?.status === "running" && !pending.some((row) => row.id === "child")) {
            yield* jobs.wait({ id: "child" })
          }
          yield* Effect.yieldNow
        }),
      )
      await new Promise<void>((resolve) => setImmediate(resolve))
    }
  }

  private async auditSettle() {
    const turns = await this.run(
      Effect.flatMap(SessionStore.Service, (store) =>
        store.turnFinalAssistantsAfter({ sessionID: child }).pipe(
          Effect.map(assistantTexts),
          Effect.catch(() => Effect.succeed([] as string[])),
        ),
      ),
    )
    const cursor = this.cursors.get(child) ?? 0
    if (turns.length > cursor) {
      const active = await this.run(Effect.flatMap(SessionExecution.Service, (execution) => execution.active))
      const rawJobs = this.process.rawJobs
      const blocking = await this.run(
        Effect.gen(function* () {
          const store = yield* SessionStore.Service
          const database = yield* Database.Service
          return yield* intendedBlocking(rawJobs, store, database.db, child, active)
        }),
      )
      if (blocking.items.length === 0) {
        this.issues.push({
          name: "persistent-never-holds",
          detail: `${turns.length - cursor} unreported turn(s) idle with no non-persistent owned work outstanding`,
        })
      }
    }
    const rows = await this.run(
      Effect.flatMap(Database.Service, (database) =>
        database.db.select().from(JobTable).all().pipe(Effect.orDie),
      ),
    )
    for (const row of rows) {
      if (row.kind !== "subagent") continue
      const recovery = row.recovery as { kind?: string; outstanding?: unknown[] }
      if (recovery.kind === "subagent" && recovery.outstanding && recovery.outstanding.length > 0) {
        this.issues.push({
          name: "no-outstanding-list-under-join",
          detail: `subagent job row ${row.id} stored ${recovery.outstanding.length} outstanding item(s)`,
        })
      }
    }
  }

  async settle() {
    await this.awaitQuiet()
    await this.auditSettle()
  }

  async snapshot(): Promise<Snap> {
    const ids = [...new Set([...this.jobIds, "child"])]
    const jobOwners = this.jobOwners
    const jobPersistent = this.jobPersistent
    const gates = this.gates
    const jobChildSession = this.jobChildSession
    const jobs = await this.run(
      Effect.gen(function* () {
        const service = yield* Job.Service
        const result: JobSnap[] = []
        for (const id of ids) {
          const info = yield* service.get(id)
          if (!info) continue
          result.push({
            id,
            kind: info.type,
            status: info.status,
            owner: jobOwners.get(id),
            persistent: jobPersistent.get(id) === true,
            controllable: gates.has(id),
            childSessionID: jobChildSession.get(id),
          })
        }
        result.sort((a, b) => a.id.localeCompare(b.id))
        return result
      }),
    )
    const rows = await this.run(
      Effect.flatMap(Database.Service, (database) =>
        database.db.select().from(JobTable).all().pipe(Effect.orDie),
      ),
    )
    const jobRows = rows
      .map((row) => {
        const recovery = row.recovery as { kind?: string; outstanding?: unknown[] }
        return {
          id: row.id,
          kind: row.kind,
          status: row.status,
          outstanding: recovery.kind === "subagent" && Array.isArray(recovery.outstanding) ? recovery.outstanding.length : 0,
        }
      })
      .sort((a, b) => a.id.localeCompare(b.id))
    const reports = await this.run(
      Effect.flatMap(SessionInbox.Service, (inbox) =>
        inbox.list(parent).pipe(
          Effect.map((items) =>
            items.flatMap((item) => {
              if (item.type !== "synthetic") return []
              const metadata = item.payload.metadata ?? {}
              if (metadata.source !== "subagent") return []
              return [
                {
                  n: this.reportOrdinals.get(item.id) ?? 0,
                  text: item.payload.text,
                  state: String(metadata.state ?? ""),
                },
              ]
            }),
          ),
        ),
      ),
    )
    const turns = await this.run(
      Effect.flatMap(SessionStore.Service, (store) =>
        store.turnFinalAssistantsAfter({ sessionID: child }).pipe(
          Effect.map(assistantTexts),
          Effect.catch(() => Effect.succeed([] as string[])),
        ),
      ),
    )
    const claims = await this.run(
      Effect.flatMap(Database.Service, (database) =>
        database.db
          .select({ id: SessionTable.id, claimed: SessionTable.time_suspended })
          .from(SessionTable)
          .all()
          .pipe(
            Effect.orDie,
            Effect.map((list) =>
              Object.fromEntries(
                list
                  .filter((row) => [parent, child, grandchild].includes(row.id))
                  .map((row) => [row.id, row.claimed !== null]),
              ),
            ),
          ),
      ),
    )
    const childJob = jobs.find((job) => job.id === "child")
    const held = childJob?.status === "running" && claims[child] === false
    return {
      issues: [...this.issues],
      jobs,
      reports,
      jobRows,
      turns,
      claims,
      held,
    }
  }

  async close() {
    if (this.process) await this.stopProcess()
    await Effect.runPromise(Scope.close(this.dbScope, Exit.void)).catch(() => {})
  }
}

type Process = {
  readonly scope: Scope.Closeable
  readonly context: Context.Context<any>
  readonly rawJobs: Job.Interface
  readonly jobs: Job.Interface
  readonly inbox: any
  readonly store: SessionStore.Interface
  readonly execution: SessionExecution.Interface
  readonly restart: SessionRestart.Interface
  readonly session: Session.Service["Service"]
  readonly stopTree: (sessionID: SessionID) => Effect.Effect<void>
}

const appHost = host<App, Act, unknown, Snap>({
  open: (ctx) => App.open(ctx.bug),
  act: async (app, action) => {
    switch (action.op) {
      case "startShell":
        await app.createJob({ kind: "shell", owner: action.owner, persistent: action.persistent })
        break
      case "startCodeMode":
        await app.createJob({ kind: "codemode", owner: action.owner })
        break
      case "startImage":
        await app.createJob({ kind: "image", owner: action.owner })
        break
      case "startVideo":
        await app.createJob({ kind: "video", owner: action.owner })
        break
      case "startNested":
        await app.createJob({ kind: "nested", owner: action.owner })
        break
      case "startSubagent":
        await app.startSubagent()
        break
      case "complete":
        await app.completeJob(action.id, action.outcome)
        break
      case "cancel":
        await app.cancelJob(action.id, action.mode)
        break
      case "teardown":
        await app.teardown(action.session)
        break
      case "wake":
        await app.wake(action.session)
        break
      case "restart":
        await app.restart()
        break
    }
    return null
  },
  settle: (app) => app.settle(),
  observe: (app) => app.snapshot(),
  close: (app) => app.close(),
})

export default test<Act, undefined, { app: typeof appHost }>({
  id: "subagent-join",
  description: "subagent_join reports only when non-persistent owned work is quiescent, on every idle",
  maxSteps: 14,
  concurrency: 2,
  bug: "skip-blocking",
  hosts: { app: appHost },
  choices(w): Choice<Act>[] {
    const snap = w.snapshots.app
    const out: Choice<Act>[] = []
    out.push(choice<Act>({ op: "startShell", owner: "child", persistent: false }, 3))
    out.push(choice<Act>({ op: "startShell", owner: "child", persistent: true }, 2))
    out.push(choice<Act>({ op: "startCodeMode", owner: "child" }, 2))
    out.push(choice<Act>({ op: "startImage", owner: "child" }, 1))
    out.push(choice<Act>({ op: "startVideo", owner: "child" }, 1))
    out.push(choice<Act>({ op: "startNested", owner: "child" }, 2))
    const childJob = snap.jobs.find((job) => job.id === "child")
    if (childJob?.status !== "running") out.push(choice<Act>({ op: "startSubagent" }, 4))
    out.push(choice<Act>({ op: "wake", session: "child" }, 3))
    for (const job of snap.jobs) {
      if (job.status !== "running" || !job.controllable) continue
      out.push(choice<Act>({ op: "complete", id: job.id, outcome: "succeeded" }, 2))
      out.push(choice<Act>({ op: "complete", id: job.id, outcome: "failed" }, 1))
      out.push(choice<Act>({ op: "cancel", id: job.id, mode: "quiet" }, 2))
      out.push(choice<Act>({ op: "cancel", id: job.id, mode: "caller" }, 1))
    }
    if (snap.held) {
      out.push(choice<Act>({ op: "cancel", id: "child", mode: "caller" }, 2))
      out.push(choice<Act>({ op: "restart" }, 2))
    }
    if (snap.jobs.some((job) => job.childSessionID === "grandchild")) {
      out.push(choice<Act>({ op: "teardown", session: "grandchild" }, 1))
    }
    return out
  },
  act(w, action) {
    w.hosts.app.send(action)
  },
  check(w) {
    const snap = w.snapshots.app
    const ids = new Set<number>()
    for (const report of snap.reports) {
      assert(!ids.has(report.n), "deliver-once", `report ${report.n} was delivered more than once`)
      ids.add(report.n)
      assert(
        !report.text.includes("Background work still running:") &&
          !report.text.includes("Persistent work running:") &&
          !report.text.includes('state="running"'),
        "no-outstanding-list-under-join",
        `report ${report.n} listed running work: ${report.text}`,
      )
      assert(
        ["completed", "error", "cancelled"].includes(report.state),
        "no-outstanding-list-under-join",
        `report ${report.n} had non-terminal state ${report.state}`,
      )
    }
    for (const issue of snap.issues) assert(false, issue.name, issue.detail)
  },
})
