// A foreground shell call across a graceful restart, through the whole app: server 1 runs the turn, prepares a
// handoff and is torn down mid-call, server 2 recovers the command from the same process daemon and resumes the session.
import { describe, expect } from "bun:test"
import path from "path"
import { Context, Effect, Exit, Fiber, Layer, Scope } from "effect"
import type { ChildProcess } from "effect/process"
import { AI } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Plugin } from "@opencode/core/plugin"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { Shell } from "@opencode/core/shell"
import { Tool, CallID, durablePhases } from "@opencode/core/tool"
import { Environment } from "@opencode/core/environment/index"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { fakeDaemon } from "./fixture/persistent-pty-daemon"
import { recordingEnvironmentLayer } from "./fixture/environment"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { noToolCalls, toolIdentity } from "./lib/tool"
import { languageModel } from "../../ai/test/lib/model"

const it = testEffect(tempGlobalLayer)
const idleCommand = process.platform === "win32" ? "Start-Sleep -Seconds 60" : "sleep 60"

type Observed = {
  readonly starts: string[]
  readonly waits: string[]
  watches: number
  readonly releases: string[]
  readonly synthetic: Array<Parameters<Session.Interface["synthetic"]>[0]>
}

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

// Everything both servers share: the process daemon, the data directory, the database and the model.
const world = Effect.gen(function* () {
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
  const server = (scope: Scope.Scope, flags?: string, observed?: Observed) => {
    const observedNodes = observed
      ? [
          Job.node.replace(
            makeGlobalNode({
              service: Job.Service,
              deps: [Database.node],
              layer: Layer.effect(
                Job.Service,
                Effect.gen(function* () {
                  const base = yield* Job.make
                  return Job.Service.of({
                    ...base,
                    start: (input) => {
                      observed.starts.push(input.id)
                      return base.start(input)
                    },
                    wait: (input) => {
                      observed.waits.push(input.id)
                      return base.wait(input)
                    },
                  })
                }),
              ),
            }),
          ),
          Shell.node.replace(
            Shell.node.mapLayer((layer) =>
              layer.pipe(
                Layer.flatMap((context) => {
                  const base = Context.get(context, Shell.Service)
                  return Layer.succeed(
                    Shell.Service,
                    Shell.Service.of({
                      ...base,
                      release: (id) =>
                        Effect.suspend(() => {
                          observed.releases.push(id)
                          return base.release(id)
                        }),
                      watch: (effect) => {
                        observed.watches += 1
                        return base.watch(effect)
                      },
                    }),
                  )
                }),
              ),
            ),
          ),
          Session.node.replace(
            Session.node.mapLayer((layer) =>
              layer.pipe(
                Layer.flatMap((context) => {
                  const base = Context.get(context, Session.Service)
                  return Layer.succeed(
                    Session.Service,
                    Session.Service.of({
                      ...base,
                      synthetic: (input) => {
                        observed.synthetic.push(input)
                        return base.synthetic(input)
                      },
                    }),
                  )
                }),
              ),
            ),
          ),
        ]
      : []
    const app = AppNodeBuilder.build(
      LayerNode.group([
        Job.node,
        PersistentPty.node,
        Shell.daemonNode,
        Session.node,
        LocationServiceMap.node,
        SessionRestart.node,
      ]),
      [
        Global.node.replace(global),
        Database.node.replace(Layer.succeedContext(database)),
        LayerNodePlatform.aiClient.replace(Layer.succeedContext(Context.pick(AI.Service)(llm))),
        PersistentPty.node.replace(PersistentPty.configured(daemon.options)),
        Environment.node.replace(recordingEnvironmentLayer(spawns)),
        Permission.node.replace(permissionLayer({ assert: () => Effect.void })),
        Watcher.node.replace(Watcher.configured({ enabled: false })),
        offlineModels,
        model,
        ...observedNodes,
      ],
    )
    return Layer.buildWithScope(
      flags === undefined ? app : Layer.provide(app, Layer.succeed(Flag.Overrides, flags)),
      scope,
    )
  }
  const shellSpawns = () => spawns.filter((spawn) => JSON.stringify(spawn).includes(idleCommand))
  return { daemon, llm: Context.get(llm, TestLLM.Test), project, server, shellSpawns }
})

const shellCall = (sessions: Session.Interface, sessionID: Session.ID) =>
  sessions
    .context(sessionID)
    .pipe(
      Effect.map((messages) =>
        messages.flatMap((message) =>
          message.type === "assistant" ? message.content.filter((part) => part.type === "tool") : [],
        ),
      ),
    )

const until = (check: () => boolean) =>
  Effect.gen(function* () {
    while (!check()) yield* Effect.sleep(5)
  })

describe("shell commands across a graceful restart", () => {
  for (const finished of [false, true])
    it.live(
      `settles a foreground call ${finished ? "whose command finished during the restart" : "whose command still runs"} and resumes its session`,
      () =>
        Effect.gen(function* () {
          const { daemon, llm, project, server } = yield* world
          // The turn's first request runs the command; anything else (a title, the resumed turn) just answers.
          let turns = 0
          yield* llm.serve((request) =>
            request.tools.some((tool) => tool.name === "shell") && turns++ === 0
              ? TestLLM.toolCall("call-restart", "shell", { command: idleCommand })
              : TestLLM.text("Done", "done"),
          )

          // Server 1 starts the turn, which waits on the command, then shuts down.
          const first = yield* Scope.make()
          const one = yield* server(first)
          const sessions = Context.get(one, Session.Service)
          const session = yield* sessions.create({
            location: { directory: AbsolutePath.make(project) },
            agent: Agent.ID.make("build"),
            model: Model.Ref.make({ id: Model.ID.make("restart"), providerID: Provider.ID.make("test") }),
          })
          yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(
            Effect.provide(Context.get(one, LocationServiceMap.Service).get(session.location)),
          )
          yield* sessions.prompt({ sessionID: session.id, text: "run it" })
          yield* until(() => daemon.processes.length === 1 && daemon.waiters(daemon.processes[0]!.id) > 0)
          const command = daemon.processes[0]!
          // A graceful restart: the server hands its daemon over to the next one, then shuts down.
          expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
          yield* Scope.close(first, Exit.void)

          // The shutdown stopped nothing and settled nothing.
          expect(command.lifecycle.status).toBe("running")
          expect(daemon.ops).not.toContain("signal")
          expect(turns).toBe(1)
          if (finished) {
            daemon.output(command.id, "finished output\n")
            daemon.exit(command.id, 0)
          }

          // Server 2 takes the command back, settles the call and resumes the turn.
          const second = yield* Scope.make()
          yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
          const two = yield* server(second)
          const resumed = Context.get(two, Session.Service)
          yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions
          yield* until(() => turns >= 2)
          const shellID = String(command.pipe?.metadata.id)
          expect(yield* shellCall(resumed, session.id)).toMatchObject([
            {
              id: "call-restart",
              state: {
                status: "completed",
                content: [
                  {
                    type: "text",
                    text: expect.stringContaining(`Command moved to the background (shell ID: ${shellID})`),
                  },
                  { type: "text", text: expect.stringContaining("You will be notified automatically") },
                ],
              },
            },
          ])
          if (!finished) {
            // The resumed turn ends while the command still runs; its completion wakes the session again.
            yield* resumed.wait(session.id)
            expect(turns).toBe(2)
            daemon.exit(command.id, 0)
            yield* until(() => turns >= 3)
          }
          // Either way the session hears how it ended.
          const notices = Effect.map(resumed.context(session.id), (messages) =>
            messages.filter((message) => message.type === "synthetic" && message.metadata?.source === "shell"),
          )
          while ((yield* notices).length === 0) yield* Effect.sleep(5)
          expect((yield* notices)[0]).toMatchObject({ metadata: { shellID, state: "completed" } })
          if (finished) expect((yield* notices)[0]).toMatchObject({ text: expect.stringContaining("finished output") })
          yield* resumed.wait(session.id)
        }),
    )

  // Without a handoff nothing takes the commands over: the shutdown stops them, while the daemon is still reachable.
  for (const starting of [false, true])
    it.live(
      `stops a command ${starting ? "still being created" : "a foreground call waits on"} when the server shuts down without a handoff`,
      () =>
        Effect.gen(function* () {
          const { daemon, llm, project, server, shellSpawns } = yield* world
          let turns = 0
          yield* llm.serve((request) =>
            request.tools.some((tool) => tool.name === "shell") && turns++ === 0
              ? TestLLM.toolCall("call-shutdown", "shell", { command: idleCommand })
              : TestLLM.text("Done", "done"),
          )
          let release = () => {}
          if (starting) daemon.holdCreate.until = new Promise<void>((resolve) => (release = resolve))

          const first = yield* Scope.make()
          const one = yield* server(first)
          const sessions = Context.get(one, Session.Service)
          const session = yield* sessions.create({
            location: { directory: AbsolutePath.make(project) },
            agent: Agent.ID.make("build"),
            model: Model.Ref.make({ id: Model.ID.make("restart"), providerID: Provider.ID.make("test") }),
          })
          yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(
            Effect.provide(Context.get(one, LocationServiceMap.Service).get(session.location)),
          )
          yield* sessions.prompt({ sessionID: session.id, text: "run it" })
          if (starting) yield* until(() => daemon.ops.includes("create_pipe"))
          else yield* until(() => daemon.processes.length === 1 && daemon.waiters(daemon.processes[0]!.id) > 0)

          const closing = yield* Scope.close(first, Exit.void).pipe(Effect.forkChild({ startImmediately: true }))
          if (starting) {
            yield* Effect.sleep(20)
            daemon.holdCreate.until = undefined
            release()
          }
          yield* Fiber.join(closing)

          // The command reached the daemon, and the shutdown stopped it there; nothing was spawned instead.
          const command = daemon.processes[0]
          expect(command).toBeDefined()
          expect(daemon.requests).toContainEqual(
            expect.objectContaining({ op: "signal", id: command?.id, signal: "SIGTERM" }),
          )
          expect(command?.lifecycle.status).toBe("exited")
          expect(shellSpawns()).toEqual([])

          // The call was settled on the way down, and the next server resumes the session.
          const second = yield* Scope.make()
          yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
          const two = yield* server(second)
          const resumed = Context.get(two, Session.Service)
          expect(yield* shellCall(resumed, session.id)).toMatchObject([
            {
              id: "call-shutdown",
              state: { status: "error", error: { type: "aborted", message: "Tool execution interrupted" } },
            },
          ])
          yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions
          yield* until(() => turns >= 2)
          yield* resumed.wait(session.id)
        }),
    )

  it.live("keeps a running Code Mode persistent shell after its execute call completed across a graceful restart", () =>
    Effect.gen(function* () {
      const { daemon, llm, project, server } = yield* world
      const persistentCommand = process.platform === "win32" ? "Start-Sleep -Seconds 120" : "sleep 120"
      let persistentStarted = false
      let firstFinished = false
      let holdStarted = false
      yield* llm.serve((request) => {
        if (!request.tools.some((tool) => tool.name === "execute" || tool.name === "shell"))
          return TestLLM.text("Done", "done")
        const body = JSON.stringify(request.messages)
        if (body.includes("hold turn")) {
          if (!holdStarted) {
            holdStarted = true
            return TestLLM.toolCall("call-holding-shell", "execute", {
              code: "return await tools.shell(" + JSON.stringify({ command: idleCommand }) + ")",
            })
          }
          return TestLLM.text("Done", "done")
        }
        if (body.includes("start persistent")) {
          if (!persistentStarted) {
            persistentStarted = true
            return TestLLM.toolCall("call-persistent-codemode", "execute", {
              code:
                "return await tools.shell(" +
                JSON.stringify({ command: persistentCommand, persistent: true }) +
                ")",
            })
          }
          firstFinished = true
          return TestLLM.text("Done", "done")
        }
        return TestLLM.text("Done", "done")
      })

      const first = yield* Scope.make()
      const one = yield* server(first, "full_codemode,subagent_join")
      const sessions = Context.get(one, Session.Service)
      const session = yield* sessions.create({
        location: { directory: AbsolutePath.make(project) },
        agent: Agent.ID.make("build"),
        model: Model.Ref.make({ id: Model.ID.make("restart"), providerID: Provider.ID.make("test") }),
      })
      const services = Context.get(one, LocationServiceMap.Service).get(session.location)
      yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services))
      yield* sessions.prompt({ sessionID: session.id, text: "start persistent" })
      yield* until(() => firstFinished)
      yield* sessions.wait(session.id)
      yield* until(() =>
        daemon.processes.some(
          (item) =>
            item.mode === "pipe" &&
            item.lifecycle.status === "running" &&
            item.pipe?.metadata.command === persistentCommand,
        ),
      )
      const persistentProcess = daemon.processes.find(
        (item) => item.mode === "pipe" && item.pipe?.metadata.command === persistentCommand,
      )!
      const shellID = String(persistentProcess.pipe?.metadata.id)
      expect(yield* shellCall(sessions, session.id)).toContainEqual(
        expect.objectContaining({ id: "call-persistent-codemode", state: expect.objectContaining({ status: "completed" }) }),
      )
      expect((yield* Context.get(one, Job.Service).get(shellID))?.status).toBe("running")

      // A later suspended turn puts the session through the Code Mode shell sweep on the next boot.
      yield* sessions.prompt({ sessionID: session.id, text: "hold turn" })
      yield* until(() =>
        daemon.processes.some(
          (item) =>
            item.mode === "pipe" &&
            item.lifecycle.status === "running" &&
            item.pipe?.metadata.command === idleCommand,
        ),
      )
      expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
      yield* Scope.close(first, Exit.void)
      expect(persistentProcess.lifecycle.status).toBe("running")

      const second = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
      const two = yield* server(second, "full_codemode,subagent_join")
      yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions
      const restartedJobs = Context.get(two, Job.Service)
      for (let attempt = 0; attempt < 1_000; attempt++) {
        if ((yield* restartedJobs.get(shellID))?.status === "running") break
        yield* Effect.sleep(5)
      }
      expect(yield* restartedJobs.get(shellID)).toMatchObject({
        status: "running",
        metadata: { persistent: true },
      })
      expect(persistentProcess.lifecycle.status).toBe("running")
      expect(
        daemon.requests.some((request) => request.op === "signal" && request.id === persistentProcess.id),
      ).toBe(false)
      yield* restartedJobs.cancel(shellID, { quiet: true })
    }))

  it.live("reattaches a persistent shell through reconnect with a fresh Job.Service instead of orphaning it", () =>
    Effect.gen(function* () {
      const { daemon, project, server } = yield* world
      const first = yield* Scope.make()
      const one = yield* server(first, "subagent_join")
      const sessions = Context.get(one, Session.Service)
      const session = yield* sessions.create({
        location: { directory: AbsolutePath.make(project) },
        agent: Agent.ID.make("build"),
        model: Model.Ref.make({ id: Model.ID.make("restart"), providerID: Provider.ID.make("test") }),
      })
      const services = Context.get(one, LocationServiceMap.Service).get(session.location)
      yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services))
      const shellTool = yield* Tool.Service.use((tools) => tools.list()).pipe(
        Effect.provide(services),
        Effect.map((tools) => tools.find((tool) => tool.id === "shell")!),
      )
      const phases = durablePhases(shellTool.execute)!
      const context: Tool.Context = {
        sessionID: session.id,
        agent: toolIdentity.agent,
        messageID: toolIdentity.messageID,
        id: CallID.make("call-persistent-reconnect"),
        progress: () => Effect.void,
        tool: noToolCalls,
      }
      const data = yield* phases.start({ command: idleCommand, persistent: true }, context)
      const shellID = String((data as { shellID: string }).shellID)
      expect((yield* Context.get(one, Job.Service).backgroundJobs).find((job) => job.id === shellID)).toMatchObject({
        kind: "shell",
        persistent: true,
      })
      expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
      yield* Scope.close(first, Exit.void)
      const command = daemon.processes.find(
        (item) => item.mode === "pipe" && item.pipe?.metadata.id === shellID,
      )!
      expect(command.lifecycle.status).toBe("running")

      // A fresh server and Job.Service, with no restart sweep: wait must reconnect and register the job.
      const second = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
      const two = yield* server(second, "subagent_join")
      const services2 = Context.get(two, LocationServiceMap.Service).get(session.location)
      yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services2))
      const shellTool2 = yield* Tool.Service.use((tools) => tools.list()).pipe(
        Effect.provide(services2),
        Effect.map((tools) => tools.find((tool) => tool.id === "shell")!),
      )
      const stages2 = durablePhases(shellTool2.execute)!
      const result = yield* stages2.wait(data, context)
      expect(result.output).toMatchObject({
        shellID,
        pid: expect.any(Number),
        fullOutputPath: expect.any(String),
      })
      const restartedJobs = Context.get(two, Job.Service)
      expect((yield* restartedJobs.get(shellID))?.status).toBe("running")
      expect((yield* restartedJobs.backgroundJobs).find((job) => job.id === shellID)).toMatchObject({
        kind: "shell",
        persistent: true,
      })
      expect((yield* restartedJobs.pendingBackground).filter((item) => item.id === shellID)).toMatchObject([
        { id: shellID, recovery: { kind: "shell", persistent: true } },
      ])
      yield* restartedJobs.cancel(shellID, { quiet: true })
    }))

  for (const order of ["sweep-first", "reconnect-first", "concurrent"] as const)
    it.live(`reattaches a persistent shell once when reconnect and the boot sweep race (${order})`, () =>
      Effect.gen(function* () {
        const { daemon, project, server } = yield* world
        const first = yield* Scope.make()
        const one = yield* server(first, "subagent_join")
        const sessions = Context.get(one, Session.Service)
        const session = yield* sessions.create({
          location: { directory: AbsolutePath.make(project) },
          agent: Agent.ID.make("build"),
          model: Model.Ref.make({ id: Model.ID.make("restart"), providerID: Provider.ID.make("test") }),
        })
        const services = Context.get(one, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services))
        const shellTool = yield* Tool.Service.use((tools) => tools.list()).pipe(
          Effect.provide(services),
          Effect.map((tools) => tools.find((tool) => tool.id === "shell")!),
        )
        const phases = durablePhases(shellTool.execute)!
        const context: Tool.Context = {
          sessionID: session.id,
          agent: toolIdentity.agent,
          messageID: toolIdentity.messageID,
          id: CallID.make("call-persistent-reattach-race"),
          progress: () => Effect.void,
          tool: noToolCalls,
        }
        const data = yield* phases.start({ command: idleCommand, persistent: true }, context)
        const shellID = String((data as { shellID: string }).shellID)
        expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
        yield* Scope.close(first, Exit.void)
        const command = daemon.processes.find(
          (item) => item.mode === "pipe" && item.pipe?.metadata.id === shellID,
        )!
        expect(command.lifecycle.status).toBe("running")

        const observed: Observed = { starts: [], waits: [], watches: 0, releases: [], synthetic: [] }
        const second = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
        const two = yield* server(second, "subagent_join", observed)
        const services2 = Context.get(two, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services2))
        const shellTool2 = yield* Tool.Service.use((tools) => tools.list()).pipe(
          Effect.provide(services2),
          Effect.map((tools) => tools.find((tool) => tool.id === "shell")!),
        )
        const stages2 = durablePhases(shellTool2.execute)!
        const sweep = Context.get(two, SessionRestart.Service).resumeSuspendedSessions
        const reconnect = stages2.wait(data, context)
        const result = yield* (order === "sweep-first"
          ? Effect.gen(function* () {
              yield* sweep
              return yield* reconnect
            })
          : order === "reconnect-first"
            ? Effect.gen(function* () {
                const result = yield* reconnect
                yield* sweep
                return result
              })
            : Effect.all([sweep, reconnect], { concurrency: "unbounded" }).pipe(Effect.map(([, result]) => result)))
        expect(result.output).toMatchObject({
          shellID,
          pid: expect.any(Number),
          fullOutputPath: expect.any(String),
        })
        const restartedJobs = Context.get(two, Job.Service)
        expect((yield* restartedJobs.backgroundJobs).filter((job) => job.id === shellID)).toHaveLength(1)
        expect(observed.starts.filter((id) => id === shellID)).toHaveLength(1)
        expect(observed.waits.filter((id) => id === shellID)).toHaveLength(1)
        expect(observed.watches).toBe(1)

        daemon.exit(command.id, 0)
        yield* until(() => observed.releases.filter((id) => id === shellID).length >= 1)
        yield* until(() => observed.synthetic.some((input) => input.metadata?.source === "shell"))
        yield* Effect.sleep(50)
        expect(observed.releases.filter((id) => id === shellID)).toHaveLength(1)
        const notices = observed.synthetic.filter((input) => input.metadata?.source === "shell")
        expect(notices).toHaveLength(1)
        expect(notices[0]).toMatchObject({
          sessionID: session.id,
          metadata: { shellID, state: "completed" },
        })

        // Once the shell has settled, a later reconnect must not start a second job or report it again.
        yield* stages2.wait(data, context)
        yield* Effect.sleep(50)
        expect(observed.starts.filter((id) => id === shellID)).toHaveLength(1)
        expect(observed.waits.filter((id) => id === shellID)).toHaveLength(1)
        expect(observed.watches).toBe(1)
        expect(observed.releases.filter((id) => id === shellID)).toHaveLength(1)
        expect(observed.synthetic.filter((input) => input.metadata?.source === "shell")).toHaveLength(1)
      }),
    )
})
