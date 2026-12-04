/**
 * Drives OpenCode's real core session runner: the real Session service, SessionExecution with its
 * run coordinator, the durable SessionInbox, the SessionRunner drain loop, SessionMove and
 * SessionRestart, over a real SQLite file. The only fake is the LLM: every model request parks
 * until the test chooses to finish or fail it, so tear decides how prompts (steer or queue),
 * interrupts (with and without resume), continues, moves, manual compactions, reverts and
 * restarts interleave with running steps.
 *
 * At every quiet point the test reads the app (inbox rows, projected messages, the durable event
 * log, the execution claim, whether the coordinator still owns the Session, which model requests
 * are open) and checks:
 *
 * - every admitted prompt is either still pending or delivered, exactly once (no loss, no
 *   duplication, nothing delivered that was never admitted);
 * - prompts are delivered in admission order within their delivery class (steer, queue);
 * - the projected user messages match the durable `inbox.delivered` log, and a committed revert
 *   removes exactly the prompts it staged;
 * - queued prompts pending at `interrupt({ resume: true })` stay parked until the user continues;
 * - a user-interrupted run stops: no open model request, no new one, not busy;
 * - with no open model request and no deliverable work the Session goes idle, releases its claim
 *   and has settled every execution it started.
 *
 * One local host runs the real app: its `act` performs an action and replies with what the test
 * needs to know, and `settle` waits until the app stops changing. The test's `reply` updates the
 * optional state, which holds only what the app can't tell: what was admitted, in which class, and
 * what the user's last interrupt promised.
 *
 *   tear test models/runner.tear.ts --runs 200
 */
import path from "path"
import fs from "fs/promises"
import { and, asc, eq, like } from "drizzle-orm"
import { Context, Deferred, Effect, Exit, Layer, Scope, Stream } from "effect"
import { AI, AIError, InvalidRequestError, LanguageModel } from "@opencode/ai/effect"
import { OpenAIChat } from "@opencode/ai/internal/protocols"
import { TestLLM } from "@opencode/ai/testing"
import { assert, choice, expect, host, test, type Choice } from "@anomaly/tear/mbt"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { EventTable } from "@opencode/core/event/sql"
import { Job } from "@opencode/core/job"
import { KV } from "@opencode/core/kv"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionMove } from "@opencode/core/session/move"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionInboxTable, SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Snapshot } from "@opencode/core/snapshot"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Agent } from "@opencode/core/agent"
import { offlineModels } from "../test/fixture/models"

type Delivery = "steer" | "queue"

type Action =
  | { readonly op: "prompt"; readonly delivery: Delivery }
  | { readonly op: "finish"; readonly call: number }
  | { readonly op: "fail"; readonly call: number }
  | { readonly op: "interrupt"; readonly resume: boolean }
  | { readonly op: "continue" }
  | { readonly op: "move"; readonly delivery: Delivery }
  | { readonly op: "compact"; readonly delivery: Delivery }
  | { readonly op: "revert"; readonly message: string }
  | { readonly op: "unrevert" }
  | { readonly op: "restart" }

/** The oracle: only what the real app can't say about itself. */
interface State {
  /** Admitted prompt ids in admission order, with their delivery class. */
  admitted: { id: string; delivery: Delivery }[]
  /** Queued prompts an `interrupt({ resume: true })` left parked, until the user continues. */
  parked: string[]
  /** Set by a user interrupt without resume: the model requests made by then. Cleared by new work. */
  stopped: { requests: number } | undefined
  /** Delivered prompts a staged revert will drop once new input commits it. */
  reverting: string[]
  /** Delivered prompts a committed revert removed from history. */
  reverted: string[]
}

/** What the app looks like at quiet, read from the real database and coordinator. */
interface View {
  readonly active: boolean
  readonly claimed: boolean
  readonly location: string
  /** The staged revert's boundary message, if any. */
  readonly revert: string | undefined
  readonly inbox: readonly { readonly id: string; readonly type: string; readonly delivery: Delivery }[]
  /** Projected user messages, in history order. */
  readonly users: readonly string[]
  /** Durable `inbox.delivered` events, in log order. */
  readonly delivered: readonly string[]
  readonly started: number
  readonly terminals: number
  /** Open model requests the test can still answer. */
  readonly open: readonly number[]
  readonly requests: number
}

type Outcome = "finish" | "fail"

/** The one fake: model requests park until the test answers them. Shared across restarts. */
class FakeLLM {
  readonly open = new Map<number, Deferred.Deferred<Outcome>>()
  requests = 0

  responder = (_request: unknown) =>
    Stream.unwrap(
      Effect.sync(() => {
        const id = ++this.requests
        const answer = Deferred.makeUnsafe<Outcome>()
        this.open.set(id, answer)
        return Stream.fromEffect(Deferred.await(answer)).pipe(
          Stream.flatMap((outcome) =>
            outcome === "finish"
              ? Stream.fromIterable(TestLLM.text(`reply ${id}`, `text-${id}`))
              : Stream.fail(new AIError({ reason: new InvalidRequestError({ message: `step ${id} rejected` }) })),
          ),
          Stream.ensuring(Effect.sync(() => this.open.delete(id))),
        )
      }),
    )

  answer(id: number, outcome: Outcome) {
    const deferred = this.open.get(id)
    if (!deferred) throw new Error(`no open model request ${id}`)
    this.open.delete(id)
    Deferred.doneUnsafe(deferred, Exit.succeed(outcome))
  }
}

const nodes = LayerNode.group([
  Database.node,
  Bus.node,
  Job.node,
  KV.node,
  Session.node,
  SessionExecution.node,
  SessionRestart.node,
  SessionMove.node,
  LocationServiceMap.node,
  SessionStore.node,
])

// Plugins stay out of the graph; only the default agent they would register is needed.
const plugins = makeLocationNode({
  name: "tear/runner-plugins",
  layer: Layer.effectDiscard(
    Agent.Service.use((agents) =>
      agents.transform((editor) =>
        editor.update(Agent.defaultID, (agent) => {
          agent.mode = "primary"
        }),
      ),
    ),
  ),
  deps: [Agent.node],
})

const models = Layer.succeed(
  SessionRunnerModel.Service,
  SessionRunnerModel.Service.of({
    select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
    resolve: () =>
      Effect.succeed(
        SessionRunnerModel.resolved(
          LanguageModel.make({
            id: "fake",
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

type Services =
  | Session.Service
  | SessionExecution.Service
  | SessionRestart.Service
  | SessionMove.Service
  | Database.Service

/** One boot of the server process over the trial's database file. */
interface Process {
  readonly scope: Scope.Closeable
  readonly context: Context.Context<Services>
}

class App {
  process!: Process
  view!: View
  sessionID!: Session.ID
  readonly llm = new FakeLLM()

  constructor(
    readonly root: string,
    readonly trial: Scope.Closeable,
    readonly global: Context.Context<Global.Service>,
    readonly llmContext: Context.Context<AI.Service | TestLLM.Test>,
  ) {}

  get dirs() {
    return [path.join(this.root, "a"), path.join(this.root, "b")]
  }

  run<A, E>(effect: Effect.Effect<A, E, Services>): Promise<A> {
    return Effect.runPromise(effect.pipe(Effect.provide(this.process.context), Effect.orDie) as Effect.Effect<A>)
  }

  async boot() {
    const scope = await Effect.runPromise(Scope.make())
    const context = await Effect.runPromise(
      Layer.buildWithScope(
        AppNodeBuilder.build(nodes, [
          Database.node.replace(Database.configured({ path: path.join(this.root, "opencode.db") })),
          Global.node.replace(Layer.succeedContext(this.global)),
          // Retain the durable event log so the test can compare it with projected history.
          Bus.node.replace(Bus.configured({ persist: true })),
          offlineModels,
          PluginSupervisor.node.replace(plugins),
          Snapshot.node.replace(Snapshot.noopLayer),
          LayerNodePlatform.aiClient.replace(Layer.succeedContext(this.llmContext)),
          SessionRunnerModel.node.replace(models),
        ]),
        scope,
      ),
    )
    this.process = { scope, context: context as Process["context"] }
  }

  /** Stops the process the way a server shutdown does: owner-scope interruption keeps the claim. */
  async shutdown() {
    await Effect.runPromise(Scope.close(this.process.scope, Exit.void))
  }

  async read(): Promise<View> {
    const sessionID = this.sessionID
    const llm = this.llm
    return this.run(
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const execution = yield* SessionExecution.Service
        const session = yield* db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get()
        const inbox = yield* db
          .select({ id: SessionInboxTable.id, type: SessionInboxTable.type, delivery: SessionInboxTable.delivery })
          .from(SessionInboxTable)
          .where(eq(SessionInboxTable.session_id, sessionID))
          .orderBy(asc(SessionInboxTable.enqueued_seq))
          .all()
        const users = yield* db
          .select({ id: SessionMessageTable.id })
          .from(SessionMessageTable)
          .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "user")))
          .orderBy(asc(SessionMessageTable.seq))
          .all()
        const events = yield* db
          .select({ type: EventTable.type, data: EventTable.data })
          .from(EventTable)
          .where(and(eq(EventTable.aggregate_id, sessionID), like(EventTable.type, "session.%")))
          .orderBy(asc(EventTable.seq))
          .all()
        const count = (prefix: string) => events.filter((event) => event.type.startsWith(prefix)).length
        return {
          active: yield* execution.isActive(sessionID),
          claimed: session?.time_suspended != null,
          location: session?.directory ?? "",
          revert: session?.revert ? String(session.revert.messageID) : undefined,
          inbox: inbox.map((row) => ({ id: row.id, type: row.type, delivery: row.delivery })),
          users: users.map((row) => row.id),
          delivered: events
            .filter((event) => event.type.startsWith("session.inbox.delivered"))
            .map((event) => String(event.data.inboxID)),
          started: count("session.execution.started"),
          terminals:
            count("session.execution.succeeded") +
            count("session.execution.failed") +
            count("session.execution.interrupted"),
          open: [...llm.open.keys()],
          requests: llm.requests,
        } satisfies View
      }),
    )
  }

  /**
   * Waits until the real app stops changing: nothing new in the database or the fake for a while.
   * A busy Session with no open model request may be booting a Location (real I/O), so it gets a
   * longer grace period before the test calls it stuck.
   */
  async settle() {
    let last = ""
    let since = performance.now()
    for (let turn = 0; turn < 20_000; turn++) {
      await new Promise((resolve) => setTimeout(resolve, turn < 50 ? 0 : 2))
      const view = await this.read()
      const print = JSON.stringify(view)
      if (print !== last) {
        last = print
        since = performance.now()
        continue
      }
      const grace = view.active && view.open.length === 0 ? 1_000 : 30
      if (performance.now() - since >= grace) {
        this.view = view
        return
      }
    }
    throw new Error("the session runner never went quiet")
  }
}

const pendingPrompts = (view: View) => view.inbox.filter((item) => item.type === "user")

/** What the runner host replies with: what an action did that the test's state needs. */
type Reply =
  | { readonly op: "prompt"; readonly id: string; readonly committed: boolean }
  | { readonly op: "answer" }
  | {
      readonly op: "interrupt"
      readonly interrupted: boolean
      readonly parked: readonly string[]
      readonly requests: number
    }
  | { readonly op: "input"; readonly committed: boolean; readonly wakes: boolean }
  | { readonly op: "revert"; readonly reverting: readonly string[] }
  | { readonly op: "unrevert" }
  | { readonly op: "restart"; readonly suspended: boolean }

const runner = host<App, Action, Reply, View>({
  async open(ctx) {
    const root = await fs.mkdtemp(path.join(ctx.dataDir, "runner-"))
    const trial = await Effect.runPromise(Scope.make())
    const global = await Effect.runPromise(
      Layer.buildWithScope(
        Global.layerWith({
          data: path.join(root, "data"),
          cache: path.join(root, "cache"),
          config: path.join(root, "config"),
          state: path.join(root, "state"),
          tmp: path.join(root, "tmp"),
          bin: path.join(root, "cache", "bin"),
          log: path.join(root, "data", "log"),
          repos: path.join(root, "data", "repos"),
        }),
        trial,
      ),
    )
    const llmContext = await Effect.runPromise(Layer.buildWithScope(TestLLM.testLayer(), trial))
    const app = new App(root, trial, global, llmContext)
    await Effect.runPromise(Context.get(llmContext, TestLLM.Test).serve(app.llm.responder))
    for (const dir of app.dirs) await fs.mkdir(dir, { recursive: true })
    await app.boot()
    const session = await app.run(
      Session.Service.use((sessions) =>
        sessions.create({
          title: "tear runner",
          location: Location.Ref.make({ directory: AbsolutePath.make(app.dirs[0]) }),
          model: Model.Ref.make({ id: Model.ID.make("fake"), providerID: Provider.ID.make("test") }),
        }),
      ),
    )
    app.sessionID = session.id
    await app.settle()
    return app
  },

  async act(app, action): Promise<Reply> {
    const sessionID = app.sessionID
    // New input commits a staged revert before it is admitted.
    const committed = app.view.revert !== undefined
    switch (action.op) {
      case "prompt": {
        const id = SessionMessage.ID.create()
        const text = `prompt ${app.llm.requests}-${id.slice(-4)}`
        await app.run(
          Session.Service.use((sessions) => sessions.prompt({ sessionID, id, text, delivery: action.delivery })),
        )
        return { op: "prompt", id, committed }
      }
      case "finish":
      case "fail":
        app.llm.answer(action.call, action.op)
        return { op: "answer" }
      case "interrupt": {
        const interrupted = await app.run(
          Session.Service.use((sessions) => sessions.interrupt(sessionID, { resume: action.resume })),
        )
        const parked = action.resume
          ? pendingPrompts(await app.read())
              .filter((item) => item.delivery === "queue")
              .map((item) => item.id)
          : []
        return { op: "interrupt", interrupted, parked, requests: app.llm.requests }
      }
      case "continue":
        await app.run(
          Session.Service.use((sessions) => sessions.resume(sessionID)).pipe(Effect.ignore, Effect.forkDetach),
        )
        return { op: "input", committed: false, wakes: true }
      case "move": {
        // A busy Session admits the move as input; an idle one applies it directly without waking.
        const wakes = app.view.active
        const target = app.view.location === app.dirs[0] ? app.dirs[1] : app.dirs[0]
        await app.run(
          SessionMove.Service.use((move) =>
            move.move({ sessionID, directory: AbsolutePath.make(target), delivery: action.delivery }),
          ),
        )
        return { op: "input", committed: false, wakes }
      }
      case "compact":
        await app.run(Session.Service.use((sessions) => sessions.compact({ sessionID, delivery: action.delivery })))
        return { op: "input", committed, wakes: true }
      case "revert":
        await app.run(
          Session.Service.use((sessions) =>
            sessions.revert.stage({ sessionID, messageID: SessionMessage.ID.make(action.message) }),
          ),
        )
        return { op: "revert", reverting: app.view.users.slice(app.view.users.indexOf(action.message)) }
      case "unrevert":
        await app.run(Session.Service.use((sessions) => sessions.revert.clear(sessionID)))
        return { op: "unrevert" }
      case "restart": {
        const suspended = app.view.claimed
        await app.shutdown()
        await app.boot()
        await app.run(SessionRestart.Service.use((restart) => restart.resumeSuspendedSessions))
        return { op: "restart", suspended }
      }
    }
  },

  settle: (app) => app.settle(),

  observe: (app) => app.view,

  async close(app) {
    await app.shutdown().catch(() => undefined)
    await Effect.runPromise(Scope.close(app.trial, Exit.void))
    await fs.rm(app.root, { recursive: true, force: true })
  },
})

/** New input commits a staged revert: the staged prompts leave history. */
function commitRevert(state: State) {
  state.reverted.push(...state.reverting)
  state.reverting = []
}

/** New input wakes the Session with full reach: the user continued. */
function continued(state: State) {
  state.parked = []
  state.stopped = undefined
}

export default test<Action, State, { runner: typeof runner }>({
  id: "core-session-runner",
  description:
    "the real session runner under prompts, model steps, interrupts, moves, compactions, reverts and restarts",
  maxSteps: 24,
  hosts: { runner },
  state: () => ({ admitted: [], parked: [], stopped: undefined, reverting: [], reverted: [] }),

  choices(w) {
    const view = w.apps.runner.view
    const out: Choice<Action>[] = []
    if (w.state.admitted.length < 5) {
      out.push(choice<Action>({ op: "prompt", delivery: "steer" }, 3))
      out.push(choice<Action>({ op: "prompt", delivery: "queue" }, 3))
    }
    for (const call of view.open) {
      out.push(choice<Action>({ op: "finish", call }, 4))
      out.push(choice<Action>({ op: "fail", call }))
    }
    if (view.active) {
      out.push(choice<Action>({ op: "interrupt", resume: false }, 2))
      out.push(choice<Action>({ op: "interrupt", resume: true }, 2))
    } else if (view.inbox.length > 0 || view.users.length > 0) {
      out.push(choice<Action>({ op: "continue" }))
    }
    out.push(choice<Action>({ op: "move", delivery: "steer" }))
    out.push(choice<Action>({ op: "move", delivery: "queue" }))
    out.push(choice<Action>({ op: "compact", delivery: "steer" }))
    out.push(choice<Action>({ op: "compact", delivery: "queue" }))
    // Reverting needs an idle Session; keep it to an empty inbox so a commit drops only history.
    if (!view.active && view.inbox.length === 0 && view.revert === undefined)
      for (const message of view.users.slice(-2)) out.push(choice<Action>({ op: "revert", message }))
    if (!view.active && view.revert !== undefined) out.push(choice<Action>({ op: "unrevert" }))
    out.push(choice<Action>({ op: "restart" }))
    return out
  },

  act(w, action) {
    w.hosts.runner.send(action)
  },

  reply(w, sent, reply) {
    const state = w.state
    const action = sent.action as Action
    const result = reply as Reply
    switch (result.op) {
      case "prompt":
        if (action.op === "prompt") state.admitted.push({ id: result.id, delivery: action.delivery })
        if (result.committed) commitRevert(state)
        continued(state)
        return
      case "answer":
        return
      case "interrupt":
        assert(result.interrupted, "interrupt-accepted", "interrupting a busy Session reports that it stopped a run")
        if (action.op === "interrupt" && action.resume) {
          state.parked = [...result.parked]
        } else {
          state.parked = []
          state.stopped = { requests: result.requests }
        }
        return
      case "input":
        if (result.committed) commitRevert(state)
        if (result.wakes) continued(state)
        return
      case "revert":
        state.reverting = [...result.reverting]
        return
      case "unrevert":
        state.reverting = []
        return
      case "restart":
        // Recovery resumes a claimed turn with full reach, as an at-least-once continuation; a
        // Session the user stopped holds no claim and stays stopped.
        if (result.suspended) state.parked = []
        return
    }
  },

  check(w) {
    const view = w.apps.runner.view
    const state = w.state
    const pending = new Set(view.inbox.map((item) => item.id))
    const admitted = new Set(state.admitted.map((item) => item.id))

    const reverted = new Set(state.reverted)
    for (const id of state.reverted) {
      assert(!view.users.includes(id), "revert-removes-history", `reverted prompt ${id} is still in history`)
      assert(!pending.has(id), "revert-removes-history", `reverted prompt ${id} is pending again`)
    }
    for (const { id } of state.admitted) {
      if (reverted.has(id)) continue
      const times = view.users.filter((user) => user === id).length
      assert(times <= 1, "delivered-at-most-once", `prompt ${id} appears ${times} times in history`)
      assert(!(times === 1 && pending.has(id)), "delivered-or-pending", `prompt ${id} is delivered and still pending`)
      assert(times === 1 || pending.has(id), "admitted-not-lost", `prompt ${id} is neither delivered nor pending`)
    }
    for (const id of view.users)
      assert(admitted.has(id), "no-phantom-delivery", `history holds a user message ${id} that was never admitted`)

    for (const delivery of ["steer", "queue"] as const) {
      const order = state.admitted
        .filter((item) => item.delivery === delivery && !reverted.has(item.id))
        .map((item) => item.id)
      const delivered = view.users.filter((id) => order.includes(id))
      expect(delivered, `delivery-order-${delivery}`).toEqual(order.slice(0, delivered.length))
    }

    expect(view.users, "history-matches-delivery-log").toEqual(
      view.delivered.filter((id) => admitted.has(id) && !reverted.has(id)),
    )

    for (const id of state.parked)
      assert(!view.users.includes(id), "queued-stay-parked", `queued prompt ${id} ran before the user continued`)

    if (state.stopped) {
      assert(!view.active, "interrupt-stops-run", "the Session is still busy after a user interrupt")
      expect(view.open, "interrupt-stops-model").toEqual([])
      expect(view.requests, "interrupt-no-new-steps").toEqual(state.stopped.requests)
    }

    // Work that is deliverable without the user: anything outside a stop, minus what stays parked.
    const deliverable = state.stopped
      ? []
      : view.inbox.filter(
          (item) => !state.parked.includes(item.id) && !(state.parked.length > 0 && item.delivery === "queue"),
        )
    if (view.open.length === 0 && deliverable.length === 0)
      assert(!view.active, "idle-when-no-work", "the Session stays busy with no model request and no deliverable work")
    if (!view.active) {
      expect(
        deliverable.map((item) => item.id),
        "idle-drains-inbox",
      ).toEqual([])
      assert(!view.claimed, "idle-releases-claim", "an idle Session still holds its execution claim")
      expect(view.started, "executions-settled").toEqual(view.terminals)
    }
  },
})
