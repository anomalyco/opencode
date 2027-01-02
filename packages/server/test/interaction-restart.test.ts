import { expect } from "bun:test"
import path from "node:path"
import { aiClient } from "@opencode/core/effect/app-node-platform"
import { Flag } from "@opencode/core/flag"
import { Session } from "@opencode/core/session"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { Form } from "@opencode/schema/form"
import { AbsolutePath } from "@opencode/schema/schema"
import { Context, Effect, Layer, Schema } from "effect"
import { OpenAIChat } from "../../ai/src/protocols/openai-chat"
import { languageModel } from "../../ai/test/lib/model"
import { TestAI, TestLLM } from "../../ai/test/lib/testing"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { eventually } from "../../core/test/lib/eventually"
import { ServerFetch } from "../src/fetch"
import { type InteractionRequest, makeRequest, options } from "./fixture/interactions"

it.live("restores a pending question after a restart and rejects replies from other Sessions", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped()
    const location = { directory: AbsolutePath.make(dir.path) }
    const llm = yield* TestLLM.Test.pipe(Effect.provide(TestLLM.layer()))
    const model = SessionRunnerModel.resolved(languageModel({ id: "test", provider: "test", api: OpenAIChat.api }), {
      capabilities: { tools: true, input: ["text"], output: ["text"] },
      cost: [],
      limit: { context: 200_000, output: 8192 },
    })
    const boot = ServerFetch.makeWithContext(
      { ...options, database: { path: path.join(dir.path, "opencode.db") } },
      {
        overrides: [
          Flag.node.replace(Flag.testLayer([], { overrides: "durable_interactions" })),
          aiClient.replace(TestAI.layer(llm)),
          SessionRunnerModel.node.replace(
            Layer.succeed(SessionRunnerModel.Service, {
              select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
              resolve: () => Effect.succeed(model),
            }),
          ),
        ],
      },
    )
    const decode = Schema.decodeUnknownSync(Schema.Struct({ data: Schema.Array(Form.Info) }))
    // ServerFetch starts recovery in the background. Wait for the same list API on each boot.
    const waitForQuestion = (request: InteractionRequest, route: string) =>
      eventually(request(route).pipe(Effect.map((r) => decode(r.body).data)), (forms) => forms.length === 1)
    const pending = yield* Effect.scoped(
      Effect.gen(function* () {
        const first = yield* boot
        const sessions = Context.get(first.context, Session.Service)
        const session = yield* sessions.create({ title: "Test", location, model: model.ref })
        yield* llm.push(
          TestLLM.toolCall("call_question", "question", {
            questions: [{ question: "Proceed?", header: "Choice", options: [{ label: "Yes", description: "Go" }] }],
          }),
          TestLLM.text("Done", "done"),
        )
        yield* sessions.prompt({ sessionID: session.id, text: "Ask me" })
        const route = `/api/session/${session.id}/form`
        const forms = yield* waitForQuestion(makeRequest(first.handler), route)
        return { sessionID: session.id, route, form: forms[0] }
      }),
    )

    const second = yield* boot
    const request = makeRequest(second.handler)
    const sessions = Context.get(second.context, Session.Service)
    expect((yield* sessions.get(pending.sessionID)).location).toEqual(location)
    expect(yield* waitForQuestion(request, pending.route)).toEqual([pending.form])
    const other = yield* tmpdirScoped()
    const forms = (directory: string) =>
      request("/api/form", { headers: { "x-opencode-directory": encodeURIComponent(directory) } })
    expect((yield* forms(other.path)).body).toEqual({ data: [], location: { directory: other.path } })
    expect((yield* forms(dir.path)).body).toEqual({ data: [pending.form], location })
    const sibling = yield* sessions.create({ location })
    const input = { body: { answer: { q0: "Yes" } } }
    expect((yield* request(`/api/session/${sibling.id}/form/${pending.form.id}/reply`, input)).status).toBe(404)
    expect((yield* request(`${pending.route}/${pending.form.id}/reply`, input)).status).toBe(204)
    yield* sessions.wait(pending.sessionID)
    expect((yield* request(pending.route)).body).toEqual({ data: [] })
    expect(yield* llm.requests()).toHaveLength(2)
  }),
)
