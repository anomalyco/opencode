import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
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
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { languageModel } from "../../ai/test/lib/model"

// #71896: redo (Session.revert.clear) woke the idle fork, and that drain promoted the pending
// <fork-notice> steer admitted with resume:false, so undo-then-redo burned a model turn nobody asked
// for. The sibling #68088 hit the same pattern on move and was fixed by #68090.
const llmLayer = TestLLM.layer({ fallback: TestLLM.text("Unexpected turn", "unexpected") })
const it = testEffect(
  Layer.merge(
    llmLayer,
    AppNodeBuilder.build(LayerNode.group([Session.node, Job.node, LocationServiceMap.node]), [
      Global.node.replace(tempGlobalLayer),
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
                  capabilities: { tools: false, input: ["text"], output: ["text"] },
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

describe("Session redo on a fresh fork", () => {
  it.live("undo then redo does not run the pending fork notice as a model turn", () =>
    Effect.gen(function* () {
      const source = yield* tmpdirScoped()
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

      const boundary = yield* sessions.messages({ sessionID: fork.id, order: "desc", limit: 1 })
      yield* sessions.revert.stage({ sessionID: fork.id, messageID: boundary[0].id, files: false })
      expect(yield* llm.requests()).toHaveLength(1)

      yield* sessions.revert.clear(fork.id)
      yield* sessions.wait(fork.id)

      // Redo restores files; it must not promote the notice or start a model turn without a user prompt.
      expect(yield* llm.requests()).toHaveLength(1)
      // The notice stays parked until the fork receives real input.
      expect((yield* sessions.inbox(fork.id)).map((item) => item.type)).toEqual(["synthetic"])
    }).pipe(Effect.timeout("30 seconds")),
    { timeout: 30_000 },
  )
})