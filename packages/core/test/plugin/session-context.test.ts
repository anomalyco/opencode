import { expect } from "bun:test"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "@opencode/ai/testing"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginPromise } from "@opencode/core/plugin/promise"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { Effect, Layer } from "effect"
import { testEffect } from "../lib/effect"
import { makePluginTestLayer } from "./fixture"
import { languageModel } from "../../../ai/test/lib/model"

const llm = TestLLM.layer()
const it = testEffect(
  Layer.merge(
    llm,
    makePluginTestLayer(undefined, undefined, [
      LayerNodePlatform.aiClient.replace(llm),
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
                  limit: { context: 100000, output: 1000 },
                },
              ),
            ),
        }),
      ),
    ]),
  ),
)

it.live("Promise plugins can read assistant text when execution succeeds", () =>
  Effect.gen(function* () {
    const model = yield* TestLLM.Test
    yield* model.push(TestLLM.text("First reply", "first"), TestLLM.text("Second reply", "second"))
    const plugins = yield* Plugin.Service
    const host = yield* PluginHost.make(plugins, "test")
    const session = yield* host.session.create({ title: "Context" })
    yield* PluginPromise.fromPromise({
      id: "test.session-context",
      async setup(ctx) {
        const events = ctx.event.subscribe({ types: ["session.execution.succeeded"] })[Symbol.asyncIterator]()
        for (const text of ["First", "Second"]) {
          const next = events.next()
          await ctx.session.prompt({ sessionID: session.id, text })
          const result = await next
          if (result.done) throw new Error("Event stream ended before execution succeeded")
          const { sessionID } = result.value.data
          expect(sessionID).toBe(session.id)
          const messages = await ctx.session.context({ sessionID })
          const assistant = messages.findLast((message) => message.type === "assistant")
          expect(assistant?.content.filter((part) => part.type === "text").map((part) => part.text)).toEqual([
            text + " reply",
          ])
        }
      },
    }).effect(host)
  }),
)
