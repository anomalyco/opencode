import { TestAI } from "@opencode/ai/testing"
import { beforeEach, describe, expect, test } from "bun:test"
import { AIError, StreamEvent, type LLMRequest } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { Agent } from "@opencode/core/agent"
import { App } from "@opencode/core/app"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { aiClient } from "@opencode/core/effect/app-node-platform"
import { Flag } from "@opencode/core/flag"
import { Instructions } from "@opencode/core/instructions/index"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionContext } from "@opencode/core/session/context"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { SessionSuggestion } from "@opencode/core/session/suggestion"
import { Tool } from "@opencode/core/tool"
import { Permission } from "@opencode/schema/permission"
import { Money } from "@opencode/schema/money"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { DateTime, Deferred, Effect, Fiber, Layer, Stream } from "effect"
import { languageModel } from "../../ai/test/lib/model"
import { testEffect } from "./lib/effect"

let requests: LLMRequest[] = []
let flagEnabled = true

const model = languageModel({
  id: "suggestion-model",
  provider: "test",
  api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
})

const cost = [
  {
    input: Money.USDPerMillionTokens.make(1),
    output: Money.USDPerMillionTokens.make(2),
    cache: {
      read: Money.USDPerMillionTokens.make(0.1),
      write: Money.USDPerMillionTokens.make(0.5),
    },
  },
]

const resolvedModel = SessionRunnerModel.resolved(model, {
  capabilities: { tools: true, input: ["text"], output: ["text"] },
  cost,
  limit: { context: 200_000, output: 32_000 },
})

const defaultStream = () =>
  Stream.make(
    StreamEvent.textDelta({ id: "suggestion", text: "Run the unit tests" }),
    StreamEvent.finish({
      reason: "stop",
      usage: {
        inputTokens: 100,
        outputTokens: 5,
        nonCachedInputTokens: 10,
        cacheReadInputTokens: 90,
        cacheWriteInputTokens: 0,
      },
    }),
  )

let responseStream: (request: LLMRequest) => Stream.Stream<StreamEvent, AIError> = defaultStream

const client = TestAI.layer({
  stream: (request: LLMRequest) => {
    requests.push(request)
    return responseStream(request)
  },
  generate: () => Effect.die("unused"),
})

const testFlagLayer = Layer.mock(Flag.Service, {
  current: () => Flag.resolve({ entries: [], channel: flagEnabled ? "dev" : "latest" }),
  enabled: (key) => Effect.succeed(key === "prompt_suggestions" ? flagEnabled : false),
})

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionProjector.node,
      SessionStore.node,
      Agent.node,
      PluginHooks.node,
      SessionSuggestion.node,
    ]),
    [
      App.node.replace(App.configured({ channel: "dev" })),
      Flag.node.replace(testFlagLayer),
      aiClient.replace(client),
      Model.node.replace(
        Layer.mock(Model.Service, {
          get: () => Effect.undefined,
          all: () => Effect.succeed([]),
          available: () => Effect.succeed([]),
          default: () => Effect.undefined,
          small: () => Effect.undefined,
        }),
      ),
      Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
      PluginSupervisor.node.replace(Layer.empty),
    ],
  ),
)

const insertSession = (id: Session.ID, options?: { readonly parentID?: Session.ID }) =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* db
      .insert(SessionTable)
      .values({
        id,
        project_id: Project.ID.global,
        parent_id: options?.parentID,
        slug: id,
        directory: "/project",
        title: "Test Session",
        version: "test",
      })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
  })

const addTurn = (sessionID: Session.ID, userText: string, assistantText: string) =>
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const userID = SessionMessage.ID.create()
    yield* bus.publish(SessionEvent.InboxEnqueued, {
      sessionID,
      inboxID: userID,
      item: { type: "user", payload: { text: userText }, delivery: "steer" },
    })
    yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID: userID })

    const assistantMessageID = SessionMessage.ID.create()
    yield* bus.publish(SessionEvent.Step.Started, {
      sessionID,
      assistantMessageID,
      agent: Agent.ID.make("build"),
      model: resolvedModel.ref,
      started: 1_000,
    })
    yield* bus.publish(SessionEvent.Text.Started, { sessionID, assistantMessageID, ordinal: 0 })
    yield* bus.publish(SessionEvent.Text.Delta, { sessionID, assistantMessageID, ordinal: 0, delta: assistantText })
    yield* bus.publish(SessionEvent.Text.Ended, { sessionID, assistantMessageID, ordinal: 0, text: assistantText })
    yield* bus.publish(SessionEvent.Step.Ended, {
      sessionID,
      assistantMessageID,
      finish: "stop",
      cost: Money.USD.make(0.01),
      tokens: { input: 100, output: 20, reasoning: 0, cache: { read: 0, write: 0 } },
    })
  })

const makeLoaded = (session: Session.Info): SessionContext.Loaded => ({
  session,
  agent: {
    id: Agent.ID.make("build"),
    info: {
      ...Agent.Info.default(Agent.ID.make("build")),
      system: "You are a coding assistant.",
    },
  },
  model: resolvedModel,
  initial: [
    {
      key: Instructions.Key.make("project/instructions"),
      text: "Project conventions.",
    },
  ],
  messages: [],
  tools: {
    definitions: [
      {
        type: "tool",
        name: "read",
        description: "Read a file",
        inputSchema: { type: "object", properties: { path: { type: "string" } } },
      },
    ],
    execute: () => new Tool.Error({ message: "unused" }),
  },
})

beforeEach(() => {
  requests = []
  flagEnabled = true
  responseStream = defaultStream
})

describe("SessionSuggestion.parse", () => {
  test("accepts concise single-line suggestions and strips wrapping quotes", () => {
    expect(SessionSuggestion.parse("Run the tests")).toBe("Run the tests")
    expect(SessionSuggestion.parse('  "Add a regression test for this"  ')).toBe("Add a regression test for this")
    expect(SessionSuggestion.parse("`Fix the remaining lint errors`")).toBe("Fix the remaining lint errors")
    expect(SessionSuggestion.parse("Yes,   update the docs too")).toBe("Yes, update the docs too")
  })

  test("rejects NO_SUGGESTION, refusals, filler, assistant voice, and multi-line replies", () => {
    expect(SessionSuggestion.parse("NO_SUGGESTION")).toBeUndefined()
    expect(SessionSuggestion.parse("no_suggestion")).toBeUndefined()
    expect(SessionSuggestion.parse("No suggestion.")).toBeUndefined()
    expect(SessionSuggestion.parse("None")).toBeUndefined()
    expect(SessionSuggestion.parse("   ")).toBeUndefined()
    expect(SessionSuggestion.parse("a")).toBeUndefined()
    expect(SessionSuggestion.parse("First line\nSecond line")).toBeUndefined()
    expect(SessionSuggestion.parse("x".repeat(SessionSuggestion.MAX_LENGTH + 1))).toBeUndefined()
    expect(SessionSuggestion.parse("```ts\nconst x = 1\n```")).toBeUndefined()
    expect(SessionSuggestion.parse("<suggestion>Run tests</suggestion>")).toBeUndefined()
    expect(SessionSuggestion.parse("Suggestion: Run the tests")).toBeUndefined()
    expect(SessionSuggestion.parse("I'd be happy to help you with that")).toBeUndefined()
    expect(SessionSuggestion.parse("Would you like me to run the tests?")).toBeUndefined()
    expect(SessionSuggestion.parse("Thanks!")).toBeUndefined()
    expect(SessionSuggestion.parse("Looks good.")).toBeUndefined()
  })
})

describe("SessionSuggestion.eligible", () => {
  const now = DateTime.makeUnsafe(1_000)
  const userMessage: SessionMessage.User = {
    id: SessionMessage.ID.create(),
    type: "user",
    text: "Fix the bug",
    time: { created: now },
  }
  const completedAssistant = (text = "Fixed the bug."): SessionMessage.Assistant => ({
    id: SessionMessage.ID.create(),
    type: "assistant",
    agent: Agent.ID.make("build"),
    model: resolvedModel.ref,
    content: text ? [{ type: "text", text }] : [],
    finish: "stop",
    time: { created: now, completed: now },
  })

  test("returns true after a user prompt and completed assistant text response", () => {
    expect(SessionSuggestion.eligible([userMessage, completedAssistant()])).toBe(true)
  })

  test("returns false for empty, user-last, failed, incomplete, or textless assistant messages", () => {
    expect(SessionSuggestion.eligible([])).toBe(false)
    expect(SessionSuggestion.eligible([userMessage])).toBe(false)
    expect(SessionSuggestion.eligible([completedAssistant()])).toBe(false)
    expect(SessionSuggestion.eligible([userMessage, completedAssistant("   ")])).toBe(false)
    expect(
      SessionSuggestion.eligible([
        userMessage,
        { ...completedAssistant(), error: { type: "aborted", message: "Stopped" } },
      ]),
    ).toBe(false)
    expect(
      SessionSuggestion.eligible([userMessage, { ...completedAssistant(), time: { created: now } }]),
    ).toBe(false)
  })
})

const collectSuggestions = Effect.gen(function* () {
  const bus = yield* Bus.Service
  const suggested: SessionEvent.PromptSuggested[] = []
  yield* bus.subscribe(SessionEvent.PromptSuggested).pipe(
    Stream.runForEach((event) =>
      Effect.sync(() => {
        suggested.push(event)
      }),
    ),
    Effect.forkScoped({ startImmediately: true }),
  )
  return suggested
})

describe("SessionSuggestion.Service", () => {
  it.effect("publishes a prompt suggestion reusing the session's cached prefix and records usage", () =>
    Effect.gen(function* () {
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const suggestion = yield* SessionSuggestion.Service
      const sessionID = Session.ID.make("ses_suggestion_basic")
      yield* insertSession(sessionID)
      yield* addTurn(sessionID, "Implement the parser", "I implemented the parser in src/parser.ts.")

      const suggested = yield* collectSuggestions
      const usageEvents: SessionEvent.UsageRecorded[] = []
      const unsubUsage = yield* bus.project(SessionEvent.UsageRecorded, (event) =>
        Effect.sync(() => {
          usageEvents.push(event)
        }),
      )
      yield* Effect.addFinalizer(() => unsubUsage)

      const session = (yield* store.get(sessionID))!
      yield* suggestion.generate(makeLoaded(session))
      yield* Effect.yieldNow

      expect(requests).toHaveLength(1)
      expect(requests[0]!.tools.map((tool) => tool.name)).toEqual(["read"])
      expect(requests[0]!.system.map((part) => part.text)).toEqual([
        "You are a coding assistant.",
        "Project conventions.",
      ])
      expect(requests[0]!.messages.at(-1)?.role).toBe("user")
      expect(suggested).toHaveLength(1)
      expect(suggested[0]!.data).toEqual({ sessionID, text: "Run the unit tests" })
      expect(usageEvents).toHaveLength(1)
      expect(usageEvents[0]!.data.source).toBe("generate")
      expect(usageEvents[0]!.data.tokens.cache.read).toBe(90)
    }),
  )

  it.effect("does nothing when prompt_suggestions flag is disabled", () =>
    Effect.gen(function* () {
      flagEnabled = false
      const store = yield* SessionStore.Service
      const suggestion = yield* SessionSuggestion.Service
      const sessionID = Session.ID.make("ses_suggestion_flag_off")
      yield* insertSession(sessionID)
      yield* addTurn(sessionID, "Implement the parser", "Done.")

      const session = (yield* store.get(sessionID))!
      yield* suggestion.generate(makeLoaded(session))
      expect(requests).toHaveLength(0)
    }),
  )

  it.effect("skips child sessions without calling the model", () =>
    Effect.gen(function* () {
      const store = yield* SessionStore.Service
      const suggestion = yield* SessionSuggestion.Service
      const parentID = Session.ID.make("ses_suggestion_parent")
      const childID = Session.ID.make("ses_suggestion_child")
      yield* insertSession(parentID)
      yield* insertSession(childID, { parentID })
      yield* addTurn(childID, "Explore codebase", "Found the files.")

      const child = (yield* store.get(childID))!
      yield* suggestion.generate(makeLoaded(child))
      expect(requests).toHaveLength(0)
    }),
  )

  it.effect("publishes nothing when the model replies NO_SUGGESTION", () =>
    Effect.gen(function* () {
      responseStream = () =>
        Stream.make(
          StreamEvent.textDelta({ id: "s", text: SessionSuggestion.SENTINEL }),
          StreamEvent.finish({ reason: "stop", usage: { inputTokens: 50, outputTokens: 2 } }),
        )
      const store = yield* SessionStore.Service
      const suggestion = yield* SessionSuggestion.Service
      const sessionID = Session.ID.make("ses_suggestion_refusal")
      yield* insertSession(sessionID)
      yield* addTurn(sessionID, "What is 2 + 2?", "4.")

      const suggested = yield* collectSuggestions

      const session = (yield* store.get(sessionID))!
      yield* suggestion.generate(makeLoaded(session))
      yield* Effect.yieldNow

      expect(requests).toHaveLength(1)
      expect(suggested).toHaveLength(0)
    }),
  )

  it.effect("aborts cleanly and publishes nothing if the model attempts a tool call", () =>
    Effect.gen(function* () {
      responseStream = () =>
        Stream.make(
          StreamEvent.toolInputStart({ id: "call_1", name: "read" }),
          StreamEvent.textDelta({ id: "s", text: "Run tests" }),
        )
      const store = yield* SessionStore.Service
      const suggestion = yield* SessionSuggestion.Service
      const sessionID = Session.ID.make("ses_suggestion_tool")
      yield* insertSession(sessionID)
      yield* addTurn(sessionID, "Check README", "Looked at it.")

      const suggested = yield* collectSuggestions

      const session = (yield* store.get(sessionID))!
      yield* suggestion.generate(makeLoaded(session))
      yield* Effect.yieldNow
      expect(suggested).toHaveLength(0)
    }),
  )

  it.effect("ignores provider errors without failing or publishing", () =>
    Effect.gen(function* () {
      responseStream = () => Stream.fail(new AIError({ reason: new AIError.RateLimit({ message: "slow down" }) }))
      const store = yield* SessionStore.Service
      const suggestion = yield* SessionSuggestion.Service
      const sessionID = Session.ID.make("ses_suggestion_error")
      yield* insertSession(sessionID)
      yield* addTurn(sessionID, "Build it", "Built.")

      const suggested = yield* collectSuggestions

      const session = (yield* store.get(sessionID))!
      yield* suggestion.generate(makeLoaded(session))
      yield* Effect.yieldNow
      expect(suggested).toHaveLength(0)
    }),
  )

  it.effect("discards stale suggestions when new input arrives while generation is in flight", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      responseStream = () =>
        Stream.unwrap(
          Effect.gen(function* () {
            yield* Deferred.succeed(started, undefined)
            yield* Deferred.await(release)
            return defaultStream()
          }),
        )

      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const suggestion = yield* SessionSuggestion.Service
      const sessionID = Session.ID.make("ses_suggestion_stale")
      yield* insertSession(sessionID)
      yield* addTurn(sessionID, "Draft the plan", "Here is the plan.")

      const suggested = yield* collectSuggestions

      const session = (yield* store.get(sessionID))!
      const fiber = yield* Effect.forkChild(suggestion.generate(makeLoaded(session)), { startImmediately: true })
      yield* Deferred.await(started)

      yield* bus.publish(SessionEvent.InboxEnqueued, {
        sessionID,
        inboxID: SessionMessage.ID.create(),
        item: { type: "user", payload: { text: "Do something else" }, delivery: "steer" },
      })
      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(fiber)
      yield* Effect.yieldNow

      expect(suggested).toHaveLength(0)
    }),
  )

  it.effect("discards stale suggestions when an ephemeral permission request arrives in flight", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      responseStream = () =>
        Stream.unwrap(
          Effect.gen(function* () {
            yield* Deferred.succeed(started, undefined)
            yield* Deferred.await(release)
            return defaultStream()
          }),
        )

      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const suggestion = yield* SessionSuggestion.Service
      const sessionID = Session.ID.make("ses_suggestion_permission")
      yield* insertSession(sessionID)
      yield* addTurn(sessionID, "Run a check", "Checked.")

      const suggested = yield* collectSuggestions
      const session = (yield* store.get(sessionID))!
      const fiber = yield* Effect.forkChild(suggestion.generate(makeLoaded(session)), { startImmediately: true })
      yield* Deferred.await(started)

      yield* bus.publish(Permission.Event.Asked, {
        id: Permission.ID.create(),
        sessionID,
        action: "bash",
        resources: ["echo hi"],
        metadata: {},
      })
      yield* Effect.yieldNow
      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(fiber)
      yield* Effect.yieldNow

      expect(suggested).toHaveLength(0)
    }),
  )

  it.effect("ignores commentary phase text and keeps final_answer text", () =>
    Effect.gen(function* () {
      responseStream = () =>
        Stream.make(
          StreamEvent.textStart({ id: "c1", native: { openai: { phase: "commentary" } } }),
          StreamEvent.textDelta({ id: "c1", text: "Let me think about the next prompt...", native: { openai: { phase: "commentary" } } }),
          StreamEvent.textEnd({ id: "c1", native: { openai: { phase: "commentary" } } }),
          StreamEvent.textStart({ id: "f1", native: { openai: { phase: "final_answer" } } }),
          StreamEvent.textDelta({ id: "f1", text: "Run the typecheck", native: { openai: { phase: "final_answer" } } }),
          StreamEvent.textEnd({ id: "f1", native: { openai: { phase: "final_answer" } } }),
          StreamEvent.finish({ reason: "stop", usage: { inputTokens: 80, outputTokens: 12 } }),
        )

      const store = yield* SessionStore.Service
      const suggestion = yield* SessionSuggestion.Service
      const sessionID = Session.ID.make("ses_suggestion_commentary")
      yield* insertSession(sessionID)
      yield* addTurn(sessionID, "Edit the handler", "Updated the handler.")

      const suggested = yield* collectSuggestions
      const session = (yield* store.get(sessionID))!
      yield* suggestion.generate(makeLoaded(session))
      yield* Effect.yieldNow

      expect(suggested).toHaveLength(1)
      expect(suggested[0]!.data).toEqual({ sessionID, text: "Run the typecheck" })
    }),
  )
})
