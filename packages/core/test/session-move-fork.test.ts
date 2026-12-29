import { describe, expect } from "bun:test"
import { Context, Deferred, Effect, Layer, Schema, Stream } from "effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "../../ai/test/lib/testing"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Job } from "@opencode/core/job"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { Tool } from "@opencode/core/tool"
import { Workspace } from "@opencode/schema/workspace"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { languageModel } from "../../ai/test/lib/model"

// CORE-13: a move wakes the fork to apply the Location handoff, and that drain also promotes the
// pending <fork-notice> steer, so a fresh fork burns a model turn with no user prompt.
const llmLayer = TestLLM.layer({ fallback: TestLLM.text("Unexpected turn", "unexpected") })
const it = testEffect(
  Layer.merge(
    llmLayer,
    AppNodeBuilder.build(LayerNode.group([Session.node, Job.node, LocationServiceMap.node, Bus.node]), [
      Global.node.replace(tempGlobalLayer),
      Bus.node.replace(Bus.configured({ persist: true })),
      offlineModels,
      Watcher.node.replace(Watcher.configured({ enabled: false })),
      LayerNodePlatform.aiClient.replace(llmLayer),
      SessionRunnerModel.node.replace(
        Layer.succeed(SessionRunnerModel.Service, {
          select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
          resolve: () =>
            Effect.succeed(
              SessionRunnerModel.resolved(
                languageModel({
                  id: "test",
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
      ),
    ]),
  ),
)

it.live("records a foreground tool result before moving and runs the next call at the destination", () =>
  Effect.gen(function* () {
    const source = { directory: AbsolutePath.make((yield* tmpdirScoped()).path), workspaceID: Workspace.ID.create() }
    const destination = {
      directory: AbsolutePath.make((yield* tmpdirScoped()).path),
      workspaceID: Workspace.ID.create(),
    }
    const locations = yield* LocationServiceMap.Service
    const sessions = yield* Session.Service
    const llm = yield* TestLLM.Test
    const bus = yield* Bus.Service
    const started = yield* Deferred.make<void>()
    const release = yield* Deferred.make<void>()
    for (const location of [source, destination]) {
      const context = yield* locations.contextEffect(location)
      const tools = Context.get(context, Tool.Service)
      yield* tools.transform((editor) =>
        editor.add({
          name: "lookup",
          description: "Look up the local docs",
          options: { codemode: false },
          input: Schema.Struct({}),
          execute: () =>
            Effect.gen(function* () {
              if (location === source) {
                yield* Deferred.succeed(started, undefined)
                yield* Deferred.await(release)
              }
              return { content: location.directory }
            }),
        }),
      )
    }
    const session = yield* sessions.create({
      location: source,
      agent: Agent.ID.make("build"),
      title: "Lookup",
      model: Model.Ref.make({ id: Model.ID.make("model"), providerID: Provider.ID.make("test") }),
    })
    yield* llm.push(
      TestLLM.toolCall("first", "lookup", {}),
      TestLLM.toolCall("second", "lookup", {}),
      TestLLM.text("Done", "done"),
    )
    yield* sessions.prompt({ sessionID: session.id, text: "Look up the local docs twice" })
    yield* Deferred.await(started)
    yield* sessions.move({ sessionID: session.id, ...destination })
    expect((yield* sessions.get(session.id)).location).toEqual(source)
    yield* Deferred.succeed(release, undefined)
    yield* sessions.wait(session.id)

    const log = yield* Stream.runCollect(bus.log({ aggregateID: session.id }))
    expect(
      log.filter((event) => event.type === "session.tool.success" || event.type === "session.moved"),
    ).toMatchObject([
      { type: "session.tool.success", data: { id: "first", content: [{ text: source.directory }] } },
      { type: "session.moved", data: { location: destination } },
      { type: "session.tool.success", data: { id: "second", content: [{ text: destination.directory }] } },
    ])
  }),
)

describe("Session move on a fresh fork", () => {
  it.live(
    "does not run the pending fork notice as a model turn",
    () =>
      Effect.gen(function* () {
        const source = yield* tmpdirScoped()
        const destination = yield* tmpdirScoped()
        const sessions = yield* Session.Service
        const llm = yield* TestLLM.Test
        const session = yield* sessions.create({
          location: { directory: AbsolutePath.make(source.path) },
          agent: Agent.ID.make("build"),
          title: "Fork source",
          model: Model.Ref.make({ id: Model.ID.make("model"), providerID: Provider.ID.make("test") }),
        })

        yield* sessions.prompt({ sessionID: session.id, text: "alpha" })
        yield* sessions.wait(session.id)
        expect(yield* llm.requests()).toHaveLength(1)

        const fork = yield* sessions.fork({ sessionID: session.id })
        // The fork notice is admitted without a wake: it waits for the fork's first real turn.
        expect((yield* sessions.inbox(fork.id)).map((item) => item.type)).toEqual(["synthetic"])
        expect(yield* llm.requests()).toHaveLength(1)

        yield* sessions.move({ sessionID: fork.id, directory: AbsolutePath.make(destination.path) })
        yield* sessions.wait(fork.id)

        // Applying the move must not promote the notice or start a model turn without a user prompt.
        expect(yield* llm.requests()).toHaveLength(1)
        // The notice stays parked until the fork receives real input.
        expect((yield* sessions.inbox(fork.id)).map((item) => item.type)).toEqual(["synthetic"])
      }).pipe(Effect.timeout("30 seconds")),
    { timeout: 30_000 },
  )
})
