import { describe, expect } from "bun:test"
import { AssistantMessage, Message, ReasoningPart, SystemPart, TextPart, ToolDefinition } from "@opencode/ai/effect"
import { compileRequest } from "@opencode/ai/testing"
import { ChatCompletions } from "@opencode/ai/apis"
import { Agent } from "@opencode/schema/agent"
import { Money } from "@opencode/schema/money"
import { Session } from "@opencode/schema/session"
import type { SessionContext, SessionRequestKind, SessionRequestMessage } from "@opencode/plugin/effect/session"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelRequest } from "@opencode/core/session/model-request"
import { SessionSystemPrompt } from "@opencode/core/session/system-prompt"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { Context, DateTime, Effect, Schema } from "effect"
import FastCheck from "fast-check"
import REMINDER from "../src/plugin/goal/reminder.txt"
import PROMPT_ANTHROPIC from "../src/plugin/system-prompt/anthropic.txt"
import PROMPT_GPT from "../src/plugin/system-prompt/gpt.txt"
import PROMPT_GPT_6_2 from "../src/plugin/system-prompt/gpt-6.2.txt"
import PROMPT_ASTRA from "../src/plugin/system-prompt/gpt-astra.txt"
import PROMPT_META from "../src/plugin/system-prompt/meta.txt"
import PROMPT_KIMI from "../src/plugin/system-prompt/kimi.txt"
import { HttpClientRequest, HttpClientResponse } from "effect/http"
import { testEffect } from "./lib/effect"
import { PluginTestLayer } from "./plugin/fixture"
import { languageModel } from "../../ai/test/lib/model"

const it = testEffect(PluginTestLayer)

const KINDS: ReadonlyArray<SessionRequestKind> = ["primary", "compaction", "title", "generate"]

const session = Session.Info.make({
  id: Session.ID.make("ses_hook_kind"),
  projectID: Project.ID.global,
  cost: Money.USD.zero,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
  location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
})
const model = SessionRunnerModel.resolved(
  languageModel({
    id: "gpt-5.5",
    provider: "test",
    api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1" }),
  }),
  {
    capabilities: { tools: true, input: ["text"], output: ["text"] },
    cost: [],
    limit: { context: 200_000, output: 32_000 },
  },
)
const transport = SessionModelTransport.Service.of({
  context: () => Context.empty(),
  close: () => Effect.void,
  closeAll: Effect.void,
})

describe("Session request prefixes", () => {
  // Each row is one plugin. The three expected callbacks form the dispatch table, independent of the registry.
  const matrix = [
    { hooks: [], primary: null, compaction: null, generate: null },
    { hooks: ["context"], primary: "context", compaction: "context", generate: "context" },
    { hooks: ["compaction"], primary: null, compaction: "compaction", generate: null },
    { hooks: ["generate"], primary: null, compaction: null, generate: "generate" },
    { hooks: ["context", "compaction"], primary: "context", compaction: "compaction", generate: "context" },
    { hooks: ["context", "generate"], primary: "context", compaction: "context", generate: "generate" },
    { hooks: ["compaction", "generate"], primary: null, compaction: "compaction", generate: "generate" },
    {
      hooks: ["context", "compaction", "generate"],
      primary: "context",
      compaction: "compaction",
      generate: "generate",
    },
  ] as const

  const seed = 48744
  const trials = FastCheck.sample(
    FastCheck.record({
      order: FastCheck.shuffledSubarray([...matrix], { minLength: matrix.length }),
      edits: FastCheck.array(
        FastCheck.record({
          names: FastCheck.shuffledSubarray(["context", "compaction", "generate"] as const, { minLength: 3 }),
          text: FastCheck.string({ minLength: 1, maxLength: 24 }),
          position: FastCheck.integer({ min: 0, max: 2 }),
        }),
        { minLength: matrix.length, maxLength: matrix.length },
      ),
    }),
    { seed, numRuns: 12 },
  )

  const prefix = Effect.fnUntraced(function* (
    requests: SessionModelRequest.Interface,
    kind: "primary" | "compaction" | "generate",
    active = false,
  ) {
    // /goal records its reminder before the step. Every request replays the same synthetic message.
    const messages = SessionModelRequest.replay({
      model,
      messages: active
        ? [
            {
              id: SessionMessage.ID.make("msg_reminder"),
              type: "synthetic",
              text: REMINDER.replace("${objective}", "Ship"),
              metadata: { source: "goal", goalID: "goal-prefix", reminder: true },
              time: { created: DateTime.makeUnsafe(0) },
            },
          ]
        : [],
    }).messages
    messages.push(Message.user("Question"), Message.assistant("Answer"))
    const review = "Review\n<untrusted_objective>\nShip\n</untrusted_objective>"
    if (kind === "generate") messages.push(Message.user(review))
    const prepared = yield* requests[kind]({
      session,
      agent: Agent.ID.make("build"),
      model,
      system: [SystemPart.make("Instructions")],
      messages,
      tools: {
        definitions: [new ToolDefinition({ name: "lookup", description: "Lookup", inputSchema: { type: "object" } })],
        execute: () => Effect.die("unused tool execution"),
      },
    })
    const { body } = yield* compileRequest(prepared.request)
    // Chat Completions puts system text in messages. Only generation already has a task appended.
    const wire = Schema.decodeUnknownSync(Schema.Array(Schema.Unknown))(body.messages)
    if (kind === "generate") expect(wire.at(-1)).toEqual({ role: "user", content: review })
    return JSON.stringify({
      ...body,
      max_tokens: undefined,
      max_completion_tokens: undefined,
      messages: kind === "generate" ? wire.slice(0, -1) : wire,
    })
  })

  for (const active of [false, true]) {
    it.effect(`preserves the wire prefix across all hook subsets (active goal: ${active})`, () =>
      Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        const host = yield* PluginHost.makeFactory(plugins)
        const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))

        const check = Effect.fnUntraced(function* (index: number) {
          const trial = trials[index]!
          const label = `seed ${seed}, trial ${index}`
          const calls: string[] = []
          for (const [i, row] of trial.order.entries()) {
            const edit = trial.edits[i]!
            const id = row.hooks.join("+")
            const plugin = host(id)
            for (const name of edit.names) {
              if (!row.hooks.some((hook) => hook === name)) continue
              yield* plugin.session.hook(name, (event) =>
                Effect.sync(() => {
                  calls.push(`${id}:${name}`)
                  // Auxiliary-only hooks have no primary edit to share.
                  if (!row.primary) return
                  const tag = `${id}:${edit.text}`
                  event.system.push(SystemPart.make(`system:${tag}`))
                  event.tools.lookup!.description += ` tool:${tag}`
                  event.messages.splice(edit.position, 0, Message.user(`message:${tag}`))
                }),
              )
            }
          }
          const prefixes = []
          for (const kind of ["primary", "compaction", "generate"] as const) {
            calls.length = 0
            prefixes.push(yield* prefix(requests, kind, active))
            expect(calls, `${label}, ${kind}`).toEqual(
              trial.order.flatMap((row) => (row[kind] ? [`${row.hooks.join("+")}:${row[kind]}`] : [])),
            )
          }
          const primary = prefixes[0]!
          expect(primary.match(/Keep working toward it\./g) ?? []).toHaveLength(active ? 1 : 0)
          for (const part of ["system", "tool", "message"]) expect(primary).toContain(`${part}:context:`)
          expect(prefixes[1], `${label}, compaction`).toBe(primary)
          expect(prefixes[2], `${label}, generate`).toBe(primary)
          return primary
        })

        const run = Effect.fnUntraced(function* (names: ReadonlyArray<"context" | "compaction" | "generate">) {
          // Seed the registry keys without changing the order of any applicable callback.
          const other = host("other")
          for (const name of names)
            yield* other.session.hook(name, () => Effect.die("wrong provider"), { providerID: "other" })
          return yield* check(0)
        })
        // Repeat one trial under all key orders, keeping the plugin order and edits fixed.
        for (let index = 1; index < trials.length; index++) yield* Effect.scoped(check(index))
        const expected = yield* Effect.scoped(run(["context", "compaction", "generate"]))
        for (const order of [
          ["context", "generate", "compaction"],
          ["compaction", "context", "generate"],
          ["compaction", "generate", "context"],
          ["generate", "context", "compaction"],
          ["generate", "compaction", "context"],
        ] as const)
          expect(yield* Effect.scoped(run(order)), order.join(",")).toBe(expected)
      }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
    )
  }

  it.effect("late overrides keep the first matching context position through disposal and re-registration", () =>
    Effect.gen(function* () {
      const plugins = yield* Plugin.Service
      const host = yield* PluginHost.makeFactory(plugins)
      const a = host("a")
      const b = host("b")
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      const append = (tag: string) => (event: SessionContext) =>
        Effect.sync(() => {
          event.tools.lookup!.description += tag
        })
      // The non-matching hook must not move A's overrides ahead of B's first edit.
      yield* a.session.hook("context", append("wrong"), { providerID: "other" })
      yield* b.session.hook("context", append("before"))
      yield* a.session.hook("context", append("A"), { providerID: "test" })
      yield* a.session.hook("context", append("B"), { providerID: "test" })
      yield* b.session.hook("context", append("after"))
      const primary = yield* prefix(requests, "primary")
      expect(primary).toContain("LookupbeforeABafter")
      for (const kind of ["compaction", "generate"] as const) {
        const first = yield* a.session.hook(kind, append("A"))
        const second = yield* a.session.hook(kind, append("B"))
        expect(yield* prefix(requests, kind)).toBe(primary)
        yield* first.dispose
        expect(yield* prefix(requests, kind)).toContain("LookupbeforeBafter")
        yield* second.dispose
        expect(yield* prefix(requests, kind)).toBe(primary)
        const again = yield* a.session.hook(kind, append("AB"))
        expect(yield* prefix(requests, kind)).toBe(primary)
        yield* again.dispose
      }
    }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
  )

  it.effect("unowned registrations cannot suppress one another", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      yield* hooks.register("session", "context", (event) =>
        Effect.sync(() => event.system.push(SystemPart.make("Shared"))),
      )
      yield* hooks.register("session", "compaction", () => Effect.void)
      expect(yield* prefix(requests, "compaction")).toContain("Shared")
    }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
  )

  it.effect("honors provider-specific opt-outs until disposed and keeps standalone requests isolated", () =>
    Effect.gen(function* () {
      const plugins = yield* Plugin.Service
      const host = yield* PluginHost.make(plugins, "shared")
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      const input = () => ({
        session,
        agent: Agent.ID.make("build"),
        model,
        system: [],
        messages: [Message.user("Original")],
      })
      yield* host.session.hook("context", (event) =>
        Effect.sync(() => {
          event.messages = [Message.user("Edited")]
        }),
      )
      yield* host.session.hook("compaction", () => Effect.void, { providerID: "other" })
      const optOut = yield* host.session.hook("compaction", () => Effect.void, { providerID: "test" })
      expect((yield* requests.compaction(input())).request.messages).toEqual(input().messages)
      yield* optOut.dispose
      expect((yield* requests.compaction(input())).request.messages).toEqual([Message.user("Edited")])
      expect((yield* requests.generate(input())).request.messages).toEqual([Message.user("Edited")])
      expect((yield* requests.generate({ ...input(), history: false })).request.messages).toEqual(input().messages)
      expect((yield* requests.title(input())).request.messages).toEqual(input().messages)

      const history: Array<boolean | undefined> = []
      yield* host.session.hook("generate", (event) => Effect.sync(() => history.push(event.history)))
      expect((yield* requests.generate(input())).request.messages).toEqual(input().messages)
      expect((yield* requests.generate({ ...input(), history: false })).request.messages).toEqual(input().messages)
      expect(history).toEqual([true, false])
    }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
  )
})

describe("SessionModelRequest HTTP hooks", () => {
  it.effect("passes declared freeform formats through for the AI package to match against the model", () =>
    Effect.gen(function* () {
      const inputSchema = { type: "object", properties: { value: { type: "string" } }, required: ["value"] }
      const formats = [
        { type: "text" },
        { type: "regex", pattern: "[0-9]+" },
        { type: "lark", grammar: 'start: "x"' },
      ] as const
      const tools = {
        definitions: formats.map(
          (freeform) => new ToolDefinition({ name: freeform.type, description: "", inputSchema, freeform }),
        ),
        execute: () => Effect.die("unused tool execution"),
      }
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      const cases: Array<typeof model.capabilities.freeform> = [undefined, [], ["text", "lark"], ["regex"]]
      for (const supported of cases) {
        const prepared = yield* requests.primary({
          session,
          agent: Agent.ID.make("build"),
          model: { ...model, capabilities: { ...model.capabilities, freeform: supported } },
          system: [],
          messages: [],
          tools,
        })
        expect(
          prepared.request.tools.map((tool) => tool.type === "tool" && [tool.name, tool.inputSchema, tool.freeform]),
        ).toEqual(formats.map((format) => [format.type, inputSchema, format]))
      }
    }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
  )

  it.effect("tags every Session request kind on http.request and http.response", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      const seen: Array<{ hook: string; kind: SessionRequestKind; agent: Agent.ID }> = []
      yield* hooks.register("session", "http.request", (event) =>
        Effect.sync(() => {
          seen.push({ hook: "request", kind: event.kind, agent: event.agent })
        }),
      )
      yield* hooks.register("session", "http.response", (event) =>
        Effect.sync(() => {
          seen.push({ hook: "response", kind: event.kind, agent: event.agent })
        }),
      )
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))

      for (const kind of KINDS) {
        const prepared = yield* requests[kind]({
          session,
          agent: Agent.ID.make("build"),
          model,
          system: [],
          messages: [],
        })
        const http = prepared.options.http
        if (!http) throw new Error(`Expected HTTP middleware for ${kind}`)
        yield* http(HttpClientRequest.post("https://example.test/v1/chat/completions"), (request) =>
          Effect.succeed(HttpClientResponse.fromWeb(request, new Response("{}", { status: 200 }))),
        )
      }

      expect(seen).toEqual(
        KINDS.flatMap((kind) => [
          { hook: "request", kind, agent: Agent.ID.make("build") },
          { hook: "response", kind, agent: Agent.ID.make("build") },
        ]),
      )
    }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
  )

  it.effect("sends a kept request's original body and a replaced request's new body", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      let replace = false
      yield* hooks.register("session", "http.request", (event) =>
        Effect.sync(() => {
          if (replace) {
            event.request = new Request(event.request.url, { method: "POST", body: '{"replaced":true}' })
            return
          }
          event.request.headers.set("x-plugin", "kept")
        }),
      )
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      const prepared = yield* requests.primary({
        session,
        agent: Agent.ID.make("build"),
        model,
        system: [],
        messages: [],
      })
      const http = prepared.options.http
      if (!http) throw new Error("Expected HTTP middleware")
      const original = HttpClientRequest.post("https://example.test/v1/chat/completions").pipe(
        HttpClientRequest.bodyText('{"messages":[]}', "application/json"),
      )
      const send = () => {
        const sent: HttpClientRequest.HttpClientRequest[] = []
        return http(original, (request) =>
          Effect.sync(() => {
            sent.push(request)
            return HttpClientResponse.fromWeb(request, new Response("{}", { status: 200 }))
          }),
        ).pipe(Effect.map(() => sent[0]!))
      }

      const kept = yield* send()
      expect(kept.body).toBe(original.body)
      expect(kept.headers["x-plugin"]).toBe("kept")

      replace = true
      const replaced = yield* send()
      expect(replaced.body._tag).toBe("Uint8Array")
      if (replaced.body._tag !== "Uint8Array") return
      expect(new TextDecoder().decode(replaced.body.body)).toBe('{"replaced":true}')
    }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
  )

  it.effect("answers a request with a response an http.request hook supplies, without sending it", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      const seen: string[] = []
      yield* hooks.register("session", "http.request", (event) =>
        Effect.sync(() => {
          seen.push(`request:${"response" in event}`)
          event.response = Response.json({ error: { message: "answered by plugin" } }, { status: 403 })
        }),
      )
      yield* hooks.register("session", "http.response", (event) =>
        Effect.sync(() => void seen.push(`response:${event.response.status}`)),
      )
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      const prepared = yield* requests.primary({
        session,
        agent: Agent.ID.make("build"),
        model,
        system: [],
        messages: [],
      })
      const http = prepared.options.http
      if (!http) throw new Error("Expected HTTP middleware")
      let sent = 0
      const response = yield* http(HttpClientRequest.post("https://example.test/v1/chat/completions"), (request) =>
        Effect.sync(() => {
          sent += 1
          return HttpClientResponse.fromWeb(request, new Response("{}", { status: 200 }))
        }),
      )

      expect(sent).toBe(0)
      expect(response.status).toBe(403)
      expect(yield* response.json).toEqual({ error: { message: "answered by plugin" } })
      expect(seen).toEqual(["request:true", "response:403"])
    }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
  )

  it.effect("keeps hook edits to a tool schema out of later requests", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      yield* hooks.register("session", "context", (event) =>
        Effect.sync(() => {
          const input = event.tools.lookup!.input as { required: string[] }
          input.required.push("extra")
        }),
      )
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      const inputSchema = { type: "object", properties: { id: { type: "string" } }, required: ["id"] }
      const tools = {
        definitions: [new ToolDefinition({ name: "lookup", description: "Lookup", inputSchema })],
        execute: () => Effect.die("unused tool execution"),
      }

      const required = yield* Effect.forEach([1, 2], () =>
        requests.primary({ session, agent: Agent.ID.make("build"), model, system: [], messages: [], tools }).pipe(
          Effect.map((prepared) => {
            const tool = prepared.request.tools[0]
            return tool?.type === "tool" ? tool.inputSchema.required : undefined
          }),
        ),
      )

      expect(required).toEqual([
        ["id", "extra"],
        ["id", "extra"],
      ])
      expect(inputSchema.required).toEqual(["id"])
    }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
  )

  const signed = (signature: string) => ({ test: { signature } })
  const transcript = [
    Message.assistant([ReasoningPart.make("Think", { native: signed("stored") }), TextPart.make("Answer")]),
  ]
  const sent = (signature: string) => [
    ReasoningPart.make("Think", { native: signed(signature) }),
    TextPart.make("Answer"),
  ]
  const editReasoning = (
    messages: Array<SessionRequestMessage>,
    edit: (part: Extract<SessionRequestMessage["content"][number], { type: "reasoning" }>) => object,
  ) =>
    messages.map((message) =>
      message.role === "assistant"
        ? { ...message, content: message.content.map((part) => (part.type === "reasoning" ? edit(part) : part)) }
        : message,
    ) as Array<SessionRequestMessage>

  it.effect("lets message hooks read and edit providerMetadata as before", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      const seen: unknown[] = []
      const hook = (event: { messages: Array<SessionRequestMessage> }) =>
        Effect.sync(() => {
          const [reasoning] = event.messages[0]?.content ?? []
          seen.push(reasoning?.type === "reasoning" ? reasoning.providerMetadata : undefined)
          event.messages = editReasoning(event.messages, (part) => ({ ...part, providerMetadata: signed("edited") }))
        })
      yield* hooks.register("session", "context", hook, { pluginID: "metadata" })
      yield* hooks.register("session", "compaction", hook, { pluginID: "metadata" })
      yield* hooks.register("session", "generate", hook, { pluginID: "metadata" })
      yield* hooks.register("session", "title", hook)
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))

      for (const kind of KINDS) {
        const prepared = yield* requests[kind]({
          session,
          agent: Agent.ID.make("build"),
          model,
          system: [],
          messages: transcript,
        })
        expect(prepared.request.messages[0]?.content).toEqual(sent("edited"))
      }
      expect(seen).toEqual(KINDS.map(() => signed("stored")))
    }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
  )

  it.effect("lets message hooks set native and rebuild messages with AI constructors", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      const edits = [
        (messages: Array<SessionRequestMessage>) =>
          editReasoning(messages, (part) => ({ ...part, native: signed("edited") })),
        (messages: Array<SessionRequestMessage>) =>
          messages.map((message) =>
            message.role === "assistant"
              ? new AssistantMessage({ ...message, content: [...message.content] })
              : message,
          ),
      ]
      let edit = edits[0]!
      const seen: unknown[] = []
      yield* hooks.register("session", "context", (event) =>
        Effect.sync(() => {
          event.messages = edit(event.messages)
        }),
      )
      // A later plugin still reads `providerMetadata`, whatever the earlier one did.
      yield* hooks.register("session", "context", (event) =>
        Effect.sync(() => {
          const [reasoning] = event.messages[0]?.content ?? []
          seen.push(reasoning?.type === "reasoning" ? reasoning.providerMetadata : undefined)
        }),
      )
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      const content = yield* Effect.forEach(edits, (next) => {
        edit = next
        return requests
          .primary({ session, agent: Agent.ID.make("build"), model, system: [], messages: transcript })
          .pipe(Effect.map((prepared) => prepared.request.messages[0]?.content))
      })

      expect(content).toEqual([sent("edited"), sent("stored")])
      expect(seen).toEqual([signed("edited"), signed("stored")])
    }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
  )

  it.effect("offers WebSocket alongside HTTP hooks and routes the WebSocket hooks", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      const seen: string[] = []
      yield* hooks.register("session", "http.request", () => Effect.sync(() => void seen.push("http.request")))
      yield* hooks.register("session", "experimental.ws.handshake", (event) =>
        Effect.sync(() => {
          seen.push(`handshake:${event.kind}:${event.url}`)
          event.headers.authorization = "Bearer minted"
          delete event.headers["api-key"]
        }),
      )
      yield* hooks.register("session", "experimental.ws.send", (event) =>
        Effect.sync(() => {
          seen.push(`send:${event.kind}:${event.frame}`)
          event.frame = `${event.frame}+plugin`
        }),
      )
      yield* hooks.register("session", "experimental.ws.receive", (event) =>
        Effect.sync(() => {
          seen.push(`receive:${event.kind}:${event.frame}`)
          event.frame = event.frame.toUpperCase()
        }),
      )
      let interceptor: SessionModelTransport.Interceptor | undefined
      const websocketTransport = SessionModelTransport.Service.of({
        context: (given) => {
          interceptor = given
          return Context.empty()
        },
        close: () => Effect.void,
        closeAll: Effect.void,
      })
      const requests = yield* SessionModelRequest.Service.pipe(
        Effect.provide(SessionModelRequest.layer),
        Effect.provideService(SessionModelTransport.Service, websocketTransport),
      )
      const prepared = yield* requests.primary({
        session,
        agent: Agent.ID.make("build"),
        model: SessionRunnerModel.resolved(
          languageModel({
            id: "gpt-5.5",
            provider: "test",
            api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1" }),
          }),
          {
            capabilities: { tools: true, input: ["text"], output: ["text"] },
            cost: [],
            limit: { context: 200_000, output: 32_000 },
            transport: "websocket",
          },
        ),
        system: [],
        messages: [],
        webSocket: "session",
      })

      expect(prepared.options.http).toBeDefined()
      expect(prepared.options.webSocket).toBeDefined()
      if (!interceptor?.handshake || !interceptor.send || !interceptor.receive)
        throw new Error("Expected a full WebSocket interceptor")
      const bound = [
        yield* interceptor.handshake({ url: "wss://example.test/v1/responses", headers: { "api-key": "k" } }),
      ]
      const frames = [yield* interceptor.send("create"), yield* interceptor.receive("created")]
      expect(bound).toEqual([{ url: "wss://example.test/v1/responses", headers: { authorization: "Bearer minted" } }])
      expect(frames).toEqual(["create+plugin", "CREATED"])
      expect(seen).toEqual([
        "handshake:primary:wss://example.test/v1/responses",
        "send:primary:create",
        "receive:primary:created",
      ])
    }),
  )
})

describe("SessionModelRequest Code Mode parallel guidance", () => {
  const makeTools = (names: ReadonlyArray<string>) => ({
    definitions: names.map(
      (name) =>
        new ToolDefinition({
          name,
          description: name,
          inputSchema: { type: "object", properties: {} },
        }),
    ),
    execute: () => Effect.die("unused tool execution"),
  })

  it.effect("replaces only the parallel line when full_codemode is on and execute is offered", () =>
    Effect.gen(function* () {
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      const base = SessionSystemPrompt.make(["execute", "subagent"])
      const instructions = SystemPart.make(`Instructions note: ${SessionSystemPrompt.PARALLEL_TOOLS_LINE}`)
      const inputSystem = [SystemPart.make(base), instructions]

      const prepared = yield* requests.primary({
        session,
        agent: Agent.ID.make("build"),
        model,
        system: inputSystem,
        messages: [],
        tools: makeTools(["execute", "subagent"]),
      })

      const text = prepared.request.system[0]?.text ?? ""
      expect(text).toContain(SessionSystemPrompt.CODEMODE_PARALLEL_LINE)
      expect(text).not.toContain(SessionSystemPrompt.PARALLEL_TOOLS_LINE)
      expect(text.replace(SessionSystemPrompt.CODEMODE_PARALLEL_LINE, SessionSystemPrompt.PARALLEL_TOOLS_LINE)).toBe(
        base,
      )
      // Later system parts (e.g. instructions) and the caller's input array are untouched.
      expect(prepared.request.system[1]?.text).toBe(instructions.text)
      expect(inputSystem[0]?.text).toBe(base)
    }).pipe(
      Effect.provideService(SessionModelTransport.Service, transport),
      Effect.provide(Flag.testLayer([], { overrides: "full_codemode" })),
    ),
  )

  for (const [name, mode, template] of [
    ["gpt", "override", PROMPT_GPT],
    ["gpt-6.2", "override", PROMPT_GPT_6_2],
    ["gpt-astra", "override", PROMPT_ASTRA],
    ["anthropic", "append", PROMPT_ANTHROPIC],
    ["meta", "append", PROMPT_META],
    ["kimi", "append", PROMPT_KIMI],
  ] as const) {
    it.effect(`applies the replacement after ${name} (${mode}) prompt hook rewrites system[0]`, () =>
      Effect.gen(function* () {
        const hooks = yield* PluginHooks.Service
        yield* hooks.register("session", "context", (event) =>
          Effect.sync(() => {
            const first = event.system[0]
            if (!first) return
            const rendered = SessionSystemPrompt.render(template, Object.keys(event.tools))
            event.system[0] = {
              ...first,
              text: mode === "append" ? `${first.text}\n\n${rendered}` : rendered,
            }
          }),
        )
        const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
        const defaultBase = SessionSystemPrompt.make(["execute"])
        const rendered = SessionSystemPrompt.render(template, ["execute"])
        const familyBase = mode === "append" ? `${defaultBase}\n\n${rendered}` : rendered

        const prepared = yield* requests.primary({
          session,
          agent: Agent.ID.make("build"),
          model,
          system: [SystemPart.make(defaultBase)],
          messages: [],
          tools: makeTools(["execute"]),
        })

        const text = prepared.request.system[0]?.text ?? ""
        expect(text).toContain(SessionSystemPrompt.CODEMODE_PARALLEL_LINE)
        expect(text).not.toContain(SessionSystemPrompt.PARALLEL_TOOLS_LINE)
        expect(text.replace(SessionSystemPrompt.CODEMODE_PARALLEL_LINE, SessionSystemPrompt.PARALLEL_TOOLS_LINE)).toBe(
          familyBase,
        )
      }).pipe(
        Effect.provideService(SessionModelTransport.Service, transport),
        Effect.provide(Flag.testLayer([], { overrides: "full_codemode" })),
      ),
    )
  }

  it.effect("keeps the original line when full_codemode is off", () =>
    Effect.gen(function* () {
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      const base = SessionSystemPrompt.make(["execute", "subagent"])

      const prepared = yield* requests.primary({
        session,
        agent: Agent.ID.make("build"),
        model,
        system: [SystemPart.make(base)],
        messages: [],
        tools: makeTools(["execute", "subagent"]),
      })

      expect(prepared.request.system[0]?.text).toBe(base)
      expect(prepared.request.system[0]?.text).toContain(SessionSystemPrompt.PARALLEL_TOOLS_LINE)
      expect(prepared.request.system[0]?.text).not.toContain(SessionSystemPrompt.CODEMODE_PARALLEL_LINE)
    }).pipe(
      Effect.provideService(SessionModelTransport.Service, transport),
      Effect.provide(Flag.testLayer([], { overrides: "-full_codemode" })),
    ),
  )

  it.effect("keeps the original line when execute is not offered or removed by a hook", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))

      const directBase = SessionSystemPrompt.make(["read", "shell"])
      const withoutExecute = yield* requests.primary({
        session,
        agent: Agent.ID.make("build"),
        model,
        system: [SystemPart.make(directBase)],
        messages: [],
        tools: makeTools(["read", "shell"]),
      })
      expect(withoutExecute.request.system[0]?.text).toBe(directBase)

      yield* hooks.register("session", "context", (event) =>
        Effect.sync(() => {
          delete event.tools.execute
        }),
      )
      const hookRemovedBase = SessionSystemPrompt.make(["execute", "subagent"])
      const hookRemoved = yield* requests.primary({
        session,
        agent: Agent.ID.make("build"),
        model,
        system: [SystemPart.make(hookRemovedBase)],
        messages: [],
        tools: makeTools(["execute", "subagent"]),
      })
      expect(hookRemoved.request.system[0]?.text).toBe(hookRemovedBase)
    }).pipe(
      Effect.provideService(SessionModelTransport.Service, transport),
      Effect.provide(Flag.testLayer([], { overrides: "full_codemode" })),
    ),
  )
})
