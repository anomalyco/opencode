// A direct durable tool call across a graceful restart: server 1 saves the call's data and hands over mid-call, server 2
// waits on the saved data in the background and tells the session how it ended.
import { describe, expect } from "bun:test"
import { readdir, stat } from "node:fs/promises"
import path from "path"
import { Context, Deferred, Effect, Exit, Layer, Option, Schema, Scope, Stream } from "effect"
import type { ChildProcess } from "effect/process"
import { AI, StreamEvent, type LLMRequest } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { App } from "@opencode/core/app"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { ServerHandoff } from "@opencode/core/codemode/handoff-signal"
import { Job } from "@opencode/core/job"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { Shell } from "@opencode/core/shell"
import { Snapshot } from "@opencode/core/snapshot"
import { Tool } from "@opencode/core/tool"
import { durable, idempotent } from "@opencode/schema/tool"
import { Environment } from "@opencode/core/environment/index"
import { Flag } from "@opencode/core/flag"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { eq } from "drizzle-orm"
import { JobTable } from "@opencode/core/job/sql"
import { SessionInboxTable, SessionPartTable, SessionTable } from "@opencode/core/session/sql"
import { fakeDaemon } from "./fixture/persistent-pty-daemon"
import { recordingEnvironmentLayer } from "./fixture/environment"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { languageModel } from "../../ai/test/lib/model"

const it = testEffect(tempGlobalLayer)

const model = SessionRunnerModel.node.replace(
  Layer.succeed(SessionRunnerModel.Service, {
    select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
    resolve: () =>
      Effect.succeed(
        SessionRunnerModel.resolved(
          languageModel({
            id: "restart",
            provider: "test",
            api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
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

// Everything both servers share: the process daemon, the data directory, the database and the model. Tools are
// durable only with full_codemode, so it is on unless a test turns it off.
const makeWorld = (fullCodemode = true) =>
  Effect.gen(function* () {
    const daemon = yield* fakeDaemon()
    const root = (yield* tmpdirScoped()).path
    const data = path.join(root, "data")
    const global = Global.layerWith({
      data,
      cache: path.join(root, "cache"),
      config: path.join(root, "config"),
      state: path.join(root, "state"),
      tmp: path.join(root, "tmp"),
      bin: path.join(root, "cache", "bin"),
      log: path.join(data, "log"),
      repos: path.join(data, "repos"),
    })
    const database = yield* Layer.build(Database.layer())
    const llm = yield* Layer.build(TestLLM.layer({ fallback: TestLLM.text("Done", "done") }))
    const project = (yield* tmpdirScoped()).path
    // Every command the servers spawn instead of handing to the daemon.
    const spawns: ChildProcess.Command[] = []
    // A server: the whole app on the shared pieces, torn down when its scope closes. The daemon comes first, as in the
    // server's routes, so it is released after the sessions and jobs.
    const server = (
      scope: Scope.Scope,
      flagOn = fullCodemode,
      snapshot?: Layer.Layer<Snapshot.Service>,
      version?: string,
      flags = flagOn ? "full_codemode" : undefined,
    ) =>
      Layer.buildWithScope(
        // The fake tool is a durable tool that does not survive a restart, as on a flag-off server.
        Layer.provide(
          AppNodeBuilder.build(
            LayerNode.group([
              ServerHandoff.node,
              CodeModeSnapshotFile.node,
              Job.node,
              PersistentPty.node,
              Shell.daemonNode,
              Session.node,
              LocationServiceMap.node,
              SessionRestart.node,
              Job.node,
            ]),
            [
              Global.node.replace(global),
              Database.node.replace(Layer.succeedContext(database)),
              LayerNodePlatform.aiClient.replace(Layer.succeedContext(Context.pick(AI.Service)(llm))),
              PersistentPty.node.replace(PersistentPty.configured(daemon.options)),
              Environment.node.replace(recordingEnvironmentLayer(spawns)),
              Permission.node.replace(permissionLayer({ assert: () => Effect.void })),
              Watcher.node.replace(Watcher.configured({ enabled: false })),
              ...(snapshot ? [Snapshot.node.replace(snapshot)] : []),
              ...(version ? [App.node.replace(App.layer({ version }))] : []),
              offlineModels,
              model,
            ],
          ),
          Layer.succeed(Flag.Overrides, flags),
        ),
        scope,
      )
    // Boots a server with the fake tools registered for the project's Location.
    const boot = Effect.fnUntraced(function* (
      tool: ReturnType<typeof fake>,
      location: Session.Info["location"],
      gate: Deferred.Deferred<void>,
    ) {
      const scope = yield* Scope.make()
      const app = yield* server(scope)
      const services = Context.get(app, LocationServiceMap.Service).get(location)
      yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services))
      yield* tool.register(services, scope, gate)
      return { scope, app }
    })
    const db = Context.get(database, Database.Service).db
    // The same snapshot store the servers' tools write, built over the shared cache.
    const snapshots = (scope: Scope.Scope) =>
      Layer.buildWithScope(
        AppNodeBuilder.build(LayerNode.group([CodeModeSnapshotFile.node]), [Global.node.replace(global)]),
        scope,
      ).pipe(Effect.map((services) => Context.get(services, CodeModeSnapshots.Service)))
    return {
      llm: Context.get(llm, TestLLM.Test),
      project,
      server,
      boot,
      snapshots,
      db,
      daemon,
      cache: path.join(root, "cache"),
    }
  })
const world = makeWorld()

// A durable tool whose `start` saves a token and whose `wait` settles once the test releases its gate.
const fake = () => {
  const starts: string[] = []
  const waits: unknown[] = []
  const cancels: unknown[] = []
  return {
    starts,
    waits,
    cancels,
    register: (
      services: ReturnType<LocationServiceMap.Interface["get"]>,
      scope: Scope.Scope,
      gate: Deferred.Deferred<void>,
    ) =>
      Tool.Service.use((tools) =>
        tools.transform((editor) =>
          editor.add({
            name: "fake_durable",
            description: "Runs long work that survives a restart.",
            input: Schema.Struct({}),
            options: { codemode: false },
            execute: durable<{}, undefined, { token: string }>({
              start: () => Effect.sync(() => (starts.push("work-1"), { token: "work-1" })),
              wait: (data) =>
                Effect.sync(() => waits.push(data)).pipe(
                  Effect.andThen(Deferred.await(gate)),
                  Effect.as({ content: `waited on ${data.token}` }),
                ),
              cancel: (data) => Effect.sync(() => void cancels.push(data)),
            }),
          }),
        ),
      ).pipe(Effect.provide(services), Scope.provide(scope)),
  }
}

const toolParts = (sessions: Session.Interface, sessionID: Session.ID) =>
  sessions
    .context(sessionID)
    .pipe(
      Effect.map((messages) =>
        messages.flatMap((message) =>
          message.type === "assistant" ? message.content.filter((part) => part.type === "tool") : [],
        ),
      ),
    )

const codeModeNotices = (sessions: Session.Interface, sessionID: Session.ID) =>
  sessions.context(sessionID).pipe(
    Effect.orDie,
    Effect.map((messages) =>
      messages.filter(
        (message): message is SessionMessage.Synthetic =>
          message.type === "synthetic" && message.metadata?.source === "codemode",
      ),
    ),
  )

// A saved run's snapshot file, and whether it is on disk.
const snapshotFile = (cache: string, runID: string) =>
  path.join(cache, CodeModeSnapshotFile.DIRECTORY, `${runID}.snapshot`)
const snapshotExists = (cache: string, runID: string) =>
  Effect.tryPromise(() => stat(snapshotFile(cache, runID))).pipe(
    Effect.as(true),
    Effect.orElseSucceed(() => false),
  )
const savedData = (parts: ReadonlyArray<{ state: unknown }>) =>
  parts.flatMap((part) => {
    const state = part.state as { data?: { runID?: unknown; shellID?: unknown } }
    return [state.data ?? {}]
  })
const snapshotCount = (cache: string) =>
  Effect.tryPromise(() => readdir(path.join(cache, CodeModeSnapshotFile.DIRECTORY))).pipe(
    Effect.map((names) => names.filter((name) => name.endsWith(".snapshot")).length),
    Effect.orElseSucceed(() => 0),
  )

const until = (check: () => boolean) =>
  Effect.gen(function* () {
    const deadline = Date.now() + 10_000
    while (!check()) {
      if (Date.now() > deadline) return yield* Effect.die(new Error("condition not met within 10s"))
      yield* Effect.sleep(5)
    }
  })

const waitFor = <E>(check: () => Effect.Effect<boolean, E>): Effect.Effect<void, E> =>
  Effect.gen(function* () {
    const deadline = Date.now() + 10_000
    while (!(yield* check())) {
      if (Date.now() > deadline) return yield* Effect.die(new Error("condition not met within 10s"))
      yield* Effect.sleep(5)
    }
  })

const waitNoJobRow = (db: Database.Interface["db"], jobID: string) =>
  waitFor(() =>
    db
      .select()
      .from(JobTable)
      .where(eq(JobTable.id, jobID))
      .all()
      .pipe(
        Effect.orDie,
        Effect.map((rows) => rows.length === 0),
      ),
  )

// A suspend can lose a race with a child's first turn, so retry until the durable call has reached its wait.
const suspendRun = (store: CodeModeSnapshots.Interface, runID: string) =>
  Effect.gen(function* () {
    for (let attempt = 0; attempt < 1_000; attempt++) {
      const outcome = yield* CodeModeTool.suspend(runID).pipe(
        Effect.provideService(CodeModeSnapshots.Service, store),
        Effect.catchTag("SuspendError", () => Effect.succeed(false)),
      )
      if (outcome) return true
      yield* Effect.yieldNow
    }
    return false
  })

const assistants = (sessions: Session.Interface, sessionID: Session.ID) =>
  sessions.context(sessionID).pipe(
    Effect.orDie,
    Effect.map((messages) =>
      messages.flatMap((message) =>
        message.type === "assistant" ? [{ id: message.id, completed: message.time.completed }] : [],
      ),
    ),
  )

// A snapshot capture a restarted server can hold open, so its resumed step is stopped before Step.Started.
const snapshot = (capture: () => Effect.Effect<Snapshot.ID | undefined>) =>
  Layer.succeed(
    Snapshot.Service,
    Snapshot.Service.of({
      transform: () => Effect.succeed({ dispose: Effect.void }),
      reload: () => Effect.void,
      capture,
      files: () => Effect.succeed([]),
      diff: () => Effect.succeed([]),
      restore: () => Effect.void,
    }),
  )

const create = (sessions: Session.Interface, project: string) =>
  sessions.create({
    location: { directory: AbsolutePath.make(project) },
    agent: Agent.ID.make("build"),
    model: Model.Ref.make({ id: Model.ID.make("restart"), providerID: Provider.ID.make("test") }),
  })

type World = Effect.Success<ReturnType<typeof makeWorld>>

// The first server of a handoff test, with a session and its Location's plugins active.
const handoffServer = (world: World) =>
  Effect.gen(function* () {
    const first = yield* Scope.make()
    yield* Effect.addFinalizer(() => Scope.close(first, Exit.void))
    const one = yield* world.server(first)
    const sessions = Context.get(one, Session.Service)
    const session = yield* create(sessions, world.project)
    const services = Context.get(one, LocationServiceMap.Service).get(session.location)
    yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services))
    return { first, one, sessions, session, services }
  })

// A background script whose only call waits on the handoff, and the job that runs it.
const backgroundScript = (world: World) =>
  Effect.gen(function* () {
    let turns = 0
    yield* world.llm.serve((request) =>
      request.tools.some((item) => item.name === "execute") && turns++ === 0
        ? TestLLM.toolCall("call-execute", "execute", {
            code: "return (await tools.fake_wait({})).output",
            background: true,
          })
        : TestLLM.text("Done", "done"),
    )
    const { first, one, sessions, session, services } = yield* handoffServer(world)
    const started = yield* Deferred.make<void>()
    yield* Tool.Service.use((tools) =>
      tools.transform((editor) =>
        editor.add({
          name: "fake_wait",
          description: "Waits until a handoff suspends it.",
          input: Schema.Struct({}),
          execute: idempotent<{}>(() => Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never))),
        }),
      ),
    ).pipe(Effect.provide(services), Scope.provide(first))
    yield* sessions.prompt({ sessionID: session.id, text: "run it" })
    yield* Deferred.await(started)
    const jobs = Context.get(one, Job.Service)
    const jobID = yield* Effect.gen(function* () {
      while (true) {
        const running = yield* jobs.runningBackground
        const job = running.find((item) => item.kind === "codemode")
        if (job) return job.jobID
        yield* Effect.sleep(5)
      }
    })
    return {
      first,
      one,
      jobs,
      jobID,
      cache: world.cache,
      db: world.db,
      sessions,
      session,
      before: yield* snapshotCount(world.cache),
    }
  })

describe("durable tool calls across a graceful restart", () => {
  it.live("closes the cut-off assistant when the resumed turn is stopped before its first step event", () =>
    Effect.gen(function* () {
      const { llm, project, server } = yield* world
      yield* llm.serve((request) => {
        const body = JSON.stringify(request)
        if (body.includes("server restarted")) return Stream.never
        if (body.includes("alpha"))
          return TestLLM.hangAfter(
            StreamEvent.textStart({ id: "text-1" }),
            StreamEvent.textDelta({ id: "text-1", text: "Hel" }),
          )
        return TestLLM.text("Done", "done")
      })

      const first = yield* Scope.make()
      const one = yield* server(first)
      const sessions = Context.get(one, Session.Service)
      const session = yield* create(sessions, project)
      yield* sessions.prompt({ sessionID: session.id, text: "alpha" })
      yield* waitFor(() => assistants(sessions, session.id).pipe(Effect.map((rows) => rows.length > 0)))
      expect(yield* assistants(sessions, session.id)).toMatchObject([{ completed: undefined }])

      // A graceful restart preserves the claim and leaves the cut-off message open for the next server.
      expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
      yield* Scope.close(first, Exit.void)
      expect(yield* assistants(sessions, session.id)).toMatchObject([{ completed: undefined }])

      const second = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
      const snapshotHold = yield* Deferred.make<void>()
      const held = snapshot(() => Deferred.await(snapshotHold).pipe(Effect.as<Snapshot.ID | undefined>(undefined)))
      const two = yield* server(second, undefined, held)
      const resumed = Context.get(two, Session.Service)
      yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions
      // The resumed turn is in its step, waiting on the start snapshot before it can publish Step.Started.
      yield* waitFor(() =>
        llm
          .requests()
          .pipe(
            Effect.map((requests) => requests.some((request) => JSON.stringify(request).includes("server restarted"))),
          ),
      )

      // The user stops the resumed turn before it produces anything for a new assistant message.
      yield* resumed.interrupt(session.id)
      yield* resumed.wait(session.id)
      yield* Deferred.succeed(snapshotHold, undefined)

      const rows = yield* assistants(resumed, session.id)
      expect(rows.filter((row) => row.completed === undefined)).toEqual([])
    }),
  )

  it.live("saves two scripts in one step and stops neither sibling", () =>
    Effect.gen(function* () {
      const built = yield* world
      const { llm, cache } = built
      let turns = 0
      yield* llm.serve((request) =>
        request.tools.some((item) => item.name === "execute") && turns++ === 0
          ? TestLLM.toolCalls(
              StreamEvent.toolCall({
                id: "call-execute-a",
                name: "execute",
                input: { code: "return (await tools.fake_wait({})).output" },
              }),
              StreamEvent.toolCall({
                id: "call-execute-b",
                name: "execute",
                input: { code: "return (await tools.fake_wait({})).output" },
              }),
            )
          : TestLLM.text("Done", "done"),
      )
      const { first, one, sessions, session, services } = yield* handoffServer(built)
      const bothStarted = yield* Deferred.make<void>()
      let started = 0
      yield* Tool.Service.use((tools) =>
        tools.transform((editor) =>
          editor.add({
            name: "fake_wait",
            description: "Waits until a handoff suspends it.",
            input: Schema.Struct({}),
            execute: idempotent<{}>(() =>
              Effect.sync(() => {
                started += 1
                if (started === 2) Deferred.doneUnsafe(bothStarted, Exit.void)
              }).pipe(Effect.andThen(Effect.never)),
            ),
          }),
        ),
      ).pipe(Effect.provide(services), Scope.provide(first))
      yield* sessions.prompt({ sessionID: session.id, text: "run both" })
      yield* Deferred.await(bothStarted)
      yield* waitFor(() =>
        toolParts(sessions, session.id).pipe(
          Effect.map((parts) => savedData(parts).filter((data) => typeof data.runID === "string").length === 2),
        ),
      )
      const runIDs = savedData(yield* toolParts(sessions, session.id)).flatMap((data) =>
        typeof data.runID === "string" ? [data.runID] : [],
      )
      expect(runIDs).toHaveLength(2)
      for (const runID of runIDs) expect(yield* snapshotExists(cache, runID)).toBe(false)

      Context.get(one, ServerHandoff.Service).begin()
      // begin -> block and save -> the handoff's PTY step. Neither save may stop the other call in the step.
      expect(yield* CodeModeTool.suspendAll.pipe(Effect.provide(one))).toBe(true)
      for (const runID of runIDs) expect(yield* snapshotExists(cache, runID)).toBe(true)
      yield* Scope.close(first, Exit.void)
      for (const runID of runIDs) expect(yield* snapshotExists(cache, runID)).toBe(true)
    }),
  )

  it.live("cancels a script a handoff could not save, with its blocked inner work", () =>
    Effect.gen(function* () {
      const built = yield* world
      const { llm, cache } = built
      let turns = 0
      yield* llm.serve((request) =>
        request.tools.some((item) => item.name === "execute") && turns++ === 0
          ? TestLLM.toolCall("call-execute", "execute", { code: "return await tools.fake_block({})" })
          : TestLLM.text("Done", "done"),
      )
      const { first, one, sessions, session, services } = yield* handoffServer(built)
      const started = yield* Deferred.make<void>()
      const interrupted = yield* Deferred.make<void>()
      yield* Tool.Service.use((tools) =>
        tools.transform((editor) =>
          editor.add({
            name: "fake_block",
            description: "Cannot be detached by a suspend.",
            input: Schema.Struct({}),
            execute: () =>
              Deferred.succeed(started, undefined).pipe(
                Effect.andThen(Effect.never),
                Effect.onInterrupt(() => Deferred.succeed(interrupted, undefined)),
              ),
          }),
        ),
      ).pipe(Effect.provide(services), Scope.provide(first))
      yield* sessions.prompt({ sessionID: session.id, text: "run it" })
      yield* Deferred.await(started)
      yield* waitFor(() =>
        toolParts(sessions, session.id).pipe(
          Effect.map((parts) => savedData(parts).some((data) => typeof data.runID === "string")),
        ),
      )
      const runID = savedData(yield* toolParts(sessions, session.id)).flatMap((data) =>
        typeof data.runID === "string" ? [data.runID] : [],
      )[0]
      if (runID === undefined) return yield* Effect.die(new Error("no execute run ID"))

      Context.get(one, ServerHandoff.Service).begin()
      // start -> block -> save: a call that cannot be detached leaves the run unsaved and gets no snapshot.
      expect(yield* CodeModeTool.suspendAll.pipe(Effect.provide(one))).toBe(true)
      expect(yield* snapshotExists(cache, runID)).toBe(false)
      yield* Scope.close(first, Exit.void)
      // Its call was not saved, so the interrupt cancels it and stops the work it was blocked on.
      expect(yield* Deferred.isDone(interrupted)).toBe(true)
      expect(yield* snapshotExists(cache, runID)).toBe(false)
    }),
  )

  it.live("saves a script beside a direct shell in one step and leaves the shell running", () =>
    Effect.gen(function* () {
      const built = yield* world
      const { llm, daemon, cache } = built
      let turns = 0
      yield* llm.serve((request) =>
        request.tools.some((item) => item.name === "execute") && turns++ === 0
          ? TestLLM.toolCalls(
              StreamEvent.toolCall({
                id: "call-execute",
                name: "execute",
                input: { code: "return (await tools.fake_wait({})).output" },
              }),
              StreamEvent.toolCall({ id: "call-shell", name: "shell", input: { command: "sleep 60" } }),
            )
          : TestLLM.text("Done", "done"),
      )
      const { first, one, sessions, session, services } = yield* handoffServer(built)
      const started = yield* Deferred.make<void>()
      yield* Tool.Service.use((tools) =>
        tools.transform((editor) =>
          editor.add({
            name: "fake_wait",
            description: "Waits until a handoff suspends it.",
            input: Schema.Struct({}),
            execute: idempotent<{}>(() => Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never))),
          }),
        ),
      ).pipe(Effect.provide(services), Scope.provide(first))
      yield* sessions.prompt({ sessionID: session.id, text: "run both" })
      yield* Deferred.await(started)
      // The model's shell call runs as a Code Mode call, so its shell ID is not on a direct part: wait for its daemon
      // command instead.
      yield* waitFor(() =>
        Effect.gen(function* () {
          const parts = yield* toolParts(sessions, session.id)
          const shellStarted = daemon.processes.some(
            (item) => item.mode === "pipe" && item.lifecycle.status === "running",
          )
          return savedData(parts).some((item) => typeof item.runID === "string") && shellStarted
        }),
      )
      const runID = savedData(yield* toolParts(sessions, session.id)).flatMap((item) =>
        typeof item.runID === "string" ? [item.runID] : [],
      )[0]
      if (runID === undefined) return yield* Effect.die(new Error("no execute run ID"))

      Context.get(one, ServerHandoff.Service).begin()
      expect(yield* CodeModeTool.suspendAll.pipe(Effect.provide(one))).toBe(true)
      expect(yield* snapshotExists(cache, runID)).toBe(true)
      // The daemon ticket comes after the save pass, as in the endpoint.
      expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
      yield* Scope.close(first, Exit.void)
      // The saved script is the next server's, and the shell it shared a step with was not stopped by its save.
      expect(yield* snapshotExists(cache, runID)).toBe(true)
      expect(
        daemon.processes.filter((item) => item.mode === "pipe" && item.lifecycle.status === "running"),
      ).toHaveLength(1)
    }),
  )

  it.live("leaves a saved background script running instead of publishing it as cancelled", () =>
    Effect.gen(function* () {
      const { first, one, jobs, jobID, cache, before } = yield* backgroundScript(yield* world)
      Context.get(one, ServerHandoff.Service).begin()
      expect(yield* CodeModeTool.suspendAll.pipe(Effect.provide(one))).toBe(true)
      expect(yield* snapshotCount(cache)).toBe(before + 1)
      // The script's own call ended at the save; its job must stay running for the next server, not become a
      // cancelled notice while this one is still up.
      expect((yield* jobs.get(jobID))?.status).toBe("running")
      yield* Scope.close(first, Exit.void)
      expect((yield* jobs.get(jobID))?.status).toBe("running")
    }),
  )

  it.live("settles a saved background script as failed when the handoff fails", () =>
    Effect.gen(function* () {
      const { one, jobs, jobID, cache, db, sessions, session, before } = yield* backgroundScript(yield* world)
      Context.get(one, ServerHandoff.Service).begin()
      expect(yield* CodeModeTool.suspendAll.pipe(Effect.provide(one))).toBe(true)
      expect(yield* snapshotCount(cache)).toBe(before + 1)
      expect((yield* jobs.get(jobID))?.status).toBe("running")
      // No next server is coming: the endpoint clears the signal, then discards the saved snapshot and its job.
      Context.get(one, ServerHandoff.Service).clear()
      yield* CodeModeTool.discardSaved.pipe(Effect.provide(one))
      expect(yield* snapshotCount(cache)).toBe(before)
      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length === 1))
      expect((yield* codeModeNotices(sessions, session.id))[0]).toMatchObject({
        text: expect.stringContaining("Interrupted by server restart."),
        metadata: { jobID, state: "error" },
      })
      // The notice is terminal, so the job and its outbox row are completed rather than left for a later boot.
      yield* waitNoJobRow(db, jobID)
      expect(yield* jobs.get(jobID)).toBeUndefined()
    }),
  )

  describe("without full_codemode", () => {
    it.live("runs a direct durable call as before: no saved data, cancelled at a handoff, not taken over", () =>
      Effect.gen(function* () {
        const { llm, project, server } = yield* makeWorld(false)
        const tool = fake()
        let turns = 0
        yield* llm.serve((request) =>
          request.tools.some((item) => item.name === "fake_durable") && turns++ === 0
            ? TestLLM.toolCall("call-durable", "fake_durable", {})
            : TestLLM.text("Done", "done"),
        )
        const location = { directory: AbsolutePath.make(project) }
        const first = yield* Scope.make()
        const one = yield* server(first)
        const sessions = Context.get(one, Session.Service)
        const session = yield* create(sessions, project)
        const located = (app: Context.Context<LocationServiceMap.Service>) =>
          Context.get(app, LocationServiceMap.Service).get(location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located(one)))
        yield* tool.register(located(one), first, yield* Deferred.make<void>())
        yield* sessions.prompt({ sessionID: session.id, text: "run it" })
        yield* until(() => tool.waits.length === 1)
        const parts = yield* toolParts(sessions, session.id)
        expect(parts).toMatchObject([{ id: "call-durable", state: { status: "running" } }])
        // No session.tool.durable event was published, so the running part carries no saved data.
        expect(parts[0]?.state).not.toHaveProperty("data")

        expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
        yield* Scope.close(first, Exit.void)
        expect(tool.cancels).toEqual([{ token: "work-1" }])

        const second = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
        const two = yield* server(second)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located(two)))
        yield* tool.register(located(two), second, yield* Deferred.make<void>())
        yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions
        expect(tool.waits).toHaveLength(1)
        expect(tool.starts).toEqual(["work-1"])
      }),
    )

    it.live("aborts an execute program a handoff interrupts", () =>
      Effect.gen(function* () {
        const { llm, project, server } = yield* makeWorld(false)
        let turns = 0
        yield* llm.serve((request) =>
          request.tools.some((item) => item.name === "execute") && turns++ === 0
            ? TestLLM.toolCall("call-execute", "execute", { code: "return await tools.fake_block({})" })
            : TestLLM.text("Done", "done"),
        )
        const location = { directory: AbsolutePath.make(project) }
        const first = yield* Scope.make()
        const one = yield* server(first)
        const services = Context.get(one, LocationServiceMap.Service).get(location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services))
        const started = yield* Deferred.make<void>()
        const aborted = yield* Deferred.make<void>()
        yield* Tool.Service.use((tools) =>
          tools.transform((editor) =>
            editor.add({
              name: "fake_block",
              description: "Waits until interrupted.",
              input: Schema.Struct({}),
              execute: () =>
                Deferred.succeed(started, undefined).pipe(
                  Effect.andThen(Effect.never),
                  Effect.onInterrupt(() => Deferred.succeed(aborted, undefined)),
                ),
            }),
          ),
        ).pipe(Effect.provide(services), Scope.provide(first))
        const sessions = Context.get(one, Session.Service)
        const session = yield* create(sessions, project)
        yield* sessions.prompt({ sessionID: session.id, text: "run it" })
        yield* Deferred.await(started)
        const parts = yield* toolParts(sessions, session.id)
        expect(parts).toMatchObject([{ id: "call-execute", state: { status: "running" } }])
        expect(parts[0]?.state).not.toHaveProperty("data")

        expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
        yield* Scope.close(first, Exit.void)
        expect(yield* Deferred.isDone(aborted)).toBe(true)
      }),
    )

    it.live("saves nothing for a restart and resumes nothing", () =>
      Effect.gen(function* () {
        const built = yield* makeWorld(false)
        const gate = yield* Deferred.make<void>()
        const tool = fakeSlow(gate)
        let turns = 0
        yield* built.llm.serve((request) =>
          request.tools.some((item) => item.name === "execute") && turns++ === 0
            ? TestLLM.toolCall("call-execute", "execute", { code: "return await tools.fake_slow({})" })
            : TestLLM.text("Done", "done"),
        )
        const first = yield* Scope.make()
        const one = yield* built.server(first)
        const sessions = Context.get(one, Session.Service)
        const session = yield* create(sessions, built.project)
        const located = (app: Context.Context<LocationServiceMap.Service>) =>
          Context.get(app, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located(one)))
        yield* tool.register(located(one), first)
        yield* sessions.prompt({ sessionID: session.id, text: "run it" })
        yield* until(() => tool.waits.length === 1)
        const parts = yield* toolParts(sessions, session.id)
        expect(parts).toMatchObject([{ id: "call-execute", state: { status: "running" } }])
        // Without a Code Mode job the run never borrows its ID, and no data is saved for a restart to resume.
        expect(parts[0]?.state).not.toHaveProperty("data")

        expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
        yield* Scope.close(first, Exit.void)

        const second = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
        const two = yield* built.server(second)
        const resumed = Context.get(two, Session.Service)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located(two)))
        yield* tool.register(located(two), second)
        yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions
        yield* resumed.wait(session.id)
        expect(tool.waits).toHaveLength(1)
        expect(yield* codeModeNotices(resumed, session.id)).toHaveLength(0)
      }),
    )
  })

  it.live("ignores a Code Mode handoff signal when full_codemode is off", () =>
    Effect.gen(function* () {
      const { llm, project, boot } = yield* makeWorld(false)
      const tool = fake()
      let turns = 0
      yield* llm.serve((request) =>
        request.tools.some((item) => item.name === "fake_durable") && turns++ === 0
          ? TestLLM.toolCall("call-durable", "fake_durable", {})
          : TestLLM.text("Done", "done"),
      )
      const location = { directory: AbsolutePath.make(project) }
      const one = yield* boot(tool, location, yield* Deferred.make<void>())
      const sessions = Context.get(one.app, Session.Service)
      const session = yield* create(sessions, project)
      yield* sessions.prompt({ sessionID: session.id, text: "run it" })
      yield* until(() => tool.waits.length === 1)
      Context.get(one.app, ServerHandoff.Service).begin()
      yield* Scope.close(one.scope, Exit.void)
      expect(tool.cancels).toEqual([{ token: "work-1" }])
    }),
  )

  // Only an interrupt leaves a saved call for the next server: work whose wait failed, or that the user stopped, is
})

// A Code Mode durable tool whose wait reconnects to the same work in a fresh process. A server where full_codemode is
// off registers it as a direct tool, like shell.
const fakeSlow = (gate: Deferred.Deferred<void>, codemode = true) => {
  const starts: string[] = []
  const waits: Array<{ token: string }> = []
  const cancels: Array<{ token: string }> = []
  const info: Tool.Info = {
    name: "fake_slow",
    description: "Waits until the test lets it finish.",
    input: Schema.Struct({}),
    options: { codemode },
    execute: durable<{}, undefined, { token: string }>({
      start: () => Effect.sync(() => (starts.push("work-1"), { token: "work-1" })),
      wait: (data) =>
        Effect.sync(() => waits.push(data)).pipe(
          Effect.andThen(Deferred.await(gate)),
          Effect.as({ content: `waited on ${data.token}` }),
        ),
      cancel: (data) => Effect.sync(() => cancels.push(data)),
    }),
  }
  return {
    starts,
    waits,
    cancels,
    info,
    register: (services: ReturnType<LocationServiceMap.Interface["get"]>, scope: Scope.Scope) =>
      Tool.Service.use((tools) => tools.transform((editor) => editor.add(info))).pipe(
        Effect.provide(services),
        Scope.provide(scope),
      ),
  }
}

describe("Code Mode scripts across a graceful restart", () => {
  // A handoff can leave the job's recovery row for the next server. The foreground job's row is not written here,
  // so the pending-job tests add it.
  const insertRecoveryRow = (
    db: Database.Interface["db"],
    sessionID: Session.ID,
    jobID: string,
    status: "running" | "cancelled" = "running",
  ) =>
    db
      .insert(JobTable)
      .values({
        notification_id: SessionMessage.ID.create(),
        id: jobID,
        session_id: sessionID,
        child_session_id: null,
        kind: "codemode",
        title: "Code Mode script",
        status,
        output: null,
        error: null,
        recovery: { kind: "codemode", sessionID, jobID },
      })
      .run()
      .pipe(Effect.orDie)

  type Script = { readonly callID: string; readonly code: string }

  const bootScript = (
    built: Effect.Success<typeof world>,
    gate: Deferred.Deferred<void>,
    scripts: ReadonlyArray<Script> = [{ callID: "call-execute", code: "return await tools.fake_slow({})" }],
    version?: string,
    worker = false,
  ) =>
    Effect.gen(function* () {
      const tool = fakeSlow(gate)
      let turns = 0
      yield* built.llm.serve((request) =>
        request.tools.some((item) => item.name === "execute") && turns++ === 0
          ? TestLLM.toolCalls(
              ...scripts.map((script) =>
                StreamEvent.toolCall({ id: script.callID, name: "execute", input: { code: script.code } }),
              ),
            )
          : TestLLM.text("Done", "done"),
      )
      const first = yield* Scope.make()
      const store = yield* built.snapshots(first)
      const one = yield* built.server(first, undefined, undefined, version)
      const sessions = Context.get(one, Session.Service)
      const session = yield* create(sessions, built.project)
      if (worker) {
        const parent = yield* create(sessions, built.project)
        yield* built.db
          .update(SessionTable)
          .set({ parent_id: parent.id })
          .where(eq(SessionTable.id, session.id))
          .run()
          .pipe(Effect.orDie)
        yield* sessions
          .setMetadata({
            sessionID: session.id,
            metadata: {
              ...(session.metadata ?? {}),
              [CodeModeAgents.METADATA_KEY]: { childID: session.id, structured: false },
            },
          })
          .pipe(Effect.orDie)
      }
      const located = (app: Context.Context<LocationServiceMap.Service>) =>
        Context.get(app, LocationServiceMap.Service).get(session.location)
      yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located(one)))
      yield* tool.register(located(one), first)
      yield* sessions.prompt({ sessionID: session.id, text: "run it" })
      const slow = scripts.filter((script) => script.code.includes("tools.fake_slow"))
      yield* until(() => tool.waits.length === slow.length)
      // A script that does not wait settles before the handoff, leaving only the waiting calls running.
      yield* waitFor(() =>
        Effect.map(toolParts(sessions, session.id), (parts) =>
          scripts
            .filter((script) => !script.code.includes("tools.fake_slow"))
            .every((script) => parts.some((part) => part.id === script.callID && part.state.status === "completed")),
        ),
      )
      const calls = (yield* toolParts(sessions, session.id)).flatMap((part) => {
        if (part.name !== "execute" || part.state.status !== "running") return []
        const data = part.state.data as { runID?: string } | undefined
        return typeof data?.runID === "string" ? [{ callID: part.id, runID: data.runID }] : []
      })
      expect(calls).toHaveLength(slow.length)
      // With full Code Mode the run is the job, so its snapshot is found again by the job's ID.
      for (const call of calls) expect(call.runID).toStartWith("cm_")
      // The handoff ticket is prepared before the suspend, so the interrupted step leaves the calls running for the
      // next server instead of settling them as failed.
      expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
      expect(
        yield* Effect.forEach(
          calls,
          (call) =>
            CodeModeTool.suspend(call.runID).pipe(
              Effect.provideService(CodeModeSnapshots.Service, store),
              Effect.provideService(App.Service, App.make({ version })),
            ),
          { discard: false },
        ),
      ).toEqual(calls.map(() => true))
      yield* Scope.close(first, Exit.void)
      return { tool, session, calls, store, sessions }
    })

  const bootNext = (
    built: Effect.Success<typeof world>,
    session: Session.Info,
    tool: ReturnType<typeof fakeSlow>,
    version?: string,
    flagOn = true,
    activation = true,
    registerTool = true,
  ) =>
    Effect.gen(function* () {
      const second = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
      const app = yield* built.server(second, flagOn, undefined, version)
      const sessions = Context.get(app, Session.Service)
      const located = Context.get(app, LocationServiceMap.Service).get(session.location)
      if (activation) yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located))
      if (registerTool) yield* tool.register(located, second)
      return { app, sessions, services: located }
    })

  // A dead worker's saved execute run is discarded through the execute cancel, so the work it had running stops even
  // though no process will wait on it again.
  it.live("discards a suspended worker's saved execute run and stops its inner work", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls, store } = yield* bootScript(built, gate, undefined, undefined, true)
      const runID = calls[0]!.runID
      const { app } = yield* bootNext(built, session, tool)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* waitFor(() => Effect.sync(() => tool.cancels.length === 1))
      expect(tool.cancels).toEqual([{ token: "work-1" }])
      // The run was discarded, not resumed: its wait never started again and its snapshot is gone.
      expect(tool.waits).toHaveLength(1)
      expect(tool.starts).toEqual(["work-1"])
      expect(Option.isNone(yield* store.read(runID))).toBe(true)
    }),
  )

  // A worker whose turn settled before its marker closed leaves only its script job. That job names the saved run,
  // which is discarded through the execute cancel like a suspended worker's.
  it.live("discards a pending worker job's saved execute run and stops its inner work", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls, store } = yield* bootScript(built, gate, undefined, undefined, true)
      const runID = calls[0]!.runID
      yield* built.db
        .update(SessionTable)
        .set({ time_suspended: null })
        .where(eq(SessionTable.id, session.id))
        .run()
        .pipe(Effect.orDie)
      yield* insertRecoveryRow(built.db, session.id, runID)
      const { app } = yield* bootNext(built, session, tool)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* waitFor(() => Effect.sync(() => tool.cancels.length === 1))
      expect(tool.cancels).toEqual([{ token: "work-1" }])
      expect(tool.waits).toHaveLength(1)
      expect(tool.starts).toEqual(["work-1"])
      expect(Option.isNone(yield* store.read(runID))).toBe(true)
    }),
  )

  // The handoff ends the foreground job before its row is written, leaving only the running call and its snapshot.
  it.live("resumes a running execute call as its job and delivers its result once", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls } = yield* bootScript(built, gate)
      const runID = calls[0]!.runID
      const { app, sessions } = yield* bootNext(built, session, tool)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* until(() => tool.waits.length === 2)
      expect(tool.starts).toEqual(["work-1"])
      expect(yield* toolParts(sessions, session.id)).toMatchObject([
        {
          id: "call-execute",
          state: {
            status: "completed",
            content: [
              { type: "text", text: `Script ${runID} is still running; its result will arrive in this session.` },
            ],
            metadata: { jobID: runID },
          },
        },
      ])

      yield* Deferred.succeed(gate, undefined)
      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length > 0))
      // The outbox row is gone only after the notice is admitted, so a late duplicate cannot hide behind a sleep.
      yield* waitNoJobRow(built.db, runID)
      const notices = yield* codeModeNotices(sessions, session.id)
      expect(notices).toHaveLength(1)
      expect(notices[0]).toMatchObject({
        text: expect.stringContaining("waited on work-1"),
        metadata: { jobID: runID, state: "completed" },
      })
    }),
  )

  // I2's sweep protects by execute call ID: the resumed call's script still waits on its commands, while a shell
  // another, already settled call started is stopped and released as before.
  it.live("keeps a resumed script's shell and settles another call's shell after boot", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls } = yield* bootScript(built, gate, [
        { callID: "call-execute", code: "return await tools.fake_slow({})" },
        { callID: "call-settled", code: "return 1" },
      ])
      const { app, sessions, services } = yield* bootNext(built, session, tool)

      const locationScope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(locationScope, Exit.void))
      const shell = Context.get(yield* Layer.buildWithScope(services, locationScope), Shell.Service)
      const create = (callID: string) =>
        shell.create({
          shell: "/bin/sh",
          command: "sleep 60",
          cwd: "/tmp",
          retain: true,
          metadata: { sessionID: session.id, callID },
        })
      const [resumedShell, settledShell] = yield* Effect.all([create(calls[0]!.callID), create("call-settled")])

      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions
      yield* until(() => tool.waits.length === 2)

      const processOf = (id: string) => built.daemon.processes.find((item) => item.pipe?.metadata.id === id)
      const signals = (id: number) =>
        built.daemon.requests.flatMap((request) =>
          request.op === "signal" && request.id === id ? [request.signal] : [],
        )
      const kept = processOf(resumedShell.id)
      expect(kept?.lifecycle.status).toBe("running")
      expect(signals(kept?.id ?? 0)).toEqual([])
      expect(kept?.pipe?.metadata).toHaveProperty("retain", true)

      const settled = processOf(settledShell.id)
      expect(settled && signals(settled.id)).toContain("SIGTERM")
      expect(settled?.lifecycle.status).toBe("exited")
      // Released too, so the daemon may evict it.
      expect(settled?.pipe?.metadata).not.toHaveProperty("retain")

      yield* Deferred.succeed(gate, undefined)
      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length > 0))
    }),
  )

  // A planned update hands the script to a server of another version, which resumes it: only the run state format and
  // the program's own engine build decide whether a snapshot resumes.
  it.live("resumes a script saved by the previous OpenCode version", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls } = yield* bootScript(built, gate, undefined, "1.0.0")
      const runID = calls[0]!.runID
      const { app, sessions } = yield* bootNext(built, session, tool, "2.0.0")
      yield* Deferred.succeed(gate, undefined)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length > 0))
      const notices = yield* codeModeNotices(sessions, session.id)
      expect(notices).toHaveLength(1)
      expect(notices[0]).toMatchObject({
        text: expect.stringContaining("waited on work-1"),
        metadata: { jobID: runID, state: "completed" },
      })
      expect(tool.starts).toEqual(["work-1"])
    }),
  )

  it.live("resumes every running execute call in the session", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls } = yield* bootScript(built, gate, [
        { callID: "call-execute-1", code: "return await tools.fake_slow({})" },
        { callID: "call-execute-2", code: "return await tools.fake_slow({})" },
      ])
      const runIDs = calls.map((call) => call.runID)
      expect(new Set(runIDs).size).toBe(2)
      const { app, sessions } = yield* bootNext(built, session, tool)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* until(() => tool.waits.length === 4)
      expect(tool.starts).toEqual(["work-1", "work-1"])
      yield* Deferred.succeed(gate, undefined)
      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length === 2))
      for (const runID of runIDs) yield* waitNoJobRow(built.db, runID)
      const notices = yield* codeModeNotices(sessions, session.id)
      expect(notices).toHaveLength(2)
      expect(notices.map((notice) => notice.metadata?.jobID).sort()).toEqual([...runIDs].sort())
      expect((yield* toolParts(sessions, session.id)).filter((part) => part.state.status === "completed")).toHaveLength(
        2,
      )
    }),
  )

  it.live("resumes a pending codemode job under its own ID", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls } = yield* bootScript(built, gate)
      const runID = calls[0]!.runID
      const { app, sessions } = yield* bootNext(built, session, tool)
      yield* insertRecoveryRow(built.db, session.id, runID)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* until(() => tool.waits.length === 2)
      yield* Deferred.succeed(gate, undefined)
      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length > 0))
      yield* waitNoJobRow(built.db, runID)
      const notices = yield* codeModeNotices(sessions, session.id)
      expect(notices).toHaveLength(1)
      expect(notices[0]).toMatchObject({
        text: expect.stringContaining("waited on work-1"),
        metadata: { jobID: runID, state: "completed" },
      })
      expect(tool.starts).toEqual(["work-1"])
    }),
  )

  it.live("cancelling a resumed job stops its script and inner work and delivers its cancelled notice", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls, store } = yield* bootScript(built, gate)
      const runID = calls[0]!.runID
      const { app, sessions } = yield* bootNext(built, session, tool)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions
      yield* until(() => tool.waits.length === 2)
      expect(tool.cancels).toEqual([])

      const jobs = Context.get(app, Job.Service)
      yield* jobs.cancel(runID)
      yield* waitFor(() => Effect.sync(() => tool.cancels.length === 1))
      // The script's inner durable work is stopped and its snapshot and local run are gone.
      expect(tool.cancels).toEqual([{ token: "work-1" }])
      expect(Option.isNone(yield* store.read(runID))).toBe(true)
      expect(yield* CodeModeTool.suspend(runID).pipe(Effect.provideService(CodeModeSnapshots.Service, store))).toBe(
        false,
      )
      yield* sessions.wait(session.id)
      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length === 1))
      expect((yield* codeModeNotices(sessions, session.id))[0]).toMatchObject({
        metadata: { jobID: runID, state: "cancelled" },
      })
      // A caller cancel is a terminal notice, so its outbox row is completed.
      yield* waitNoJobRow(built.db, runID)
    }),
  )

  it.live("does not resume a codemode job the user cancelled", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls, store } = yield* bootScript(built, gate)
      const runID = calls[0]!.runID
      const { app, sessions } = yield* bootNext(built, session, tool)
      yield* insertRecoveryRow(built.db, session.id, runID, "cancelled")
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length > 0))
      yield* waitNoJobRow(built.db, runID)
      expect(tool.waits).toHaveLength(1)
      expect(tool.starts).toEqual(["work-1"])
      const notices = yield* codeModeNotices(sessions, session.id)
      expect(notices).toHaveLength(1)
      expect(notices[0]).toMatchObject({ metadata: { jobID: runID, state: "cancelled" } })
      // The cancel drops the snapshot, so a later sweep cannot resume the call through its leftover part.
      expect(Option.isNone(yield* store.read(runID))).toBe(true)
      expect(tool.cancels).toEqual([{ token: "work-1" }])
    }),
  )

  it.live("reports a codemode job interrupted when its snapshot is missing", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls, store } = yield* bootScript(built, gate)
      const runID = calls[0]!.runID
      const { app, sessions, services } = yield* bootNext(built, session, tool)
      // The job row survives the restart and its call still reads as running, but no snapshot can resume it. Its
      // shell must be stopped and released rather than protected as a resumable script's.
      const locationScope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(locationScope, Exit.void))
      const shell = Context.get(yield* Layer.buildWithScope(services, locationScope), Shell.Service)
      const command = yield* shell.create({
        shell: "/bin/sh",
        command: "sleep 60",
        cwd: "/tmp",
        retain: true,
        metadata: { sessionID: session.id, callID: calls[0]!.callID },
      })
      yield* store.remove(runID)
      yield* insertRecoveryRow(built.db, session.id, runID)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length > 0))
      const notices = yield* codeModeNotices(sessions, session.id)
      expect(notices).toHaveLength(1)
      expect(notices[0]).toMatchObject({
        text: expect.stringContaining("Interrupted by server restart."),
        metadata: { jobID: runID, state: "cancelled" },
      })
      // The notice settles the execute part, so a second crash cannot report the same run again.
      expect((yield* toolParts(sessions, session.id)).filter((part) => part.state.status === "running")).toEqual([])
      expect(tool.waits).toHaveLength(1)
      expect(tool.starts).toEqual(["work-1"])
      const process = built.daemon.processes.find((item) => item.pipe?.metadata.id === command.id)
      expect(
        process && built.daemon.requests.some((request) => request.op === "signal" && request.id === process.id),
      ).toBe(true)
      expect(process?.pipe?.metadata).not.toHaveProperty("retain")
    }),
  )

  it.live("discards a codemode job's snapshot when no call is left to report", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls, store } = yield* bootScript(built, gate)
      const runID = calls[0]!.runID
      // The part is gone (dropped or compacted away), so only the job row names the run and nothing can resume it.
      yield* built.db
        .delete(SessionPartTable)
        .where(eq(SessionPartTable.call_id, calls[0]!.callID))
        .run()
        .pipe(Effect.orDie)
      const { app, sessions } = yield* bootNext(built, session, tool)
      yield* insertRecoveryRow(built.db, session.id, runID)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length > 0))
      const notices = yield* codeModeNotices(sessions, session.id)
      expect(notices).toHaveLength(1)
      expect(notices[0]).toMatchObject({
        text: expect.stringContaining("Interrupted by server restart."),
        metadata: { jobID: runID, state: "cancelled" },
      })
      expect(Option.isNone(yield* store.read(runID))).toBe(true)
      expect(tool.waits).toHaveLength(1)
      expect(tool.cancels).toEqual([{ token: "work-1" }])
      // The notice settles the running part too, so no later sweep reports the same run again.
      expect((yield* toolParts(sessions, session.id)).filter((part) => part.state.status === "running")).toEqual([])
    }),
  )

  // An idle session has no claim left to resume, so its Code Mode interruption notice is the only thing that can
  // wake it; otherwise it waits in the inbox until the user sends another prompt.
  it.live("wakes an idle session when a running codemode job's snapshot is missing", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls, store } = yield* bootScript(built, gate)
      const runID = calls[0]!.runID
      yield* store.remove(runID)
      // The turn ended before the crash, so no claim is left for the restart sweep to resume.
      yield* built.db
        .update(SessionTable)
        .set({ time_suspended: null })
        .where(eq(SessionTable.id, session.id))
        .run()
        .pipe(Effect.orDie)
      yield* insertRecoveryRow(built.db, session.id, runID)
      const { app, sessions } = yield* bootNext(built, session, tool)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length > 0))
      yield* waitNoJobRow(built.db, runID)
      const notices = yield* codeModeNotices(sessions, session.id)
      expect(notices).toHaveLength(1)
      expect(notices[0]).toMatchObject({
        text: expect.stringContaining("Interrupted by server restart."),
        metadata: { jobID: runID, state: "cancelled" },
      })
    }),
  )

  // A worker is never revived by a recovery notice: its owner may still be waiting for it, and its result belongs to
  // that owner's turn.
  it.live("does not wake a worker session for a codemode job that cannot resume", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls, store } = yield* bootScript(built, gate, undefined, undefined, true)
      const runID = calls[0]!.runID
      // A live handle keeps recovery from classifying the worker as a dead tree, so its job is recovered normally.
      CodeModeAgents.openWorker(session.id)
      yield* Effect.addFinalizer(() => Effect.sync(() => CodeModeAgents.releaseWorker(session.id)))
      yield* store.remove(runID)
      yield* built.db
        .update(SessionTable)
        .set({ time_suspended: null })
        .where(eq(SessionTable.id, session.id))
        .run()
        .pipe(Effect.orDie)
      yield* insertRecoveryRow(built.db, session.id, runID)
      const { app, sessions } = yield* bootNext(built, session, tool)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions
      // Joins a drain if the notice started one; a worker keeps its notice until its own turn takes it.
      yield* sessions.wait(session.id)

      expect(yield* codeModeNotices(sessions, session.id)).toHaveLength(0)
      // The notice is still admitted for the worker's own turn to pick up.
      const admitted = yield* built.db
        .select({ id: SessionInboxTable.id })
        .from(SessionInboxTable)
        .where(eq(SessionInboxTable.session_id, session.id))
        .all()
        .pipe(Effect.orDie)
      expect(admitted).toHaveLength(1)
    }),
  )

  it.live("reports a running execute call interrupted when its snapshot is missing and no job row survives", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls, store } = yield* bootScript(built, gate)
      const runID = calls[0]!.runID
      const { app, sessions } = yield* bootNext(built, session, tool)
      yield* store.remove(runID)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length > 0))
      const notices = yield* codeModeNotices(sessions, session.id)
      expect(notices).toHaveLength(1)
      // The notice ID is the run's own ascending ID, so it sorts with the session's messages and a later boot reuses it.
      expect(notices[0]).toMatchObject({
        id: `msg_${runID.slice("cm_".length)}`,
        text: expect.stringContaining("Interrupted by server restart."),
        metadata: { jobID: runID, state: "cancelled" },
      })
      // Nothing waits on the call again, so its part is settled instead of staying running.
      expect((yield* toolParts(sessions, session.id)).filter((part) => part.state.status === "running")).toEqual([])
      expect(tool.waits).toHaveLength(1)
      expect(tool.starts).toEqual(["work-1"])

      // A second restart finds no running part, so it neither resumes the call nor repeats the notice.
      const again = yield* bootNext(built, session, tool)
      yield* Context.get(again.app, SessionRestart.Service).resumeSuspendedSessions
      yield* again.sessions.wait(session.id)
      expect(yield* codeModeNotices(again.sessions, session.id)).toHaveLength(1)
      expect(tool.waits).toHaveLength(1)
    }),
  )

  it.live("discards a snapshot in another run state format and reports the script interrupted once", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session, calls, store } = yield* bootScript(built, gate)
      const runID = calls[0]!.runID
      // Builds before the run state format saved their OpenCode version in its place.
      const saved = Option.getOrThrow(yield* store.read(runID))
      yield* store.write(runID, { ...saved.header, fingerprint: "1.0.0" }, saved.bytes).pipe(Effect.orDie)
      const { app, sessions } = yield* bootNext(built, session, tool)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* waitFor(() => Effect.map(codeModeNotices(sessions, session.id), (notices) => notices.length > 0))
      const notices = yield* codeModeNotices(sessions, session.id)
      expect(notices).toHaveLength(1)
      expect(notices[0]).toMatchObject({
        id: `msg_${runID.slice("cm_".length)}`,
        text: expect.stringContaining("Interrupted by server restart."),
        metadata: { jobID: runID, state: "cancelled" },
      })
      // This build cannot resume its run state, so its snapshot is discarded through the cancel and the saved work is
      // never reconnected.
      expect(Option.isNone(yield* store.read(runID))).toBe(true)
      expect(tool.waits).toHaveLength(1)
      expect(tool.starts).toEqual(["work-1"])
      expect((yield* toolParts(sessions, session.id)).filter((part) => part.state.status === "running")).toEqual([])
      expect(tool.cancels).toEqual([{ token: "work-1" }])
    }),
  )

  it.live("discards a saved script without resuming it when full_codemode is off", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { session, calls, store } = yield* bootScript(built, gate)
      const runID = calls[0]!.runID
      // With the flag off the new server registers a durable tool as direct, like shell, not in the Code Mode inventory.
      const tool = fakeSlow(gate, false)
      const { app, sessions } = yield* bootNext(built, session, tool, undefined, false)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions
      yield* sessions.wait(session.id)

      expect(Option.isNone(yield* store.read(runID))).toBe(true)
      expect(tool.waits).toHaveLength(0)
      expect(tool.starts).toEqual([])
      // The registry still finds the saved tool, so the work its snapshot named is stopped.
      expect(tool.cancels).toEqual([{ token: "work-1" }])
      // Without the flag there is no Code Mode restart notice, as on dev.
      expect(yield* codeModeNotices(sessions, session.id)).toHaveLength(0)
    }),
  )

  it.live("runs the outer execute after hook once when a resumed script settles", () =>
    Effect.gen(function* () {
      const built = yield* world
      const gate = yield* Deferred.make<void>()
      const { tool, session } = yield* bootScript(built, gate)
      const { app, services } = yield* bootNext(built, session, tool)
      const after: Array<{ tool: string; status: string; input: unknown }> = []
      const settled = yield* Deferred.make<void>()
      yield* PluginHooks.Service.use((hooks) =>
        hooks.register("tool", "execute.after", (event) =>
          Effect.sync(() => {
            if (event.tool !== "execute") return
            after.push({ tool: event.tool, status: event.status, input: event.input })
            Deferred.doneUnsafe(settled, Exit.void)
          }),
        ),
      ).pipe(Effect.provide(services))
      yield* Deferred.succeed(gate, undefined)
      yield* Context.get(app, SessionRestart.Service).resumeSuspendedSessions

      yield* Deferred.await(settled)
      expect(after).toEqual([
        { tool: "execute", status: "completed", input: { code: "return await tools.fake_slow({})" } },
      ])
    }),
  )

  // A durable agent() call in flight is a child session whose only resumer is the resumed script's wait. Boot must
  // leave its claim and marker alone so that wait reconnects to it and delivers its result exactly once.
  it.live(
    "keeps a durable agent() child when its script resumes and delivers the result once",
    () =>
      Effect.gen(function* () {
        const built = yield* world
        const childStarted = yield* Deferred.make<void>()
        const childResumed = yield* Deferred.make<void>()
        const childRelease = yield* Deferred.make<void>()
        let turns = 0
        let childTurns = 0
        const isChild = (request: LLMRequest) =>
          JSON.stringify(request.messages).includes("You are a subagent started by a Code Mode script")
        yield* built.llm.serve((request) => {
          if (isChild(request)) {
            childTurns += 1
            if (childTurns === 1)
              return Stream.fromEffect(Deferred.succeed(childStarted, undefined)).pipe(
                Stream.flatMap(() => Stream.never),
              )
            return Stream.fromEffect(Deferred.succeed(childResumed, undefined)).pipe(
              Stream.flatMap(() => Stream.fromEffect(Deferred.await(childRelease))),
              Stream.flatMap(() => Stream.fromIterable(TestLLM.text("child-done", "child-done"))),
            )
          }
          // The title and other side calls share this model; only the session's own request offers execute.
          if (!request.tools.some((tool) => tool.name === "execute")) return TestLLM.text("Done", "done")
          turns += 1
          return turns === 1
            ? TestLLM.toolCall("call-execute", "execute", {
                code: 'return await agent("Check the draft", { agent: "general" })',
              })
            : TestLLM.text("Done", "done")
        })
        const first = yield* Scope.make()
        const store = yield* built.snapshots(first)
        const one = yield* built.server(first, true, undefined, undefined, "full_codemode,codemode_agents")
        const sessions = Context.get(one, Session.Service)
        const session = yield* create(sessions, built.project)
        const located = Context.get(one, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located))
        yield* sessions.prompt({ sessionID: session.id, text: "run it" })
        yield* Deferred.await(childStarted)
        const runID = (yield* toolParts(sessions, session.id)).flatMap((part) => {
          if (part.name !== "execute" || part.state.status !== "running") return []
          const data = part.state.data as { runID?: string } | undefined
          return typeof data?.runID === "string" ? [data.runID] : []
        })[0]
        if (runID === undefined) return yield* Effect.die(new Error("execute saved no run ID"))
        expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
        expect(yield* suspendRun(store, runID)).toBe(true)
        yield* Scope.close(first, Exit.void)

        const second = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
        const two = yield* built.server(second, true, undefined, undefined, "full_codemode,codemode_agents")
        const resumed = Context.get(two, Session.Service)
        const next = Context.get(two, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(next))
        yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions

        // The resumed script's wait has reconnected to the child, which is running its next turn.
        yield* Deferred.await(childResumed)
        const [child] = (yield* resumed.list({ parentID: session.id })).data
        expect(child).toBeDefined()
        expect(CodeModeAgents.isClosedWorker(child!.id, child!.metadata)).toBe(false)
        expect(CodeModeAgents.sessionMarker(child!.id, child!.metadata)).toMatchObject({
          kind: "agent",
          structured: false,
        })
        // The claim is still the child's: only the resumed wait may finish it and close the child.
        const claim = yield* built.db
          .select({ suspended: SessionTable.time_suspended })
          .from(SessionTable)
          .where(eq(SessionTable.id, child!.id))
          .get()
          .pipe(Effect.orDie)
        expect(claim?.suspended).not.toBeNull()

        yield* Deferred.succeed(childRelease, undefined)
        yield* waitFor(() => Effect.map(codeModeNotices(resumed, session.id), (notices) => notices.length > 0))
        yield* waitNoJobRow(built.db, runID)
        const notices = yield* codeModeNotices(resumed, session.id)
        expect(notices).toHaveLength(1)
        expect(notices[0]).toMatchObject({
          text: expect.stringContaining("child-done"),
          metadata: { jobID: runID, state: "completed" },
        })
        const [finished] = (yield* resumed.list({ parentID: session.id })).data
        expect(CodeModeAgents.isClosedWorker(finished!.id, finished!.metadata)).toBe(true)
        yield* Effect.sleep(25)
        expect(yield* codeModeNotices(resumed, session.id)).toHaveLength(1)
      }),
    30_000,
  )

  // A kept agent() child is not dead: the shell call it had in flight is taken over as an ordinary suspended
  // session's work before the resumed parent's wait reconnects to the child.
  it.live(
    "resumes a kept agent() child with its shell call still in flight",
    () =>
      Effect.gen(function* () {
        const built = yield* world
        const childRelease = yield* Deferred.make<void>()
        const childResumed = yield* Deferred.make<void>()
        let parentTurns = 0
        let childTurns = 0
        const isChild = (request: LLMRequest) =>
          JSON.stringify(request.messages).includes("You are a subagent started by a Code Mode script")
        yield* built.llm.serve((request) => {
          if (isChild(request)) {
            childTurns += 1
            if (childTurns === 1) return TestLLM.toolCall("call-child-shell", "shell", { command: "sleep 60" })
            return Stream.fromEffect(Deferred.succeed(childResumed, undefined)).pipe(
              Stream.flatMap(() => Stream.fromEffect(Deferred.await(childRelease))),
              Stream.flatMap(() => Stream.fromIterable(TestLLM.text("child-done", "child-done"))),
            )
          }
          // The title and other side calls share this model; only the session's own request offers execute.
          if (!request.tools.some((item) => item.name === "execute")) return TestLLM.text("Done", "done")
          parentTurns += 1
          return parentTurns === 1
            ? TestLLM.toolCall("call-execute", "execute", {
                code: 'return await agent("Check the draft", { agent: "general" })',
              })
            : TestLLM.text("Done", "done")
        })
        const first = yield* Scope.make()
        const store = yield* built.snapshots(first)
        const one = yield* built.server(first, true, undefined, undefined, "full_codemode,codemode_agents")
        const sessions = Context.get(one, Session.Service)
        const session = yield* create(sessions, built.project)
        const located = Context.get(one, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located))
        yield* sessions.prompt({ sessionID: session.id, text: "run it" })
        // The child's shell command is running in the daemon when the handoff starts.
        yield* waitFor(() =>
          Effect.sync(() =>
            built.daemon.processes.some(
              (item) =>
                item.mode === "pipe" &&
                item.lifecycle.status === "running" &&
                item.pipe?.metadata.command === "sleep 60",
            ),
          ),
        )
        const parentRun = (yield* toolParts(sessions, session.id)).flatMap((part) => {
          if (part.name !== "execute" || part.state.status !== "running") return []
          const data = part.state.data as { runID?: string } | undefined
          return typeof data?.runID === "string" ? [data.runID] : []
        })[0]
        if (parentRun === undefined) return yield* Effect.die(new Error("execute saved no run ID"))
        expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
        expect(yield* suspendRun(store, parentRun)).toBe(true)
        yield* Scope.close(first, Exit.void)

        const second = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
        const two = yield* built.server(second, true, undefined, undefined, "full_codemode,codemode_agents")
        const resumed = Context.get(two, Session.Service)
        const next = Context.get(two, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(next))
        yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions

        const [child] = (yield* resumed.list({ parentID: session.id })).data
        // The child's running shell call settles as moved to the background before the parent's wait reconnects.
        expect((yield* toolParts(resumed, child!.id)).find((part) => part.id === "call-child-shell")).toMatchObject({
          id: "call-child-shell",
          state: {
            status: "completed",
            content: [
              { type: "text", text: expect.stringContaining("Command moved to the background") },
              { type: "text", text: expect.any(String) },
            ],
            metadata: { status: "running" },
          },
        })
        // The claim is still the child's: only the resumed wait may finish it and close the child.
        const claim = yield* built.db
          .select({ suspended: SessionTable.time_suspended })
          .from(SessionTable)
          .where(eq(SessionTable.id, child!.id))
          .get()
          .pipe(Effect.orDie)
        expect(claim?.suspended).not.toBeNull()
        expect(CodeModeAgents.isClosedWorker(child!.id, child!.metadata)).toBe(false)

        // The resumed script's wait has reconnected to the child, which is running its next turn.
        yield* Deferred.await(childResumed)
        yield* Deferred.succeed(childRelease, undefined)
        yield* waitFor(() => Effect.map(codeModeNotices(resumed, session.id), (notices) => notices.length > 0))
        yield* waitNoJobRow(built.db, parentRun)
        expect(yield* codeModeNotices(resumed, session.id)).toMatchObject([
          { text: expect.stringContaining("child-done"), metadata: { jobID: parentRun, state: "completed" } },
        ])
        const [finished] = (yield* resumed.list({ parentID: session.id })).data
        expect(CodeModeAgents.isClosedWorker(finished!.id, finished!.metadata)).toBe(true)
        yield* Effect.sleep(25)
        expect(yield* codeModeNotices(resumed, session.id)).toHaveLength(1)
      }),
    30_000,
  )
  // Two execute calls in one session, each with an agent() child. Only one run has a snapshot to resume, so only that
  // run's child may be kept; the other child belongs to a run this boot reports interrupted and must close.
  it.live(
    "keeps only the agent() child whose exact run resumed and releases the other run's child",
    () =>
      Effect.gen(function* () {
        const built = yield* world
        const childTurns = new Map<string, number>()
        let parentTurns = 0
        const isChild = (request: LLMRequest) =>
          JSON.stringify(request.messages).includes("You are a subagent started by a Code Mode script")
        yield* built.llm.serve((request) => {
          if (isChild(request)) {
            const body = JSON.stringify(request.messages)
            const label = body.includes("Check A") ? "A" : "B"
            const turns = (childTurns.get(label) ?? 0) + 1
            childTurns.set(label, turns)
            return turns === 1 ? Stream.never : TestLLM.text("child-" + label + "-done", "child-" + label + "-done")
          }
          // The title and other side calls share this model; only the session's own request offers execute.
          if (!request.tools.some((item) => item.name === "execute")) return TestLLM.text("Done", "done")
          parentTurns += 1
          return parentTurns === 1
            ? TestLLM.toolCalls(
                StreamEvent.toolCall({
                  id: "call-execute-a",
                  name: "execute",
                  input: { code: 'return await agent("Check A", { agent: "general" })' },
                }),
                StreamEvent.toolCall({
                  id: "call-execute-b",
                  name: "execute",
                  input: { code: 'return await agent("Check B", { agent: "general" })' },
                }),
              )
            : TestLLM.text("Done", "done")
        })
        const runs = (
          parts: ReadonlyArray<{ name: string; state: { status: string; data?: unknown; input?: unknown } }>,
        ) =>
          parts.flatMap((part) => {
            if (part.name !== "execute" || part.state.status !== "running") return []
            const data = part.state.data as { runID?: unknown } | undefined
            if (typeof data?.runID !== "string") return []
            const code = (part.state.input as { code?: unknown } | undefined)?.code
            return [{ runID: data.runID, ...(typeof code === "string" ? { code } : {}) }]
          })
        const first = yield* Scope.make()
        const store = yield* built.snapshots(first)
        const one = yield* built.server(first, true, undefined, undefined, "full_codemode,codemode_agents")
        const sessions = Context.get(one, Session.Service)
        const session = yield* create(sessions, built.project)
        const located = Context.get(one, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located))
        yield* sessions.prompt({ sessionID: session.id, text: "run both" })
        yield* waitFor(() => sessions.list({ parentID: session.id }).pipe(Effect.map((list) => list.data.length === 2)))
        const parentRuns = runs(yield* toolParts(sessions, session.id))
        const runA = parentRuns.find((run) => run.code?.includes("Check A"))
        const runB = parentRuns.find((run) => run.code?.includes("Check B"))
        if (runA === undefined || runB === undefined) return yield* Effect.die(new Error("missing execute runs"))
        const children = (yield* sessions.list({ parentID: session.id })).data
        const childByRun = new Map(
          children.flatMap((child) => {
            const marker = CodeModeAgents.sessionMarker(child.id, child.metadata)
            return marker?.runID === undefined ? [] : [[marker.runID, child] as const]
          }),
        )
        expect(childByRun.get(runA.runID)?.id).toBeDefined()
        expect(childByRun.get(runB.runID)?.id).toBeDefined()
        expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
        const [suspendedA, suspendedB] = yield* Effect.all(
          [suspendRun(store, runA.runID), suspendRun(store, runB.runID)],
          { concurrency: 2 },
        )
        expect(suspendedA).toBe(true)
        expect(suspendedB).toBe(true)
        // The second run has nothing to resume, so its child has nobody left to wait on it.
        yield* store.remove(runB.runID)
        yield* Scope.close(first, Exit.void)

        const second = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
        const two = yield* built.server(second, true, undefined, undefined, "full_codemode,codemode_agents")
        const resumed = Context.get(two, Session.Service)
        const next = Context.get(two, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(next))
        yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions

        yield* waitFor(() => codeModeNotices(resumed, session.id).pipe(Effect.map((notices) => notices.length >= 2)))
        const notices = yield* codeModeNotices(resumed, session.id)
        expect(notices).toMatchObject(
          expect.arrayContaining([
            { text: expect.stringContaining("child-A-done"), metadata: { jobID: runA.runID, state: "completed" } },
          ]),
        )
        // The resumed run's child ran its next turn.
        expect(childTurns.get("A")).toBe(2)
        const childA = childByRun.get(runA.runID)!
        const childB = childByRun.get(runB.runID)!
        const settledA = yield* resumed.get(childA.id)
        const settledB = yield* resumed.get(childB.id)
        expect(CodeModeAgents.isClosedWorker(settledA.id, settledA.metadata)).toBe(true)
        expect(CodeModeAgents.isClosedWorker(settledB.id, settledB.metadata)).toBe(true)
        const claimB = yield* built.db
          .select({ suspended: SessionTable.time_suspended })
          .from(SessionTable)
          .where(eq(SessionTable.id, childB.id))
          .get()
          .pipe(Effect.orDie)
        expect(claimB?.suspended).toBeNull()
        // The run with no snapshot was reported interrupted, and its child never resumed.
        expect(childTurns.get("B")).toBe(1)
        expect(yield* codeModeNotices(resumed, session.id)).toHaveLength(2)
      }),
    30_000,
  )

  // A resumed agent() child can end its next turn before its own resumed script job does. The job's notice wakes the
  // child for another turn, so the wait must read that turn instead of closing the child on its interim text.
  it.live(
    "waits for a resumed agent() child's own background job before reading its reply",
    () =>
      Effect.gen(function* () {
        const built = yield* world
        const gate = yield* Deferred.make<void>()
        const tool = fakeSlow(gate)
        let parentTurns = 0
        let childTurns = 0
        const isChild = (request: LLMRequest) =>
          JSON.stringify(request.messages).includes("You are a subagent started by a Code Mode script")
        yield* built.llm.serve((request) => {
          if (isChild(request)) {
            childTurns += 1
            if (childTurns === 1)
              return TestLLM.toolCall("call-child-execute", "execute", {
                code: "return await tools.fake_slow({})",
              })
            // The resumed turn ends while its own script job still waits on the gate.
            if (childTurns === 2) return TestLLM.text("Still running", "still running")
            return TestLLM.text("child-final", "child-final")
          }
          // The title and other side calls share this model; only the session's own request offers execute.
          if (!request.tools.some((item) => item.name === "execute")) return TestLLM.text("Done", "done")
          parentTurns += 1
          return parentTurns === 1
            ? TestLLM.toolCall("call-execute", "execute", {
                code: 'return await agent("Check the draft", { agent: "general" })',
              })
            : TestLLM.text("Done", "done")
        })
        const first = yield* Scope.make()
        const store = yield* built.snapshots(first)
        const one = yield* built.server(first, true, undefined, undefined, "full_codemode,codemode_agents")
        const sessions = Context.get(one, Session.Service)
        const session = yield* create(sessions, built.project)
        const located = Context.get(one, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located))
        yield* tool.register(located, first)
        yield* sessions.prompt({ sessionID: session.id, text: "run it" })
        // The child's own script has started and is waiting on the gate.
        yield* until(() => tool.waits.length === 1)
        const [child] = (yield* sessions.list({ parentID: session.id })).data
        if (child === undefined) return yield* Effect.die(new Error("agent() started no child"))
        const runs = (sessionID: Session.ID) =>
          toolParts(sessions, sessionID).pipe(
            Effect.map((parts) =>
              parts.flatMap((part) => {
                if (part.name !== "execute" || part.state.status !== "running") return []
                const data = part.state.data as { runID?: unknown } | undefined
                return typeof data?.runID === "string" ? [data.runID] : []
              }),
            ),
          )
        const [parentRun] = yield* runs(session.id)
        const childRun = (yield* runs(child.id))[0]
        if (parentRun === undefined || childRun === undefined)
          return yield* Effect.die(new Error("execute saved no run ID"))
        expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
        expect(yield* suspendRun(store, childRun)).toBe(true)
        expect(yield* suspendRun(store, parentRun)).toBe(true)
        yield* Scope.close(first, Exit.void)

        const second = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
        const two = yield* built.server(second, true, undefined, undefined, "full_codemode,codemode_agents")
        const resumed = Context.get(two, Session.Service)
        const next = Context.get(two, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(next))
        yield* tool.register(next, second)
        yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions

        const childText = () =>
          resumed.context(child.id).pipe(
            Effect.orDie,
            Effect.map((messages) =>
              messages.flatMap((message) =>
                message.type === "assistant"
                  ? message.content.flatMap((part) => (part.type === "text" ? [part.text] : []))
                  : [],
              ),
            ),
          )
        // The child's resumed script is still waiting on the gate when its interim turn ends.
        yield* until(() => tool.waits.length === 2)
        yield* waitFor(() => Effect.map(childText(), (text) => text.includes("Still running")))
        // The wait has read the interim turn by now. Without waiting for the child's job it closes the child here,
        // cancelling the script that is still running.
        yield* sessions.wait(child.id).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
        yield* Effect.sleep(25)
        expect(tool.cancels).toEqual([])
        yield* Deferred.succeed(gate, undefined)
        yield* waitFor(() => Effect.map(codeModeNotices(resumed, session.id), (notices) => notices.length > 0))
        const notices = yield* codeModeNotices(resumed, session.id)
        expect(notices).toHaveLength(1)
        // The parent receives the child's final turn, not the interim text it ended while its script still ran.
        expect(notices[0]?.text).toContain("child-final")
        expect(notices[0]?.text).not.toContain("Still running")
        expect(notices[0]?.metadata).toMatchObject({ jobID: parentRun, state: "completed" })
      }),
    30_000,
  )

  // A durable agent() child that delegated through SubagentTool to a grandchild must keep that grandchild and wait
  // for it after a restart: its job is registered before the resumed script waits, and the sweep does not kill it.
  it.live(
    "keeps a SubagentTool grandchild of a kept agent() child alive across restart and waits for it",
    () =>
      Effect.gen(function* () {
        const built = yield* world
        const grandchildStarted = yield* Deferred.make<void>()
        const grandchildResumed = yield* Deferred.make<void>()
        const grandchildGate = yield* Deferred.make<void>()
        let parentTurns = 0
        let childTurns = 0
        let grandchildTurns = 0
        yield* built.llm.serve((request) => {
          const body = JSON.stringify(request.messages)
          if (body.includes("Run the slow grandchild") && body.includes("spawned by another session")) {
            grandchildTurns += 1
            if (grandchildTurns === 1)
              return Stream.fromEffect(Deferred.succeed(grandchildStarted, undefined)).pipe(
                Stream.flatMap(() => Stream.never),
              )
            return Stream.fromEffect(Deferred.succeed(grandchildResumed, undefined)).pipe(
              Stream.flatMap(() => Stream.fromEffect(Deferred.await(grandchildGate))),
              Stream.flatMap(() => Stream.fromIterable(TestLLM.text("grandchild done", "grandchild-done"))),
            )
          }
          if (body.includes("You are a subagent started by a Code Mode script") && body.includes("Check the draft")) {
            childTurns += 1
            if (childTurns === 1)
              return TestLLM.toolCall("call-subagent", "subagent", {
                agent: "general",
                description: "slow grandchild",
                prompt: "Run the slow grandchild",
              })
            if (childTurns === 2) return TestLLM.text("child interim", "child-interim")
            return TestLLM.text("child final", "child-final")
          }
          if (!request.tools.some((tool) => tool.name === "execute")) return TestLLM.text("Done", "done")
          parentTurns += 1
          return parentTurns === 1
            ? TestLLM.toolCall("call-execute", "execute", {
                code: 'return await agent("Check the draft", { agent: "general" })',
              })
            : TestLLM.text("Done", "done")
        })
        const flags = "full_codemode,codemode_agents,subagent_join"
        const first = yield* Scope.make()
        const store = yield* built.snapshots(first)
        const one = yield* built.server(first, true, undefined, undefined, flags)
        const sessions = Context.get(one, Session.Service)
        const session = yield* create(sessions, built.project)
        const located = Context.get(one, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located))
        yield* sessions.prompt({ sessionID: session.id, text: "run it" })
        yield* Deferred.await(grandchildStarted)
        yield* waitFor(() =>
          sessions.list({ parentID: session.id }).pipe(
            Effect.map((list) => list.data.some((child) => child.agent === Agent.ID.make("general"))),
          ),
        )
        const [agentChild] = (yield* sessions.list({ parentID: session.id })).data
        if (agentChild === undefined) return yield* Effect.die(new Error("agent() started no child"))
        yield* waitFor(() =>
          sessions.context(agentChild.id).pipe(
            Effect.orDie,
            Effect.map((messages) =>
              messages.some(
                (message) =>
                  message.type === "assistant" &&
                  message.content.some((part) => part.type === "text" && part.text.includes("child interim")),
              ),
            ),
          ),
        )
        const parentRun = (yield* toolParts(sessions, session.id)).flatMap((part) => {
          if (part.name !== "execute" || part.state.status !== "running") return []
          const data = part.state.data as { runID?: unknown } | undefined
          return typeof data?.runID === "string" ? [data.runID] : []
        })[0]
        if (parentRun === undefined) return yield* Effect.die(new Error("execute saved no run ID"))
        expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
        expect(yield* suspendRun(store, parentRun)).toBe(true)
        yield* Scope.close(first, Exit.void)

        const second = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
        const two = yield* built.server(second, true, undefined, undefined, flags)
        const resumed = Context.get(two, Session.Service)
        const next = Context.get(two, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(next))
        yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions

        // The grandchild survived restart and is running its resumed turn; the parent wait has not closed its child.
        const resumedTurn = yield* Deferred.await(grandchildResumed).pipe(Effect.timeoutOption("3 seconds"))
        expect(Option.isSome(resumedTurn)).toBe(true)
        const keptChild = yield* resumed.get(agentChild.id)
        expect(CodeModeAgents.isClosedWorker(keptChild.id, keptChild.metadata)).toBe(false)
        expect(yield* codeModeNotices(resumed, session.id)).toEqual([])
        yield* Deferred.succeed(grandchildGate, undefined)
        yield* waitFor(() => Effect.map(codeModeNotices(resumed, session.id), (notices) => notices.length > 0))
        const notices = yield* codeModeNotices(resumed, session.id)
        expect(notices).toHaveLength(1)
        expect(notices[0]?.text).toContain("child final")
        expect(notices[0]?.metadata).toMatchObject({ jobID: parentRun, state: "completed" })
      }),
    30_000,
  )
})
