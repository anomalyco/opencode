import { describe, expect } from "bun:test"
import { AssistantMessage, LanguageModel, Message, ReasoningPart, TextPart, ToolDefinition } from "@opencode/ai/effect"
import { OpenAIChat } from "@opencode/ai/internal/protocols"
import { Agent } from "@opencode/schema/agent"
import { Money } from "@opencode/schema/money"
import { Session } from "@opencode/schema/session"
import type { SessionRequestKind, SessionRequestMessage } from "@opencode/plugin/effect/session"
import { Location } from "@opencode/core/location"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionHookMessage } from "@opencode/core/session/hook-message"
import { SessionModelRequest } from "@opencode/core/session/model-request"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { DateTime, Effect, Stream } from "effect"
import { HttpClientRequest, HttpClientResponse } from "effect/http"
import { testEffect } from "./lib/effect"
import { PluginTestLayer } from "./plugin/fixture"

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
  LanguageModel.make({
    id: "gpt-5.5",
    provider: "test",
    api: OpenAIChat.api.with({ baseURL: "https://api.openai.com/v1" }),
  }),
  {
    capabilities: { tools: true, input: ["text"], output: ["text"] },
    cost: [],
    limit: { context: 200_000, output: 32_000 },
  },
)
const transport = SessionModelTransport.Service.of({
  bind: () => ({ execute: () => Effect.die("unused WebSocket execution") }),
  close: () => Effect.void,
  closeAll: Effect.void,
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

  it.effect("shares untouched tool schemas and lazily clones only accessed ones", () =>
    Effect.gen(function* () {
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      const untouchedSchema = { type: "object", properties: { a: { type: "string" } }, required: ["a"] }
      const renamedSchema = { type: "object", properties: { b: { type: "string" } }, required: ["b"] }
      const replacedSchema = { type: "object", properties: { c: { type: "string" } }, required: ["c"] }
      const nextSchema = { type: "object", properties: { d: { type: "number" } }, required: ["d"] }
      const tools = {
        definitions: [
          new ToolDefinition({ name: "untouched", description: "Untouched", inputSchema: untouchedSchema }),
          new ToolDefinition({ name: "rename_me", description: "Rename", inputSchema: renamedSchema }),
          new ToolDefinition({ name: "replace_me", description: "Replace", inputSchema: replacedSchema }),
        ],
        execute: () => Effect.die("unused tool execution"),
      }

      // With zero hooks, all schemas pass through by reference.
      const noHooks = yield* requests.primary({
        session,
        agent: Agent.ID.make("build"),
        model,
        system: [],
        messages: [],
        tools,
      })
      const noHookUntouched = noHooks.request.tools.find((t) => t.type === "tool" && t.name === "untouched")
      expect(noHookUntouched?.type === "tool" && noHookUntouched.inputSchema).toBe(tools.definitions[0]!.inputSchema)

      // With a hook that renames one tool and replaces another's input, untouched and renamed schemas are not deep-cloned.
      const hooks = yield* PluginHooks.Service
      yield* hooks.register("session", "context", (event) =>
        Effect.sync(() => {
          event.tools.renamed = event.tools.rename_me!
          delete event.tools.rename_me
          event.tools.replace_me!.input = nextSchema
        }),
      )
      const withHooks = yield* requests.primary({
        session,
        agent: Agent.ID.make("build"),
        model,
        system: [],
        messages: [],
        tools,
      })
      const byName = new Map(withHooks.request.tools.map((t) => [t.type === "tool" ? t.name : "", t]))
      const tUntouched = byName.get("untouched")
      const tRenamed = byName.get("renamed")
      const tReplaced = byName.get("replace_me")
      expect(tUntouched?.type === "tool" && tUntouched.inputSchema).toBe(tools.definitions[0]!.inputSchema)
      expect(tRenamed?.type === "tool" && tRenamed.inputSchema.properties).toBe(renamedSchema.properties)
      expect(tReplaced?.type === "tool" && tReplaced.inputSchema).toEqual(nextSchema)
      expect(replacedSchema.properties).toEqual({ c: { type: "string" } })
    }).pipe(Effect.provideService(SessionModelTransport.Service, transport)),
  )

  it.effect("preserves clean message and array references across no-op message hooks", () =>
    Effect.gen(function* () {
      const clean = Message.user([TextPart.make("hello"), TextPart.make("world")])
      expect(SessionHookMessage.toHook(clean)).toBe(clean)
      expect(SessionHookMessage.fromHook(SessionHookMessage.toHook(clean))).toBe(clean)

      const hooks = yield* PluginHooks.Service
      yield* hooks.register("session", "context", () => Effect.void)
      yield* hooks.register("session", "context", () => Effect.void)
      const messages: Array<SessionRequestMessage> = [SessionHookMessage.toHook(clean)]
      const event = yield* hooks.trigger("session", "context", {
        sessionID: session.id,
        model: model.ref,
        agent: Agent.ID.make("build"),
        system: [],
        messages,
        tools: {},
        options: {},
      })
      expect(event.messages).toBe(messages)
    }),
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
      yield* hooks.register("session", "context", hook)
      yield* hooks.register("session", "compaction", hook)
      yield* hooks.register("session", "generate", hook)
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

  it.effect("offers the WebSocket executor alongside HTTP hooks and routes the WebSocket hooks", () =>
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
      const bound: Array<{ url: string; headers: Record<string, string> }> = []
      const frames: string[] = []
      const websocketTransport = SessionModelTransport.Service.of({
        bind: (_sessionID, interceptor) => ({
          execute: () =>
            Effect.gen(function* () {
              if (!interceptor?.handshake || !interceptor.send || !interceptor.receive)
                throw new Error("Expected a full WebSocket interceptor")
              bound.push(
                yield* interceptor.handshake({ url: "wss://example.test/v1/responses", headers: { "api-key": "k" } }),
              )
              frames.push(yield* interceptor.send("create"))
              frames.push(yield* interceptor.receive("created"))
              return { frames: Stream.empty, complete: Effect.void }
            }),
        }),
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
          LanguageModel.make({
            id: "gpt-5.5",
            provider: "test",
            api: OpenAIChat.api.with({ baseURL: "https://api.openai.com/v1" }),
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
      yield* prepared.options.webSocket!.execute({} as never)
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
