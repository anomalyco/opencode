import { SubagentTool } from "@opencode/core/tool/plugin/subagent"
import { describe, expect } from "bun:test"
import path from "path"
import { AI, AIError, StreamEvent, SystemPart } from "@opencode/ai/effect"
import type { TextRequest } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "../../ai/test/lib/testing"
import { Agent } from "@opencode/core/agent"
import { App } from "@opencode/core/app"
import { Bus } from "@opencode/core/bus"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Environment } from "@opencode/core/environment/index"
import { FileAccess } from "@opencode/core/file-access"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { KV } from "@opencode/core/kv"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { NotFoundError as SessionNotFoundError } from "@opencode/core/session/error"
import { SessionContext } from "@opencode/core/session/context"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { Skill } from "@opencode/core/skill"
import { Tool } from "@opencode/core/tool"
import { CodeModeAgentsPlugin } from "@opencode/core/tool/plugin/codemode-agents"
import { TextGenerateTool } from "@opencode/core/tool/plugin/text-generate"
import { VideoID } from "@opencode/schema/generate"
import { CallID } from "@opencode/schema/tool"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Cause, Context, Deferred, Effect, Exit, Fiber, Layer, Queue, Ref, Result, Schema, Stream } from "effect"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { noToolCalls, registerToolPlugin } from "./lib/tool"
import { languageModel } from "../../ai/test/lib/model"

const e2e = testEffect(Layer.empty)

const pluginSupervisor = (captured: Ref.Ref<CodeModeAgents.Implementation | undefined>) =>
  makeLocationNode({
    name: "test/codemode-agents-plugins",
    layer: Layer.effectDiscard(
      Effect.gen(function* () {
        const hooks = yield* PluginHooks.Service
        const registry = yield* CodeModeAgents.Service
        yield* registerToolPlugin(SubagentTool.Plugin, {}, (name, callback) => hooks.register("tool", name, callback))
        yield* registerToolPlugin(TextGenerateTool.Plugin)
        yield* registerToolPlugin(CodeModeAgentsPlugin.Plugin, {
          session: { hook: (name, callback, options) => hooks.register("session", name, callback, options) },
        })
        // Kept for tests that drive the registered implementation directly.
        yield* Ref.set(captured, yield* registry.current)
      }),
    ),
    deps: [
      Agent.node,
      CodeModeAgents.node,
      CodeModeRepl.node,
      Config.node,
      Database.node,
      Environment.node,
      FileAccess.node,
      Flag.node,
      Job.node,
      Location.node,
      Model.node,
      Permission.node,
      PluginHooks.node,
      Session.node,
      SessionContext.node,
      LayerNodePlatform.aiClient,
      Skill.node,
      Bus.node,
      SessionStore.node,
      SubagentJob.node,
      Tool.node,
    ],
  })

const nodes = LayerNode.group([
  Database.node,
  Bus.node,
  Job.node,
  Session.node,
  SessionExecution.node,
  SessionRestart.node,
  LocationServiceMap.node,
  SessionStore.node,
  KV.node,
])

// Each agent gets a model named after it, so a responder can answer the parent and its children apart.
const modelLayer = Layer.succeed(
  SessionRunnerModel.Service,
  SessionRunnerModel.Service.of({
    select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
    resolve: (session, _available, request) =>
      Effect.succeed(
        SessionRunnerModel.resolved(
          languageModel({
            id: request.agent,
            provider: "test",
            api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
          }),
          {
            capabilities: { tools: true, input: ["text"], output: ["text"] },
            ...(session.model?.variant === undefined ? {} : { variant: session.model.variant }),
            cost: [],
            limit: { context: 200_000, output: 32_000 },
          },
        ),
      ),
  }),
)

type Response = TestLLM.Response

const script = (responses: Record<string, ReadonlyArray<Response>>) => {
  const queues = new Map(Object.entries(responses).map(([agent, queue]) => [agent, [...queue]]))
  return (request: { readonly model: { readonly id: string } }) =>
    queues.get(request.model.id)?.shift() ?? TestLLM.text("unexpected request", "unexpected")
}

const harness = Effect.fnUntraced(function* (
  options?: number | { readonly depth?: number; readonly fullCodemode?: boolean },
) {
  const opts = typeof options === "number" ? { depth: options } : (options ?? {})
  const dir = yield* tmpdirScoped()
  yield* Effect.promise(() =>
    Bun.write(
      path.join(dir.path, "opencode.json"),
      JSON.stringify({
        experimental: {
          codemode_agents: true,
          subagent_depth: opts.depth,
          ...(opts.fullCodemode === undefined ? {} : { full_codemode: opts.fullCodemode }),
        },
      }),
    ),
  )
  const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
  const captured = yield* Ref.make<CodeModeAgents.Implementation | undefined>(undefined)
  const scope = yield* Effect.scope
  const global = yield* Layer.buildWithScope(tempGlobalLayer, scope)
  const llmContext = yield* Layer.buildWithScope(
    TestLLM.layer({ fallback: TestLLM.text("fallback", "fallback") }),
    scope,
  )
  const context = yield* Layer.buildWithScope(
    AppNodeBuilder.build(nodes, [
      Database.node.replace(Database.configured({ path: ":memory:" })),
      Global.node.replace(Layer.succeedContext(global)),
      offlineModels,
      PluginSupervisor.node.replace(pluginSupervisor(captured)),
      LayerNodePlatform.aiClient.replace(Layer.succeedContext(llmContext as Context.Context<AI.Service>)),
      SessionRunnerModel.node.replace(modelLayer),
    ]),
    scope,
  )
  const locations = Context.get(context, LocationServiceMap.Service)
  yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(locations.get(location)))
  yield* Agent.Service.use((agents) =>
    agents.transform((editor) => {
      editor.update(Agent.ID.make("build"), (agent) => {
        agent.permissions.push({ action: "*", resource: "*", effect: "allow" })
      })
      editor.update(Agent.ID.make("reviewer"), (agent) => {
        agent.mode = "subagent"
        agent.permissions.push({ action: "*", resource: "*", effect: "allow" })
      })
      editor.update(Agent.ID.make("readonly"), (agent) => {
        agent.mode = "subagent"
        agent.permissions.push({ action: "*", resource: "*", effect: "deny" })
      })
    }),
  ).pipe(Effect.provide(locations.get(location)))
  const sessions = Context.get(context, Session.Service)
  const jobs = Context.get(context, Job.Service)
  const execution = Context.get(context, SessionExecution.Service)
  const parent = yield* sessions.create({
    location,
    model: Model.Ref.make({ id: Model.ID.make("build"), providerID: Provider.ID.make("test") }),
  })
  const llm = Context.get(llmContext, TestLLM.Test)
  // Runs `code` as the parent's execute call and returns what the script returned, as the model reads it.
  const run = (code: string, responses: Record<string, ReadonlyArray<Response>>) =>
    Effect.gen(function* () {
      yield* llm.serve(
        script({
          ...responses,
          build: [
            TestLLM.toolCall("call-execute", "execute", { code }),
            ...(responses.build ?? []),
            TestLLM.text("done", "done"),
          ],
        }),
      )
      yield* sessions.prompt({ sessionID: parent.id, text: "Run the script" })
      yield* sessions.wait(parent.id)
      const part = (yield* sessions.context(parent.id))
        .flatMap((message) => (message.type === "assistant" ? message.content : []))
        .find((item) => item.type === "tool" && item.id === "call-execute")
      if (part?.type !== "tool" || part.state.status !== "completed")
        throw new Error(`execute did not complete: ${JSON.stringify(part)}`)
      return part.state.content.flatMap((item) => (item.type === "text" ? [item.text] : [])).join("\n")
    })
  const store = Context.get(context, SessionStore.Service)
  const restart = Context.get(context, SessionRestart.Service)
  const implementation = yield* Ref.get(captured)
  return { sessions, parent, llm, run, store, restart, implementation, jobs, execution, locations, location }
})

const toolNames = (request: TextRequest) => request.tools.map((tool) => tool.name)
const text = (request: TextRequest) => JSON.stringify(request.messages)

type Harness = Effect.Success<ReturnType<typeof harness>>

type BackgroundKind = "shell" | "codemode" | "image" | "video" | "subagent"

type BackgroundJob = {
  readonly id: string
  readonly sessionID: Session.ID
  readonly notificationID: SessionMessage.ID
  readonly release: Deferred.Deferred<void>
  readonly persistent: boolean
  readonly kind: BackgroundKind
  readonly command: string
}

const registerBackgroundTools = (h: Harness) =>
  Effect.gen(function* () {
    const started = yield* Queue.unbounded<BackgroundJob>()
    const ready = yield* Deferred.make<void>()
    const checkpoint = yield* Deferred.make<void>()
    let count = 0
    yield* Tool.Service.use((registry) =>
      registry.transform((editor) => {
        editor.add({
          name: "bg_job",
          description: "Starts a test background job",
          options: { codemode: false },
          input: Schema.Struct({
            kind: Schema.Literals(["shell", "codemode", "image", "video", "subagent"]),
            persistent: Schema.optionalKey(Schema.Boolean),
            command: Schema.optionalKey(Schema.String),
          }),
          execute: (input, context) =>
            Effect.gen(function* () {
              const command = input.command ?? "sleep 60"
              const persistent = input.kind === "shell" && input.persistent === true
              const nested =
                input.kind === "subagent"
                  ? yield* h.sessions.create({
                      parentID: context.sessionID,
                      title: "nested test",
                      agent: Agent.ID.make("reviewer"),
                    })
                  : undefined
              const serial = nested ? 0 : ++count
              const id =
                nested?.id ??
                (input.kind === "video"
                  ? `video_${"0".repeat(12)}${String(serial).padStart(14, "0")}`
                  : `${input.kind}_${serial}`)
              const notificationID = SessionMessage.ID.create()
              const sessionID = context.sessionID
              const recovery: Job.Recovery =
                input.kind === "shell"
                  ? {
                      kind: "shell",
                      sessionID,
                      shellID: id,
                      command,
                      ...(persistent ? { persistent: true } : {}),
                    }
                  : input.kind === "codemode"
                    ? { kind: "codemode", sessionID, jobID: id }
                    : input.kind === "image"
                      ? { kind: "image", sessionID, path: "/tmp/out.png", model: "test/image" }
                      : input.kind === "video"
                        ? { kind: "video", sessionID, path: "/tmp/out.mp4", videoID: VideoID.make(id) }
                        : {
                            kind: "subagent",
                            parentSessionID: sessionID,
                            childSessionID: nested!.id,
                            agent: "reviewer",
                            description: "nested test",
                          }
              const release = yield* Deferred.make<void>()
              yield* h.jobs.start({
                id,
                type: input.kind,
                title: command,
                metadata: { sessionID },
                notificationID,
                recovery,
                background: true,
                run: Deferred.await(release).pipe(Effect.as("done")),
              })
              Queue.offerUnsafe(started, {
                id,
                sessionID,
                notificationID,
                release,
                persistent,
                kind: input.kind,
                command,
              })
              yield* Deferred.succeed(ready, undefined).pipe(Effect.ignore)
              return { content: `Started background ${input.kind}: ${id}` }
            }).pipe(Effect.orDie),
        })
        editor.add({
          name: "wait_bg",
          description: "Waits until a background job has started",
          input: Schema.Struct({}),
          execute: () => Deferred.await(ready).pipe(Effect.as({ content: "started" }), Effect.orDie),
        })
        editor.add({
          name: "wait_checkpoint",
          description: "Waits for the test to release the checkpoint",
          input: Schema.Struct({}),
          execute: () => Deferred.await(checkpoint).pipe(Effect.as({ content: "checkpoint" }), Effect.orDie),
        })
      }),
    ).pipe(Effect.provide(h.locations.get(h.location)))
    return { started, checkpoint }
  })

const finishBackground = (h: Harness, job: BackgroundJob) =>
  Effect.gen(function* () {
    yield* Deferred.succeed(job.release, undefined)
    yield* h.jobs.wait({ id: job.id })
    yield* h.sessions.synthetic({
      id: job.notificationID,
      sessionID: job.sessionID,
      text: `Background ${job.kind} finished: ${job.command}`,
      description: job.command,
      // Shell and Code Mode notices tell open workers not to resume (the worker itself waits); image, video and
      // subagent notices resume like production.
      ...(job.kind !== "subagent" &&
      job.kind !== "image" &&
      job.kind !== "video" &&
      CodeModeAgents.isOpenWorker(job.sessionID)
        ? { resume: false }
        : {}),
      metadata: {
        source: job.kind === "subagent" ? "subagent" : job.kind === "codemode" ? "codemode" : "shell",
      },
    })
    yield* h.jobs.completeBackground(job.notificationID)
  })

const assertStillRunning = (fiber: Parameters<typeof Fiber.await>[0]) =>
  Effect.raceFirst(Fiber.await(fiber).pipe(Effect.as(true)), Effect.sleep("50 millis").pipe(Effect.as(false))).pipe(
    Effect.flatMap((early) => Effect.sync(() => expect(early).toBe(false))),
  )

const addSubagent = (h: Harness, id: string) =>
  Agent.Service.use((agents) =>
    agents.transform((editor) => {
      editor.update(Agent.ID.make(id), (agent) => {
        agent.mode = "subagent"
        agent.permissions.push({ action: "*", resource: "*", effect: "allow" })
      })
    }),
  ).pipe(Effect.provide(h.locations.get(h.location)))

const withTimeout = <A, E>(effect: Effect.Effect<A, E>) =>
  Effect.raceFirst(
    effect.pipe(Effect.map((value) => ({ done: true as const, value }))),
    Effect.sleep("2 seconds").pipe(Effect.as({ done: false as const })),
  )

const narrationThenTool = (narration: string, textID: string, callID: string, name: string, input: unknown) =>
  TestLLM.toolCalls(
    StreamEvent.textStart({ id: textID }),
    StreamEvent.textDelta({ id: textID, text: narration }),
    StreamEvent.textEnd({ id: textID }),
    StreamEvent.toolCall({ id: callID, name, input }),
  )

describe("agent()", () => {
  e2e.live("returns the value a child recorded through structured_output, after it fixed what failed the schema", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await agent("Find bugs in src", { agent: "reviewer", label: "bug hunt", schema: { type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false } })`,
        {
          reviewer: [
            TestLLM.toolCall("call-bad", "structured_output", { bugs: "off by one" }),
            TestLLM.toolCall("call-good", "structured_output", { bugs: ["off by one"] }),
            TestLLM.text("Recorded", "child-done"),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ bugs: ["off by one"] })

      const requests = yield* h.llm.requests()
      const child = requests.filter((request) => request.model.id === "reviewer")
      // Accepted structured_output ends the child's turn immediately: no 3rd model step.
      expect(child).toHaveLength(2)
      expect(child[0]?.tools.find((tool) => tool.name === "structured_output")).toMatchObject({
        inputSchema: {
          type: "object",
          properties: { bugs: { type: "array", items: { type: "string" } } },
          required: ["bugs"],
          additionalProperties: false,
        },
      })
      expect(text(child[0]!)).toContain("Find bugs in src")
      expect(text(child[1]!)).toContain("does not match the required schema")
      // Only children with a schema see the tool.
      expect(requests.filter((request) => request.model.id === "build").flatMap(toolNames)).not.toContain(
        "structured_output",
      )
      // The registered plugin is what makes the parent get the guide.
      expect(JSON.stringify(requests.find((request) => request.model.id === "build"))).toContain("agent() and agent.start() in Code Mode")
      const [session] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      expect(session?.title).toBe("bug hunt")
      expect(session && CodeModeAgents.isClosedWorker(session.id, session.metadata)).toBe(true)
    }),
  )

  e2e.live("lets a deny-by-default subagent (like explore) call structured_output", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await agent("Check auth", { agent: "readonly", schema: { type: "object", properties: { ok: { type: "boolean" } }, required: ["ok"], additionalProperties: false } })`,
        {
          readonly: [
            TestLLM.toolCall("call-ok", "structured_output", { ok: true }),
            TestLLM.text("Done", "readonly-done"),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ ok: true })
      const child = (yield* h.llm.requests()).filter((request) => request.model.id === "readonly")
      expect(child).toHaveLength(1)
    }),
  )

  e2e.live("releases a durable agent() child on restart when no script resumes to wait on it", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      // A durable child and an older marker written before durable agent() both have nobody left to resume them.
      const durableID = Session.ID.create()
      const legacyID = Session.ID.create()
      yield* h.sessions.create({
        id: durableID,
        parentID: h.parent.id,
        title: "orphan",
        agent: Agent.ID.make("reviewer"),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: durableID, structured: false, kind: "agent" } },
      })
      yield* h.sessions.create({
        id: legacyID,
        parentID: h.parent.id,
        title: "legacy orphan",
        agent: Agent.ID.make("reviewer"),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: legacyID, structured: false } },
      })
      yield* h.store.claim(durableID)
      yield* h.store.claim(legacyID)
      expect(yield* h.store.listSuspended()).toEqual(expect.arrayContaining([durableID, legacyID]))

      yield* h.restart.resumeSuspendedSessions
      expect(yield* h.store.listSuspended()).not.toContain(durableID)
      expect(yield* h.store.listSuspended()).not.toContain(legacyID)
      for (const id of [durableID, legacyID]) {
        const session = yield* h.sessions.get(id)
        expect(CodeModeAgents.isClosedWorker(id, session.metadata)).toBe(true)
      }
      expect(yield* h.llm.requests()).toHaveLength(0)
    }),
  )

  e2e.live("without a schema returns the child's final text; calls started together all finish", () =>
    Effect.gen(function* () {
      const h = yield* harness(1)
      const result = yield* h.run(
        `return await Promise.all([1, 2].map((n) => agent("Say hi " + n, { agent: "reviewer" })))`,
        {
          reviewer: [TestLLM.text("hi", "child-1"), TestLLM.text("hi", "child-2")],
        },
      )
      expect(JSON.parse(result)).toEqual(["hi", "hi"])
      // Children at the depth limit don't get the agent() guide, while tools.generate.text remains available.
      const requests = yield* h.llm.requests()
      const parent = requests.find((request) => request.model.id === "build")!
      const child = requests.find((request) => request.model.id === "reviewer")!
      expect(toolNames(parent)).toContain("subagent")
      expect(toolNames(child)).not.toContain("subagent")
      expect(JSON.stringify(parent.system)).toContain("await agent(")
      expect(JSON.stringify(child.system)).not.toContain("await agent(")
      expect(JSON.stringify(child.system)).toContain("tools.generate.text")
    }),
  )

  e2e.live("retries the task after the schema reminder still misses when retries remain", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await agent("Find bugs", { agent: "reviewer", retries: 1, schema: { type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false } })`,
        {
          reviewer: [
            TestLLM.text("I forgot", "miss-1"),
            TestLLM.text("Still forgot", "miss-2"),
            TestLLM.toolCall("call-good", "structured_output", { bugs: ["off by one"] }),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ bugs: ["off by one"] })
    }),
  )

  e2e.live("fails with the reminder turn's error and the child session", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const message = yield* h.run(
        `return await agent("Find bugs", { agent: "reviewer", schema: { type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false } }).then(() => "no error", (error) => error.message)`,
        {
          reviewer: [
            TestLLM.text("I forgot", "miss-1"),
            TestLLM.failAfter(new AIError({ reason: new AIError.InvalidRequest({ message: "provider exploded" }) })),
          ],
        },
      )
      const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      expect(message).toBe(`provider exploded (session ${child!.id})`)
    }),
  )

  e2e.live("does not repeat the schema reminder when wait re-enters after it already ran", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const implementation = h.implementation
      if (implementation === undefined) throw new Error("agent() is not registered")
      const execution: Parameters<CodeModeAgents.Implementation["start"]>[1] = {
        sessionID: h.parent.id,
        agent: Agent.ID.make("build"),
        messageID: SessionMessage.ID.make("msg_reminder_resume"),
        id: CallID.make("call_reminder_resume"),
        progress: () => Effect.void,
        tool: noToolCalls,
        signal: new AbortController().signal,
      }
      const output = CodeModeAgents.output({
        type: "object",
        properties: { bugs: { type: "array", items: { type: "string" } } },
        required: ["bugs"],
        additionalProperties: false,
      })
      if (Result.isFailure(output)) throw new Error(output.failure)
      const input = { prompt: "Find bugs", agent: "reviewer", output: output.success }
      yield* h.llm.push(TestLLM.text("I forgot", "miss-1"), TestLLM.text("Still forgot", "miss-2"))
      const data = yield* implementation.agent.start(input, execution)
      const childID = Session.ID.make(data.childSessionID)
      const reminder = `You ended without calling ${CodeModeAgents.OUTPUT_TOOL}. Call it now with your result, and do nothing else.`

      // The task and its one reminder both answer in text, so this attempt ends with the schema miss.
      const first = yield* Effect.flip(implementation.agent.wait(data, input, execution))
      expect(first.message).toContain("finished without returning a result")

      // A resumed wait re-enters attempt() with the reminder already the latest user turn. It must not send it again.
      const second = yield* Effect.flip(implementation.agent.wait(data, input, execution))
      expect(second.message).toContain("finished without returning a result")
      const reminders = (yield* h.sessions.messages({ sessionID: childID, type: "user" })).filter(
        (message) => message.type === "user" && message.text === reminder,
      )
      expect(reminders).toHaveLength(1)
    }),
  )

  e2e.live("shares one retry budget between schema misses and errors", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await agent("Find bugs", { agent: "reviewer", retries: 1, schema: { type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false } })`,
        {
          reviewer: [
            TestLLM.text("I forgot", "miss-1"),
            TestLLM.text("Still forgot", "miss-2"),
            TestLLM.failAfter(new AIError({ reason: new AIError.InvalidRequest({ message: "provider exploded" }) })),
            TestLLM.text("should not run", "extra"),
          ],
        },
      )
      // The schema miss spent the only retry, so the error on the second attempt is final.
      expect(result).toContain("provider exploded")
      const calls = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      // First attempt, its schema reminder, and the one retry: no third attempt.
      expect(calls).toHaveLength(3)
    }),
  )

  e2e.live("retries a failed child in the same session when retries remain", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(`return await agent("Say hi", { agent: "reviewer", retries: 1 })`, {
        reviewer: [
          TestLLM.failAfter(new AIError({ reason: new AIError.InvalidRequest({ message: "provider exploded" }) })),
          TestLLM.text("hi", "child-retry"),
        ],
      })
      expect(result).toBe("hi")
      const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      const messages = yield* h.sessions.messages({ sessionID: child!.id, type: "assistant" })
      // The failed attempt and the successful retry share one child session.
      expect(messages).toHaveLength(2)
      expect(messages.some((message) => message.type === "assistant" && message.error !== undefined)).toBe(true)
      expect(CodeModeAgents.isClosedWorker(child!.id, child!.metadata)).toBe(true)
    }),
  )

  e2e.live("leaves the child open when wait is interrupted (suspend), closes on finish and cancel", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const implementation = h.implementation
      if (implementation === undefined) throw new Error("agent() is not registered")
      const execution: Parameters<CodeModeAgents.Implementation["start"]>[1] = {
        sessionID: h.parent.id,
        agent: Agent.ID.make("build"),
        messageID: SessionMessage.ID.make("msg_suspend_close"),
        id: CallID.make("call_suspend_close"),
        progress: () => Effect.void,
        tool: noToolCalls,
        signal: new AbortController().signal,
      }

      // 1. Interrupting wait (as suspend does) must not close or interrupt the child; resuming wait completes and closes it.
      const started = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      yield* h.llm.push(
        Stream.fromEffect(Deferred.succeed(started, undefined).pipe(Effect.andThen(Deferred.await(release)))).pipe(
          Stream.flatMap(() => Stream.fromIterable(TestLLM.text("resumed answer", "resumed-1"))),
        ),
      )
      const input = { prompt: "Work across suspend", agent: "reviewer" }
      const data = yield* implementation.agent.start(input, execution)
      const childID = Session.ID.make(data.childSessionID)
      yield* Deferred.await(started)

      const waitFiber = yield* Effect.forkChild(implementation.agent.wait(data, input, execution))
      yield* Fiber.interrupt(waitFiber)
      const mid = yield* h.sessions.get(childID)
      expect(CodeModeAgents.isClosedWorker(childID, mid.metadata)).toBe(false)
      expect((yield* h.sessions.active).has(childID)).toBe(true)

      yield* Deferred.succeed(release, undefined)
      const answer = yield* implementation.agent.wait(data, input, execution)
      expect(answer).toBe("resumed answer")
      const done = yield* h.sessions.get(childID)
      expect(CodeModeAgents.isClosedWorker(childID, done.metadata)).toBe(true)

      // 2. Real abort calls cancel(), which stops the child, cancels its jobs, and marks it durably closed.
      const abortStarted = yield* Deferred.make<void>()
      yield* h.llm.push(Stream.fromEffect(Deferred.succeed(abortStarted, undefined).pipe(Effect.andThen(Effect.never))))
      const aborted = yield* implementation.agent.start({ prompt: "Hang forever", agent: "reviewer" }, execution)
      const abortedID = Session.ID.make(aborted.childSessionID)
      yield* Deferred.await(abortStarted)
      yield* h.jobs.start({
        id: "sh_agent_abort",
        type: "shell",
        recovery: { kind: "shell", sessionID: abortedID, shellID: "sh_agent_abort", command: "sleep 60" },
        background: true,
        run: Effect.never,
      })

      yield* implementation.agent.cancel(aborted, execution)
      expect((yield* h.sessions.active).has(abortedID)).toBe(false)
      expect(yield* h.jobs.backgroundJobs).toEqual([])
      const closed = yield* h.sessions.get(abortedID)
      expect(CodeModeAgents.isClosedWorker(abortedID, closed.metadata)).toBe(true)
    }),
  )

  e2e.live("fails only this call when something else interrupts its child", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const implementation = h.implementation
      if (implementation === undefined) throw new Error("agent() is not registered")
      const execution: Parameters<CodeModeAgents.Implementation["start"]>[1] = {
        sessionID: h.parent.id,
        agent: Agent.ID.make("build"),
        messageID: SessionMessage.ID.make("msg_child_interrupted"),
        id: CallID.make("call_child_interrupted"),
        progress: () => Effect.void,
        tool: noToolCalls,
        signal: new AbortController().signal,
      }
      const started = yield* Deferred.make<void>()
      yield* h.llm.push(Stream.fromEffect(Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never))))
      const input = { prompt: "Hang until interrupted", agent: "reviewer", retries: 1 }
      const data = yield* implementation.agent.start(input, execution)
      yield* Deferred.await(started)

      // Interrupting the child (as opencode.session.interrupt does) must reject this agent() call, not interrupt the
      // wait and with it the Code Mode run and every sibling lane.
      const waitFiber = yield* Effect.forkChild(implementation.agent.wait(data, input, execution))
      // Let the wait join the child's run first.
      yield* Effect.sleep("50 millis")
      yield* h.sessions.interrupt(Session.ID.make(data.childSessionID))
      const exit = yield* Fiber.await(waitFiber)
      expect(Exit.isFailure(exit) && !Cause.hasInterrupts(exit.cause)).toBe(true)
      if (Exit.isFailure(exit)) expect(Cause.squash(exit.cause)).toBeInstanceOf(CodeModeAgents.CallError)
      // The interrupt is not a failed attempt: retries must not prompt the child to start the task again.
      const prompts = yield* h.sessions.messages({ sessionID: Session.ID.make(data.childSessionID), type: "user" })
      expect(prompts).toHaveLength(1)
    }),
  )
})

describe("tools.generate.text()", () => {
  e2e.live("keeps provider routing and usage without running session prompt hooks", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const hooks = yield* PluginHooks.Service.pipe(Effect.provide(h.locations.get(h.location)))
      yield* hooks.register("session", "generate", (event) =>
        Effect.sync(() => {
          event.system.push(SystemPart.make("Session instructions"))
        }),
      )
      yield* hooks.register("session", "model.request", (event) =>
        Effect.sync(() => {
          if (event.kind === "generate") event.headers["x-test-provider"] = "routed"
        }),
      )
      const result = yield* h.run(
        `return [await tools.generate.text({ prompt: "Save crashes.", system: "Classify the issue." }), await tools.generate.text({ prompt: "Say ok" })]`,
        { build: [TestLLM.textWithUsage("bug", "classification", 42), TestLLM.text("ok", "plain")] },
      )
      expect(JSON.parse(result)).toEqual(["bug", "ok"])
      const calls = (yield* h.llm.requests()).filter((req) => req.http?.headers?.["x-test-provider"] === "routed")
      expect(calls).toHaveLength(2)
      expect(calls[0]?.system.map((part) => part.text)).toEqual(["Classify the issue."])
      expect(calls[1]?.system).toEqual([])
      const ids = calls.map((call) => call.http?.headers?.["x-opencode-session"])
      expect(ids).not.toContain(h.parent.id)
      expect(ids[0]).not.toBe(ids[1])
      for (const call of calls) {
        expect(call.messages).toHaveLength(1)
        expect(call.tools).toEqual([])
        expect(call.affinity).toBeUndefined()
        expect(call.http?.headers?.["User-Agent"]).toBe(App.useragent(App.make()))
        expect(call.http?.headers?.["x-opencode-project"]).toBe(h.parent.projectID)
        expect(call.http?.headers?.["x-opencode-client"]).toBe("opencode")
        expect(call.http?.headers?.["x-opencode-session-id"]).toBeUndefined()
        expect(call.http?.headers?.["x-opencode-session"]).toStartWith("ses_")
      }
      expect((yield* h.sessions.get(h.parent.id)).tokens.input).toBe(42)
    }),
  )

  e2e.live("asks again with the schema problems until the answer fits, with no session history", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await tools.generate.text({ prompt: "Classify: the app crashes on save", system: "Classify the issue.", schema: { type: "object", properties: { kind: { enum: ["bug", "feature"] } }, required: ["kind"], additionalProperties: false } })`,
        {
          build: [
            TestLLM.toolCall("call-1", "respond", { kind: "crash" }),
            TestLLM.toolCall("call-2", "respond", { kind: "bug" }),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ kind: "bug" })
      const calls = (yield* h.llm.requests()).filter((request) => toolNames(request).includes("respond"))
      expect(calls).toHaveLength(2)
      for (const call of calls) expect(call.system.map((part) => part.text)).toEqual(["Classify the issue."])
      expect(calls[0]?.messages).toHaveLength(1)
      expect(text(calls[0]!)).not.toContain("Run the script")
      expect(text(calls[1]!)).toContain("did not match the required schema")
    }),
  )

  e2e.live("falls back to toolChoice auto when a provider rejects named tool_choice", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await tools.generate.text({ prompt: "Say ok", schema: { type: "object", properties: { ok: { type: "boolean" } }, required: ["ok"] } })`,
        {
          build: [
            TestLLM.failAfter(
              new AIError({
                reason: new AIError.InvalidRequest({ message: "Only tool_choice: auto is supported by this gateway" }),
              }),
            ),
            TestLLM.toolCall("call-auto", "respond", { ok: true }),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ ok: true })
      const calls = (yield* h.llm.requests()).filter((request) => toolNames(request).includes("respond"))
      expect(calls).toHaveLength(2)
      expect(calls[0]?.toolChoice?.type).toBe("tool")
      expect(calls[1]?.toolChoice?.type).toBe("auto")
    }),
  )

  e2e.live("enforces bare-model permission rules and picks the low variant when model is omitted", () =>
    Effect.gen(function* () {
      const setup = (rules: ReadonlyArray<{ action: string; resource: string; effect: "allow" | "deny" }>) =>
        Effect.gen(function* () {
          const h = yield* harness()
          const loc = h.locations.get(h.location)
          const providerID = Provider.ID.make("test")
          yield* Provider.Service.use((providers) =>
            providers.transform((editor) => {
              editor.update(providerID, () => {})
              editor.models.update(providerID, Model.ID.make("build"), (model) => {
                model.variants = [{ id: Model.VariantID.make("low") }]
              })
            }),
          ).pipe(Effect.provide(loc))
          const seen: Array<string | undefined> = []
          const hooks = yield* PluginHooks.Service.pipe(Effect.provide(loc))
          yield* hooks.register("session", "model.request", (event) =>
            Effect.sync(() => {
              if (event.kind === "generate") seen.push(event.model.variant)
            }),
          )
          yield* Agent.Service.use((agents) =>
            agents.transform((editor) => {
              editor.update(Agent.ID.make("build"), (agent) => {
                agent.permissions.push(...rules)
              })
            }),
          ).pipe(Effect.provide(loc))
          return { h, seen }
        })

      const deny = yield* setup([{ action: "generate_text", resource: "test/build", effect: "deny" }])
      expect(yield* deny.h.run(`return await tools.generate.text({ prompt: "blocked" })`, {})).toContain(
        "Permission denied",
      )
      expect(deny.seen).toEqual([])

      const allow = yield* setup([
        { action: "generate_text", resource: "*", effect: "deny" },
        { action: "generate_text", resource: "test/build", effect: "allow" },
      ])
      expect(
        yield* allow.h.run(`return await tools.generate.text({ prompt: "ok" })`, {
          build: [TestLLM.text("yes", "low-ok")],
        }),
      ).toContain("yes")
      expect(allow.seen).toEqual(["low"])
    }),
  )

  e2e.live("returns opt-in metrics across schema attempts and concurrent calls", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const extra = { reasoningTokens: 2, cacheReadInputTokens: 3, cacheWriteInputTokens: 1 }
      const call = (id: string, ok: unknown, n: number) =>
        TestLLM.complete(
          { reason: "tool-calls", usage: { nonCachedInputTokens: n, outputTokens: n + 2, ...extra } },
          StreamEvent.toolCall({ id, name: "respond", input: { ok } }),
        )
      const reply = (value: string, n: number) => TestLLM.textWithUsage(value, value, n)
      const parsed = JSON.parse(
        yield* h.run(
          `const schema = { type: "object", properties: { ok: { type: "boolean" } }, required: ["ok"], additionalProperties: false }
const retried = await tools.generate.text({ prompt: "s", schema, metrics: true })
const plain = await tools.generate.text({ prompt: "p", metrics: false })
const pair = await Promise.allSettled([tools.generate.text({ prompt: "c1", metrics: true }), tools.generate.text({ prompt: "c2", metrics: true })])
return { retried, plain, pair: pair.map((r) => r.value.value + ":" + r.value.tokens.input).sort() }`,
          { build: [call("1", "no", 10), call("2", true, 5), reply("bare", 9), reply("a", 11), reply("b", 23)] },
        ),
      )
      expect(parsed.retried).toMatchObject({
        value: { ok: true },
        tokens: { input: 15, output: 15, reasoning: 4, cache: { read: 6, write: 2 } },
      })
      expect(Number.isInteger(parsed.retried.durationMs) && parsed.retried.durationMs >= 0).toBe(true)
      expect(parsed.plain).toBe("bare")
      expect(parsed.pair).toEqual(["a:11", "b:23"])
    }),
  )
})

describe("agent.start() worker handles", () => {
  e2e.live("returns opt-in metrics for agent() and per-ask deltas across queued asks and retries", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const answer = (id: string, n: number, input: number, output: number) =>
        TestLLM.complete(
          { reason: "tool-calls", usage: { nonCachedInputTokens: input, outputTokens: output } },
          StreamEvent.toolCall({ id, name: "structured_output", input: { n } }),
        )
      const tokens = (input: number, output = 0) => ({ input, output, reasoning: 0, cache: { read: 0, write: 0 } })
      const parsed = JSON.parse(
        yield* h.run(
          `const schema = { type: "object", properties: { n: { type: "integer" } }, required: ["n"], additionalProperties: false }
const one = await agent("go", { agent: "reviewer", schema, metrics: true })
const bare = await agent("plain", { agent: "reviewer", metrics: false })
const w = await agent.start({ agent: "reviewer" })
const [first, second] = await Promise.all([w.ask("t1", { schema, retries: 1, metrics: true }), w.ask("t2", { metrics: true })])
await w.close()
return { one, bare, first, second }`,
          {
            reviewer: [
              TestLLM.textWithUsage("forgot", "a1", 10),
              answer("a2", 1, 7, 3),
              TestLLM.textWithUsage("ok", "b1", 4),
              TestLLM.textWithUsage("miss1", "w1a", 6),
              TestLLM.textWithUsage("miss2", "w1b", 8),
              answer("w1c", 2, 5, 2),
              TestLLM.textWithUsage("two", "w2", 9),
            ],
          },
        ),
      )
      expect(parsed.one).toMatchObject({ value: { n: 1 }, tokens: tokens(17, 3) })
      expect(parsed.bare).toBe("ok")
      expect(parsed.first).toMatchObject({ value: { n: 2 }, tokens: tokens(19, 2) })
      expect(parsed.second).toMatchObject({ value: "two", tokens: tokens(9) })
      for (const item of [parsed.one, parsed.first, parsed.second])
        expect(Number.isInteger(item.durationMs) && item.durationMs >= 0).toBe(true)
    }),
  )

  e2e.live("runs FIFO ask() turns with isolated per-turn schema, wait permission, and zero parent reports", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        [
          `const w = await agent.start({ agent: "reviewer", label: "multi-turn" })`,
          `const schema = { type: "object", properties: { n: { type: "integer" } }, required: ["n"], additionalProperties: false }`,
          `const [first, second, third] = await Promise.all([w.ask("Turn 1", { schema }), w.ask("Turn 2"), w.ask("Turn 3", { schema })])`,
          `await w.close()`,
          `return { id: w.id, first, second, third }`,
        ].join("\n"),
        {
          reviewer: [
            TestLLM.toolCall("call-t1", "structured_output", { n: 1 }),
            TestLLM.text("Turn 2 reply", "turn-2"),
            TestLLM.text("Forgot tool", "turn-3-text"),
            TestLLM.toolCall("call-t3", "structured_output", { n: 3 }),
          ],
        },
      )
      const parsed = JSON.parse(result)
      expect(parsed).toMatchObject({ first: { n: 1 }, second: "Turn 2 reply", third: { n: 3 } })

      const child = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(child).toHaveLength(4)
      expect(toolNames(child[0]!)).toContain("structured_output")
      expect(toolNames(child[1]!)).not.toContain("structured_output")
      expect(text(child[1]!)).toContain("Turn 1")
      expect(text(child[1]!)).toContain("Turn 2")
      expect(toolNames(child[2]!)).toContain("structured_output")
      expect(text(child[3]!)).toContain("You ended without calling structured_output")

      const workerSession = yield* h.sessions.get(Session.ID.make(parsed.id))
      expect(workerSession.permissions).toContainEqual({ action: "structured_output", resource: "*", effect: "allow" })
      expect((yield* h.sessions.messages({ sessionID: h.parent.id })).filter((m) => m.type === "synthetic")).toEqual([])
      const executePart = (yield* h.sessions.context(h.parent.id))
        .flatMap((message) => (message.type === "assistant" ? message.content : []))
        .find((item) => item.type === "tool" && item.id === "call-execute")
      expect(
        executePart?.type === "tool" && executePart.state.status === "completed" && executePart.state.metadata,
      ).toMatchObject({
        toolCalls: [{ tool: "agent.start", status: "completed", input: { label: "multi-turn", agent: "reviewer" } }],
      })
    }),
  )

  e2e.live("w.stop() cancels an active turn and queued asks while keeping the handle open", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const turnStarted = yield* Deferred.make<void>()
      yield* Tool.Service.use((registry) =>
        registry.transform((editor) => {
          editor.add({
            name: "wait_turn_started",
            description: "Test latch",
            input: Schema.Struct({}),
            execute: () => Deferred.await(turnStarted).pipe(Effect.as({ content: "started" })),
          })
        }),
      ).pipe(Effect.provide(h.locations.get(h.location)))

      const parsed = JSON.parse(
        yield* h.run(
          [
            `const w = await agent.start({ agent: "reviewer" })`,
            `const first = w.ask("Slow").then(() => "ok", (e) => e.message)`,
            `const second = w.ask("Queued").then(() => "ok", (e) => e.message)`,
            `await tools.wait_turn_started({})`,
            `await w.stop()`,
            `return { first: await first, second: await second, after: await w.ask("Fresh") }`,
          ].join("\n"),
          {
            reviewer: [
              Stream.fromEffect(Deferred.succeed(turnStarted, undefined).pipe(Effect.andThen(Effect.never))),
              TestLLM.text("Recovered reply", "after-stop"),
            ],
          },
        ),
      )
      expect(parsed.first).toContain("was stopped")
      expect(parsed.second).toContain("was stopped")
      expect(parsed.after).toBe("Recovered reply")
    }),
  )

  e2e.live("w.jobs() lists running jobs and script exit auto-closes handle, jobs, and descendants quietly", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const grandchildID = Session.ID.create()
      const grandchildStarted = yield* Deferred.make<void>()
      yield* Tool.Service.use((registry) =>
        registry.transform((editor) => {
          editor.add({
            name: "seed_worker_work",
            description: "Seeds worker background work",
            input: Schema.Struct({ workerID: Schema.String }),
            execute: (input) =>
              Effect.gen(function* () {
                const workerID = Session.ID.make(input.workerID)
                yield* h.jobs.start({
                  id: "sh_worker_bg",
                  type: "shell",
                  title: "sleep 60",
                  recovery: { kind: "shell", sessionID: workerID, shellID: "sh_worker_bg", command: "sleep 60" },
                  background: true,
                  run: Effect.never,
                })
                yield* h.jobs.start({
                  id: "cm_worker_bg",
                  type: "codemode",
                  title: "Code Mode script",
                  recovery: { kind: "codemode", sessionID: workerID, jobID: "cm_worker_bg" },
                  background: true,
                  run: Effect.never,
                })
                yield* h.sessions.create({
                  id: grandchildID,
                  parentID: workerID,
                  title: "grandchild",
                  agent: Agent.ID.make("reviewer"),
                })
                yield* h.sessions.prompt({ sessionID: grandchildID, text: "Work forever", resume: false })
                yield* h.jobs.start({
                  id: grandchildID,
                  type: "subagent",
                  recovery: {
                    kind: "subagent",
                    parentSessionID: workerID,
                    childSessionID: grandchildID,
                    agent: "reviewer",
                    description: "grandchild",
                  },
                  background: true,
                  run: h.execution.resume(grandchildID).pipe(Effect.as("")),
                })
                yield* Deferred.await(grandchildStarted)
                return { content: "seeded" }
              }).pipe(Effect.orDie),
          })
        }),
      ).pipe(Effect.provide(h.locations.get(h.location)))

      const parsed = JSON.parse(
        yield* h.run(
          `const w = await agent.start({ agent: "reviewer" })\nawait tools.seed_worker_work({ workerID: w.id })\nreturn { id: w.id, jobs: await w.jobs() }`,
          {
            reviewer: [
              Stream.fromEffect(Deferred.succeed(grandchildStarted, undefined).pipe(Effect.andThen(Effect.never))),
            ],
          },
        ),
      )
      const workerID = Session.ID.make(parsed.id)
      expect(parsed.jobs).toEqual([
        {
          id: "sh_worker_bg",
          kind: "shell",
          title: "sleep 60",
          command: "sleep 60",
          status: "running",
          startedAt: expect.any(Number),
        },
        {
          id: "cm_worker_bg",
          kind: "codemode",
          title: "Code Mode script",
          status: "running",
          startedAt: expect.any(Number),
        },
      ])
      expect(yield* h.jobs.backgroundJobs).toEqual([])
      expect(yield* h.jobs.pendingBackground).toEqual([])
      expect((yield* h.sessions.active).has(workerID)).toBe(false)
      expect((yield* h.sessions.active).has(grandchildID)).toBe(false)
      expect((yield* h.sessions.messages({ sessionID: h.parent.id })).filter((m) => m.type === "synthetic")).toEqual([])
      expect((yield* h.sessions.messages({ sessionID: workerID })).filter((m) => m.type === "synthetic")).toEqual([])
    }),
  )

  e2e.live("persists closed: true to reject turns while allowing unclosed markers from another process", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const workerID = Session.ID.make(
        yield* h.run(`const w = await agent.start({ agent: "reviewer" })\nawait w.ask("hi")\nreturn w.id`, {
          reviewer: [TestLLM.text("hello", "w-reply")],
        }),
      )
      const closed = yield* h.sessions.get(workerID)
      expect(CodeModeAgents.sessionMarker(workerID, closed.metadata)).toEqual({
        childID: workerID,
        kind: "worker",
        structured: false,
        closed: true,
      })

      const tag = (effect: Effect.Effect<unknown, { readonly _tag: string }>) =>
        effect.pipe(
          Effect.flip,
          Effect.map((error) => error._tag),
        )
      expect(
        yield* Effect.all([
          tag(h.sessions.prompt({ sessionID: workerID, text: "late" })),
          tag(h.sessions.resume(workerID)),
          tag(h.sessions.compact({ sessionID: workerID })),
          tag(h.sessions.shell({ sessionID: workerID, command: "echo hi" })),
          tag(h.sessions.skill({ sessionID: workerID, skill: Skill.ID.make("codemode-agents") })),
        ]),
      ).toEqual([
        "Session.ClosedError",
        "Session.ClosedError",
        "Session.ClosedError",
        "Session.ClosedError",
        "Session.ClosedError",
      ])
      expect((yield* h.sessions.messages({ sessionID: workerID })).length).toBeGreaterThan(0)
      yield* h.sessions.rename({ sessionID: workerID, title: "inspected" })
      yield* h.sessions.remove(workerID)

      // Unclosed marker not in this process's openWorkers (historical child or worker owned by another process).
      const foreignWorkerID = Session.ID.create()
      yield* h.sessions.create({
        id: foreignWorkerID,
        parentID: h.parent.id,
        title: "foreign-or-historical",
        agent: Agent.ID.make("reviewer"),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: foreignWorkerID, structured: false } },
      })
      yield* h.sessions.prompt({ sessionID: foreignWorkerID, text: "still allowed", resume: false })
      expect((yield* h.sessions.inbox(foreignWorkerID)).length).toBe(1)
    }),
  )

  e2e.live("cleans up orphaned unclosed workers and descendants on restart and marks them durably closed", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const deadWorkerID = Session.ID.create()
      const grandchildID = Session.ID.create()
      yield* h.sessions.create({
        id: deadWorkerID,
        parentID: h.parent.id,
        title: "dead worker",
        agent: Agent.ID.make("reviewer"),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: deadWorkerID, structured: false } },
      })
      yield* h.sessions.create({
        id: grandchildID,
        parentID: deadWorkerID,
        title: "orphan grandchild",
        agent: Agent.ID.make("reviewer"),
      })
      yield* h.store.claim(deadWorkerID)
      yield* h.store.claim(grandchildID)
      yield* h.jobs.start({
        id: "sh_orphan",
        type: "shell",
        recovery: { kind: "shell", sessionID: deadWorkerID, shellID: "sh_orphan", command: "sleep 60" },
        background: true,
        run: Effect.never,
      })
      yield* h.jobs.start({
        id: "cm_orphan",
        type: "codemode",
        recovery: { kind: "codemode", sessionID: deadWorkerID, jobID: "cm_orphan" },
        background: true,
        run: Effect.never,
      })
      yield* h.jobs.start({
        id: grandchildID,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: deadWorkerID,
          childSessionID: grandchildID,
          agent: "reviewer",
          description: "orphan grandchild",
        },
        background: true,
        run: Effect.never,
      })

      yield* h.restart.resumeSuspendedSessions

      expect(yield* h.store.listSuspended()).toEqual([])
      expect(yield* h.jobs.pendingBackground).toEqual([])
      expect(yield* h.llm.requests()).toHaveLength(0)
      expect(yield* h.sessions.inbox(h.parent.id)).toEqual([])
      expect(yield* h.sessions.inbox(deadWorkerID)).toEqual([])
      const updated = yield* h.sessions.get(deadWorkerID)
      expect(CodeModeAgents.isClosedWorker(deadWorkerID, updated.metadata)).toBe(true)
      const promptError = yield* h.sessions.prompt({ sessionID: deadWorkerID, text: "after restart" }).pipe(Effect.flip)
      expect(promptError._tag).toBe("Session.ClosedError")
    }),
  )

  e2e.live("rejects structured_output inside execute or nested context.tool.call", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const tools = yield* Tool.Service.use((s) => Effect.succeed(s)).pipe(Effect.provide(h.locations.get(h.location)))
      yield* tools.transform((ed) =>
        ed.add({
          name: "proxy_out",
          description: "Proxy",
          input: Schema.Struct({}),
          execute: (_, ctx) => ctx.tool.call(CodeModeAgents.OUTPUT_TOOL, { ok: true }),
        }),
      )
      const snap = yield* tools.snapshot(undefined, { mode: { full: false, agents: true } })
      const code = `return [await tools.structured_output({ ok: true }).catch((e) => e.message), await tools.proxy_out({}).catch((e) => e.message)]`
      const res = yield* snap.execute({
        sessionID: h.parent.id,
        agent: Agent.ID.make("build"),
        messageID: SessionMessage.ID.make("msg_so"),
        call: { type: "tool-call", id: "call-so", name: "execute", input: { code } },
      })
      const msg = "structured_output must be called directly, not inside execute."
      expect(JSON.parse((res.output as { output: string }).output)).toEqual([msg, msg])
    }),
  )
})

describe("joined subagent work", () => {
  for (const kind of ["shell", "codemode", "image", "video", "subagent"] as const) {
    e2e.live(`agent() joins owned ${kind} work and returns every turn's final message`, () =>
      Effect.gen(function* () {
        const h = yield* harness({ fullCodemode: false })
        const bg = yield* registerBackgroundTools(h)
        const runFiber = yield* Effect.forkChild(
          h.run(`return await agent("Do work", { agent: "reviewer" })`, {
            reviewer: [
              TestLLM.toolCall("call-bg", "bg_job", { kind }),
              TestLLM.text("Turn 1 done", "turn-1"),
              TestLLM.text("Turn 2 done", "turn-2"),
            ],
          }),
        )
        const job = yield* Queue.take(bg.started)
        yield* h.sessions.wait(job.sessionID)
        yield* assertStillRunning(runFiber)
        yield* finishBackground(h, job)
        expect(yield* Fiber.join(runFiber)).toBe("Turn 1 done\n\nTurn 2 done")
      }),
    )
  }

  e2e.live("agent() does not join a persistent shell and stops it on close", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      const bg = yield* registerBackgroundTools(h)
      const result = yield* h.run(`return await agent("Start server", { agent: "reviewer" })`, {
        reviewer: [
          TestLLM.toolCall("call-bg", "bg_job", { kind: "shell", persistent: true }),
          TestLLM.text("Server running", "server-running"),
        ],
      })
      expect(result).toBe("Server running")
      const job = yield* Queue.take(bg.started)
      expect(job.persistent).toBe(true)
      expect(yield* Deferred.isDone(job.release)).toBe(false)
      expect(yield* h.jobs.backgroundJobs).toEqual([])
    }),
  )

  e2e.live("agent() joins before checking structured_output or sending the reminder", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      const bg = yield* registerBackgroundTools(h)
      const runFiber = yield* Effect.forkChild(
        h.run(
          `return await agent("Find bugs", { agent: "reviewer", schema: { type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false } })`,
          {
            reviewer: [
              TestLLM.toolCall("call-bg", "bg_job", { kind: "shell" }),
              TestLLM.text("Working on it", "working"),
              TestLLM.toolCall("call-out", "structured_output", { bugs: ["off by one"] }),
            ],
          },
        ),
      )
      const job = yield* Queue.take(bg.started)
      yield* h.sessions.wait(job.sessionID)
      yield* assertStillRunning(runFiber)
      const before = yield* h.llm.requests()
      expect(before.some((request) => text(request).includes("You ended without calling structured_output"))).toBe(
        false,
      )
      yield* finishBackground(h, job)
      expect(JSON.parse(yield* Fiber.join(runFiber))).toEqual({ bugs: ["off by one"] })
      const after = yield* h.llm.requests()
      expect(after.some((request) => text(request).includes("You ended without calling structured_output"))).toBe(false)
    }),
  )

  for (const kind of ["shell", "codemode"] as const) {
    e2e.live(`worker.ask() drains a resume:false ${kind} notice and pins each ask's text cursor`, () =>
      Effect.gen(function* () {
        const h = yield* harness({ fullCodemode: false })
        const bg = yield* registerBackgroundTools(h)
        const runFiber = yield* Effect.forkChild(
          h.run(
            [
              `const w = await agent.start({ agent: "reviewer" })`,
              `const first = await w.ask("Start background")`,
              `const second = await w.ask("Follow up")`,
              `await w.close()`,
              `return { id: w.id, first, second }`,
            ].join("\n"),
            {
              reviewer: [
                TestLLM.toolCall("call-bg", "bg_job", { kind }),
                TestLLM.text("Worker turn 1", "worker-turn-1"),
                TestLLM.text("Worker follow-up", "worker-turn-2"),
                TestLLM.text("Worker second ask", "worker-ask-2"),
              ],
            },
          ),
        )
        const job = yield* Queue.take(bg.started)
        expect(CodeModeAgents.isOpenWorker(job.sessionID)).toBe(true)
        yield* h.sessions.wait(job.sessionID)
        yield* assertStillRunning(runFiber)
        yield* finishBackground(h, job)
        const parsed = JSON.parse(yield* Fiber.join(runFiber))
        expect(parsed.first).toBe("Worker turn 1\n\nWorker follow-up")
        expect(parsed.second).toBe("Worker second ask")
        const childRequests = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
        expect(text(childRequests[0]!)).toContain("Start background")
        expect(text(childRequests[0]!)).not.toContain("wait for it before finishing")
      }),
    )
  }

  e2e.live("worker.ask() joins before structured reminder and does not scold a running shell", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      const bg = yield* registerBackgroundTools(h)
      const runFiber = yield* Effect.forkChild(
        h.run(
          [
            `const w = await agent.start({ agent: "reviewer" })`,
            `const value = await w.ask("Return n", { schema: { type: "object", properties: { n: { type: "integer" } }, required: ["n"], additionalProperties: false } })`,
            `await w.close()`,
            `return value`,
          ].join("\n"),
          {
            reviewer: [
              TestLLM.toolCall("call-bg", "bg_job", { kind: "shell" }),
              TestLLM.text("Working on it", "working"),
              TestLLM.toolCall("call-out", "structured_output", { n: 1 }),
            ],
          },
        ),
      )
      const job = yield* Queue.take(bg.started)
      yield* h.sessions.wait(job.sessionID)
      yield* assertStillRunning(runFiber)
      const before = yield* h.llm.requests()
      expect(before.some((request) => text(request).includes("You ended without calling structured_output"))).toBe(
        false,
      )
      yield* finishBackground(h, job)
      expect(JSON.parse(yield* Fiber.join(runFiber))).toEqual({ n: 1 })
      const after = yield* h.llm.requests()
      expect(after.some((request) => text(request).includes("You ended without calling structured_output"))).toBe(false)
    }),
  )

  e2e.live("worker.stop() stops leftover background work so the next ask is clean", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      const bg = yield* registerBackgroundTools(h)
      const runFiber = yield* Effect.forkChild(
        h.run(
          [
            `const w = await agent.start({ agent: "reviewer" })`,
            `const first = w.ask("Run background").then(() => "finished", (e) => e.message)`,
            `await tools.wait_bg({})`,
            `await tools.wait_checkpoint({})`,
            `await w.stop()`,
            `const jobs = await w.jobs()`,
            `const next = await w.ask("Fresh")`,
            `await w.close()`,
            `return { first: await first, jobs, next }`,
          ].join("\n"),
          {
            reviewer: [
              TestLLM.toolCall("call-bg", "bg_job", { kind: "shell" }),
              TestLLM.text("Holding turn", "holding"),
              TestLLM.text("Fresh answer", "fresh"),
            ],
          },
        ),
      )
      const job = yield* Queue.take(bg.started)
      yield* h.sessions.wait(job.sessionID)
      yield* Deferred.succeed(bg.checkpoint, undefined)
      const parsed = JSON.parse(yield* Fiber.join(runFiber))
      expect(parsed.first).toContain("was stopped")
      expect(parsed.jobs).toEqual([])
      expect(parsed.next).toBe("Fresh answer")
      expect(yield* h.jobs.backgroundJobs).toEqual([])
    }),
  )

  e2e.live("worker.stop() stops a persistent shell left by an earlier ask", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      yield* registerBackgroundTools(h)
      const parsed = JSON.parse(
        yield* h.run(
          [
            `const w = await agent.start({ agent: "reviewer" })`,
            `const first = await w.ask("Start persistent")`,
            `const before = (await w.jobs()).length`,
            `await w.stop()`,
            `const after = (await w.jobs()).length`,
            `const next = await w.ask("Fresh")`,
            `await w.close()`,
            `return { first, before, after, next }`,
          ].join("\n"),
          {
            reviewer: [
              TestLLM.toolCall("call-bg", "bg_job", { kind: "shell", persistent: true }),
              TestLLM.text("Persistent started", "persistent-started"),
              TestLLM.text("Fresh answer", "fresh"),
            ],
          },
        ),
      )
      expect(parsed).toEqual({ first: "Persistent started", before: 1, after: 0, next: "Fresh answer" })
      expect(yield* h.jobs.backgroundJobs).toEqual([])
    }),
  )

  e2e.live("frame() wording leaves waiting to the joined call", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      yield* h.run(`return await agent("Frame check", { agent: "reviewer" })`, {
        reviewer: [TestLLM.text("ok", "frame-ok")],
      })
      const child = (yield* h.llm.requests()).find((request) => request.model.id === "reviewer")!
      const prompt = text(child)
      expect(prompt).toContain("Frame check")
      expect(prompt).not.toContain("wait for it before finishing")
      expect(prompt).not.toContain("Anything still running when the worker closes is stopped")
    }),
  )

  e2e.live("agent() omits intermediate narration that shares a step with a tool call", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      const bg = yield* registerBackgroundTools(h)
      const runFiber = yield* Effect.forkChild(
        h.run(`return await agent("Do work", { agent: "reviewer" })`, {
          reviewer: [
            narrationThenTool("Let me start a job...", "narr-1", "call-bg", "bg_job", { kind: "shell" }),
            TestLLM.text("Turn 1 done", "turn-1"),
            TestLLM.text("Turn 2 done", "turn-2"),
          ],
        }),
      )
      const job = yield* Queue.take(bg.started)
      yield* h.sessions.wait(job.sessionID)
      yield* assertStillRunning(runFiber)
      yield* finishBackground(h, job)
      const result = yield* Fiber.join(runFiber)
      expect(result).toBe("Turn 1 done\n\nTurn 2 done")
      expect(result).not.toContain("Let me start a job...")
    }),
  )

  e2e.live("agent() fails immediately when Turn 1 errors while its background job is still running", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      const bg = yield* registerBackgroundTools(h)
      const runFiber = yield* Effect.forkChild(
        h.run(`return await agent("Do work", { agent: "reviewer" }).then(() => "no error", (error) => error.message)`, {
          reviewer: [
            TestLLM.toolCall("call-bg", "bg_job", { kind: "shell" }),
            TestLLM.failAfter(new AIError({ reason: new AIError.InvalidRequest({ message: "provider exploded" }) })),
          ],
        }),
      )
      const job = yield* Queue.take(bg.started)
      const outcome = yield* withTimeout(Fiber.await(runFiber))
      expect(outcome.done).toBe(true)
      if (!outcome.done) return
      expect(Exit.isSuccess(outcome.value)).toBe(true)
      if (Exit.isSuccess(outcome.value)) expect(outcome.value.value).toContain("provider exploded")
      expect(yield* Deferred.isDone(job.release)).toBe(false)
    }),
  )

  e2e.live("worker.ask() propagates a failed background-woken Turn 2 instead of returning Turn 1 text", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      const bg = yield* registerBackgroundTools(h)
      const runFiber = yield* Effect.forkChild(
        h.run(
          [
            `const w = await agent.start({ agent: "reviewer" })`,
            `const first = await w.ask("Start background").then((value) => ({ ok: true, value }), (error) => ({ ok: false, message: error.message, limit: error.limit }))`,
            `await w.close()`,
            `return first`,
          ].join("\n"),
          {
            reviewer: [
              TestLLM.toolCall("call-bg", "bg_job", { kind: "image" }),
              TestLLM.text("Worker turn 1", "worker-turn-1"),
              TestLLM.failAfter(
                new AIError({ reason: new AIError.QuotaExceeded({ message: "Quota exhausted", retryAfterMs: 1_000 }) }),
              ),
            ],
          },
        ),
      )
      const job = yield* Queue.take(bg.started)
      expect(CodeModeAgents.isOpenWorker(job.sessionID)).toBe(true)
      yield* h.sessions.wait(job.sessionID)
      yield* assertStillRunning(runFiber)
      yield* finishBackground(h, job)
      const parsed = JSON.parse(yield* Fiber.join(runFiber))
      expect(parsed.ok).toBe(false)
      expect(parsed.message).toContain("Quota exhausted")
      expect(parsed.message).not.toContain("Worker turn 1")
    }),
  )

  e2e.live("agent() propagates a failed background-woken turn after the schema reminder", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      const bg = yield* registerBackgroundTools(h)
      const schema =
        '{ type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false }'
      const runFiber = yield* Effect.forkChild(
        h.run(
          `return await agent("Find bugs", { agent: "reviewer", schema: ${schema} }).then((value) => ({ ok: true, value }), (error) => ({ ok: false, message: error.message, limit: error.limit }))`,
          {
            reviewer: [
              TestLLM.text("I forgot", "forgot-1"),
              TestLLM.toolCall("call-bg", "bg_job", { kind: "shell" }),
              TestLLM.text("Reminder forgot", "forgot-2"),
              TestLLM.failAfter(
                new AIError({ reason: new AIError.QuotaExceeded({ message: "Quota exhausted", retryAfterMs: 1_000 }) }),
              ),
            ],
          },
        ),
      )
      const job = yield* Queue.take(bg.started)
      yield* h.sessions.wait(job.sessionID)
      yield* assertStillRunning(runFiber)
      yield* finishBackground(h, job)
      const parsed = JSON.parse(yield* Fiber.join(runFiber))
      expect(parsed.ok).toBe(false)
      expect(parsed.message).toContain("Quota exhausted")
      expect(parsed.message).not.toContain("finished without returning a result")
    }),
  )

  e2e.live("interrupting one agent() during Turn 2 rejects and closes only it while its sibling finishes", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      const bg = yield* registerBackgroundTools(h)
      yield* addSubagent(h, "reviewerA")
      yield* addSubagent(h, "reviewerB")
      const turn2Started = yield* Deferred.make<void>()
      const runFiber = yield* Effect.forkChild(
        h.run(
          [
            `const settled = await Promise.allSettled([agent("A", { agent: "reviewerA" }), agent("B", { agent: "reviewerB" })])`,
            `return { results: settled.map((result) => result.status === "fulfilled" ? { status: result.status, value: result.value } : { status: result.status, message: result.reason.message }) }`,
          ].join("\n"),
          {
            reviewerA: [
              TestLLM.toolCall("call-bg", "bg_job", { kind: "shell" }),
              TestLLM.text("A interim", "a-interim"),
              Stream.fromEffect(Deferred.succeed(turn2Started, undefined).pipe(Effect.andThen(Effect.never))),
            ],
            reviewerB: [TestLLM.toolCall("call-wait", "wait_checkpoint", {}), TestLLM.text("B done", "b-done")],
          },
        ),
      )
      const job = yield* Queue.take(bg.started)
      const childA = job.sessionID
      yield* h.sessions.wait(childA)
      yield* finishBackground(h, job)
      const started = yield* withTimeout(Deferred.await(turn2Started))
      expect(started.done).toBe(true)
      if (!started.done) return
      yield* h.sessions.interrupt(childA)
      yield* Deferred.succeed(bg.checkpoint, undefined)
      const parsed = JSON.parse(yield* Fiber.join(runFiber))
      expect(parsed.results[0].status).toBe("rejected")
      expect(parsed.results[0].message).toContain("interrupted")
      expect(parsed.results[1]).toEqual({ status: "fulfilled", value: "B done" })
      const closedA = yield* h.sessions.get(childA)
      expect(CodeModeAgents.isClosedWorker(childA, closedA.metadata)).toBe(true)
    }),
  )

  e2e.live("retried agent() after a failed Turn 2 omits the earlier attempt's text", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      const bg = yield* registerBackgroundTools(h)
      const runFiber = yield* Effect.forkChild(
        h.run(`return await agent("Do work", { agent: "reviewer", retries: 1 })`, {
          reviewer: [
            TestLLM.toolCall("call-bg", "bg_job", { kind: "shell" }),
            TestLLM.text("Attempt 1 interim", "attempt-1-interim"),
            TestLLM.failAfter(new AIError({ reason: new AIError.InvalidRequest({ message: "provider exploded" }) })),
            TestLLM.text("Attempt 2 answer", "attempt-2-answer"),
          ],
        }),
      )
      const job = yield* Queue.take(bg.started)
      yield* h.sessions.wait(job.sessionID)
      yield* finishBackground(h, job)
      const result = yield* Fiber.join(runFiber)
      expect(result).toBe("Attempt 2 answer")
      expect(result).not.toContain("Attempt 1 interim")
    }),
  )

  e2e.live("retried agent() after a failed Turn 2 does not reuse the earlier attempt's structured_output", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      const bg = yield* registerBackgroundTools(h)
      const schema =
        '{ type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false }'
      const runFiber = yield* Effect.forkChild(
        h.run(`return await agent("Find bugs", { agent: "reviewer", retries: 1, schema: ${schema} })`, {
          reviewer: [
            TestLLM.toolCall("call-bg", "bg_job", { kind: "shell" }),
            TestLLM.toolCall("call-out-1", "structured_output", { bugs: ["attempt-1"] }),
            TestLLM.failAfter(new AIError({ reason: new AIError.InvalidRequest({ message: "provider exploded" }) })),
            TestLLM.text("Attempt 2 forgot", "attempt-2-forgot"),
            TestLLM.toolCall("call-out-2", "structured_output", { bugs: ["attempt-2"] }),
          ],
        }),
      )
      const job = yield* Queue.take(bg.started)
      yield* h.sessions.wait(job.sessionID)
      yield* assertStillRunning(runFiber)
      yield* finishBackground(h, job)
      expect(JSON.parse(yield* Fiber.join(runFiber))).toEqual({ bugs: ["attempt-2"] })
      const requests = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(requests.some((request) => text(request).includes("You ended without calling structured_output"))).toBe(
        true,
      )
    }),
  )

  e2e.live(
    "agent() completes more than 100 background notice rounds",
    () =>
      Effect.gen(function* () {
        const h = yield* harness({ fullCodemode: false })
        const bg = yield* registerBackgroundTools(h)
        const rounds = 105
        const responses: Response[] = []
        for (let round = 0; round < rounds; round++) {
          responses.push(
            TestLLM.toolCall(`call-bg-${round}`, "bg_job", { kind: "shell" }),
            TestLLM.text(`round ${round}`, `round-${round}`),
          )
        }
        responses.push(TestLLM.text("final", "final"))
        const runFiber = yield* Effect.forkChild(
          h.run(`return await agent("Do work", { agent: "reviewer" })`, { reviewer: responses }),
        )
        for (let round = 0; round < rounds; round++) {
          const job = yield* Queue.take(bg.started)
          yield* h.sessions.wait(job.sessionID)
          yield* finishBackground(h, job)
        }
        const result = yield* Fiber.join(runFiber)
        expect(result).toContain("round 104")
        expect(result.endsWith("final")).toBe(true)
      }),
    60_000,
  )

  e2e.live("agent() resumes an idle descendant with a pending resume:false notice before returning", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      yield* addSubagent(h, "descendant")
      const descendantID = yield* Ref.make<Session.ID | undefined>(undefined)
      const descendantStarted = yield* Deferred.make<void>()
      const descendantRelease = yield* Deferred.make<void>()
      yield* Tool.Service.use((registry) =>
        registry.transform((editor) => {
          editor.add({
            name: "seed_idle_descendant",
            description: "Seeds an idle descendant with a pending notice",
            options: { codemode: false },
            input: Schema.Struct({}),
            execute: (_input, context) =>
              Effect.gen(function* () {
                const childID = Session.ID.create()
                const child = yield* h.sessions.create({
                  id: childID,
                  parentID: context.sessionID,
                  title: "idle descendant",
                  agent: Agent.ID.make("descendant"),
                  metadata: { [CodeModeAgents.METADATA_KEY]: { childID, kind: "agent", structured: false } },
                })
                yield* Ref.set(descendantID, child.id)
                yield* h.sessions.synthetic({
                  sessionID: child.id,
                  text: "Pending descendant notice",
                  description: "Pending descendant notice",
                  resume: false,
                })
                return { content: "seeded" }
              }).pipe(Effect.orDie),
          })
          editor.add({
            name: "hold_descendant",
            description: "Holds the descendant turn open",
            options: { codemode: false },
            input: Schema.Struct({}),
            execute: () =>
              Effect.gen(function* () {
                yield* Deferred.succeed(descendantStarted, undefined).pipe(Effect.ignore)
                yield* Deferred.await(descendantRelease)
                return { content: "released" }
              }).pipe(Effect.orDie),
          })
        }),
      ).pipe(Effect.provide(h.locations.get(h.location)))
      const runFiber = yield* Effect.forkChild(
        h.run('return await agent("Do work", { agent: "reviewer" })', {
          reviewer: [
            TestLLM.toolCall("call-seed", "seed_idle_descendant", {}),
            TestLLM.text("child done", "child-done"),
          ],
          descendant: [
            TestLLM.toolCall("call-hold", "hold_descendant", {}),
            TestLLM.text("descendant drained", "descendant-drained"),
          ],
        }),
      )
      const started = yield* withTimeout(Deferred.await(descendantStarted))
      expect(started.done).toBe(true)
      if (!started.done) return
      yield* assertStillRunning(runFiber)
      yield* Deferred.succeed(descendantRelease, undefined)
      expect(yield* Fiber.join(runFiber)).toBe("child done")
      const id = yield* Ref.get(descendantID)
      expect(id).toBeDefined()
      if (id === undefined) return
      expect(yield* h.sessions.inbox(id)).toEqual([])
      const descendantRequests = (yield* h.llm.requests()).filter((request) => request.model.id === "descendant")
      expect(descendantRequests).toHaveLength(2)
      expect(text(descendantRequests[0]!)).toContain("Pending descendant notice")
      expect(text(descendantRequests[1]!)).toContain("released")
      const descendantMessages = yield* h.sessions.messages({ sessionID: id })
      expect(
        descendantMessages
          .filter((message) => message.type === "assistant")
          .flatMap((message) => message.content)
          .some((part) => part.type === "text" && part.text === "descendant drained"),
      ).toBe(true)
    }),
  )

  e2e.live("agent() settles without spinning when an idle descendant's resume fails before promoting its inbox", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      yield* addSubagent(h, "descendant")
      const descendantID = yield* Ref.make<Session.ID | undefined>(undefined)
      const resumeCalls = yield* Ref.make(0)
      const originalResume = h.sessions.resume
      const mutableSessions = h.sessions as { resume: typeof h.sessions.resume }
      mutableSessions.resume = (id) =>
        Effect.gen(function* () {
          const target = yield* Ref.get(descendantID)
          if (target === undefined || id !== target) return yield* originalResume(id)
          yield* Ref.update(resumeCalls, (count) => count + 1)
          return yield* Effect.fail(new SessionNotFoundError({ sessionID: id }))
        })
      yield* Effect.addFinalizer(() =>
        Effect.sync(() => {
          mutableSessions.resume = originalResume
        }),
      )
      yield* Tool.Service.use((registry) =>
        registry.transform((editor) => {
          editor.add({
            name: "seed_unresumable_descendant",
            description: "Seeds an idle descendant with a pending notice whose resume fails",
            options: { codemode: false },
            input: Schema.Struct({}),
            execute: (_input, context) =>
              Effect.gen(function* () {
                const childID = Session.ID.create()
                const child = yield* h.sessions.create({
                  id: childID,
                  parentID: context.sessionID,
                  title: "unresumable descendant",
                  agent: Agent.ID.make("descendant"),
                  metadata: { [CodeModeAgents.METADATA_KEY]: { childID, kind: "agent", structured: false } },
                })
                yield* Ref.set(descendantID, child.id)
                yield* h.sessions.synthetic({
                  sessionID: child.id,
                  text: "Pending descendant notice",
                  description: "Pending descendant notice",
                  resume: false,
                })
                return { content: "seeded" }
              }).pipe(Effect.orDie),
          })
        }),
      ).pipe(Effect.provide(h.locations.get(h.location)))
      const result = yield* withTimeout(
        h.run('return await agent("Do work", { agent: "reviewer" })', {
          reviewer: [
            TestLLM.toolCall("call-seed", "seed_unresumable_descendant", {}),
            TestLLM.text("child done", "child-done"),
          ],
        }),
      )
      expect(result.done).toBe(true)
      if (!result.done) return
      expect(result.value).toBe("child done")
      const id = yield* Ref.get(descendantID)
      expect(id).toBeDefined()
      if (id === undefined) return
      expect(yield* Ref.get(resumeCalls)).toBe(1)
      expect((yield* h.llm.requests()).filter((request) => request.model.id === "descendant")).toEqual([])
    }),
  )

  e2e.live("agent() skips a stopping descendant's pending inbox and waits for an active descendant", () =>
    Effect.gen(function* () {
      const h = yield* harness({ fullCodemode: false })
      yield* addSubagent(h, "stopping")
      yield* addSubagent(h, "active")
      const stoppingID = yield* Ref.make<Session.ID | undefined>(undefined)
      const activeID = yield* Ref.make<Session.ID | undefined>(undefined)
      const activeStarted = yield* Deferred.make<void>()
      const activeRelease = yield* Deferred.make<void>()
      yield* Effect.addFinalizer(() =>
        Ref.get(stoppingID).pipe(
          Effect.map((id) => (id === undefined ? undefined : CodeModeAgents.unmarkStopping(id))),
        ),
      )
      yield* Tool.Service.use((registry) =>
        registry.transform((editor) => {
          editor.add({
            name: "seed_stopping_and_active",
            description: "Seeds a stopping inbox row and an active descendant",
            options: { codemode: false },
            input: Schema.Struct({}),
            execute: (_input, context) =>
              Effect.gen(function* () {
                const stoppingSessionID = Session.ID.create()
                const stopping = yield* h.sessions.create({
                  id: stoppingSessionID,
                  parentID: context.sessionID,
                  title: "stopping descendant",
                  agent: Agent.ID.make("stopping"),
                  metadata: {
                    [CodeModeAgents.METADATA_KEY]: { childID: stoppingSessionID, kind: "agent", structured: false },
                  },
                })
                const activeSessionID = Session.ID.create()
                const active = yield* h.sessions.create({
                  id: activeSessionID,
                  parentID: context.sessionID,
                  title: "active descendant",
                  agent: Agent.ID.make("active"),
                  metadata: {
                    [CodeModeAgents.METADATA_KEY]: { childID: activeSessionID, kind: "agent", structured: false },
                  },
                })
                yield* Ref.set(stoppingID, stopping.id)
                yield* Ref.set(activeID, active.id)
                CodeModeAgents.markStopping(stopping.id)
                yield* h.sessions.synthetic({
                  sessionID: stopping.id,
                  text: "Pending stopping notice",
                  description: "Pending stopping notice",
                  resume: false,
                })
                yield* h.sessions.prompt({ sessionID: active.id, text: "Work" })
                yield* Deferred.await(activeStarted)
                return { content: "seeded" }
              }).pipe(Effect.orDie),
          })
          editor.add({
            name: "hold_active_descendant",
            description: "Holds the active descendant turn open",
            options: { codemode: false },
            input: Schema.Struct({}),
            execute: () =>
              Effect.gen(function* () {
                yield* Deferred.succeed(activeStarted, undefined).pipe(Effect.ignore)
                yield* Deferred.await(activeRelease)
                return { content: "released" }
              }).pipe(Effect.orDie),
          })
        }),
      ).pipe(Effect.provide(h.locations.get(h.location)))
      const runFiber = yield* Effect.forkChild(
        h.run('return await agent("Do work", { agent: "reviewer" })', {
          reviewer: [
            TestLLM.toolCall("call-seed", "seed_stopping_and_active", {}),
            TestLLM.text("child done", "child-done"),
          ],
          active: [
            TestLLM.toolCall("call-hold", "hold_active_descendant", {}),
            TestLLM.text("active done", "active-done"),
          ],
        }),
      )
      const started = yield* withTimeout(Deferred.await(activeStarted))
      expect(started.done).toBe(true)
      if (!started.done) return
      yield* assertStillRunning(runFiber)
      const stopping = yield* Ref.get(stoppingID)
      expect(stopping).toBeDefined()
      if (stopping === undefined) return
      expect(yield* h.sessions.inbox(stopping)).toHaveLength(1)
      expect((yield* h.llm.requests()).filter((request) => request.model.id === "stopping")).toEqual([])
      yield* Deferred.succeed(activeRelease, undefined)
      expect(yield* Fiber.join(runFiber)).toBe("child done")
      const requests = yield* h.llm.requests()
      expect(requests.filter((request) => request.model.id === "stopping")).toEqual([])
      const activeRequests = requests.filter((request) => request.model.id === "active")
      expect(activeRequests).toHaveLength(2)
      const active = yield* Ref.get(activeID)
      expect(active).toBeDefined()
      if (active === undefined) return
      const activeMessages = yield* h.sessions.messages({ sessionID: active })
      expect(
        activeMessages
          .filter((message) => message.type === "assistant")
          .flatMap((message) => message.content)
          .some((part) => part.type === "text" && part.text === "active done"),
      ).toBe(true)
    }),
  )
})
