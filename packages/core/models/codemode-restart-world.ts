import fs from "node:fs/promises"
import path from "node:path"
import { asc, eq, sql } from "drizzle-orm"
import { Clock, Context, Deferred, Duration, Effect, Exit, Layer, Option, Scope, Schema, Stream } from "effect"
import type { ChildProcess } from "effect/process"
import { AI, LanguageModel, type LLMRequest } from "@opencode/ai/effect"
import { OpenAIChat } from "@opencode/ai/internal/protocols"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { App } from "@opencode/core/app"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { ServerHandoff } from "@opencode/core/codemode/handoff-signal"
import { CodeModeJob } from "@opencode/core/codemode/job"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { CodeModeSnapshotSweep } from "@opencode/core/codemode/snapshot-sweep"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Environment } from "@opencode/core/environment/index"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { JobTable } from "@opencode/core/job/sql"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Plugin } from "@opencode/core/plugin"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionTable } from "@opencode/core/session/sql"
import { Shell } from "@opencode/core/shell"
import { Snapshot } from "@opencode/core/snapshot"
import { Tool } from "@opencode/core/tool"
import { idempotent } from "@opencode/schema/tool"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { recordingEnvironmentLayer } from "../test/fixture/environment"
import { offlineModels } from "../test/fixture/models"
import { fakeDaemon, writeRegistration } from "../test/fixture/persistent-pty-daemon"
import { permissionLayer } from "../test/lib/permission"

const model = SessionRunnerModel.node.replace(
  Layer.succeed(SessionRunnerModel.Service, {
    select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
    resolve: () =>
      Effect.succeed(
        SessionRunnerModel.resolved(
          LanguageModel.make({
            id: "restart",
            provider: "test",
            api: OpenAIChat.api.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
          }),
          {
            capabilities: { tools: true, input: ["text"], output: ["text"] },
            cost: [],
            limit: { context: 200_000, output: 32_000 },
          },
        ),
      ),
  }),
)

const liveClock = Clock.Clock.defaultValue()
const shiftedClock = (offsetMs: number): Clock.Clock => ({
  currentTimeMillisUnsafe: () => liveClock.currentTimeMillisUnsafe() + offsetMs,
  currentTimeMillis: Effect.sync(() => liveClock.currentTimeMillisUnsafe() + offsetMs),
  currentTimeNanosUnsafe: () => liveClock.currentTimeNanosUnsafe() + BigInt(offsetMs) * 1_000_000n,
  currentTimeNanos: Effect.sync(() => liveClock.currentTimeNanosUnsafe() + BigInt(offsetMs) * 1_000_000n),
  monotonicTimeNanosUnsafe: () => liveClock.monotonicTimeNanosUnsafe(),
  monotonicTimeNanos: liveClock.monotonicTimeNanos,
  sleep: (duration) => liveClock.sleep(duration),
})

export interface Directive {
  readonly id: string
  readonly callID: string
  readonly toolName: string
  readonly input: Record<string, unknown>
  dispatched: boolean
}

interface GateEntry {
  count: number
  resolved: boolean
  readonly waiters: Set<() => void>
}

export class FakeHttpEdge {
  readonly gets = new Map<string, GateEntry>()
  readonly posts = new Map<string, GateEntry>()
  /** Requests to `/body/<tag>`, which answer at once, so a script can hold, drop or read the response. */
  readonly bodies = new Map<string, number>()
  private server: ReturnType<typeof Bun.serve>

  constructor() {
    this.server = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch: (req) => {
        const url = new URL(req.url)
        const parts = url.pathname.split("/").filter(Boolean)
        const route = parts[0]
        const tag = parts[1] ?? "unknown"
        if (route === "get" && req.method === "GET") return this.hold(this.gets, tag, req.signal, `get-${tag}-ok`)
        if (route === "post" && req.method === "POST") return this.hold(this.posts, tag, req.signal, `post-${tag}-ok`)
        if (route === "body" && req.method === "GET") {
          this.bodies.set(tag, (this.bodies.get(tag) ?? 0) + 1)
          return new Response(`body-${tag}`, { status: 200 })
        }
        return new Response("not found", { status: 404 })
      },
    })
  }

  get baseUrl() {
    return `http://127.0.0.1:${this.server.port}`
  }

  private entry(map: Map<string, GateEntry>, tag: string) {
    const found = map.get(tag)
    if (found) return found
    const created: GateEntry = { count: 0, resolved: false, waiters: new Set() }
    map.set(tag, created)
    return created
  }

  private hold(map: Map<string, GateEntry>, tag: string, signal: AbortSignal, body: string) {
    const item = this.entry(map, tag)
    item.count += 1
    if (item.resolved) return Promise.resolve(new Response(body, { status: 200 }))
    return new Promise<Response>((resolve, reject) => {
      const done = () => {
        item.waiters.delete(done)
        resolve(new Response(body, { status: 200 }))
      }
      const abort = () => {
        item.waiters.delete(done)
        reject(new DOMException("Aborted", "AbortError"))
      }
      if (signal.aborted) {
        abort()
        return
      }
      signal.addEventListener("abort", abort, { once: true })
      item.waiters.add(done)
    })
  }

  resolveGet(tag: string) {
    const item = this.entry(this.gets, tag)
    item.resolved = true
    for (const waiter of [...item.waiters]) waiter()
  }

  resolvePost(tag: string) {
    const item = this.entry(this.posts, tag)
    item.resolved = true
    for (const waiter of [...item.waiters]) waiter()
  }

  getCount(tag: string) {
    return this.gets.get(tag)?.count ?? 0
  }

  postCount(tag: string) {
    return this.posts.get(tag)?.count ?? 0
  }

  stop() {
    this.server.stop(true)
  }
}

export class FakeEdges {
  readonly directives = new Map<string, Directive>()
  readonly idempotent = new Map<string, { count: number; resolved: boolean; waiters: Set<Deferred.Deferred<void>> }>()
  readonly plain = new Map<string, { count: number; resolved: boolean; waiters: Set<Deferred.Deferred<void>> }>()
  readonly agents = new Map<string, { turns: number; resolved: boolean; waiters: Set<Deferred.Deferred<void>> }>()

  private toolEntry(
    map: Map<string, { count: number; resolved: boolean; waiters: Set<Deferred.Deferred<void>> }>,
    tag: string,
  ) {
    const found = map.get(tag)
    if (found) return found
    const created = { count: 0, resolved: false, waiters: new Set<Deferred.Deferred<void>>() }
    map.set(tag, created)
    return created
  }

  private agentEntry(tag: string) {
    const found = this.agents.get(tag)
    if (found) return found
    const created = { turns: 0, resolved: false, waiters: new Set<Deferred.Deferred<void>>() }
    this.agents.set(tag, created)
    return created
  }

  resolveIdempotent(tag: string) {
    const item = this.toolEntry(this.idempotent, tag)
    item.resolved = true
    for (const waiter of [...item.waiters]) Deferred.doneUnsafe(waiter, Exit.void)
    item.waiters.clear()
  }

  resolvePlain(tag: string) {
    const item = this.toolEntry(this.plain, tag)
    item.resolved = true
    for (const waiter of [...item.waiters]) Deferred.doneUnsafe(waiter, Exit.void)
    item.waiters.clear()
  }

  resolveAgent(tag: string) {
    const item = this.agentEntry(tag)
    item.resolved = true
    for (const waiter of [...item.waiters]) Deferred.doneUnsafe(waiter, Exit.void)
    item.waiters.clear()
  }

  isResolved(tag: string) {
    return (
      (this.idempotent.get(tag)?.resolved ?? false) ||
      (this.plain.get(tag)?.resolved ?? false) ||
      (this.agents.get(tag)?.resolved ?? false)
    )
  }

  responder = (request: LLMRequest) => {
    if (request.tools.length === 0) return TestLLM.text("Title", "title")
    const serialized = JSON.stringify(request.messages)
    const agentMatch = /AGENT_TASK:([a-zA-Z0-9_-]+)/.exec(serialized)
    if (agentMatch && serialized.includes("You are a subagent started by a Code Mode script")) {
      const tag = agentMatch[1]!
      return Stream.unwrap(
        Effect.sync(() => {
          const entry = this.agentEntry(tag)
          entry.turns += 1
          if (entry.resolved) return Stream.fromIterable(TestLLM.text(`agent-${tag}-ok`, `agent-${tag}`))
          const gate = Deferred.makeUnsafe<void>()
          entry.waiters.add(gate)
          return Stream.fromEffect(Deferred.await(gate)).pipe(
            Stream.flatMap(() => Stream.fromIterable(TestLLM.text(`agent-${tag}-ok`, `agent-${tag}`))),
            Stream.ensuring(Effect.sync(() => void entry.waiters.delete(gate))),
          )
        }),
      )
    }
    const matches = [...serialized.matchAll(/TASK:([a-zA-Z0-9_-]+)/g)].map((m) => m[1]!)
    for (let i = matches.length - 1; i >= 0; i--) {
      const directive = this.directives.get(matches[i]!)
      if (directive && !directive.dispatched && request.tools.some((t) => t.name === directive.toolName)) {
        directive.dispatched = true
        return TestLLM.toolCall(directive.callID, directive.toolName, directive.input)
      }
    }
    return TestLLM.text("Done", "done")
  }

  registerTools(services: ReturnType<LocationServiceMap.Interface["get"]>, scope: Scope.Scope) {
    return Tool.Service.use((tools) =>
      tools.transform((editor) => {
        editor.add({
          name: "cm_idempotent",
          description: "Idempotent Code Mode tool that parks until resolved.",
          input: Schema.Struct({ tag: Schema.String }),
          execute: idempotent<{ readonly tag: string }>(({ tag }) =>
            Effect.suspend(() => {
              const entry = this.toolEntry(this.idempotent, tag)
              entry.count += 1
              if (entry.resolved) return Effect.succeed({ content: `idem-${tag}-ok` })
              const gate = Deferred.makeUnsafe<void>()
              entry.waiters.add(gate)
              return Deferred.await(gate).pipe(
                Effect.ensuring(Effect.sync(() => void entry.waiters.delete(gate))),
                Effect.as({ content: `idem-${tag}-ok` }),
              )
            }),
          ),
        })
        editor.add({
          name: "cm_plain",
          description: "Non-idempotent Code Mode tool that parks until resolved.",
          input: Schema.Struct({ tag: Schema.String }),
          execute: ({ tag }: { readonly tag: string }) =>
            Effect.suspend(() => {
              const entry = this.toolEntry(this.plain, tag)
              entry.count += 1
              if (entry.resolved) return Effect.succeed({ content: `plain-${tag}-ok` })
              const gate = Deferred.makeUnsafe<void>()
              entry.waiters.add(gate)
              return Deferred.await(gate).pipe(
                Effect.ensuring(Effect.sync(() => void entry.waiters.delete(gate))),
                Effect.as({ content: `plain-${tag}-ok` }),
              )
            }),
        })
      }),
    ).pipe(Effect.provide(services), Scope.provide(scope))
  }
}

export interface PartSummary {
  readonly id: string
  readonly name: string
  readonly status: string
  readonly runID?: string
  readonly jobID?: string
  readonly shellID?: string
  readonly hasData: boolean
  readonly text: string
}

export interface NoticeSummary {
  readonly id: string
  readonly delivered: boolean
  readonly source: string
  readonly jobID?: string
  readonly shellID?: string
  readonly state?: string
  readonly text: string
}

export interface DaemonShellSummary {
  readonly id: number
  readonly pid: number | null
  readonly status: "running" | "exited"
  readonly exitCode?: number | null
  readonly signal?: string
  readonly shellID?: string
  readonly sessionID?: string
  readonly callID?: string
  readonly retain: boolean
  readonly command: string
}

export interface SessionObservation {
  readonly id: string
  readonly exists: boolean
  readonly active: boolean
  readonly claimed: boolean
  readonly parts: readonly PartSummary[]
  readonly notices: readonly NoticeSummary[]
}

export interface WorldObservation {
  readonly version: string
  readonly handingOff: boolean
  readonly snapshotFiles: readonly string[]
  readonly tmpFiles: readonly string[]
  readonly codemodeJobs: readonly { readonly id: string; readonly sessionID: string; readonly status: string }[]
  readonly daemonShells: readonly DaemonShellSummary[]
  readonly agentChildren: readonly {
    readonly id: string
    readonly parentID?: string
    readonly runID?: string
    readonly closed: boolean
    readonly claimed: boolean
  }[]
  readonly sessions: Readonly<Record<string, SessionObservation>>
}

type ServerApp = Context.Context<
  | App.Service
  | CodeModeSnapshots.Service
  | ServerHandoff.Service
  | Job.Service
  | PersistentPty.Service
  | Session.Service
  | SessionExecution.Service
  | SessionRestart.Service
  | LocationServiceMap.Service
  | Database.Service
>

export interface RestartWorldOptions {
  readonly dataDir: string
  readonly flagMode: "off" | "mixed"
}

export class RestartWorld {
  root!: string
  dbPath!: string
  cacheDir!: string
  dirOn!: string
  dirOff!: string
  noDaemonRoot!: string
  trialScope!: Scope.Closeable
  daemon!: Effect.Success<ReturnType<typeof fakeDaemon>>
  daemonSocket!: string
  daemonDirectory!: string
  llmContext!: Context.Context<AI.Service | TestLLM.Test>
  globalLayer!: Layer.Layer<Global.Service>
  readonly http = new FakeHttpEdge()
  readonly edges = new FakeEdges()
  readonly spawns: ChildProcess.Command[] = []

  serverScope?: Scope.Closeable
  app?: ServerApp
  version = "v1"
  handingOff = false
  adoptedDaemon = true
  private directiveSeq = 0

  static async create(options: RestartWorldOptions) {
    const world = new RestartWorld()
    await world.init(options)
    return world
  }

  private async init(options: RestartWorldOptions) {
    this.root = await fs.mkdtemp(path.join(options.dataDir, "cm-restart-"))
    this.dbPath = path.join(this.root, "opencode.db")
    this.cacheDir = path.join(this.root, "cache")
    this.dirOn = path.join(this.root, "project-on")
    this.dirOff = path.join(this.root, "project-off")
    this.noDaemonRoot = path.join(this.root, "no-daemon")
    await fs.mkdir(this.dirOn, { recursive: true })
    await fs.mkdir(this.dirOff, { recursive: true })
    await fs.mkdir(this.noDaemonRoot, { recursive: true })

    await fs.writeFile(
      path.join(this.dirOn, "opencode.json"),
      JSON.stringify({ experimental: { full_codemode: true, codemode_agents: true } }),
    )
    await fs.writeFile(
      path.join(this.dirOff, "opencode.json"),
      JSON.stringify({ experimental: { full_codemode: false, codemode_agents: false } }),
    )

    this.trialScope = await Effect.runPromise(Scope.make())
    this.daemon = await Effect.runPromise(fakeDaemon().pipe(Scope.provide(this.trialScope)))
    this.daemonDirectory = this.daemon.options.handoff.directory
    const regRaw = JSON.parse(await fs.readFile(path.join(this.daemonDirectory, "service.json"), "utf8")) as {
      socket: string
    }
    this.daemonSocket = regRaw.socket

    const data = path.join(this.root, "data")
    this.globalLayer = Global.layerWith({
      data,
      cache: this.cacheDir,
      config: path.join(this.root, "config"),
      state: path.join(this.root, "state"),
      tmp: path.join(this.root, "tmp"),
      bin: path.join(this.cacheDir, "bin"),
      log: path.join(data, "log"),
      repos: path.join(data, "repos"),
    })
    this.llmContext = await Effect.runPromise(Layer.buildWithScope(TestLLM.testLayer(), this.trialScope))
    await Effect.runPromise(Context.get(this.llmContext, TestLLM.Test).serve(this.edges.responder))

    await this.bootServer({
      version: "v1",
      flags: options.flagMode === "off" ? "-full_codemode" : undefined,
      withDaemon: true,
      recover: false,
    })
  }

  async bootServer(options: {
    readonly version: string
    readonly flags: string | undefined
    readonly withDaemon: boolean
    readonly recover: boolean
  }) {
    this.version = options.version
    this.handingOff = false
    this.adoptedDaemon = options.withDaemon

    if (options.withDaemon) {
      await fs.mkdir(this.daemonDirectory, { recursive: true })
      await writeRegistration(this.daemonDirectory, this.daemonSocket)
    }

    const ptyOptions = options.withDaemon
      ? {
          root: this.daemon.options.root,
          handoff: {
            ...this.daemon.options.handoff,
            expiresAt: Date.now() + 60_000,
          },
        }
      : { root: this.noDaemonRoot }

    const scope = await Effect.runPromise(Scope.make())
    const built = await Effect.runPromise(
      Layer.buildWithScope(
        Layer.provide(
          AppNodeBuilder.build(
            LayerNode.group([
              App.node,
              Database.node,
              ServerHandoff.node,
              CodeModeSnapshotFile.node,
              Job.node,
              PersistentPty.node,
              Shell.daemonNode,
              Session.node,
              SessionExecution.node,
              LocationServiceMap.node,
              SessionRestart.node,
            ]),
            [
              Global.node.replace(this.globalLayer),
              Database.node.replace(Database.configured({ path: this.dbPath })),
              LayerNodePlatform.aiClient.replace(Layer.succeedContext(Context.pick(AI.Service)(this.llmContext))),
              PersistentPty.node.replace(PersistentPty.configured(ptyOptions)),
              Environment.node.replace(recordingEnvironmentLayer(this.spawns)),
              Permission.node.replace(permissionLayer({ assert: () => Effect.void })),
              Watcher.node.replace(Watcher.configured({ enabled: false })),
              Snapshot.node.replace(Snapshot.noopLayer),
              App.node.replace(App.layer({ version: options.version, channel: "latest" })),
              offlineModels,
              model,
            ],
          ),
          Layer.succeed(Flag.Overrides, options.flags),
        ),
        scope,
      ),
    )
    this.serverScope = scope
    this.app = built as ServerApp

    for (const dir of options.flags === "-full_codemode" ? [this.dirOff] : [this.dirOn, this.dirOff]) {
      const services = Context.get(this.app, LocationServiceMap.Service).get({ directory: AbsolutePath.make(dir) })
      await Effect.runPromise(Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services)))
      await Effect.runPromise(this.edges.registerTools(services, scope))
    }

    if (options.recover) {
      await Effect.runPromise(Context.get(this.app, SessionRestart.Service).resumeSuspendedSessions)
    }
  }

  async checkLocationFlag(dir: string) {
    if (!this.app) throw new Error("server not running")
    const services = Context.get(this.app, LocationServiceMap.Service).get({ directory: AbsolutePath.make(dir) })
    return Effect.runPromise(
      Effect.gen(function* () {
        const enabled = yield* Flag.enabled("full_codemode")
        const snap = yield* Tool.Service.use((t) => t.snapshot())
        const directNames = [...snap.definitions.values()].map((d) => d.name)
        return { enabled, directShell: directNames.includes("shell") }
      }).pipe(Effect.provide(services)),
    )
  }

  async createSession(kind: "on" | "off") {
    if (!this.app) throw new Error("server not running")
    const dir = kind === "on" ? this.dirOn : this.dirOff
    const sessions = Context.get(this.app, Session.Service)
    const created = await Effect.runPromise(
      sessions.create({
        location: { directory: AbsolutePath.make(dir) },
        agent: Agent.ID.make("build"),
        model: Model.Ref.make({ id: Model.ID.make("restart"), providerID: Provider.ID.make("test") }),
      }),
    )
    return created.id
  }

  enqueueDirective(toolName: string, callID: string, input: Record<string, unknown>) {
    const id = `d_${++this.directiveSeq}`
    this.edges.directives.set(id, { id, callID, toolName, input, dispatched: false })
    return id
  }

  async promptDirective(sessionID: Session.ID, directiveID: string) {
    if (!this.app) throw new Error("server not running")
    const sessions = Context.get(this.app, Session.Service)
    await Effect.runPromise(sessions.prompt({ sessionID, text: `Run TASK:${directiveID}` }))
  }

  async injectDuplicateCodemodeNotice(sessionID: Session.ID, jobID: string, text: string) {
    if (!this.app) throw new Error("server not running")
    const sessions = Context.get(this.app, Session.Service)
    await Effect.runPromise(
      sessions.synthetic({
        id: SessionMessage.ID.create(),
        sessionID,
        description: "Script",
        text,
        metadata: { source: "codemode", jobID, state: "completed" },
      }),
    )
  }

  async interruptSession(sessionID: Session.ID) {
    if (!this.app) throw new Error("server not running")
    return Effect.runPromise(Context.get(this.app, Session.Service).interrupt(sessionID))
  }

  async cancelJob(jobID: string) {
    if (!this.app) throw new Error("server not running")
    return Effect.runPromise(Context.get(this.app, Job.Service).cancel(jobID))
  }

  async removeSession(sessionID: Session.ID) {
    if (!this.app) throw new Error("server not running")
    await Effect.runPromise(
      Context.get(this.app, Session.Service)
        .remove(sessionID)
        .pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void)),
    )
  }

  async beginPlannedHandoff(withDaemon: boolean) {
    if (!this.app) throw new Error("server not running")
    const app = this.app
    Context.get(app, ServerHandoff.Service).begin()
    const hadFullRuns = await Effect.runPromise(CodeModeTool.suspendAll.pipe(Effect.provide(app)))
    const ticket = withDaemon
      ? await Effect.runPromise(
          Context.get(app, PersistentPty.Service)
            .handoff()
            .pipe(Effect.orElseSucceed(() => null)),
        )
      : null
    this.handingOff = true
    this.adoptedDaemon = true
    return { hadFullRuns, ticketIssued: ticket !== null }
  }

  /** Removes a run's saved snapshot, as a suspend that refused it would have left none. */
  async removeSnapshot(runID: string) {
    await fs.rm(path.join(this.cacheDir, CodeModeSnapshotFile.DIRECTORY, `${runID}.snapshot`), { force: true })
  }

  async failHandoffAndShutdown(fromActiveHandoff: boolean) {
    if (!this.app) throw new Error("server not running")
    const app = this.app
    if (!fromActiveHandoff) {
      Context.get(app, ServerHandoff.Service).begin()
      await Effect.runPromise(CodeModeTool.suspendAll.pipe(Effect.provide(app)))
    }
    // Clear before discarding, like the handoff endpoint: a run released by that cancel settles as failed work
    // instead of treating the handoff as one the next server will take over.
    Context.get(app, ServerHandoff.Service).clear()
    await Effect.runPromise(CodeModeTool.discardSaved.pipe(Effect.provide(app)))
    await Effect.runPromise(Context.get(app, PersistentPty.Service).shutdown().pipe(Effect.ignore))
    // A shut-down daemon takes its commands with it. The fixture only unregisters itself, so end them here; a saved
    // shell cannot be signalled after its owner scope closed at the suspend.
    for (const process of this.daemon.processes) {
      if (process.lifecycle.status === "running") this.daemon.exit(process.id, null, "SIGTERM")
    }
    // The client replaces a server whose handoff failed. Unsaved runs die with this process, and the next server
    // reports them from their outbox rows, so boot the replacement instead of leaving the old one running.
    await this.closeCurrentServer()
    await this.bootServer({ version: this.version, flags: undefined, withDaemon: true, recover: true })
    this.handingOff = false
  }

  /**
   * Simulates an abrupt SIGKILL of the server process while the persistent PTY daemon stays alive:
   * snapshots the live SQLite state before tearing down in-process Effect scopes (while shielding
   * running daemon pipes from teardown signals), then restores the exact crash-time database.
   */
  async crashAndReboot(options: { readonly flags: string | undefined; readonly killDaemonProcesses?: boolean }) {
    if (!this.app) throw new Error("server not running")
    const crashDb = path.join(this.root, `crash-${Date.now()}.db`)
    const db = Context.get(this.app, Database.Service).db
    await Effect.runPromise(db.run(sql.raw(`VACUUM INTO '${crashDb.replaceAll("'", "''")}'`)))

    // Shield running daemon processes from our in-process Scope.close cleanup so Server 2's boot
    // recovery sees the exact surviving daemon processes a SIGKILL'd server leaves behind.
    const shielded = this.daemon.processes.filter((p) => p.lifecycle.status === "running").map((p) => p.id)
    const savedTrap = new Set(this.daemon.trap)
    const savedFailTerminate = new Set(this.daemon.failTerminate)
    for (const id of shielded) {
      this.daemon.trap.add(id)
      this.daemon.failTerminate.add(`pty_persistent_${id}`)
    }
    const origExit = this.daemon.exit
    const savedLifecycles = new Map(
      shielded.map((id) => {
        const proc = this.daemon.processes.find((p) => p.id === id)!
        return [id, { lifecycle: { ...proc.lifecycle }, exited_at: proc.exited_at, meta: { ...proc.pipe?.metadata } }]
      }),
    )

    await this.closeCurrentServer()

    this.daemon.trap.clear()
    for (const id of savedTrap) this.daemon.trap.add(id)
    this.daemon.failTerminate.clear()
    for (const key of savedFailTerminate) this.daemon.failTerminate.add(key)

    for (const [id, prev] of savedLifecycles) {
      const proc = this.daemon.processes.find((p) => p.id === id)
      if (!proc) continue
      if (options.killDaemonProcesses) {
        origExit(id, null, "SIGKILL")
      } else {
        proc.lifecycle = prev.lifecycle
        proc.exited_at = prev.exited_at
        if (proc.pipe) proc.pipe.metadata = prev.meta
      }
    }

    await fs.rm(`${this.dbPath}-wal`, { force: true })
    await fs.rm(`${this.dbPath}-shm`, { force: true })
    await fs.rename(crashDb, this.dbPath)

    // Remove any snapshots that may have existed if crash happened mid-handoff? Wait: if crash happened
    // outside a handoff, there are 0 snapshots; if crash happened after handoff saved snapshots, keeping
    // them tests recovery from saved snapshots too!
    await this.bootServer({
      version: this.version,
      flags: options.flags,
      withDaemon: true,
      recover: true,
    })
  }

  async closeCurrentServer() {
    if (!this.serverScope) return
    const scope = this.serverScope
    this.serverScope = undefined
    this.app = undefined
    this.handingOff = false
    await Effect.runPromise(Scope.close(scope, Exit.void))
  }

  async runSweep() {
    if (!this.app) throw new Error("server not running")
    const app = this.app
    const services = Context.get(app, LocationServiceMap.Service).get({
      directory: AbsolutePath.make(this.dirOn),
    })
    await Effect.runPromise(
      CodeModeSnapshotSweep.sweep().pipe(
        Effect.provideService(Clock.Clock, shiftedClock(Duration.toMillis(Duration.hours(2)))),
        Effect.provide(services),
        Effect.provide(app),
      ),
    )
  }

  exitDaemonShell(daemonID: number, exitCode = 0, signal?: string) {
    this.daemon.output(daemonID, `out-${daemonID}\n`)
    this.daemon.exit(daemonID, exitCode, signal)
  }

  async waitUntil(predicate: () => boolean | Promise<boolean>, label: string, timeoutMs = 3_000) {
    const deadline = Date.now() + timeoutMs
    while (!(await predicate())) {
      if (Date.now() > deadline) throw new Error(`Timed out waiting for ${label}`)
      await new Promise((r) => setTimeout(r, 4))
    }
  }

  async readSession(sessionID: Session.ID): Promise<SessionObservation> {
    if (!this.app) throw new Error("server not running")
    const app = this.app
    const db = Context.get(app, Database.Service).db
    return Effect.runPromise(
      Effect.gen(function* () {
        const row = yield* db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get()
        if (!row) {
          return { id: sessionID, exists: false, active: false, claimed: false, parts: [], notices: [] }
        }
        const active = yield* Context.get(app, SessionExecution.Service).isActive(sessionID)
        const sessionSvc = Context.get(app, Session.Service)
        const messages = yield* sessionSvc
          .context(sessionID)
          .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
        const inbox = yield* sessionSvc.inbox(sessionID).pipe(Effect.orElseSucceed(() => []))
        const parts: PartSummary[] = messages.flatMap((m) =>
          m.type === "assistant"
            ? m.content.flatMap((part) => {
                if (part.type !== "tool") return []
                const state = part.state as {
                  status: string
                  data?: { runID?: unknown; shellID?: unknown }
                  metadata?: { jobID?: unknown; shellID?: unknown }
                  content?: ReadonlyArray<{ type: string; text?: string }>
                  error?: { message?: string }
                }
                const text =
                  state.status === "error"
                    ? (state.error?.message ?? "")
                    : (state.content ?? []).flatMap((c) => (c.type === "text" && c.text ? [c.text] : [])).join("\n")
                return [
                  {
                    id: part.id,
                    name: part.name,
                    status: state.status,
                    ...(typeof state.data?.runID === "string" ? { runID: state.data.runID } : {}),
                    ...(typeof state.metadata?.jobID === "string" ? { jobID: state.metadata.jobID } : {}),
                    ...(typeof state.data?.shellID === "string"
                      ? { shellID: state.data.shellID }
                      : typeof state.metadata?.shellID === "string"
                        ? { shellID: state.metadata.shellID }
                        : {}),
                    hasData: state.data !== undefined,
                    text,
                  },
                ]
              })
            : [],
        )
        const deliveredNotices: NoticeSummary[] = messages.flatMap((m) => {
          if (m.type !== "synthetic") return []
          const meta = (m.metadata ?? {}) as Record<string, unknown>
          return [
            {
              id: m.id,
              delivered: true,
              source: typeof meta.source === "string" ? meta.source : String(meta.notice ?? "other"),
              ...(typeof meta.jobID === "string" ? { jobID: meta.jobID } : {}),
              ...(typeof meta.shellID === "string" ? { shellID: meta.shellID } : {}),
              ...(typeof meta.state === "string" ? { state: meta.state } : {}),
              text: m.text,
            },
          ]
        })
        const queuedNotices: NoticeSummary[] = inbox.flatMap((item) => {
          if (item.type !== "synthetic") return []
          const meta = (item.payload.metadata ?? {}) as Record<string, unknown>
          return [
            {
              id: item.id,
              delivered: false,
              source: typeof meta.source === "string" ? meta.source : String(meta.notice ?? "other"),
              ...(typeof meta.jobID === "string" ? { jobID: meta.jobID } : {}),
              ...(typeof meta.shellID === "string" ? { shellID: meta.shellID } : {}),
              ...(typeof meta.state === "string" ? { state: meta.state } : {}),
              text: item.payload.text,
            },
          ]
        })
        return {
          id: sessionID,
          exists: true,
          active,
          claimed: row.time_suspended != null,
          parts,
          notices: [...deliveredNotices, ...queuedNotices],
        }
      }),
    )
  }

  async observe(trackedSessions: readonly Session.ID[]): Promise<WorldObservation> {
    if (!this.app) throw new Error("server not running")
    const snapDir = path.join(this.cacheDir, CodeModeSnapshotFile.DIRECTORY)
    const names = await fs.readdir(snapDir).catch(() => [] as string[])
    const snapshotFiles = names.filter((n) => n.endsWith(".snapshot")).sort()
    const tmpFiles = names.filter((n) => n.endsWith(".tmp")).sort()

    const db = Context.get(this.app, Database.Service).db
    const jobRows = await Effect.runPromise(db.select().from(JobTable).orderBy(asc(JobTable.time_created)).all())
    const codemodeJobs = jobRows
      .filter((r) => r.kind === "codemode")
      .map((r) => ({ id: r.id, sessionID: r.session_id, status: r.status }))

    const allSessions = await Effect.runPromise(db.select().from(SessionTable).orderBy(asc(SessionTable.id)).all())
    const agentChildren = allSessions.flatMap((row) => {
      const marker = CodeModeAgents.sessionMarker(row.id, row.metadata ?? undefined)
      if (!marker || marker.kind !== "agent") return []
      return [
        {
          id: row.id,
          ...(row.parent_id ? { parentID: row.parent_id } : {}),
          ...(marker.runID ? { runID: marker.runID } : {}),
          closed: marker.closed === true,
          claimed: row.time_suspended != null,
        },
      ]
    })

    const daemonShells: DaemonShellSummary[] = this.daemon.processes
      .filter((p) => p.mode === "pipe")
      .map((p) => {
        const meta = p.pipe?.metadata ?? {}
        return {
          id: p.id,
          pid: p.pid,
          status: p.lifecycle.status,
          ...(p.lifecycle.exit_code !== undefined ? { exitCode: p.lifecycle.exit_code } : {}),
          ...(p.lifecycle.signal !== undefined ? { signal: p.lifecycle.signal } : {}),
          ...(typeof meta.id === "string" ? { shellID: meta.id } : {}),
          ...(typeof meta.sessionID === "string" ? { sessionID: meta.sessionID } : {}),
          ...(typeof meta.callID === "string" ? { callID: meta.callID } : {}),
          retain: meta.retain === true,
          command: p.command.join(" "),
        }
      })

    const sessions: Record<string, SessionObservation> = {}
    for (const id of trackedSessions) {
      sessions[id] = await this.readSession(id)
    }

    return {
      version: this.version,
      handingOff: this.handingOff,
      snapshotFiles,
      tmpFiles,
      codemodeJobs,
      daemonShells,
      agentChildren,
      sessions,
    }
  }

  async settle(trackedSessions: readonly Session.ID[]) {
    if (!this.app) throw new Error("server not running")
    const app = this.app
    const deadline = Date.now() + 5_000
    // Bound every signal wait by the settle deadline, so a live script or a stuck delivery still ends in an observation.
    const bounded = <A>(effect: Effect.Effect<A>, ms = deadline - Date.now()) =>
      Effect.runPromise(effect.pipe(Effect.timeoutOption(Math.max(1, ms))))
    const sessions = Context.get(app, Session.Service)
    const runningSessions = (obs: WorldObservation) =>
      new Set(obs.codemodeJobs.filter((job) => job.status === "running").map((job) => job.sessionID))

    let last = ""
    let stableTicks = 0
    while (Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 6))
      const obs = await this.observe(trackedSessions)
      const running = runningSessions(obs)
      // A delivery fiber waits for its job to settle, so only a session with no running Code Mode job can have a
      // notice to admit; a saved run parked across a handoff must not stall the observation.
      const admitted = await bounded(
        Effect.forEach(
          trackedSessions.filter((id) => !running.has(id)),
          (id) => CodeModeJob.waitBackground(id),
          { concurrency: "unbounded" },
        ),
        500,
      ).catch(() => Option.some<readonly boolean[]>([true]))
      // A delivery admitted a notice while we observed: start the stability window over from the fresh state.
      if (Option.isNone(admitted) || admitted.value.some((waited) => waited)) {
        last = ""
        stableTicks = 0
        continue
      }
      const serialized = JSON.stringify(obs)
      if (serialized !== last) {
        last = serialized
        stableTicks = 0
        continue
      }
      stableTicks += 1
      if (stableTicks < 2) continue
      // A stable state with no running job leaves nothing for an active session to run, so it is expected to go idle:
      // wait for its turn to finish rather than guessing a quiet window. Bounded, so a real hang still times out.
      const expectedIdle = trackedSessions.filter((id) => {
        const session = obs.sessions[id]
        return session?.active === true && !running.has(id) && !session.parts.some((part) => part.status === "running")
      })
      if (expectedIdle.length === 0) return obs
      await bounded(
        Effect.forEach(expectedIdle, (id) => sessions.wait(id).pipe(Effect.ignore), {
          concurrency: "unbounded",
          discard: true,
        }),
        1_000,
      ).catch(() => undefined)
      last = ""
      stableTicks = 0
    }
    return this.observe(trackedSessions)
  }

  async close() {
    this.http.stop()
    if (this.app && this.handingOff) {
      await Effect.runPromise(CodeModeTool.discardSaved.pipe(Effect.provide(this.app))).catch(() => undefined)
    }
    await this.closeCurrentServer().catch(() => undefined)
    if (this.trialScope) await Effect.runPromise(Scope.close(this.trialScope, Exit.void)).catch(() => undefined)
    if (this.root) await fs.rm(this.root, { recursive: true, force: true }).catch(() => undefined)
  }
}
