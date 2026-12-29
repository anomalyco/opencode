// A turn whose only tool the user declined ends with an interrupt, not a shutdown: server 2 must not resume it.
import { describe, expect } from "bun:test"
import { eq } from "drizzle-orm"
import path from "path"
import { Context, Effect, Exit, Layer, Schema, Scope } from "effect"
import type { ChildProcess } from "effect/process"
import { AI } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "../../ai/test/lib/testing"
import { Agent } from "@opencode/core/agent"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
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
import { SessionTable } from "@opencode/core/session/sql"
import { Shell } from "@opencode/core/shell"
import { Tool } from "@opencode/core/tool"
import { Environment } from "@opencode/core/environment/index"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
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
  const spawns: ChildProcess.Command[] = []
  // A server: the whole app on the shared pieces, torn down when its scope closes.
  const server = (scope: Scope.Scope, permission: Layer.Layer<Permission.Service>) =>
    Layer.buildWithScope(
      AppNodeBuilder.build(
        LayerNode.group([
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
          Permission.node.replace(permission),
          Watcher.node.replace(Watcher.configured({ enabled: false })),
          offlineModels,
          model,
        ],
      ),
      scope,
    )
  return { llm: Context.get(llm, TestLLM.Test), database: Context.get(database, Database.Service), project, server }
})

// The tool the user "declines": SessionModelRequest turns its defect into the typed decline the
// step reports, exactly as Permission.assert does after a rejected request.
const registerDeclined = (services: ReturnType<LocationServiceMap.Interface["get"]>, scope: Scope.Scope) =>
  Tool.Service.use((tools) =>
    tools.transform((editor) =>
      editor.add({
        name: "declined",
        description: "A tool the user declined.",
        input: Schema.Struct({}),
        output: Schema.Struct({}),
        options: { codemode: false },
        execute: () => Effect.die(new Permission.DeclinedError()),
      }),
    ),
  ).pipe(Effect.provide(services), Scope.provide(scope))

describe("a declined permission across a restart", () => {
  it.live(
    "does not resume a turn whose tool the user declined",
    () =>
      Effect.gen(function* () {
        const { llm, database, project, server } = yield* world
        // The turn calls the declined tool once; every other request (title, any resurrected turn) only answers.
        let turns = 0
        yield* llm.serve((request) =>
          request.tools.some((tool) => tool.name === "declined") && turns++ === 0
            ? TestLLM.toolCall("call-declined", "declined", {})
            : TestLLM.text("Done", "done"),
        )
        const declinedRequests = () =>
          Effect.map(llm.requests(), (requests) =>
            requests.filter((request) => request.tools.some((tool) => tool.name === "declined")),
          )

        const first = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(first, Exit.void))
        const one = yield* server(first, permissionLayer())
        const sessions = Context.get(one, Session.Service)
        const session = yield* sessions.create({
          location: { directory: AbsolutePath.make(project) },
          agent: Agent.ID.make("build"),
          model: Model.Ref.make({ id: Model.ID.make("restart"), providerID: Provider.ID.make("test") }),
        })
        const firstServices = Context.get(one, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(firstServices))
        yield* registerDeclined(firstServices, first)

        yield* sessions.prompt({ sessionID: session.id, text: "run it" })
        yield* sessions.wait(session.id)

        // The user's answer ended the turn: the tool is failed as declined, and no other request ran.
        expect(turns).toBe(1)
        expect((yield* sessions.context(session.id)).find((message) => message.type === "assistant")).toMatchObject({
          content: [
            {
              type: "tool",
              state: { status: "error", error: { type: "aborted", message: "The user declined this tool call" } },
            },
          ],
        })
        expect(yield* declinedRequests()).toHaveLength(1)
        // The user said no; the process did not die. Keeping the write-ahead claim would make the
        // next boot treat the settled turn as a crashed one and continue it.
        expect(
          yield* database.db
            .select({ suspended: SessionTable.time_suspended })
            .from(SessionTable)
            .where(eq(SessionTable.id, session.id))
            .get(),
        ).toEqual({ suspended: null })

        yield* Scope.close(first, Exit.void)

        const second = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
        const two = yield* server(second, permissionLayer())
        const resumed = Context.get(two, Session.Service)
        const secondServices = Context.get(two, LocationServiceMap.Service).get(session.location)
        yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(secondServices))
        yield* registerDeclined(secondServices, second)

        yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions
        // Nothing was claimed, so this returns at once; a resurrected turn would run to idle first.
        yield* resumed.wait(session.id)

        // A resurrected turn injects the synthetic restart prompt and asks the model to continue
        // the rejected turn. Nothing a boot does may add another request for the declined tool.
        expect(yield* declinedRequests()).toHaveLength(1)
        expect(yield* resumed.context(session.id)).not.toContainEqual(
          expect.objectContaining({ type: "synthetic", metadata: { notice: "restart" } }),
        )
      }),
    30_000,
  )
})
