import { expect } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { createHash } from "node:crypto"
import { Context, Effect, Fiber, Layer, Logger, Schedule, Schema, Stream } from "effect"
import { TestClock } from "effect/testing"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { serveRoutes } from "./fixture/routes"
import type { SessionMessage } from "@opencode/schema/session-message"
import { Bus } from "@opencode/core/bus"
import { KV } from "@opencode/core/kv"
import { Database } from "@opencode/core/database/database"
import { SessionCwd } from "@opencode/core/session/cwd"
import { Environment } from "@opencode/core/environment/index"
import { AbsolutePath } from "@opencode/core/schema"
import { generateTitle, SessionAcpTurn } from "@opencode/core/session/acp/turn"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Location } from "@opencode/schema/location"
import { SessionStore } from "@opencode/core/session/store"
import { SessionRunner } from "@opencode/core/session/runner/index"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { storage } from "../../core/src/plugin/host"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionSchema } from "@opencode/core/session/schema"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
import { Permission } from "@opencode/schema/permission"
import { AcpBackend } from "@opencode/core/session/acp/backend"
import { mappingKey } from "@opencode/core/session/acp/mapping"
import { unmappedTools } from "@opencode/core/session/acp/tool"
import { antigravityBackend } from "../../core/src/plugin/provider/antigravity/backend"
import { connect } from "../../core/src/session/acp/connection"
import { withEnv } from "../../core/test/fixture/env"

// The fixture shadows the official executable via a POSIX shebang.
const fixedAgent: AcpBackend.Descriptor = {
  id: "fixed-agent",
  name: "Fixed ACP fixture",
  providerID: Provider.ID.make("fixed-acp"),
  command: [process.execPath, path.join(import.meta.dir, "fixture", "acp-fixed-agent.ts")],
  connect,
  loadTools: async () => unmappedTools,
  resolve: (catalog, model) =>
    catalog.some((entry) => entry.providerID === model.providerID && entry.id === model.id) ? {} : undefined,
}

const test = process.platform === "win32" ? it.live.skip : it.live
test("switches providers through the session API and preserves ACP context", () => {
  const logs: unknown[][] = []
  const logger = Logger.make((event) => {
    if (Array.isArray(event.message)) logs.push(event.message)
  })
  return withEnv({ OPENCODE_ACP_TRACE: undefined }, () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const before = process.env.PATH
      const executable = path.join(tmp.path, "agy")
      const script = path.join(import.meta.dir, "fixture", "antigravity-agent.ts")
      yield* Effect.promise(() =>
        fs.writeFile(executable, `#!/bin/sh\nexec "${process.execPath}" "${script}" "$@"\n`, { mode: 0o700 }),
      )
      yield* Effect.acquireRelease(
        Effect.sync(() => {
          process.env.PATH = `${tmp.path}${path.delimiter}${before ?? ""}`
        }),
        () =>
          Effect.sync(() => {
            if (before === undefined) delete process.env.PATH
            else process.env.PATH = before
          }),
      )
      const regularPrompts: string[] = []
      const regular = yield* Effect.acquireRelease(
        Effect.sync(() =>
          Bun.serve({
            hostname: "127.0.0.1",
            port: 0,
            async fetch(request) {
              const body = await request.json()
              regularPrompts.push(JSON.stringify(body.messages ?? body.input))
              const response = {
                id: "answer",
                object: "chat.completion.chunk",
                created: 1,
                model: "ordinary",
                choices: [{ index: 0, delta: { role: "assistant", content: "ORDINARY_REPLY" }, finish_reason: "stop" }],
              }
              return new Response(`data: ${JSON.stringify(response)}\n\ndata: [DONE]\n\n`, {
                headers: { "content-type": "text/event-stream" },
              })
            },
          }),
        ),
        (server) => Effect.promise(() => server.stop(true)),
      )
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, "AGENTS.md"), "Follow ACP_AGENTS_RULE in this repo.\n"))
      yield* Effect.promise(() =>
        Bun.write(
          path.join(tmp.path, "opencode.json"),
          JSON.stringify({
            experimental: { antigravity: true, machines: true },
            agents: { "acp-custom": { mode: "primary", system: "ACP_CUSTOM_AGENT_BODY" } },
            providers: {
              [fixedAgent.providerID]: {
                package: "",
                models: {
                  fixed: {},
                  "native-override": {
                    package: "aisdk:@ai-sdk/openai-compatible",
                    settings: { apiKey: "fixture", baseURL: regular.url.href },
                  },
                },
              },
              regular: {
                package: "aisdk:@ai-sdk/openai-compatible",
                settings: { apiKey: "fixture", baseURL: regular.url.href },
                models: { ordinary: {} },
              },
            },
          }),
        ),
      )
      const server = yield* serveRoutes(
        {
          database: { path: ":memory:" },
          config: { directory: tmp.path, claude: false },
          fs: { filewatcher: false },
          models: { fetch: false },
        },
        [AcpBackend.node.replace(AcpBackend.layer([...AcpBackend.builtins, fixedAgent]))],
      )
      const call = <T = unknown>(route: string, payload?: object, method = "POST") =>
        Effect.promise(async () => {
          const url = new URL(route, "http://opencode.local")
          url.searchParams.set("location[directory]", tmp.path)
          const response = await server.fetch(
            url,
            payload === undefined
              ? undefined
              : {
                  method,
                  headers: { "content-type": "application/json" },
                  body: JSON.stringify(payload),
                },
          )
          if (!response.ok) throw new Error(`${route} returned ${response.status}: ${await response.text()}`)
          return response.status === 204 ? (undefined as T) : ((await response.json()).data as T)
        })
      yield* server.pluginsLoaded(tmp.path)
      const models = yield* call<Model.Info[]>("/api/model").pipe(
        Effect.flatMap((data) =>
          data.some((model) => model.providerID === "antigravity") ? Effect.succeed(data) : Effect.fail("discovering"),
        ),
        Effect.retry({ schedule: Schedule.spaced("25 millis"), times: 100 }),
      )
      expect(
        models
          .filter((model) => model.providerID === "antigravity")
          .map((model) => String(model.id))
          .sort(),
      ).toEqual(["gemini-4-neon", "gemini-4-neon-xhigh", "gemini-one", "gemini-two", "gemini-unavailable", "new-model"])
      const neon = models.find((model) => model.id === "gemini-4-neon")
      expect(neon).toMatchObject({ modelID: "gemini-4-neon-high", variants: [{ id: "low" }, { id: "high" }], cost: [] })
      expect(neon?.limit).toEqual({ context: 524288, output: 0 })
      expect(models.find((model) => model.id === "new-model")).toMatchObject({
        modelID: "new-model-high",
        variants: [{ id: "low" }, { id: "high" }],
        limit: { context: 1000000, output: 0 },
      })
      expect(models.find((model) => model.id === "gemini-unavailable")?.limit).toEqual({ context: 0, output: 0 })
      expect(yield* call("/api/provider")).toEqual(
        expect.arrayContaining([expect.objectContaining({ id: "antigravity" })]),
      )
      const session = yield* call<{ id: string }>("/api/session", {
        location: { directory: tmp.path },
        title: "ACP test",
      })
      const root = `/api/session/${session.id}`
      const sessionID = SessionSchema.ID.make(session.id)
      const bus = Context.get(server.context, Bus.Service)
      const kv = Context.get(server.context, KV.Service)
      const db = Context.get(server.context, Database.Service).db
      const wait = () => call(`/api/experimental/session/${session.id}/wait`, {})
      const send = (providerID: string, id: string, text: string) =>
        call(`${root}/model`, { model: { providerID, id } }).pipe(Effect.andThen(call(`${root}/prompt`, { text })))
      const messages = () => call<SessionMessage.Info[]>(`${root}/message?order=asc&limit=200`)
      const last = () =>
        messages().pipe(
          Effect.map((messages) => {
            const message = messages.findLast((message) => message.type === "assistant")
            if (!message) throw new Error(`No assistant message: ${JSON.stringify(messages)}`)
            if (message.error) throw new Error(JSON.stringify(message.error))
            return message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("")
          }),
        )
      yield* send("regular", "ordinary", "write initial code")
      yield* wait()
      expect(yield* last()).toBe("ORDINARY_REPLY")
      yield* Effect.gen(function* () {
        const model = Model.Ref.make({ providerID: Provider.ID.openai, id: Model.ID.make("gpt") })
        yield* bus.publish(SessionEvent.Compaction.Started, { sessionID, reason: "manual" })
        yield* bus.publish(SessionEvent.Compaction.Ended, {
          sessionID,
          reason: "manual",
          model,
          text: "",
          native: {
            messages: [
              {
                role: "assistant",
                content: [{ type: "compaction", provider: "openai", encrypted: "opaque-checkpoint" }],
              },
            ],
          },
        })
      })
      yield* call(`${root}/model`, { model: { providerID: "antigravity", id: "gemini-two" } })
      yield* call(`${root}/prompt`, { text: "user input in a mixed batch", resume: false })
      yield* call(`${root}/synthetic`, { text: "background notice in a mixed batch" })
      yield* wait()
      const mixed = yield* last()
      expect(mixed).toContain("ACP_AGENTS_RULE")
      expect(mixed).not.toContain("skill://")
      expect(mixed).toContain("user input in a mixed batch")
      expect(mixed).toContain("OpenCode background context")
      expect(mixed).toContain("background notice in a mixed batch")
      expect(mixed).toContain("ORDINARY_REPLY")
      expect(mixed).toContain("write initial code")
      expect(mixed).not.toContain("opaque-checkpoint")
      yield* call(`${root}/synthetic`, { text: "notice before a queued prompt", resume: false })
      yield* call(`${root}/prompt`, { text: "queued user input", delivery: "queue" })
      yield* wait()
      const queued = yield* last()
      expect(queued).toContain("notice before a queued prompt")
      expect(queued).toContain("queued user input")
      yield* call(`${root}/agent`, { agent: "acp-custom" })
      yield* call(`${root}/prompt`, { text: "queued before a restart", delivery: "queue", resume: false })
      const locations = Context.get(server.context, LocationServiceMap.Service)
      const location = locations.get(Location.Ref.make({ directory: AbsolutePath.make(tmp.path) }))
      yield* SessionRunner.Service.use((runner) =>
        runner.drain({ sessionID, at: { _tag: "Continue", step: 1 } }),
      ).pipe(Effect.provide(location))
      const resumed = yield* last()
      expect(resumed).toContain("queued before a restart")
      expect(resumed).toContain("ACP_CUSTOM_AGENT_BODY")
      yield* call(`${root}/agent`, { agent: "build" })

      const exportURL = `/api/experimental/session/${session.id}/export`
      const exported = yield* call<{ messages: SessionMessage.Info[] }>(exportURL)
      expect(exported.messages.findLast((message) => message.type === "assistant")?.native?.acp).toBeDefined()
      const sanitized = yield* call<{ messages: SessionMessage.Info[] }>(`${exportURL}?sanitize=true`)
      expect(sanitized.messages.findLast((message) => message.type === "assistant")?.native).toEqual({
        acpBackend: "antigravity",
      })
      yield* send("antigravity", "gemini-two", "ask permission")
      const pendingPermission = () =>
        call<{ id: string; metadata: { input: { fixturePID: number } } }[]>(`${root}/permission`).pipe(
          Effect.flatMap((data) => (data[0] ? Effect.succeed(data[0]) : Effect.fail("waiting for permission"))),
          Effect.retry({ schedule: Schedule.spaced("25 millis"), times: 100 }),
        )
      const permission = yield* pendingPermission()
      yield* call(`${root}/permission/${permission.id}/reply`, { decision: "once" })
      yield* wait()
      const review = yield* last()
      expect(review).not.toContain("write initial code")
      expect(review).toContain("permission:true")
      const reviewMessage = (yield* messages()).findLast((message) => message.type === "assistant")
      const reviewTools = reviewMessage?.content.filter((part) => part.type === "tool")
      expect(reviewTools).toHaveLength(1)
      expect(reviewTools?.[0]).toMatchObject({
        name: "read",
        state: { status: "completed", input: { path: path.join(tmp.path, ".env") } },
      })
      const acp = review.split(":")[1]!
      expect(review).toStartWith(`gemini-two:${acp}:`)
      yield* send("regular", "ordinary", "make the fix")
      yield* wait()
      expect(yield* last()).toBe("ORDINARY_REPLY")
      expect(regularPrompts.at(-1)).toContain("permission:true")
      expect(regularPrompts.at(-1)).toContain("ACP_TOOL_RESULT")
      yield* send("antigravity", "gemini-one", "expire after this")
      yield* wait()
      const check = yield* last()
      expect(check).toStartWith(`gemini-one:${acp}:`)
      expect(check).toContain("make the fix")
      expect(check).not.toContain("write initial code")
      yield* send("antigravity", "gemini-one", "rebuild")
      yield* wait()
      const recovered = yield* last()
      expect(recovered.split(":")[1]).not.toBe(acp)
      expect(recovered).toContain("write initial code")
      const rewind = (yield* messages()).find((message) => message.type === "user" && message.text === "rebuild")!
      yield* call(`${root}/revert/stage`, { messageID: rewind.id, files: false })
      yield* call(`${root}/revert/commit`, {})
      yield* send("antigravity", "gemini-two", "after rewind")
      yield* wait()
      const rewound = yield* last()
      expect(rewound.split(":")[1]).not.toBe(recovered.split(":")[1])
      expect(rewound).not.toContain("rebuild")

      yield* send("antigravity", "gemini-two", "ask permission")
      const denied = yield* pendingPermission()
      yield* call(`${root}/permission/${denied.id}/reply`, { decision: "reject" })
      yield* wait()
      expect(yield* last()).toContain("permission:false")

      yield* send("antigravity", "gemini-two", "wait for cancel")
      const assistant = () =>
        messages().pipe(Effect.map((items) => items.findLast((message) => message.type === "assistant")))
      yield* assistant().pipe(
        Effect.flatMap((message) =>
          message?.content.some((part) => part.type === "text" && part.text.endsWith("wait for cancel"))
            ? Effect.void
            : Effect.fail("waiting for ACP output"),
        ),
        Effect.retry({ schedule: Schedule.spaced("25 millis"), times: 100 }),
      )
      const other = yield* call<{ id: string }>("/api/session", {
        location: { directory: tmp.path },
        title: "Concurrent ACP test",
        model: { providerID: "antigravity", id: "gemini-one" },
      })
      yield* call(`/api/session/${other.id}/model`, { model: { providerID: "antigravity", id: "gemini-one" } })
      yield* call(`/api/session/${other.id}/prompt`, { text: "independent input" })
      yield* call(`/api/experimental/session/${other.id}/wait`, {})
      const independent = JSON.stringify(yield* call(`/api/session/${other.id}/message`))
      expect(independent).toContain("independent input")
      expect(independent).not.toContain(rewound.split(":")[1]!)
      expect(independent).not.toContain("write initial code")

      yield* call(`${root}/interrupt`, {})
      yield* wait()
      expect((yield* assistant())?.error?.type).toBe("aborted")
      expect((yield* assistant())?.native?.acpBackend).toBe(antigravityBackend.id)
      const hungPID = Number(yield* Effect.promise(() => Bun.file(path.join(tmp.path, ".acp-fixture-hung-pid")).text()))
      expect(() => process.kill(hungPID, 0)).toThrow(expect.objectContaining({ code: "ESRCH" }))
      expect(JSON.stringify(yield* assistant())).not.toContain("late fixture output after cancel")
      expect(yield* call(`${root}/permission`)).toEqual([])
      yield* send("antigravity", "gemini-two", "ask permission before crash")
      const beforeCrash = yield* pendingPermission()
      const cancelledPermission = yield* bus.subscribe(Permission.Event.Replied).pipe(
        Stream.filter((event) => event.data.requestID === beforeCrash.id),
        Stream.runHead,
        Effect.timeout("3 seconds"),
        Effect.forkChild({ startImmediately: true }),
      )
      yield* Effect.sync(() => process.kill(beforeCrash.metadata.input.fixturePID, "SIGKILL"))
      yield* wait()
      expect((yield* assistant())?.error?.message).toMatch(/ACP|acp/i)
      expect((yield* assistant())?.native?.acpBackend).toBe(antigravityBackend.id)
      expect(yield* call(`${root}/permission`)).toEqual([])
      expect(yield* Fiber.join(cancelledPermission)).toMatchObject({ value: { data: { reply: "reject" } } })
      yield* send("antigravity", "gemini-unavailable", "must not send")
      yield* wait()
      expect((yield* assistant())?.error?.message).toContain("selected model is not available")
      expect((yield* assistant())?.content).toHaveLength(0)
      const acpSession = () =>
        messages().pipe(
          Effect.map((items) => {
            const assistant = items.findLast((item) => item.type === "assistant")
            if (assistant?.type !== "assistant") return undefined
            const native = assistant.native?.acp
            return Schema.is(Schema.Struct({ sessionId: Schema.String }))(native) ? native.sessionId : undefined
          }),
        )
      yield* send("antigravity", "gemini-one", "checkpoint before failed prompt")
      yield* wait()
      const failedFrom = yield* acpSession()
      expect(failedFrom).toBeString()
      const beforeExit = (yield* messages()).filter((message) => message.type === "assistant").length
      yield* send("antigravity", "gemini-one", "exit immediately")
      yield* wait()
      expect((yield* assistant())?.error?.message).toMatch(/ACP|acp/i)
      const completed = (yield* messages()).filter((message) => message.type === "assistant")
      expect(completed).toHaveLength(beforeExit + 1)
      const failedPrompt = (yield* messages()).findLast(
        (message) => message.type === "user" && message.text === "exit immediately",
      )!
      yield* call(`${root}/revert/stage`, { messageID: failedPrompt.id, files: false })
      yield* call(`${root}/revert/commit`, {})
      yield* send("antigravity", "gemini-one", "fresh prompt after exit")
      yield* wait()
      expect(yield* last()).toContain("fresh prompt after exit")
      // The failed turn may have reached the peer, so resuming an older session would replay stale context.
      const afterFailure = yield* acpSession()
      expect(afterFailure).toBeString()
      expect(afterFailure).not.toBe(failedFrom)

      // A peer that exits right after a successful turn is restored from the durable ACP session
      // mapping, so the next turn still has the conversation the process lost.
      yield* send("antigravity", "gemini-two", "remember acp-pineapple then exit after reply")
      yield* wait()
      const remembered = (yield* last()).split(":")[1]!
      yield* send("antigravity", "gemini-two", "recall")
      yield* wait()
      const recalled = yield* last()
      expect(recalled).toContain("remember acp-pineapple")
      expect(recalled.split(":")[1]).toBe(remembered)
      const savedMapping = kv.get(`antigravity:${session.id}`)
      expect(yield* savedMapping).toMatchObject({ sessionId: remembered })

      // The two peers intentionally report the same remote ID, so only backend ownership
      // distinguishes their live connections and persisted cursors.
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, ".acp-fixed-session-id"), remembered))
      const fixedMapping = kv.get(mappingKey(sessionID, fixedAgent.id))
      const agyBeforeSwitch = yield* savedMapping
      yield* send(fixedAgent.providerID, "fixed", "first fixed prompt")
      yield* wait()
      expect(yield* last()).toBe("FIXED_REPLY:1")
      const fixedReply = yield* assistant()
      if (!fixedReply) throw new Error("Expected the fixed ACP agent reply")
      expect(fixedReply.native?.acpBackend).toBe(fixedAgent.id)
      expect(yield* fixedMapping).toEqual({ sessionId: remembered, cursor: fixedReply.id })
      expect(yield* savedMapping).toEqual(agyBeforeSwitch)

      yield* send("antigravity", "gemini-two", "recall")
      yield* wait()
      expect(yield* acpSession()).toBe(remembered)
      expect(yield* last()).toContain("remember acp-pineapple")
      expect(yield* fixedMapping).toEqual({ sessionId: remembered, cursor: fixedReply.id })

      yield* send(fixedAgent.providerID, "fixed", "second fixed prompt")
      yield* wait()
      expect(yield* last()).toBe("FIXED_REPLY:2")

      yield* send("antigravity", "gemini-4-neon-low", "legacy fixture input")
      yield* wait()
      expect(yield* last()).toStartWith("gemini-4-neon-low:")
      yield* send("antigravity", "gemini-4-neon", "report usage and shell")
      yield* wait()
      const usageAssistant = (yield* messages()).findLast((message) => message.type === "assistant")
      expect(usageAssistant?.tokens).toEqual({
        input: 1000,
        output: 2000,
        reasoning: 500,
        cache: { read: 49000, write: 0 },
      })
      const shellTool = usageAssistant?.content.find((part) => part.type === "tool")
      expect(shellTool).toMatchObject({
        name: "shell",
        state: { status: "completed", content: [{ type: "text", text: "hi\n" }] },
      })
      expect(shellTool?.type === "tool" ? shellTool.state.input : undefined).toEqual({
        command: "echo hi",
        description: "Say hi",
      })
      yield* send("antigravity", "gemini-4-neon", "report failed shell")
      yield* wait()
      expect((yield* assistant())?.content.find((part) => part.type === "tool")).toMatchObject({
        name: "shell",
        executed: true,
        state: { status: "error", metadata: { status: "failed", exit: 3 } },
      })

      // Permission requests are checked as OpenCode's own tools would check the same work.
      const outside = yield* tmpdirScoped()
      const guarded = yield* call<{ id: string }>("/api/session", {
        location: { directory: tmp.path },
        title: "ACP permission rules",
        // OpenCode allows everything by default, so ask first to show that the specific rules decide.
        permissions: [
          { action: "shell", resource: "*", effect: "ask" },
          { action: "shell", resource: "git status", effect: "allow" },
          { action: "shell", resource: "rm *", effect: "deny" },
          { action: "edit", resource: "*", effect: "ask" },
          { action: "edit", resource: "src/*", effect: "allow" },
          { action: "external_directory", resource: "*", effect: "ask" },
          { action: "webfetch", resource: "*", effect: "ask" },
        ],
      })
      const guardedRoot = `/api/session/${guarded.id}`
      yield* call(`${guardedRoot}/model`, { model: { providerID: "antigravity", id: "gemini-one" } })
      const ask = (toolCall: object) =>
        call(`${guardedRoot}/prompt`, { text: `permission case:${JSON.stringify(toolCall)}` })
      const guardedPending = () =>
        call<{ id: string; action: string; resources: string[] }[]>(`${guardedRoot}/permission`).pipe(
          Effect.flatMap((data) => (data[0] ? Effect.succeed(data[0]) : Effect.fail("waiting for permission"))),
          Effect.retry({ schedule: Schedule.spaced("25 millis"), times: 100 }),
        )
      const settled = () =>
        call(`/api/experimental/session/${guarded.id}/wait`, {}).pipe(
          Effect.andThen(call<SessionMessage.Info[]>(`${guardedRoot}/message?order=asc&limit=200`)),
          Effect.map((items) => {
            const message = items.findLast((item) => item.type === "assistant")
            if (message?.type !== "assistant") throw new Error("No assistant message")
            return message
          }),
        )
      const reply = (message: SessionMessage.Info) =>
        message.type === "assistant"
          ? message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("")
          : ""

      yield* ask({ toolCallId: "allowed", kind: "execute", rawInput: { CommandLine: "git status" } })
      expect(reply(yield* settled())).toEndWith("permission:true")
      yield* ask({
        toolCallId: "denied",
        kind: "execute",
        title: "git status",
        rawInput: { CommandLine: "git status && rm -rf build" },
      })
      expect(reply(yield* settled())).toEndWith("permission:false")
      // A relative edit rule matches an absolute ACP location inside the project.
      yield* ask({
        toolCallId: "inside",
        kind: "edit",
        locations: [{ path: path.join(tmp.path, "src", "a.ts") }],
        content: [{ type: "diff", path: path.join(tmp.path, "src", "a.ts"), oldText: "a\n", newText: "b\n" }],
      })
      expect(reply(yield* settled())).toEndWith("permission:true")
      yield* ask({
        toolCallId: "outside",
        kind: "edit",
        locations: [{ path: path.join(outside.path, "a.ts") }],
        content: [{ type: "diff", path: path.join(outside.path, "a.ts"), oldText: "a\n", newText: "b\n" }],
      })
      const external = yield* guardedPending()
      expect(external.action).toBe("external_directory")
      yield* call(`${guardedRoot}/permission/${external.id}/reply`, { decision: "once" })
      const edit = yield* guardedPending().pipe(
        Effect.filterOrFail(
          (request) => request.id !== external.id,
          () => "waiting for edit permission",
        ),
        Effect.retry({ schedule: Schedule.spaced("25 millis"), times: 100 }),
      )
      expect(edit).toMatchObject({ action: "edit", metadata: { files: [{ status: "modified" }] } })
      yield* call(`${guardedRoot}/permission/${edit.id}/reply`, { decision: "reject" })
      expect(reply(yield* settled())).toEndWith("permission:false")
      yield* ask({ toolCallId: "fetch", kind: "fetch", rawInput: { Url: " https://opencode.ai/docs#section " } })
      const fetch = yield* guardedPending()
      expect(fetch).toMatchObject({ action: "webfetch", resources: ["https://opencode.ai/docs"] })
      yield* call(`${guardedRoot}/permission/${fetch.id}/reply`, { decision: "always" })
      expect(reply(yield* settled())).toEndWith("permission:true")
      // Saved OpenCode "always" rules auto-approve subsequent ACP requests without prompting again.
      yield* ask({ toolCallId: "fetch-again", kind: "fetch", rawInput: { Url: "https://opencode.ai/docs" } })
      expect(reply(yield* settled())).toEndWith("permission:true")
      yield* ask({ toolCallId: "fetch-invalid", kind: "fetch", rawInput: { Url: "mailto:example@example.test" } })
      expect(reply(yield* settled())).toEndWith("permission:false")
      expect(yield* call(`${guardedRoot}/permission`)).toEqual([])
      yield* ask({ toolCallId: "delete", kind: "delete", title: "Delete a.ts", locations: [{ path: "a.ts" }] })
      const unsupported = yield* settled()
      expect(reply(unsupported)).toEndWith("permission:false")
      expect(JSON.stringify(unsupported.content)).toContain("no matching OpenCode permission")
      expect(yield* call(`${guardedRoot}/permission`)).toEqual([])
      yield* ask({
        toolCallId: "external-interrupt",
        kind: "read",
        locations: [{ path: outside.path }],
      })
      const interrupted = yield* guardedPending()
      expect(interrupted).toMatchObject({ action: "external_directory", resources: [path.join(outside.path, "*")] })
      const replied = yield* bus.subscribe(Permission.Event.Replied).pipe(
        Stream.filter((event) => event.data.requestID === interrupted.id),
        Stream.runHead,
        Effect.timeout("3 seconds"),
        Effect.forkChild({ startImmediately: true }),
      )
      yield* call(`${guardedRoot}/interrupt`, {})
      yield* settled()
      expect(yield* Fiber.join(replied)).toMatchObject({ value: { data: { reply: "reject" } } })
      expect(yield* call(`${guardedRoot}/permission`)).toEqual([])

      // The session cwd, even outside its original Location, is internal and scopes relative edit rules.
      yield* SessionCwd.write(db, SessionSchema.ID.make(guarded.id), {
        absolute: AbsolutePath.make(outside.path),
        environment: { id: Environment.localID },
      })
      yield* ask({ toolCallId: "after-cd", kind: "edit", locations: [{ path: path.join(outside.path, "src", "a") }] })
      expect(reply(yield* settled())).toEndWith("permission:true")
      const refreshedModels = yield* call<Model.Info[]>("/api/model")
      expect(
        refreshedModels.find((model) => model.providerID === "antigravity" && model.id === "gemini-4-neon")?.limit,
      ).toEqual({
        context: 1048576,
        output: 0,
      })
      const pluginStorage = storage(kv, "opencode.provider.antigravity")
      expect(yield* pluginStorage.get("antigravity:context-limit:gemini-4-neon")).toBe(1048576)
      expect(yield* pluginStorage.get("antigravity:probed-limits")).toMatchObject({
        "gemini-4-neon": 524288,
        "new-model": 1000000,
      })
      // A setup usage_update carries no model. Deferred until the prompt arrives, it trails the
      // prompt write but precedes any output, so it must not be attributed to the selected model.
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, ".acp-fixture-usage"), "on-prompt"))
      yield* send("antigravity", "gemini-two", "late setup usage before output")
      yield* wait()
      expect(yield* last()).toContain("late setup usage before output")
      expect(yield* pluginStorage.get("antigravity:context-limit:gemini-4-neon")).toBe(1048576)
      expect(yield* pluginStorage.get("antigravity:context-limit:gemini-two")).toBeUndefined()
      // Once the turn produced output, the same notification cannot be told apart from the turn's
      // own usage, so it is recorded. This is the documented ACP limitation, not a regression.
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, ".acp-fixture-usage"), "after-output"))
      yield* send("antigravity", "gemini-two", "late setup usage after output")
      yield* wait()
      expect(yield* last()).toContain("late setup usage after output")
      expect(yield* pluginStorage.get("antigravity:context-limit:gemini-4-neon")).toBe(1048576)
      expect(yield* pluginStorage.get("antigravity:context-limit:gemini-two")).toBe(777777)
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, ".acp-fixture-usage"), ""))
      expect(logs.some((entry) => entry[0] === "ACP prompt trace")).toBe(false)
      const image = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
      const userID = "msg_private-custom-input-id"
      const probeSession = yield* call<{ id: string }>("/api/session", { location: { directory: tmp.path } })
      const probeRoot = `/api/session/${probeSession.id}`
      const traceMessages = yield* withEnv({ OPENCODE_ACP_TRACE: "1" }, () =>
        Effect.gen(function* () {
          yield* call(`${probeRoot}/model`, { model: { providerID: "regular", id: "ordinary" } })
          yield* call(`${probeRoot}/prompt`, { text: "legacy fixture input" })
          yield* call(`/api/experimental/session/${probeSession.id}/wait`, {})
          yield* call(`${probeRoot}/model`, {
            model: { providerID: "antigravity", id: "gemini-4-neon", variant: "high" },
          })
          yield* call(`${probeRoot}/prompt`, {
            id: userID,
            text: "private prompt sentinel",
            files: [{ uri: `data:image/png;base64,${image}`, name: "private-filename.png" }],
          })
          yield* call(`/api/experimental/session/${probeSession.id}/wait`, {})
          return yield* call<SessionMessage.Info[]>(`${probeRoot}/message?order=asc`)
        }),
      )
      const traced = logs.filter((entry) => entry[0] === "ACP prompt trace").map((entry) => entry[1])
      const probe = traceMessages.findLast((message) => message.type === "assistant")
      const user = traceMessages.findLast((message) => message.type === "user")
      expect(String(user?.id)).toBe(userID)
      const text = probe?.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("")
      expect(text).toStartWith("gemini-4-neon-high:")
      expect(text).toContain("private prompt sentinel")
      expect(text).toContain("fixture received PNG")
      const traceID = { sessionID: probeSession.id, assistantMessageID: probe?.id }
      expect(traced).toEqual([
        expect.objectContaining({
          ...traceID,
          stage: "prompt.assembled",
          currentTextBlocks: 1,
          imageBlocks: 1,
          messageIDs: [`sha256:${createHash("sha256").update(userID).digest("hex")}`],
        }),
        { ...traceID, stage: "prompt.written" },
        { ...traceID, stage: "peer.update", kind: "agent_message_chunk" },
        { ...traceID, stage: "peer.response", stopReason: "end_turn", usageReported: false },
      ])
      const logged = JSON.stringify(logs.filter((entry) => entry[0] === "ACP prompt trace"))
      for (const forbidden of [
        "private prompt sentinel",
        "private-filename.png",
        image,
        "fixture received PNG",
        "legacy fixture input",
        remembered,
        userID,
      ])
        expect(logged).not.toContain(forbidden)
      yield* send("antigravity", "gemini-two", "ask permission")
      const idlePeer = yield* pendingPermission()
      yield* call(`${root}/permission/${idlePeer.id}/reply`, { decision: "reject" })
      yield* wait()
      expect(process.kill(idlePeer.metadata.input.fixturePID, 0)).toBe(true)
      yield* call(`${root}/model`, { model: { providerID: "antigravity", id: "gemini-4-neon", variant: "xhigh" } })
      yield* call(`${root}/prompt`, { text: "unpublished effort" })
      yield* wait()
      const unavailableAssistant = (yield* messages()).findLast((message) => message.type === "assistant")
      expect(unavailableAssistant?.type === "assistant" ? unavailableAssistant.error?.message : "").not.toContain(
        "Cause(",
      )
      expect(unavailableAssistant).toMatchObject({
        error: { type: "unknown", message: expect.stringContaining("gemini-4-neon#xhigh") },
        content: [],
      })
      expect(unavailableAssistant?.type === "assistant" ? unavailableAssistant.time.streamed : undefined).toBeUndefined()
      expect(() => process.kill(idlePeer.metadata.input.fixturePID, 0)).toThrow(expect.objectContaining({ code: "ESRCH" }))
      const compactSession = yield* call<{ id: string }>("/api/session", { location: { directory: tmp.path } })
      const compactRoot = `/api/session/${compactSession.id}`
      const compactWait = () => call(`/api/experimental/session/${compactSession.id}/wait`, {})
      const compactMessages = () => call<SessionMessage.Info[]>(`${compactRoot}/message?order=asc`)
      yield* call(`${compactRoot}/model`, { model: { providerID: "antigravity", id: "gemini-one" } })
      yield* call(`${compactRoot}/compact`, {})
      yield* compactWait()
      expect((yield* compactMessages()).findLast((message) => message.type === "compaction")).toMatchObject({
        status: "failed",
        error: { type: "compaction.unavailable", message: "Nothing to compact yet" },
      })
      yield* call(`${compactRoot}/prompt`, { text: "remember alpha" })
      yield* compactWait()
      const beforeManual = (yield* compactMessages())
        .findLast((message) => message.type === "assistant")
        ?.content.flatMap((part) => (part.type === "text" ? [part.text] : []))
        .join("")
        .split(":")[1]!
      yield* call(`${compactRoot}/compact`, {})
      yield* compactWait()
      const manualCompact = (yield* compactMessages()).findLast((message) => message.type === "compaction")
      expect(manualCompact).toMatchObject({
        type: "compaction",
        status: "completed",
        reason: "manual",
        model: { providerID: "antigravity", id: "gemini-one" },
        summary: expect.stringContaining(`ACP_COMPACTION_SUMMARY:gemini-one:${beforeManual}`),
      })
      yield* call(`${compactRoot}/prompt`, { text: "after manual compact" })
      yield* compactWait()
      const afterManualReply = (yield* compactMessages())
        .findLast((message) => message.type === "assistant")
        ?.content.flatMap((part) => (part.type === "text" ? [part.text] : []))
        .join("")!
      expect(afterManualReply.split(":")[1]).not.toBe(beforeManual)
      expect(afterManualReply).toContain(`ACP_COMPACTION_SUMMARY:gemini-one:${beforeManual}`)
      expect(afterManualReply).toContain("after manual compact")
      expect(afterManualReply).not.toContain("remember alpha")

      yield* call(`${compactRoot}/prompt`, { text: "report high usage" })
      yield* compactWait()
      const beforeAuto = (yield* compactMessages())
        .findLast((message) => message.type === "assistant")
        ?.content.flatMap((part) => (part.type === "text" ? [part.text] : []))
        .join("")
        .split(":")[1]!
      yield* call(`${compactRoot}/prompt`, { text: "after high usage" })
      yield* compactWait()
      const afterAutoList = yield* compactMessages()
      const autoCompactIndex = afterAutoList.findLastIndex(
        (message) => message.type === "compaction" && message.reason === "auto",
      )
      const afterAutoUserIndex = afterAutoList.findLastIndex(
        (message) => message.type === "user" && message.text === "after high usage",
      )
      expect(autoCompactIndex).toBeGreaterThan(-1)
      expect(autoCompactIndex).toBeLessThan(afterAutoUserIndex)
      expect(afterAutoList[autoCompactIndex]).toMatchObject({
        type: "compaction",
        status: "completed",
        reason: "auto",
        model: { providerID: "antigravity", id: "gemini-one" },
        summary: expect.stringContaining(`ACP_COMPACTION_SUMMARY:gemini-one:${beforeAuto}`),
      })
      const afterAutoReply = afterAutoList
        .findLast((message) => message.type === "assistant")
        ?.content.flatMap((part) => (part.type === "text" ? [part.text] : []))
        .join("")!
      expect(afterAutoReply.split(":")[1]).not.toBe(beforeAuto)
      expect(afterAutoReply).toContain(`ACP_COMPACTION_SUMMARY:gemini-one:${beforeAuto}`)
      expect(afterAutoReply).toContain("after high usage")

      const compactionBehavior = path.join(tmp.path, ".acp-fixture-compaction")
      yield* Effect.promise(() => Bun.write(compactionBehavior, "truncate"))
      yield* call(`${compactRoot}/compact`, {})
      yield* compactWait()
      expect((yield* compactMessages()).findLast((message) => message.type === "compaction")).toMatchObject({
        status: "failed",
        error: { type: "compaction.failed", message: expect.stringContaining("max_tokens") },
      })

      yield* call(`${compactRoot}/prompt`, { text: "after truncated compact: report high usage" })
      yield* compactWait()
      const afterTruncatedReply = (yield* compactMessages())
        .findLast((message) => message.type === "assistant")
        ?.content.flatMap((part) => (part.type === "text" ? [part.text] : []))
        .join("")!
      expect(afterTruncatedReply).toContain(`ACP_COMPACTION_SUMMARY:gemini-one:${beforeAuto}`)
      expect(afterTruncatedReply).not.toContain("ACP_PARTIAL_SUMMARY")

      yield* Effect.promise(() => Bun.write(compactionBehavior, `disconnect:${afterTruncatedReply.split(":")[1]}`))
      yield* call(`${compactRoot}/prompt`, { text: "prompt after disconnected compaction" })
      yield* compactWait()
      // Recoverable auto-compaction failure records Compaction.Failed and still promotes the waiting prompt
      // onto a fresh peer with bounded history — no second wake message needed.
      const afterDisconnected = yield* compactMessages()
      expect(afterDisconnected.findLast((message) => message.type === "compaction")).toMatchObject({
        reason: "auto",
        status: "failed",
        error: { type: "compaction.failed" },
      })
      expect(afterDisconnected.filter((message) => message.type === "compaction" && message.reason === "auto")).toHaveLength(2)
      expect(afterDisconnected.findLast((message) => message.type === "assistant")).toMatchObject({
        content: [expect.objectContaining({ text: expect.stringContaining("prompt after disconnected compaction") })],
      })

      yield* Effect.promise(() => Bun.write(compactionBehavior, "quota"))
      yield* call(`${compactRoot}/compact`, {})
      yield* compactWait()
      expect((yield* compactMessages()).findLast((message) => message.type === "compaction")).toMatchObject({
        status: "failed",
        error: { type: "compaction.failed", message: expect.stringContaining("Individual quota reached") },
      })
      yield* Effect.promise(() => Bun.write(compactionBehavior, ""))
      yield* call(`${compactRoot}/prompt`, { text: "after quota compact" })
      yield* compactWait()
      const afterQuotaCompactReply = (yield* compactMessages())
        .findLast((message) => message.type === "assistant")
        ?.content.flatMap((part) => (part.type === "text" ? [part.text] : []))
        .join("")!
      expect(afterQuotaCompactReply).toContain(`ACP_COMPACTION_SUMMARY:gemini-one:${beforeAuto}`)
      expect(afterQuotaCompactReply).not.toContain("Individual quota reached")

      const titled = yield* call<{ title: string }>(`/api/session/${compactSession.id}`).pipe(
        Effect.flatMap((data) =>
          data.title === "ACP Generated Title" ? Effect.succeed(data) : Effect.fail("waiting for ACP title"),
        ),
        Effect.retry({ schedule: Schedule.spaced("25 millis"), times: 100 }),
      )
      expect(titled.title).toBe("ACP Generated Title")
      yield* call(`/api/session/${compactSession.id}`, { title: "" }, "PATCH")
      expect(yield* call(`/api/session/${compactSession.id}`)).toMatchObject({ title: "ACP Regenerated Title" })

      const titleBehavior = path.join(tmp.path, ".acp-fixture-title")
      yield* Effect.promise(() => Bun.write(titleBehavior, "quota"))
      yield* call(`/api/session/${compactSession.id}`, { title: "" }, "PATCH")
      expect(yield* call(`/api/session/${compactSession.id}`)).toMatchObject({ title: "ACP Regenerated Title" })

      const quotaTitleSession = yield* call<{ id: string; title?: string }>("/api/session", {
        location: { directory: tmp.path },
      })
      yield* call(`/api/session/${quotaTitleSession.id}/model`, {
        model: { providerID: "antigravity", id: "gemini-one" },
      })
      yield* call(`/api/session/${quotaTitleSession.id}/prompt`, { text: "first prompt under quota" })
      yield* call(`/api/experimental/session/${quotaTitleSession.id}/wait`, {})
      yield* Effect.tryPromise(() => Bun.file(path.join(tmp.path, ".acp-fixture-title-quota")).text()).pipe(
        Effect.filterOrFail(
          (value) => value === "seen",
          () => "waiting for quota title attempt",
        ),
        Effect.retry({ schedule: Schedule.spaced("25 millis"), times: 100 }),
      )
      expect((yield* call<{ title?: string }>(`/api/session/${quotaTitleSession.id}`)).title).toBeUndefined()

      yield* Effect.promise(() => Bun.write(titleBehavior, ""))
      yield* call(`/api/session/${quotaTitleSession.id}/prompt`, { text: "second prompt after quota reset" })
      yield* call(`/api/experimental/session/${quotaTitleSession.id}/wait`, {})
      const recoveredTitle = yield* call<{ title: string }>(`/api/session/${quotaTitleSession.id}`).pipe(
        Effect.flatMap((data) =>
          data.title === "ACP Generated Title" ? Effect.succeed(data) : Effect.fail("waiting for recovered ACP title"),
        ),
        Effect.retry({ schedule: Schedule.spaced("25 millis"), times: 100 }),
      )
      expect(recoveredTitle.title).toBe("ACP Generated Title")
      expect(
        yield* generateTitle({
          backend: { ...antigravityBackend, command: [executable, "acp"] },
          cwd: tmp.path,
          modelID: "gemini-one",
          text: "refuse-title",
        }),
      ).toBeUndefined()

      const compactHistory = yield* messages()
      yield* Effect.promise(() => Bun.write(compactionBehavior, "hang"))
      yield* Effect.gen(function* () {
        const acp = yield* SessionAcpTurn.make
        const compact = yield* acp
          .compact({
            sessionID,
            model: Model.Ref.make({ providerID: Provider.ID.antigravity, id: Model.ID.make("gemini-one") }),
            backend: { ...antigravityBackend, command: [executable, "acp"] },
            cwd: tmp.path,
            history: compactHistory,
            modelID: "gemini-one",
            reason: "auto",
          })
          .pipe(Effect.forkScoped)
        const pid = yield* Effect.tryPromise(() =>
          Bun.file(path.join(tmp.path, ".acp-fixture-compact-pid")).text(),
        ).pipe(
          Effect.map(Number),
          Effect.filterOrFail(
            (pid) => pid > 0,
            () => "waiting for compact peer",
          ),
          Effect.retry({ schedule: Schedule.spaced("25 millis"), times: 100 }),
          TestClock.withLive,
        )
        yield* TestClock.adjust("15 minutes")
        expect(yield* Fiber.join(compact).pipe(Effect.timeout("5 seconds"), TestClock.withLive)).toMatchObject({
          status: "failed",
          error: { message: "Antigravity: ACP compaction timed out" },
        })
        expect(() => process.kill(pid, 0)).toThrow(expect.objectContaining({ code: "ESRCH" }))
      }).pipe(
        Effect.scoped,
        Effect.provide(TestClock.layer()),
        Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(tmp.path) }))),
        Effect.provide(
          LayerNode.compile(SessionStore.node, {
            replacements: [
              Database.node.replace(Layer.succeed(Database.Service, Context.get(server.context, Database.Service))),
            ],
          }),
        ),
        Effect.provide(server.context),
      )

      yield* Effect.gen(function* () {
        const title = yield* generateTitle({
          backend: { ...antigravityBackend, command: [executable, "acp"] },
          cwd: tmp.path,
          modelID: "gemini-one",
          text: "hang-title",
        }).pipe(Effect.forkScoped)
        const pid = yield* Effect.tryPromise(() => Bun.file(path.join(tmp.path, ".acp-fixture-title-pid")).text()).pipe(
          Effect.map(Number),
          Effect.filterOrFail(
            (pid) => pid > 0,
            () => new Error("Waiting for title peer PID"),
          ),
          Effect.retry({ schedule: Schedule.spaced("25 millis"), times: 100 }),
          TestClock.withLive,
        )
        expect(process.kill(pid, 0)).toBe(true)
        yield* TestClock.adjust("30 seconds")
        expect(yield* Fiber.join(title).pipe(Effect.timeout("5 seconds"), TestClock.withLive)).toBeUndefined()
        expect(() => process.kill(pid, 0)).toThrow(expect.objectContaining({ code: "ESRCH" }))
      }).pipe(Effect.scoped, Effect.provide(TestClock.layer()))

      const persistedLimit = yield* storage(kv, "opencode.provider.antigravity").get(
        "antigravity:context-limit:gemini-4-neon",
      )
      expect(persistedLimit).toBe(1048576)

      // Reject one projection while the agent is still waiting. No prompt response will wake the writer.
      yield* db
        .run(
          `CREATE TRIGGER fail_acp_call BEFORE UPDATE ON session_part
        WHEN NEW.type = 'tool' AND json_extract(NEW.data, '$.state.status') = 'running'
        BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END`,
        )
        .pipe(Effect.orDie)
      yield* send("antigravity", "gemini-one", "hang during write failure")
      yield* wait().pipe(Effect.timeout("10 seconds"))
      expect((yield* assistant())?.error?.message).toMatch(/query|SQL|fixture write failure/i)
      expect(yield* savedMapping).toEqual({ sessionId: "", cursor: "" })
      const failedPID = Number(
        yield* Effect.promise(() => Bun.file(path.join(tmp.path, ".acp-fixture-write-pid")).text()),
      )
      expect(() => process.kill(failedPID, 0)).toThrow(expect.objectContaining({ code: "ESRCH" }))
      yield* db.run("DROP TRIGGER fail_acp_call").pipe(Effect.orDie)

      const blockedRPC = path.join(tmp.path, ".acp-fixture-block-rpc")
      const blockedPID = path.join(tmp.path, ".acp-fixture-blocked-pid")
      for (const method of ["initialize", "session/set_model"]) {
        yield* Effect.promise(() => Bun.write(blockedRPC, method))
        yield* send("antigravity", "gemini-one", `interrupt during ${method}`)
        const pid = yield* Effect.tryPromise(() => Bun.file(blockedPID).text()).pipe(
          Effect.map(Number),
          Effect.filterOrFail(
            (pid) => pid > 0,
            () => "waiting for blocked RPC",
          ),
          Effect.retry({ schedule: Schedule.spaced("25 millis"), times: 100 }),
        )
        yield* call(`${root}/interrupt`, {})
        yield* wait()
        expect((yield* assistant())?.error?.type).toBe("aborted")
        expect(() => process.kill(pid, 0)).toThrow(expect.objectContaining({ code: "ESRCH" }))
        yield* Effect.promise(() => fs.unlink(blockedPID))
      }
      yield* Effect.promise(() => fs.unlink(blockedRPC))

      const deleted = yield* Effect.promise(() =>
        server.fetch(new URL(root, "http://opencode.local"), { method: "DELETE" }),
      )
      expect(deleted.status).toBe(204)
      expect(yield* savedMapping).toBeUndefined()
      expect(yield* fixedMapping).toBeUndefined()

      const override = yield* call<{ id: string }>("/api/session", {
        location: { directory: tmp.path },
        title: "Native model override on an ACP provider",
        model: { providerID: fixedAgent.providerID, id: "native-override" },
      })
      yield* call(`/api/session/${override.id}/prompt`, { text: "route through the model's own package" })
      yield* call(`/api/experimental/session/${override.id}/wait`, {})
      const overrideMessages = yield* call<SessionMessage.Info[]>(`/api/session/${override.id}/message`)
      expect(JSON.stringify(overrideMessages)).toContain("ORDINARY_REPLY")
      expect(regularPrompts.at(-1)).toContain("route through the model's own package")
    }),
  ).pipe(Effect.provide(Logger.layer([logger], { mergeWithExisting: false })), Effect.scoped)
})
