// The app the prompt-cache model drives: the real session runner, instruction sources and state over one
// database that outlives each simulated process. See README.md next to this file.
import { type LLMRequest } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM, compileRequest } from "@opencode/ai/testing"
import { Database } from "@opencode/core/database/database"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Bus } from "@opencode/core/bus"
import { Permission } from "@opencode/core/permission"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Form } from "@opencode/core/form"
import { Job } from "@opencode/core/job"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Snapshot } from "@opencode/core/snapshot"
import { SessionCompaction } from "@opencode/core/session/compaction"
import { SessionContext } from "@opencode/core/session/context"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRunCoordinator } from "@opencode/core/session/run-coordinator"
import { SessionRunner } from "@opencode/core/session/runner/index"
import { SessionRunnerLLM } from "@opencode/core/session/runner/llm"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { OptimizePlugin } from "@opencode/core/plugin/optimize"
import { IdentityPlugin } from "@opencode/core/plugin/identity"
import { PlanPlugin } from "@opencode/core/plugin/plan"
import { PersistentPlugin } from "@opencode/core/plugin/persistent"
import { Agent } from "@opencode/core/agent"
import { Config } from "@opencode/core/config"
import { Tool } from "@opencode/core/tool"
import {
  InstructionBlobTable,
  InstructionStateTable,
  SessionMessageTable,
  SessionTable,
} from "@opencode/core/session/sql"
import { InstructionState } from "@opencode/core/session/instruction-state"
import { InstructionEntry } from "@opencode/core/session/instruction-entry"
import { SessionStore } from "@opencode/core/session/store"
import { Instructions } from "@opencode/core/instructions/index"
import { InstructionBuiltIns } from "@opencode/core/instructions/builtins"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { Mcp } from "@opencode/core/mcp/index"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Global } from "@opencode/util/global"
import { Clock, Context, Effect, Exit, Layer, ManagedRuntime, Schema, Scope } from "effect"
import { FetchHttpClient } from "effect/http"
import { and, asc, eq, gte } from "drizzle-orm"
import { TestDatabase } from "../../lib/database"
import { refuseNetwork } from "../../lib/effect"
import { permissionLayer } from "../../lib/permission"
import { promptLocationNode } from "../../fixture/prompt-location"
import { agentHost, modelHost, host, noProviders } from "../../plugin/host"
import { languageModel } from "../../../../ai/test/lib/model"

/** A Code Mode tool a plugin registers, at the top level or under a namespace. */
export interface CodeTool {
  readonly name: string
  readonly namespace?: string
  readonly pinned: boolean
  readonly description: string
}

export interface McpServer {
  readonly instructions: string
  readonly tools: ReadonlyArray<string>
  readonly connected: boolean
  /** Bumped on every reconnect, so the server lists its tools in a different order. */
  readonly generation: number
}

/** Everything outside the session that instruction sources read. The test owns it; the app reads it. */
export interface World {
  tools: Record<string, CodeTool>
  /** Plugin registration order of the Code Mode tools and MCP servers. */
  order: string[]
  mcp: Record<string, McpServer>
  agentsMd: string | undefined
  codeMode: boolean
  /** Milliseconds on the session clock. Starts at noon UTC so a day's hours stay on one date. */
  now: number
  /** Registers the Plan plugin before the built-in optimize and identity plugins. */
  planFirst: boolean
}

export const initialWorld = (): World => ({
  tools: {},
  order: [],
  mcp: {},
  agentsMd: undefined,
  codeMode: true,
  now: Date.UTC(2026, 0, 15, 12),
  planFirst: false,
})

export type RequestKind = "step" | "compaction"

export interface Recorded {
  readonly kind: RequestKind
  readonly sessionID: Session.ID
  readonly request: LLMRequest
  /** The provider request body, as bytes would be sent. */
  readonly body: { readonly messages: ReadonlyArray<unknown>; readonly tools: ReadonlyArray<unknown> }
}

const model = languageModel({
  id: "cache-model",
  provider: "fake",
  api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
})

const directory = AbsolutePath.make("/project")
const projectFile = "/project/AGENTS.md"
const fixedGlobal = Global.make({
  home: "/home/tear",
  data: "/home/tear/.local/share/opencode",
  cache: "/home/tear/.cache/opencode",
  config: "/home/tear/.config/opencode",
  state: "/home/tear/.local/state/opencode",
  tmp: "/tmp/opencode-tear",
  bin: "/home/tear/.cache/opencode/bin",
  log: "/home/tear/.local/share/opencode/log",
  repos: "/home/tear/.local/share/opencode/repos",
})

const reviewer = Agent.ID.make("reviewer")
const builtinTools = ["edit", "shell", "write"]
export const agents = ["build", "plan", "reviewer"] as const
export type AgentName = (typeof agents)[number]

/** One simulated process: its services and in-memory state, over the shared database. */
interface Process {
  readonly runtime: ManagedRuntime.ManagedRuntime<Services, never>
  /** Holds what plugins register for the life of the process. */
  readonly scope: Scope.Closeable
}

type Services =
  | Session.Service
  | SessionContext.Service
  | Tool.Service
  | Agent.Service
  | InstructionDiscovery.Service
  | PluginHooks.Service
  | Database.Service
  | Model.Service
  | InstructionEntry.Service
  | TestLLM.Test

export class App {
  readonly world: World = initialWorld()
  readonly recorded: Recorded[] = []
  private kind: RequestKind = "step"
  private stepping: Session.ID | undefined
  private process: Process | undefined
  private mcpTools: Mcp.Tool[] = []
  private mcpKey = ""

  private constructor(
    private readonly database: Context.Context<Database.Service>,
    private readonly dbScope: Scope.Closeable,
  ) {}

  static async open() {
    const scope = Effect.runSync(Scope.make())
    const database = await Effect.runPromise(Layer.buildWithScope(TestDatabase.layer, scope))
    const app = new App(database, scope)
    await app.start()
    return app
  }

  async close() {
    await this.stop()
    await Effect.runPromise(Scope.close(this.dbScope, Exit.void))
  }

  /** Stops this process and starts another over the same database, as a server restart does. */
  async restart() {
    await this.stop()
    await this.start()
  }

  private async stop() {
    const process = this.process
    if (!process) return
    this.process = undefined
    await process.runtime.runPromise(Scope.close(process.scope, Exit.void))
    await process.runtime.dispose()
  }

  run<A, E>(effect: Effect.Effect<A, E, Services | Scope.Scope>): Promise<A> {
    const process = this.process
    if (!process) throw new Error("no process")
    return process.runtime.runPromise(
      effect.pipe(
        Effect.provideService(Scope.Scope, process.scope),
        Effect.provideService(FetchHttpClient.Fetch, refuseNetwork([])),
      ),
    )
  }

  /** Applies the world to the registries that hold a copy of it. */
  async sync() {
    await this.run(
      Effect.gen(function* () {
        const tools = yield* Tool.Service
        const agentService = yield* Agent.Service
        const discovery = yield* InstructionDiscovery.Service
        yield* tools.reload()
        yield* agentService.reload()
        yield* discovery.reload()
      }),
    )
  }

  async createSession(id: Session.ID) {
    await this.run(
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        yield* db
          .insert(SessionTable)
          .values({
            id,
            project_id: Project.ID.global,
            slug: id,
            directory: "/project",
            title: "cache",
            version: "test",
          })
          .run()
          .pipe(Effect.orDie)
      }),
    )
  }

  /** Admits one prompt and runs the session until it goes idle. */
  async step(sessionID: Session.ID, text: string) {
    await this.sync()
    this.kind = "step"
    this.stepping = sessionID
    await this.run(
      Effect.gen(function* () {
        const session = yield* Session.Service
        yield* session.prompt({ sessionID, text, resume: false })
        yield* session.resume(sessionID)
      }),
    )
  }

  /** Runs a turn whose first model call asks for the `note` tool, which edits AGENTS.md before the next call. */
  async stepWithNote(sessionID: Session.ID, text: string, note: string) {
    await this.sync()
    this.kind = "step"
    this.stepping = sessionID
    await this.run(
      Effect.gen(function* () {
        const llm = yield* TestLLM.Test
        yield* llm.push(TestLLM.toolCall(`call-${text.replaceAll(" ", "-")}`, "note", { text: note }))
        const session = yield* Session.Service
        yield* session.prompt({ sessionID, text, resume: false })
        yield* session.resume(sessionID)
      }),
    )
  }

  /** Runs a turn whose first model call asks for the `wait` tool, which lets `hours` pass before the next call. */
  async stepWithWait(sessionID: Session.ID, text: string, hours: number) {
    await this.sync()
    this.kind = "step"
    this.stepping = sessionID
    await this.run(
      Effect.gen(function* () {
        const llm = yield* TestLLM.Test
        yield* llm.push(TestLLM.toolCall(`call-${text.replaceAll(" ", "-")}`, "wait", { hours }))
        const session = yield* Session.Service
        yield* session.prompt({ sessionID, text, resume: false })
        yield* session.resume(sessionID)
      }),
    )
  }

  /** The Persistent mode reminders recorded for a session, oldest first. */
  async reminders(sessionID: Session.ID) {
    return this.run(
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const rows = yield* db
          .select({ seq: SessionMessageTable.seq, data: SessionMessageTable.data })
          .from(SessionMessageTable)
          .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "synthetic")))
          .orderBy(asc(SessionMessageTable.seq))
          .all()
          .pipe(Effect.orDie)
        return rows.flatMap((row) => {
          const data = row.data as { text?: string; metadata?: Record<string, unknown> }
          return data.metadata?.["openai.persistent-reminder"] === undefined
            ? []
            : [{ seq: row.seq, text: data.text ?? "" }]
        })
      }),
    )
  }

  /** Whether Persistent mode's instruction entry is set on a session. */
  async persistent(sessionID: Session.ID) {
    return this.run(
      InstructionEntry.Service.use((entries) => entries.list(sessionID)).pipe(
        Effect.map((entries) => entries.some((entry) => entry.key === "openai.persistent-mode")),
      ),
    )
  }

  async compact(sessionID: Session.ID) {
    await this.sync()
    this.kind = "compaction"
    this.stepping = sessionID
    await this.run(
      Effect.gen(function* () {
        const session = yield* Session.Service
        yield* session.compact({ sessionID })
        yield* session.resume(sessionID)
      }),
    )
  }

  async switchAgent(sessionID: Session.ID, agent: AgentName) {
    await this.run(
      Effect.gen(function* () {
        const session = yield* Session.Service
        yield* session.switchAgent({ sessionID, agent: Agent.ID.make(agent) })
      }),
    )
  }

  /** Sets or removes a session's context entry, as the API does. */
  async entry(sessionID: Session.ID, key: string, value: string | undefined) {
    await this.run(
      Effect.gen(function* () {
        const entries = yield* InstructionEntry.Service
        if (value === undefined) return yield* entries.remove({ sessionID, key: InstructionEntry.Key.make(key) })
        yield* entries.put({ sessionID, key: InstructionEntry.Key.make(key), value })
      }),
    )
  }

  /** Forks before the user message holding `text`. */
  async fork(sessionID: Session.ID, text: string) {
    return this.run(
      Effect.gen(function* () {
        const session = yield* Session.Service
        const message = (yield* session.messages({ sessionID })).find(
          (item) => item.type === "user" && item.text === text,
        )
        if (!message) return yield* Effect.die(new Error(`no user message ${text}`))
        return (yield* session.fork({ sessionID, before: message.id })).id
      }),
    )
  }

  /** Reverts to before the user message holding `text`, and commits it. */
  async revert(sessionID: Session.ID, text: string) {
    await this.run(
      Effect.gen(function* () {
        const session = yield* Session.Service
        const message = (yield* session.messages({ sessionID })).find(
          (item) => item.type === "user" && item.text === text,
        )
        if (!message) return yield* Effect.die(new Error(`no user message ${text}`))
        yield* session.revert.stage({ sessionID, messageID: message.id })
        yield* session.revert.commit(sessionID)
      }),
    )
  }

  /**
   * Compares what the model was shown in `request` with a fresh read of the session's instruction sources: the
   * baseline it carries plus the update notices it carries, folded in order, against the truth now.
   */
  async audit(sessionID: Session.ID, request: LLMRequest) {
    return this.run(
      Effect.gen(function* () {
        const context = yield* SessionContext.Service
        const { db } = yield* Database.Service
        const selected = yield* context.select(sessionID)
        const observed = yield* Instructions.read(selected.instructions)
        const issues: Array<{ readonly name: string; readonly detail: string }> = []
        const state = yield* db
          .select()
          .from(InstructionStateTable)
          .where(eq(InstructionStateTable.session_id, sessionID))
          .get()
          .pipe(Effect.orDie)
        if (!state) return [{ name: "view-equals-truth", detail: "no instruction state after a step" }]
        const baseline = request.system.flatMap((part) => {
          const rendered = (part.metadata as { experimental?: { instructions?: unknown } } | undefined)?.experimental
            ?.instructions
          return rendered === undefined ? [] : [rendered]
        })
        const expected = yield* InstructionState.initial(db, sessionID, selected.instructions)
        if (JSON.stringify(baseline[0] ?? []) !== JSON.stringify(expected))
          issues.push({ name: "view-equals-truth", detail: "the request's baseline is not the stored epoch baseline" })

        const rows = yield* db
          .select({ seq: SessionMessageTable.seq, data: SessionMessageTable.data })
          .from(SessionMessageTable)
          .where(
            and(
              eq(SessionMessageTable.session_id, sessionID),
              eq(SessionMessageTable.type, "system"),
              gte(SessionMessageTable.seq, state.epoch_start),
            ),
          )
          .orderBy(asc(SessionMessageTable.seq))
          .all()
          .pipe(Effect.orDie)
        const notices = rows.flatMap((row) => {
          const data = row.data as { text?: string; metadata?: Record<string, unknown> }
          if (data.metadata?.notice !== "instructions") return []
          return [
            {
              seq: row.seq,
              text: data.text ?? "",
              delta: (data.metadata.instructionDelta ?? {}) as Instructions.Delta,
            },
          ]
        })
        const shown = request.messages.flatMap((message) =>
          message.role === "system"
            ? [message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("")]
            : [],
        )
        let folded: Instructions.Values = state.initial_values
        let next = 0
        for (const text of shown) {
          const index = notices.findIndex((notice, position) => position >= next && notice.text === text)
          if (index < 0) continue
          for (const skipped of notices.slice(next, index))
            issues.push({ name: "view-equals-truth", detail: `notice at seq ${skipped.seq} is not in the request` })
          folded = Instructions.applyHashDelta(folded, notices[index]!.delta)
          next = index + 1
        }
        for (const skipped of notices.slice(next))
          issues.push({ name: "view-equals-truth", detail: `notice at seq ${skipped.seq} is not in the request` })

        // A source may change without anything the model could see changing (an agent losing instructions while
        // still selected). Such a difference is not drift, so compare what the source would say about it.
        const blobs = new Map(
          (yield* db.select().from(InstructionBlobTable).all().pipe(Effect.orDie)).map((row) => [row.hash, row.value]),
        )
        for (const source of selected.instructions) {
          const entry = observed.find((item) => item.key === source.key)
          if (!entry || entry.value === Instructions.unavailable) continue
          const truth = entry.value === Instructions.removed ? undefined : (entry.value as Schema.Json)
          const seen = folded[source.key]
          if (truth === undefined ? seen === undefined : seen === Instructions.hash(truth)) continue
          const before = seen === undefined ? undefined : blobs.get(seen)
          const text =
            truth === undefined
              ? before === undefined
                ? undefined
                : source.removed(before)
              : before === undefined
                ? source.initial(truth)
                : source.changed(before, truth)
          if (text === undefined || text.length === 0) continue
          issues.push({
            name: "view-equals-truth",
            detail: `${source.key}: the model holds ${seen?.slice(0, 8) ?? "nothing"}, the source reads ${truth === undefined ? "nothing" : Instructions.hash(truth).slice(0, 8)}`,
          })
        }
        for (const key of Object.keys(folded))
          if (!selected.instructions.some((source) => source.key === key))
            issues.push({ name: "view-equals-truth", detail: `${key}: the model holds a source that no longer exists` })
        return issues
      }),
    )
  }

  /** Instruction notice deltas recorded for a session, by message sequence. */
  async notices(sessionID: Session.ID) {
    return this.run(
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const rows = yield* db
          .select({ seq: SessionMessageTable.seq, data: SessionMessageTable.data })
          .from(SessionMessageTable)
          .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "system")))
          .orderBy(asc(SessionMessageTable.seq))
          .all()
          .pipe(Effect.orDie)
        return rows.flatMap((row) => {
          const data = row.data as { text?: string; metadata?: Record<string, unknown> }
          if (data.metadata?.notice !== "instructions") return []
          return [{ seq: row.seq, text: data.text ?? "", keys: Object.keys(data.metadata.instructionDelta ?? {}) }]
        })
      }),
    )
  }

  private async start() {
    const app = this
    const llm = TestLLM.layer({
      fallback: TestLLM.text("ok", "reply"),
      transformRequest: (request) => {
        app.pending.push({ kind: app.kind, sessionID: app.stepping!, request })
        return request
      },
    })
    const runtime = ManagedRuntime.make(this.layer(llm) as Layer.Layer<Services>)
    this.process = { runtime, scope: Effect.runSync(Scope.make()) }
    await this.setup()
  }

  /** Requests seen by the fake provider but not yet compiled to bytes. */
  private readonly pending: Array<Omit<Recorded, "body">> = []

  /** Compiles every request the provider saw since the last call to the bytes it would send. */
  async drain() {
    const items = this.pending.splice(0)
    for (const item of items) {
      const compiled = await Effect.runPromise(compileRequest(item.request))
      const body = compiled.body as { messages?: unknown[]; tools?: unknown[] }
      this.recorded.push({ ...item, body: { messages: body.messages ?? [], tools: body.tools ?? [] } })
    }
    return this.recorded.slice(this.recorded.length - items.length)
  }

  private async setup() {
    const world = this.world
    await this.run(
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const agentService = yield* Agent.Service
        const models = yield* Model.Service
        const hooks = yield* PluginHooks.Service
        const sessions = yield* Session.Service
        const instructionEntries = yield* InstructionEntry.Service
        const pluginHost = host({
          agent: agentHost(agentService),
          model: modelHost(models),
          provider: noProviders,
          session: {
            hook: (name, callback) => hooks.register("session", name, callback),
            get: (input) => sessions.get(input.sessionID),
            instructions: {
              entry: {
                list: (input) => instructionEntries.list(input.sessionID),
                put: () => Effect.die("unused session.instructions.entry.put"),
                remove: () => Effect.die("unused session.instructions.entry.remove"),
              },
            },
          },
          tool: {
            transform: () => Effect.die("unused tool.transform"),
            reload: () => Effect.die("unused tool.reload"),
            list: () => Effect.die("unused tool.list"),
            hook: (name, callback) => hooks.register("tool", name, callback),
          },
        })
        const builtin = Effect.gen(function* () {
          yield* Effect.forEach(OptimizePlugin.Plugins, (plugin) => plugin.effect(pluginHost), { discard: true })
          yield* IdentityPlugin.Plugin.effect(pluginHost)
          yield* PersistentPlugin.effect(pluginHost)
        })
        const plan = PlanPlugin.Plugin.effect(pluginHost).pipe(Effect.provideService(Global.Service, fixedGlobal))
        if (world.planFirst) {
          yield* plan
          yield* builtin
        } else {
          yield* builtin
          yield* plan
        }
        yield* agentService.transform((editor) => {
          editor.update(Agent.ID.make("build"), (agent) => {
            agent.mode = "primary"
          })
          editor.update(reviewer, (agent) => {
            agent.mode = "primary"
            agent.instructions = "Review the change for correctness before anything else."
          })
          if (!world.codeMode)
            for (const id of agents)
              editor.update(Agent.ID.make(id), (agent) => {
                agent.permissions.push({ action: "execute", resource: "*", effect: "deny" })
              })
        })
        yield* db
          .insert(ProjectTable)
          .values({ id: Project.ID.global, worktree: directory, sandboxes: [] })
          .onConflictDoNothing()
          .run()
          .pipe(Effect.orDie)
      }),
    )
    await this.sync()
  }

  private mcpToolList(): Mcp.Tool[] {
    const servers = this.world.order.filter((name) => this.world.mcp[name]?.connected)
    const key = JSON.stringify(servers.map((name) => [name, this.world.mcp[name]]))
    if (key === this.mcpKey) return this.mcpTools
    this.mcpKey = key
    this.mcpTools = servers.flatMap((server) => {
      const info = this.world.mcp[server]!
      // A reconnect may list the same tools in another order.
      const listed = info.generation % 2 === 0 ? info.tools : info.tools.toReversed()
      return listed.map(
        (name): Mcp.Tool => ({
          server: Mcp.ServerName.make(server),
          name,
          description: `${name} on ${server}.`,
          inputSchema: { type: "object", properties: {} },
        }),
      )
    })
    return this.mcpTools
  }

  private layer(llm: ReturnType<typeof TestLLM.layer>) {
    const app = this
    const world = this.world
    const mcp = Layer.mock(Mcp.Service, {
      tools: () => Effect.sync(() => app.mcpToolList()),
      instructions: () =>
        Effect.sync(() =>
          world.order
            .filter((name) => world.mcp[name]?.connected)
            .map((name) => ({ server: Mcp.ServerName.make(name), instructions: world.mcp[name]!.instructions })),
        ),
      awaitStartup: () => Effect.void,
      skills: () => Effect.succeed([]),
      prompts: () => Effect.succeed([]),
    })
    const codeTools = Layer.effectDiscard(
      Effect.gen(function* () {
        const registry = yield* Tool.Service
        const discovery = yield* InstructionDiscovery.Service
        yield* registry.transform((editor) => {
          // Built-in tools the Plan agent's permissions narrow.
          for (const name of builtinTools)
            editor.add({
              name,
              description: `The ${name} tool.`,
              input: Schema.Struct({ text: Schema.String }),
              output: Schema.Struct({ text: Schema.String }),
              execute: ({ text }) => Effect.succeed({ output: { text } }),
            })
          // A direct tool whose call edits AGENTS.md, so instructions change in the middle of a turn.
          editor.add({
            name: "note",
            description: "Write a note into AGENTS.md.",
            input: Schema.Struct({ text: Schema.String }),
            output: Schema.Struct({ text: Schema.String }),
            options: { codemode: false },
            // A file watcher reloads discovery when AGENTS.md changes.
            execute: ({ text }) =>
              Effect.sync(() => {
                world.agentsMd = text
              }).pipe(Effect.andThen(discovery.reload()), Effect.as({ output: { text } })),
          })
          // A direct tool whose call lets hours pass, so the clock moves in the middle of a turn.
          editor.add({
            name: "wait",
            description: "Wait some hours.",
            input: Schema.Struct({ hours: Schema.Number }),
            output: Schema.Struct({ hours: Schema.Number }),
            options: { codemode: false },
            execute: ({ hours }) =>
              Effect.sync(() => {
                world.now += hours * 60 * 60 * 1000
              }).pipe(Effect.as({ output: { hours } })),
          })
          for (const name of world.order) {
            const tool = world.tools[name]
            if (!tool) continue
            editor.add({
              name: tool.name,
              description: tool.description,
              input: Schema.Struct({ text: Schema.String }),
              output: Schema.Struct({ text: Schema.String }),
              options: {
                ...(tool.namespace ? { namespace: tool.namespace } : {}),
                codemode: tool.pinned ? { pinned: true } : true,
              },
              execute: ({ text }) => Effect.succeed({ output: { text } }),
            })
          }
        })
      }),
    )
    const codeToolsNode = makeLocationNode({
      name: "test/cache-code-tools",
      layer: codeTools,
      deps: [Tool.node, InstructionDiscovery.node],
    })
    const agentsMd = Layer.effectDiscard(
      InstructionDiscovery.Service.use((discovery) =>
        discovery.transform((editor) => {
          if (world.agentsMd !== undefined)
            editor.add(new InstructionDiscovery.File({ path: projectFile, content: world.agentsMd }))
        }),
      ),
    )
    const agentsMdNode = makeLocationNode({
      name: "test/cache-agents-md",
      layer: agentsMd,
      deps: [InstructionDiscovery.node],
    })
    const models = Layer.mock(SessionRunnerModel.Service)({
      select: () =>
        Effect.succeed({
          info: Model.Info.default(Provider.ID.make(model.provider), Model.ID.make(model.id)),
          variant: undefined,
        }),
      resolve: () =>
        Effect.succeed(
          SessionRunnerModel.resolved(model, {
            capabilities: { tools: true, input: ["text"], output: ["text"] },
            cost: [],
            limit: { context: 200_000, output: 32_000 },
          }),
        ),
    })
    const transport = Layer.succeed(
      SessionModelTransport.Service,
      SessionModelTransport.Service.of({
        context: () => Context.empty(),
        close: () => Effect.void,
        closeAll: Effect.void,
      }),
    )
    const promptModels = Layer.mock(Model.Service, {
      transform: () => Effect.succeed({ dispose: Effect.void }),
      get: () => Effect.undefined,
      all: () => Effect.succeed([]),
      available: () => Effect.succeed([]),
      default: () => Effect.undefined,
      small: () => Effect.undefined,
    })
    const replacements: LayerNode.Replacements = [
      Snapshot.node.replace(Snapshot.noopLayer),
      LayerNodePlatform.aiClient.replace(llm),
      SessionRunnerModel.node.replace(models),
      Location.node.replace(Location.boundNode({ directory })),
      SkillInstructions.node.replace(
        Layer.mock(SkillInstructions.Service, { load: () => Effect.succeed(Instructions.empty) }),
      ),
      ReferenceInstructions.node.replace(
        Layer.mock(ReferenceInstructions.Service, { load: () => Effect.succeed(Instructions.empty) }),
      ),
      Mcp.node.replace(mcp),
      Global.node.replace(Layer.succeed(Global.Service, fixedGlobal)),
      Permission.node.replace(permissionLayer()),
      Config.node.replace(Config.testLayer([])),
      PluginSupervisor.node.replace(Layer.empty),
      Plugin.node.replace(Layer.mock(Plugin.Service, { awaitActivation: Effect.void })),
      SessionModelTransport.node.replace(transport),
    ]
    const runnerLayer = AppNodeBuilder.build(LayerNode.group([SessionRunnerLLM.node, codeToolsNode, agentsMdNode]), [
      ...replacements,
      Database.node.replace(Layer.succeedContext(this.database)),
    ])
    const execution = Layer.effect(
      SessionExecution.Service,
      Effect.gen(function* () {
        const runner = yield* SessionRunner.Service
        const drain = (
          sessionID: Session.ID,
          at: SessionRunner.Position,
        ): Effect.Effect<void, SessionRunner.RunError> =>
          runner
            .drain({ sessionID, at })
            .pipe(Effect.flatMap((result) => (result._tag === "Complete" ? Effect.void : drain(sessionID, result.at))))
        const coordinator = yield* SessionRunCoordinator.make<Session.ID, SessionRunner.RunError, "user">({
          drain: (sessionID, force) => drain(sessionID, { _tag: "Fresh", forced: force }),
          settled: () => Effect.void,
        })
        return SessionExecution.Service.of({
          active: coordinator.active,
          isActive: coordinator.isActive,
          resume: coordinator.run,
          wake: coordinator.wake,
          poke: coordinator.poke,
          interrupt: (sessionID) => coordinator.interrupt(sessionID),
          awaitIdle: coordinator.awaitIdle,
          wakeIfIdle: coordinator.wakeIfIdle,
          serialized: (_sessionID, effect) => effect,
        })
      }),
    ).pipe(Layer.provide(runnerLayer), Layer.orDie)
    return AppNodeBuilder.build(
      LayerNode.group([
        Database.node,
        Bus.node,
        Form.node,
        SessionProjector.node,
        SessionStore.node,
        SessionInbox.node,
        Agent.node,
        Model.node,
        Tool.node,
        PluginHooks.node,
        Job.node,
        codeToolsNode,
        agentsMdNode,
        SessionRunnerModel.node,
        InstructionBuiltIns.node,
        InstructionDiscovery.node,
        InstructionEntry.node,
        SkillInstructions.node,
        ReferenceInstructions.node,
        Config.node,
        Snapshot.node,
        SessionCompaction.node,
        SessionContext.node,
        LayerNodePlatform.aiClient,
        SessionRunnerLLM.node,
        SessionExecution.node,
        Session.node,
      ]),
      [
        ...replacements,
        Database.node.replace(Layer.succeedContext(this.database)),
        Bus.node.replace(Bus.configured({ persist: true })),
        LocationServiceMap.node.replace(promptLocationNode),
        Model.node.replace(promptModels),
        SessionExecution.node.replace(execution),
      ],
    ).pipe(Layer.provideMerge(Layer.succeed(Clock.Clock, worldClock(world))), Layer.provideMerge(llm))
  }
}

const live = Clock.Clock.defaultValue()

/** Reads the world's time, so the date moves only when the test moves it; sleeps stay real and short. */
function worldClock(world: World): Clock.Clock {
  return {
    currentTimeMillisUnsafe: () => world.now,
    currentTimeMillis: Effect.sync(() => world.now),
    currentTimeNanosUnsafe: () => BigInt(world.now) * 1_000_000n,
    currentTimeNanos: Effect.sync(() => BigInt(world.now) * 1_000_000n),
    monotonicTimeNanosUnsafe: () => live.monotonicTimeNanosUnsafe(),
    monotonicTimeNanos: live.monotonicTimeNanos,
    sleep: (duration) => live.sleep(duration),
  }
}
