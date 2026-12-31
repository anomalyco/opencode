import { describe, expect } from "bun:test"
import path from "node:path"
import { Context, Effect, Exit, Layer, Scope } from "effect"
import { StreamEvent } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Flag } from "@opencode/core/flag"
import { Form } from "@opencode/core/form"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { languageModel } from "../../ai/test/lib/model"
import { TestLLM } from "../../ai/test/lib/testing"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"
import { eventually } from "./lib/eventually"

const model = SessionRunnerModel.resolved(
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
)

const world = Effect.gen(function* () {
  const global = yield* Layer.build(tempGlobalLayer)
  const ai = yield* Layer.build(TestLLM.layer())
  const dir = yield* tmpdirScoped()
  const location = { directory: AbsolutePath.make(dir.path) }
  const replies: string[] = []
  const app = AppNodeBuilder.build(
    LayerNode.group([Session.node, SessionRestart.node, LocationServiceMap.node, Bus.node]),
    [
      Global.node.replace(Layer.succeedContext(global)),
      Database.node.replace(Database.configured({ path: "restart.db" })),
      LayerNodePlatform.aiClient.replace(Layer.succeedContext(ai)),
      SessionRunnerModel.node.replace(
        Layer.succeed(SessionRunnerModel.Service, {
          select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
          resolve: () => Effect.succeed(model),
        }),
      ),
      Watcher.node.replace(Watcher.configured({ enabled: false })),
      Flag.node.replace(Flag.testLayer([], { overrides: "-full_codemode,durable_interactions" })),
      offlineModels,
    ],
  )

  // Close the entire server, including SQLite and all Location services, between boots.
  const boot = Effect.gen(function* () {
    const scope = yield* Scope.make()
    const close = Scope.close(scope, Exit.void)
    yield* Effect.addFinalizer(() => close)
    const services = yield* Layer.buildWithScope(app, scope)
    const bus = Context.get(services, Bus.Service)
    const prompts: unknown[] = []
    const unsubscribe = yield* bus.listen((event) =>
      Effect.sync(() => {
        if (event.type === Permission.Event.Asked.type || event.type === Form.Event.Created.type)
          prompts.push(event.data)
        if (["permission.replied", "form.replied", "form.cancelled"].includes(event.type)) replies.push(event.type)
      }),
    )
    yield* Effect.addFinalizer(() => unsubscribe)
    const local = yield* Context.get(services, LocationServiceMap.Service)
      .contextEffect(location)
      .pipe(Scope.provide(scope))
    yield* Context.get(local, Plugin.Service).awaitActivation
    yield* Context.get(services, SessionRestart.Service).resumeSuspendedSessions
    return {
      close,
      prompts,
      locations: Context.get(services, LocationServiceMap.Service),
      sessions: Context.get(services, Session.Service),
      forms: Context.get(local, Form.Service),
      permissions: Context.get(local, Permission.Service),
    }
  })
  const first = yield* boot
  const session = yield* first.sessions.create({ location, title: "Restart", model: model.ref })
  const sessionID = session.id
  const prompt = Effect.fnUntraced(function* (ask?: "shell" | "question") {
    yield* first.sessions.setPermissions({
      sessionID,
      permissions: [
        { action: "question", resource: "*", effect: ask === "question" ? "ask" : "allow" },
        { action: "shell", resource: "*", effect: ask === "shell" ? "ask" : "allow" },
      ],
    })
    yield* first.sessions.prompt({ sessionID, text: "Run" })
  })
  const restart = Effect.fnUntraced(function* (server: typeof first) {
    yield* server.close
    expect(replies).toEqual([])
    return yield* boot
  })
  const permission = (server: typeof first) =>
    eventually(server.permissions.forSession(sessionID), (items) => items.length === 1)
  return { boot, restart, permission, first, sessionID, prompt, llm: Context.get(ai, TestLLM.Test), location, replies }
})

const settleOnce = Effect.fnUntraced(function* (settle: Effect.Effect<void, Error>) {
  const results = yield* Effect.all([Effect.result(settle), Effect.result(settle)], { concurrency: 2 })
  expect(results.map((result) => result._tag).sort()).toEqual(["Failure", "Success"])
})

const command = { command: process.platform === "win32" ? "Add-Content marker run" : "echo run >> marker" }
const question = { questions: [{ header: "Choose", question: "Which color?", options: [] }] }

describe("interactive waits across managed restarts", () => {
  for (const reply of ["answer", "cancel"] as const) {
    it.live(`keeps the original question and accepts only one reply (${reply})`, () =>
      Effect.gen(function* () {
        const h = yield* world
        const file = path.join(h.location.directory, "marker")
        // A command in the same step already finished. Answering the question must not run it again.
        yield* h.llm.push(
          TestLLM.toolCalls(
            StreamEvent.toolCall({ id: "call-1", name: "shell", input: command }),
            StreamEvent.toolCall({ id: "call-2", name: "question", input: question }),
          ),
          TestLLM.text("Done", "done"),
        )
        yield* h.prompt()
        const pending = (server: typeof h.first) =>
          eventually(server.forms.list({ sessionID: h.sessionID }), (items) => items.length === 1)
        const [form] = yield* pending(h.first)
        yield* eventually(h.first.sessions.context(h.sessionID), (messages) =>
          messages.some(
            (m) =>
              m.type === "assistant" &&
              m.content.some((p) => p.type === "tool" && p.name === "shell" && p.state.status === "completed"),
          ),
        )
        const second = yield* h.restart(h.first)
        expect(yield* pending(second)).toEqual([form])
        const last = yield* h.restart(second)
        expect(yield* pending(last)).toEqual([form])
        expect(last.prompts).toEqual([{ form }])
        expect(yield* h.llm.requests()).toHaveLength(1)
        expect(yield* Effect.promise(() => Bun.file(file).exists())).toBe(true)

        const settle: Effect.Effect<void, Error> =
          reply === "answer" ? last.forms.reply({ id: form.id, answer: { q0: "blue" } }) : last.forms.cancel(form.id)
        yield* settleOnce(settle)
        yield* last.sessions.wait(h.sessionID)
        expect(yield* last.forms.list()).toEqual([])
        expect(h.replies).toEqual([reply === "answer" ? "form.replied" : "form.cancelled"])
        const requests = yield* h.llm.requests()
        expect(requests).toHaveLength(reply === "answer" ? 2 : 1)
        expect((yield* Effect.promise(() => Bun.file(file).text())).trim()).toBe("run")
        if (reply === "answer") {
          expect(requests.at(-1)?.messages.slice(-2)).toMatchObject([
            { role: "tool", content: [{ id: "call-1" }] },
            {
              role: "tool",
              content: [{ id: "call-2", result: { type: "text", value: expect.stringContaining("blue") } }],
            },
          ])
        }
      }),
    )
  }

  it.live("reloading a Location during a restored question still continues the turn", () =>
    Effect.gen(function* () {
      const h = yield* world
      yield* h.llm.push(TestLLM.toolCall("a", "question", question), TestLLM.text("Done", "done"))
      yield* h.prompt()
      const pending = (server: typeof h.first) => eventually(server.forms.list(), (items) => items.length === 1)
      const original = yield* pending(h.first)
      const second = yield* h.restart(h.first)
      expect(yield* pending(second)).toEqual(original)
      yield* second.locations.reload
      yield* second.sessions.wait(h.sessionID)
      const requests = yield* h.llm.requests()
      expect(requests).toHaveLength(2)
      expect(requests[1].messages.at(-1)).toMatchObject({
        content: [{ type: "text", text: expect.stringContaining("The location reloaded") }],
      })
    }),
  )

  it.live("dismissing one restored question stops the other without restarting the step", () =>
    Effect.gen(function* () {
      const h = yield* world
      yield* h.llm.push(
        TestLLM.toolCalls(
          StreamEvent.toolCall({ id: "a", name: "question", input: question }),
          StreamEvent.toolCall({ id: "b", name: "question", input: question }),
        ),
      )
      yield* h.prompt()
      const both = (server: typeof h.first) =>
        eventually(server.forms.list({ sessionID: h.sessionID }), (forms) => forms.length === 2)
      const pending = yield* both(h.first)
      const second = yield* h.restart(h.first)
      expect(yield* both(second)).toEqual(expect.arrayContaining(pending))
      expect(h.replies).toEqual([])
      yield* second.forms.cancel(pending[0].id)
      yield* second.sessions.wait(h.sessionID)
      expect(yield* second.forms.list()).toEqual([])
      expect(h.replies).toEqual(["form.cancelled", "form.cancelled"])
      expect(yield* h.llm.requests()).toHaveLength(1)
    }),
  )

  for (const reply of ["once", "reject"] as const) {
    it.live(`keeps the original shell request and accepts only one reply (${reply})`, () =>
      Effect.gen(function* () {
        const h = yield* world
        const file = path.join(h.location.directory, "marker")
        yield* h.llm.push(TestLLM.toolCall("a", "shell", command), TestLLM.text("Done", "done"))
        yield* h.prompt("shell")
        const [request] = yield* h.permission(h.first)
        const second = yield* h.restart(h.first)
        expect(yield* h.permission(second)).toEqual([request])
        const last = yield* h.restart(second)
        expect(yield* h.permission(last)).toEqual([request])
        expect(last.prompts).toEqual([request])
        expect(yield* h.llm.requests()).toHaveLength(1)
        expect(yield* Effect.promise(() => Bun.file(file).exists())).toBe(false)
        yield* settleOnce(last.permissions.reply({ requestID: request.id, reply }))
        yield* last.sessions.wait(h.sessionID)
        expect(yield* last.permissions.forSession(h.sessionID)).toEqual([])
        expect(h.replies).toEqual(["permission.replied"])
        expect(yield* h.llm.requests()).toHaveLength(reply === "once" ? 2 : 1)
        if (reply === "reject") expect(yield* Effect.promise(() => Bun.file(file).exists())).toBe(false)
        else expect((yield* Effect.promise(() => Bun.file(file).text())).trim()).toBe("run")
      }),
    )
  }

  it.live("a restored one-time approval cannot override a new shell denial", () =>
    Effect.gen(function* () {
      const h = yield* world
      yield* h.llm.push(TestLLM.toolCall("a", "shell", command), TestLLM.text("Done", "done"))
      yield* h.prompt("shell")
      const [request] = yield* h.permission(h.first)
      const second = yield* h.restart(h.first)
      expect(yield* h.permission(second)).toEqual([request])
      yield* second.sessions.setPermissions({
        sessionID: h.sessionID,
        permissions: [{ action: "shell", resource: "*", effect: "deny" }],
      })
      yield* second.permissions.reply({ requestID: request.id, reply: "once" })
      yield* second.sessions.wait(h.sessionID)
      expect(yield* Effect.promise(() => Bun.file(path.join(h.location.directory, "marker")).exists())).toBe(false)
      expect((yield* h.llm.requests()).at(-1)?.messages.find((m) => m.role === "tool")).toMatchObject({
        role: "tool",
        content: [{ id: "a", result: { type: "error", value: { error: { type: "permission.rejected" } } } }],
      })
    }),
  )

  it.live("restarts first on approval, then on the question without asking permission again", () =>
    Effect.gen(function* () {
      const h = yield* world
      yield* h.llm.push(TestLLM.toolCall("a", "question", question), TestLLM.text("Done", "done"))
      yield* h.prompt("question")
      const [request] = yield* h.permission(h.first)
      const second = yield* h.restart(h.first)
      expect(yield* h.permission(second)).toEqual([request])
      yield* second.permissions.reply({ requestID: request.id, reply: "once" })
      const pending = (server: typeof h.first) =>
        eventually(server.forms.list({ sessionID: h.sessionID }), (items) => items.length === 1)
      const [form] = yield* pending(second)
      yield* second.close
      const last = yield* h.boot
      expect(yield* pending(last)).toEqual([form])
      expect(yield* last.permissions.forSession(h.sessionID)).toEqual([])
      yield* last.forms.reply({ id: form.id, answer: { q0: "red" } })
      yield* last.sessions.wait(h.sessionID)
      expect(h.replies).toEqual(["permission.replied", "form.replied"])
      expect(yield* h.llm.requests()).toHaveLength(2)
    }),
  )
})
