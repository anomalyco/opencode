import { TestAI } from "@opencode/ai/testing"
import { expect, test } from "bun:test"
import { AIError, HttpContext, StreamEvent, Message, ToolDefinition, type LLMRequest } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { Google } from "@opencode/ai/providers/google"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { aiClient } from "@opencode/core/effect/app-node-platform"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Bus } from "@opencode/core/bus"
import { EventTable } from "@opencode/core/event/sql"
import { Instructions } from "@opencode/core/instructions/index"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { SessionCompaction } from "@opencode/core/session/compaction"
import { SessionCompactionBackground } from "@opencode/core/session/compaction-background"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { SessionCompactionSubagents } from "@opencode/core/session/compaction-subagents"
import type { SessionContext } from "@opencode/core/session/context"
import { MessageDecodeError } from "@opencode/core/session/error"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionHistory } from "@opencode/core/session/history"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelRequest } from "@opencode/core/session/model-request"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Token } from "@opencode/core/util/token"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRecentText } from "@opencode/core/session/recent-text"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { toLLMMessages } from "@opencode/core/session/runner/to-llm-message"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Session } from "@opencode/core/session"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { App } from "@opencode/core/app"
import { Agent } from "@opencode/core/agent"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Money } from "@opencode/schema/money"
import { Skill } from "@opencode/schema/skill"
import { Shell } from "@opencode/schema/shell"
import { DateTime, Deferred, Effect, Fiber, Layer, Schema, Stream, Tracer } from "effect"
import { TestClock } from "effect/testing"
import { asc, eq, inArray, sql } from "drizzle-orm"
import { testEffect } from "./lib/effect"
import { languageModel } from "../../ai/test/lib/model"

let requests: LLMRequest[] = []
/** Runs before a request's response streams; tests hold it back to keep a background summary in flight. */
let beforeResponse: Effect.Effect<void> = Effect.void
let reject: ((request: LLMRequest) => boolean) | undefined
let fail: ((request: LLMRequest) => AIError | undefined) | undefined
let respond: ((request: LLMRequest) => string) | undefined
const model = languageModel({
  id: "summary-model",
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
const client = TestAI.layer({
  stream: (request: LLMRequest) => {
    requests.push(request)
    const failure = fail?.(request)
    if (failure) return Stream.fail(failure)
    if (reject?.(request)) {
      return Stream.fail(
        new AIError({
          reason: new AIError.ContextOverflow({ message: "prompt too long" }),
        }),
      )
    }
    return Stream.fromEffect(beforeResponse).pipe(
      Stream.drain,
      Stream.concat(
        Stream.make(
          StreamEvent.textDelta({ id: "summary", text: respond?.(request) ?? "## Objective\n- manual summary" }),
          StreamEvent.finish({
            reason: "stop",
            usage: {
              inputTokens: 15,
              outputTokens: 6,
              nonCachedInputTokens: 10,
              cacheReadInputTokens: 3,
              cacheWriteInputTokens: 2,
              reasoningTokens: 2,
            },
          }),
        ),
      ),
    )
  },
  generate: () => Effect.die("unused"),
})
const resolved = SessionRunnerModel.resolved(model, {
  capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
  cost,
  limit: { context: 200_000, output: 32_000 },
})
const layer = AppNodeBuilder.build(
  LayerNode.group([
    Database.node,
    Bus.node,
    Job.node,
    SessionProjector.node,
    SessionStore.node,
    SessionCompaction.node,
    SessionModelRequest.node,
    PluginHooks.node,
  ]),
  [
    Bus.node.replace(Bus.configured({ persist: true })),
    aiClient.replace(client),
    Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
  ],
)
// Tests channels keep flags off; the subagent tests turn theirs on.
const it = testEffect(layer)
const flagged = testEffect(layer.pipe(Layer.provide(Layer.succeed(Flag.Overrides, "compaction_jobs"))))

it.effect("compaction describes tool media without embedding base64", () =>
  Effect.gen(function* () {
    const base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"
    const recent = yield* recentWithToolOutput(Session.ID.make("ses_tool_media"), [
      { type: "text", text: "Image read successfully" },
      {
        type: "file",
        uri: `data:image/png;base64,${base64}`,
        mime: "image/png",
        name: "pixel.png",
      },
    ])

    expect(recent).toContain("[Tool result]: Image read successfully\n[Attached image/png: pixel.png]")
    expect(recent).not.toContain(base64)
  }),
)

it.effect("compaction truncation does not split surrogate pairs", () =>
  Effect.gen(function* () {
    const prefix = "a".repeat(1_249)
    const split = yield* recentWithToolOutput(Session.ID.make("ses_truncate_split"), [
      { type: "text", text: `${prefix}😀suffix` },
    ])
    const whole = yield* recentWithToolOutput(Session.ID.make("ses_truncate_whole"), [
      { type: "text", text: "😀".repeat(1_250) },
    ])

    expect(split).toEndWith(`[Tool result]: ${prefix}😀\n[truncated]`)
    expect(whole).toEndWith(`[Tool result]: ${"😀".repeat(1_250)}`)
  }),
)

it.effect("summaries written before kept-message references keep their stored recent text", () =>
  Effect.gen(function* () {
    const id = Session.ID.make("ses_legacy_recent")
    yield* insertSession(id)
    yield* storeMessages(id, [textUser("Kept question")])
    const db = (yield* Database.Service).db
    // Stored before v2.1: the kept text sits in `recent`, with no reference.
    const legacy = {
      status: "completed" as const,
      reason: "auto" as const,
      summary: "## Objective\n- legacy",
      recent: "[User]: Kept question as flattened then",
      time: { created: 0 },
    }
    yield* db
      .insert(SessionMessageTable)
      .values({
        id: SessionMessage.ID.create(),
        session_id: id,
        type: "compaction",
        seq: 2,
        time_created: 0,
        data: legacy,
      })
      .run()
      .pipe(Effect.orDie)
    const store = yield* SessionStore.Service
    const [compaction] = yield* store.context(id)
    expect(compaction).toMatchObject({
      type: "compaction",
      metadata: { recent: "[User]: Kept question as flattened then" },
    })
    expect(compaction).not.toHaveProperty("recent")
  }),
)

it.effect("forks rebuild the recent text of a summary they copied", () =>
  Effect.gen(function* () {
    const parentID = Session.ID.make("ses_fork_recent_parent")
    const childID = Session.ID.make("ses_fork_recent_child")
    const session = yield* insertSession(parentID)
    const messages = [textUser("Earlier question"), textUser("Kept question")]
    yield* storeMessages(parentID, messages)
    expect(yield* compactManually(session, messages)).toEqual({ status: "completed" })
    const store = yield* SessionStore.Service
    const [parent] = yield* store.context(parentID)
    expect(parent).toMatchObject({ type: "compaction", metadata: { recent: "[User]: Kept question" } })

    const bus = yield* Bus.Service
    yield* bus.publish(SessionEvent.Forked, {
      sessionID: childID,
      parentID,
      boundary: { type: "through", messageID: parent.id },
    })
    const [child] = yield* store.context(childID)
    expect(child).toMatchObject({ type: "compaction", metadata: { recent: "[User]: Kept question" } })
    expect(child.metadata?.keepID).not.toBe(parent.metadata?.keepID)
  }),
)

it.effect("ignores non-message keepID strings when loading history or forking", () =>
  Effect.gen(function* () {
    const parentID = Session.ID.make("ses_invalid_keepid_parent")
    const childID = Session.ID.make("ses_invalid_keepid_child")
    yield* insertSession(parentID)
    const compaction = SessionMessage.CompactionCompleted.make({
      id: SessionMessage.ID.create(),
      type: "compaction",
      status: "completed",
      reason: "manual",
      summary: "## Objective\n- plugin summary",
      metadata: { keepID: "not-a-msg-id" },
      time: { created: DateTime.makeUnsafe(0) },
    })
    yield* storeMessages(parentID, [textUser("Earlier question"), compaction])

    const store = yield* SessionStore.Service
    const [parent] = yield* store.context(parentID)
    expect(parent).toMatchObject({
      type: "compaction",
      metadata: { keepID: "not-a-msg-id" },
    })

    const bus = yield* Bus.Service
    yield* bus.publish(SessionEvent.Forked, {
      sessionID: childID,
      parentID,
      boundary: { type: "through", messageID: compaction.id },
    })
    const [child] = yield* store.context(childID)
    expect(child).toMatchObject({
      type: "compaction",
      metadata: { keepID: "not-a-msg-id" },
    })
  }),
)

it.effect("history from the latest completed compaction matches the full transcript cut there", () =>
  Effect.gen(function* () {
    const store = yield* SessionStore.Service
    const db = (yield* Database.Service).db
    const failed = SessionMessage.CompactionFailed.make({
      id: SessionMessage.ID.create(),
      type: "compaction",
      status: "failed",
      reason: "auto",
      error: { type: "unknown", message: "failed" },
      time: { created: DateTime.makeUnsafe(0) },
    })
    const scenarios = {
      none: [textUser("a"), textUser("b")],
      one: [textUser("a"), completedSummary("one"), textUser("b")],
      several: [textUser("a"), completedSummary("one"), textUser("b"), completedSummary("two"), textUser("c")],
      failed: [textUser("a"), completedSummary("one"), textUser("b"), failed, textUser("c")],
    }
    for (const [name, messages] of Object.entries(scenarios)) {
      const id = Session.ID.make(`ses_history_bound_${name}`)
      yield* insertSession(id)
      yield* storeMessages(id, messages)
      const all = yield* store.messages({ sessionID: id, order: "asc" })
      const start = Math.max(
        0,
        all.findLastIndex((message) => message.type === "compaction" && message.status === "completed"),
      )
      const history = yield* SessionHistory.load(db, id, resolved)
      expect(toLLMMessages(history, resolved.ref)).toEqual(toLLMMessages(all.slice(start), resolved.ref))
    }
  }),
)

it.effect("history never decodes rows before the latest compaction or its kept tail", () =>
  Effect.gen(function* () {
    const id = Session.ID.make("ses_history_bound_kept")
    yield* insertSession(id)
    const kept = textUser("Kept question")
    const compaction = SessionMessage.CompactionCompleted.make({
      ...completedSummary("two"),
      metadata: { keepID: kept.id },
    })
    const tail = textUser("After")
    const earlier = [textUser("old 1"), completedSummary("one"), textUser("old 2")]
    yield* storeMessages(id, [...earlier, kept, compaction, tail])
    const db = (yield* Database.Service).db
    // Rows the model no longer sees, made undecodable: reading any of them would fail the load.
    yield* db
      .update(SessionMessageTable)
      .set({ data: sql`json('{}')` })
      .where(
        inArray(
          SessionMessageTable.id,
          earlier.map((message) => message.id),
        ),
      )
      .run()
      .pipe(Effect.orDie)
    const store = yield* SessionStore.Service
    expect(yield* store.messages({ sessionID: id }).pipe(Effect.flip)).toBeInstanceOf(MessageDecodeError)

    const history = yield* SessionHistory.load(db, id, resolved)
    expect(toLLMMessages(history, resolved.ref)).toEqual(
      toLLMMessages(
        [{ ...compaction, metadata: { keepID: kept.id, recent: "[User]: Kept question" } }, tail],
        resolved.ref,
      ),
    )
  }),
)

const completedSummary = (summary: string) =>
  SessionMessage.CompactionCompleted.make({
    id: SessionMessage.ID.create(),
    type: "compaction",
    status: "completed",
    reason: "auto",
    summary,
    time: { created: DateTime.makeUnsafe(0) },
  })

const textUser = (text: string) =>
  SessionMessage.User.make({
    id: SessionMessage.ID.create(),
    type: "user",
    text,
    time: { created: DateTime.makeUnsafe(0) },
  })

test("compaction prompt requires the checkpoint headings in order", () => {
  const prompt = SessionCompaction.buildPrompt(false)
  expect(prompt.match(/^#{2,3} .+$/gm)).toEqual([
    "## Objective",
    "## Requirements",
    "## Decisions",
    "## Work State",
    "### Completed",
    "### Active",
    "### Blocked",
    "## Next Move",
    "## Relevant Files",
    "## Important Context",
  ])
})

test("compaction update prompt rewrites legacy checkpoints only when asked", () => {
  const rewrite = "The existing checkpoint was written with an earlier format"
  expect(SessionCompaction.buildPrompt(true, true)).toContain(rewrite)
  expect(SessionCompaction.buildPrompt(true)).not.toContain(rewrite)
  expect(SessionCompaction.buildPrompt(false, true)).not.toContain(rewrite)
})

test("compaction prompts prohibit task execution", () => {
  for (const update of [false, true])
    expect(SessionCompaction.buildPrompt(update)).toContain("Do not continue the task or call tools")
})

it.effect("auto compaction estimates current content against the buffered prompt ceiling", () =>
  Effect.gen(function* () {
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_input_limit"))
    const input = (tokens: number, limit: { context: number; input?: number; output: number }) => ({
      session,
      model: SessionRunnerModel.resolved(model, {
        capabilities: { tools: true, input: ["text", "image", "pdf"], output: ["text"] },
        cost: [],
        limit,
      }),
      messages: [
        Schema.decodeUnknownSync(SessionMessage.Assistant)({
          id: SessionMessage.ID.make("msg_assistant"),
          type: "assistant",
          agent: Agent.defaultID,
          model: { id: "summary-model", providerID: "test" },
          content: [{ type: "text", text: "Done" }],
          tokens: { input: tokens, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
          time: { created: 0, completed: 0 },
        }),
      ],
      agent: {
        id: Agent.defaultID,
        info: { ...Agent.Info.default(Agent.defaultID), system: "You are a helpful assistant." },
      },
      initial: [{ key: Instructions.Key.make("test/project"), text: "Project instructions." }],
      tools: {
        definitions: [
          ToolDefinition.make({ name: "read", description: "Read files", inputSchema: { type: "object" } }),
        ],
        execute: () => Effect.die("unused"),
      },
    })
    // An automatic compaction that is not due is skipped.
    const due = (context: SessionContext.Loaded, estimate?: SessionCompaction.Estimate) =>
      compaction
        .compact({ reason: "auto", context, estimate })
        .pipe(Effect.map((outcome) => outcome.status !== "skipped"))

    // 85% of the input limit, which takes precedence over the context window.
    const inputLimited = { context: 400_000, input: 272_000, output: 128_000 }
    expect(yield* due(input(231_199, inputLimited))).toBe(false)
    expect(yield* due(input(231_200, inputLimited))).toBe(true)
    const native = (tokens: number, limit: { context: number; input?: number; output: number } = inputLimited) => {
      const selected = input(tokens, limit)
      return { ...selected, model: { ...selected.model, compaction: { type: "native" as const } } }
    }
    expect(yield* due(native(231_199))).toBe(false)
    expect(yield* due(native(231_200))).toBe(true)
    expect(yield* due(native(1_000_000, { context: 0, input: undefined, output: 0 }))).toBe(false)

    // An input limit above the context window, as some catalogs and config overrides report, cannot be used in full.
    const overstated = { context: 128_000, input: 272_000, output: 128_000 }
    expect(yield* due(input(108_799, overstated))).toBe(false)
    expect(yield* due(input(108_800, overstated))).toBe(true)
    expect(yield* due(input(200_000, { context: 0, input: 272_000, output: 0 }))).toBe(false)

    // The summary's 16k output limit is more than 15% of a 100k window, so it sets the ceiling.
    const contextLimited = { context: 100_000, output: 10_000 }
    expect(yield* due(input(83_999, contextLimited))).toBe(false)
    expect(yield* due(input(84_000, contextLimited))).toBe(true)

    // The reply limit does not lower the ceiling.
    const outputLimited = { context: 100_000, output: 30_000 }
    expect(yield* due(input(83_999, outputLimited))).toBe(false)
    expect(yield* due(input(84_000, outputLimited))).toBe(true)

    // A buffer that leaves the model no room, such as one set for a larger model, falls back to the default reserve.
    yield* Effect.scoped(
      Effect.gen(function* () {
        yield* compaction.transform((editor) => editor.configure({ buffer: 100_000 }))
        expect(yield* due(input(60_000, contextLimited))).toBe(false)
        expect(yield* due(input(84_000, contextLimited))).toBe(true)
      }),
    )

    // A percentage buffer is a share of the model's window.
    yield* Effect.scoped(
      Effect.gen(function* () {
        yield* compaction.transform((editor) => editor.configure({ buffer: "25%" }))
        expect(yield* due(input(74_999, contextLimited))).toBe(false)
        expect(yield* due(input(75_000, contextLimited))).toBe(true)
      }),
    )

    const assistant = input(89_000, contextLimited).messages[0]
    const tool = SessionMessage.AssistantTool.make({
      type: "tool",
      id: "call_read",
      name: "read",
      state: { status: "completed", input: {}, content: [{ type: "text", text: "x".repeat(4_000) }] },
      time: { created: DateTime.makeUnsafe(0), ran: DateTime.makeUnsafe(0) },
    })
    const grown = { ...input(89_000, contextLimited), messages: [{ ...assistant, content: [tool] }] }
    expect(SessionCompaction.estimateContext(grown)).toBe(90_000)
    expect(yield* due(grown)).toBe(true)
    // A step estimates its prompt once and passes it; compaction decides on that instead of estimating again.
    expect(yield* due(grown, { measured: 0, estimated: 0 })).toBe(false)
    expect(yield* due(input(1_000, contextLimited), { measured: 84_000, estimated: 0 })).toBe(true)

    const interrupted = { ...assistant, id: SessionMessage.ID.create(), tokens: undefined }
    expect(SessionCompaction.estimateContext({ ...grown, messages: [...grown.messages, interrupted] })).toBe(90_001)
    // Without provider usage, include 20 tokens for the system prompt, instructions, and tool definition.
    expect(SessionCompaction.estimateContext({ ...grown, messages: [interrupted] })).toBe(21)
    // Another provider's usage is not trusted either.
    const foreign = { ...assistant, model: { ...assistant.model, providerID: Provider.ID.make("other") } }
    expect(SessionCompaction.estimateContext({ ...grown, messages: [foreign] })).toBe(21)
    expect(
      SessionCompaction.estimateContext({
        ...grown,
        messages: [{ ...interrupted, tokens: input(0, contextLimited).messages[0].tokens }],
      }),
    ).toBe(21)

    const media = [
      { type: "file", mime: "image/png", uri: `data:image/png;base64,${"a".repeat(100_000)}` },
      { type: "file", mime: "application/pdf", uri: `data:application/pdf;base64,${"a".repeat(100_000)}` },
    ] as const
    const messages = [
      { ...assistant, content: [{ ...tool, state: { status: "completed" as const, input: {}, content: media } }] },
    ]
    expect(SessionCompaction.estimateContext({ ...grown, messages })).toBe(92_500)
    const user = Schema.decodeUnknownSync(SessionMessage.User)({
      id: SessionMessage.ID.create(),
      type: "user",
      text: "",
      files: media.map((file) => ({ mime: file.mime, data: "a".repeat(100_000), source: { type: "inline" } })),
      time: { created: 0 },
    })
    expect(SessionCompaction.estimateContext({ ...grown, messages: [...messages, user] })).toBe(96_000)
    for (const [modalities, tokens, fallback] of [
      [["text", "image"], 92_040, 1_520],
      [["text", "pdf"], 93_042, 2_021],
      [["text"], 89_082, 41],
    ] as const) {
      const selected = {
        ...grown,
        model: { ...grown.model, capabilities: { ...grown.model.capabilities, input: modalities } },
      }
      expect(SessionCompaction.estimateContext({ ...selected, messages: [...messages, user] })).toBe(tokens)
      expect(SessionCompaction.estimateContext({ ...selected, messages: [user] })).toBe(fallback + 20)
    }

    // On a model that takes them, audio and video count by their size, a video at least as much as an image.
    const gemini = {
      ...grown,
      model: {
        ...grown.model,
        model: Google.google({ apiKey: "fixture" }).model("gemini-fixture"),
        capabilities: { ...grown.model.capabilities, input: ["text", "video", "audio"] },
      },
    }
    for (const [video, audio, tokens] of [
      [100_000, 0, 1_500],
      [3_000_000, 0, 6_000],
      [0, 650_000, 1_000],
      [3_000_000, 650_000, 7_000],
    ] as const) {
      const clip = Schema.decodeUnknownSync(SessionMessage.User)({
        id: SessionMessage.ID.create(),
        type: "user",
        text: "",
        files: [
          ...(video ? [{ mime: "video/mp4", data: "a".repeat(video), source: { type: "inline" } }] : []),
          ...(audio ? [{ mime: "audio/mpeg", data: "a".repeat(audio), source: { type: "inline" } }] : []),
        ],
        time: { created: 0 },
      })
      expect(SessionCompaction.estimateContext({ ...gemini, messages: [clip] })).toBe(tokens + 20)
    }

    const checkpoint = Schema.decodeUnknownSync(SessionMessage.CompactionCompleted)({
      id: SessionMessage.ID.create(),
      type: "compaction",
      status: "completed",
      reason: "auto",
      summary: "x".repeat(400_000),
      time: { created: 0, completed: 0 },
    })
    expect(yield* due({ ...grown, messages: [checkpoint] })).toBe(false)
  }),
)

/** Seeds the global project plus one session row, returning the projected session. */
const insertSession = (id: Session.ID, overrides?: Partial<typeof SessionTable.$inferInsert>) =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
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
        slug: id,
        directory: "/project",
        title: id,
        version: "test",
        ...overrides,
      })
      .run()
      .pipe(Effect.orDie)
    const store = yield* SessionStore.Service
    return yield* store
      .get(id)
      .pipe(Effect.flatMap((session) => (session ? Effect.succeed(session) : Effect.die(`session missing: ${id}`))))
  })

const loaded = (session: Session.Info, messages: readonly SessionMessage.Info[]) => ({
  session,
  messages,
  model: resolved,
  agent: { id: Agent.defaultID, info: Agent.Info.default(Agent.defaultID) },
  initial: [{ key: Instructions.Key.make("test/session"), text: "Session instructions" }],
  tools: { definitions: [], execute: () => Effect.die("Compaction must not execute tools") },
})

/** Opens the compaction's message as the runner does when it delivers `/compact`, then compacts. */
const compactManually = (
  session: Session.Info,
  messages: readonly SessionMessage.Info[],
  inputID = SessionMessage.ID.create(),
) =>
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const compaction = yield* SessionCompaction.Service
    yield* bus.publish(SessionEvent.Compaction.Started, {
      sessionID: session.id,
      reason: "manual",
      inputID,
    })
    return yield* compaction.compact({ reason: "manual", context: loaded(session, messages), inputID })
  })

/** Stores messages as the session's history so far, ahead of anything published next. */
const storeMessages = (sessionID: Session.ID, messages: readonly SessionMessage.Info[]) =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    yield* db
      .insert(SessionMessageTable)
      .values(
        messages.map((message, index) => {
          const { id, type, ...data } = Schema.encodeSync(SessionMessage.Info)(message)
          return { id: SessionMessage.ID.make(id), session_id: sessionID, type, seq: index + 1, time_created: 0, data }
        }),
      )
      .run()
      .pipe(Effect.orDie)
    yield* Bus.reserveSequence(db, sessionID, messages.length)
  })

/** The recent text a manual compaction keeps when the latest exchange is one tool call with this output. */
const recentWithToolOutput = (id: Session.ID, content: SessionMessage.ToolStateCompleted["content"]) =>
  Effect.gen(function* () {
    const session = yield* insertSession(id)
    const user = (text: string) =>
      SessionMessage.User.make({
        id: SessionMessage.ID.create(),
        type: "user",
        text,
        time: { created: DateTime.makeUnsafe(0) },
      })
    const assistant = Schema.decodeUnknownSync(SessionMessage.Assistant)({
      id: SessionMessage.ID.create(),
      type: "assistant",
      agent: Agent.defaultID,
      model: { id: "summary-model", providerID: "test" },
      content: [
        {
          type: "tool",
          id: "call_read",
          name: "read",
          state: { status: "completed", input: {}, content },
          time: { created: 0 },
        },
      ],
      time: { created: 0, completed: 0 },
    })
    const messages = [user("Earlier question"), user("Read it"), assistant]
    yield* storeMessages(id, messages)
    expect(yield* compactManually(session, messages)).toEqual({
      status: "completed",
    })
    const store = yield* SessionStore.Service
    const stored = (yield* store.context(id))[0]
    return stored?.type === "compaction" && stored.status === "completed" ? stored.metadata?.recent : ""
  })

it.effect("manual compaction summarizes short context instead of no-op", () =>
  Effect.gen(function* () {
    requests = []
    const db = (yield* Database.Service).db
    const bus = yield* Bus.Service
    const store = yield* SessionStore.Service
    const sessionID = Session.ID.make("ses_manual_compaction")
    const parentID = Session.ID.make("ses_manual_compaction_parent")
    const userMessage = {
      id: SessionMessage.ID.create(),
      type: "user" as const,
      text: "Manual compaction should include this short conversation.",
      skills: [
        {
          id: Skill.ID.make("effect"),
          name: Skill.Name.make("Effect"),
          text: "Use Effect services and generators.",
        },
      ],
      time: { created: DateTime.makeUnsafe(0) },
    }
    const session = yield* insertSession(sessionID, { parent_id: parentID })
    const hooks = yield* PluginHooks.Service
    let hooked = 0
    yield* hooks.register("session", "compaction", (event) =>
      Effect.sync(() => {
        hooked = event.messages.length
        expect(JSON.stringify(event.messages)).not.toContain("Summarize only what")
      }),
    )
    const messages = [
      userMessage,
      SessionMessage.Shell.make({
        id: SessionMessage.ID.create(),
        type: "shell",
        shellID: Shell.ID.make("sh_background"),
        status: "exited",
        command: "pwd",
        metadata: { background: true },
        output: { output: "display-only-output", cursor: 19, size: 19, truncated: false },
        time: { created: DateTime.makeUnsafe(0), completed: DateTime.makeUnsafe(1) },
      }),
      SessionMessage.Synthetic.make({
        id: SessionMessage.ID.create(),
        type: "synthetic",
        text: "User shell pwd completed: /project",
        time: { created: DateTime.makeUnsafe(2) },
      }),
    ]

    const delta = yield* bus
      .subscribe(SessionEvent.Compaction.Delta)
      .pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)
    yield* Effect.yieldNow
    expect(yield* compactManually(session, messages, SessionMessage.ID.make("msg_manual_compaction"))).toEqual({
      status: "completed",
    })
    expect(Array.from(yield* Fiber.join(delta)).map((event) => event.data.text)).toEqual([
      "## Objective\n- manual summary",
    ])

    expect(requests).toHaveLength(1)
    expect(requests[0]?.affinity).toBe(parentID)
    expect(requests[0]?.http?.headers).toEqual({
      "x-opencode-session-id": session.id,
      "x-opencode-parent-session-id": parentID,
      "x-session-affinity": parentID,
      "X-Session-Id": parentID,
      "x-parent-session-id": parentID,
      "User-Agent": App.useragent(App.make()),
      "x-opencode-project": Project.ID.global,
      "x-opencode-session": parentID,
      "x-opencode-client": "opencode",
    })
    expect(requests[0]?.maxTokens).toBe(30_000)
    expect(JSON.stringify(requests[0]?.messages)).toContain("Manual compaction should include this short conversation.")
    expect(JSON.stringify(requests[0]?.messages)).toContain("Use Effect services and generators.")
    expect(JSON.stringify(requests[0]?.messages)).toContain("User shell pwd completed: /project")
    expect(requests[0]?.messages).toHaveLength(hooked + 1)
    expect(JSON.stringify(requests[0]?.messages.at(-1))).toContain("Summarize only what")
    expect(JSON.stringify(requests[0]?.messages)).not.toContain("display-only-output")
    // The compaction message carries its own request usage so clients can show what compacting cost.
    expect(yield* store.context(sessionID)).toMatchObject([
      {
        type: "compaction",
        reason: "manual",
        summary: "## Objective\n- manual summary",
        cost: 0.0000233,
        tokens: { input: 10, output: 4, reasoning: 2, cache: { read: 3, write: 2 } },
      },
    ])
    expect(yield* store.get(sessionID)).toMatchObject({
      cost: 0.0000233,
      tokens: { input: 10, output: 4, reasoning: 2, cache: { read: 3, write: 2 } },
    })
    expect(
      yield* db
        .select({ type: EventTable.type })
        .from(EventTable)
        .where(eq(EventTable.aggregate_id, sessionID))
        .orderBy(asc(EventTable.seq))
        .all()
        .pipe(Effect.orDie),
    ).toEqual([
      { type: Bus.versionedType(SessionEvent.Compaction.Started.type, 1) },
      { type: Bus.versionedType(SessionEvent.UsageRecorded.type, 1) },
      { type: Bus.versionedType(SessionEvent.Compaction.Ended.type, 1) },
    ])
  }),
)

it.effect("summary updates include the retained tail in compaction hooks and the model request", () =>
  Effect.gen(function* () {
    requests = []
    const session = yield* insertSession(Session.ID.make("ses_compaction_full_update"))
    const messages = [
      SessionMessage.CompactionCompleted.make({
        id: SessionMessage.ID.create(),
        type: "compaction",
        status: "completed",
        reason: "auto",
        summary: "## Objective\n- Previous objective",
        metadata: { recent: "[User]: Previous exact request" },
        time: { created: DateTime.makeUnsafe(0) },
      }),
      SessionMessage.User.make({
        id: SessionMessage.ID.create(),
        type: "user",
        text: "The latest request supersedes the previous objective.",
        time: { created: DateTime.makeUnsafe(1) },
      }),
    ]
    const context = loaded(session, messages)
    const expected = SessionModelRequest.baseTranscript({ ...context, agent: context.agent.info }).messages
    const hooks = yield* PluginHooks.Service
    yield* hooks.register("session", "compaction", (event) =>
      Effect.sync(() => {
        expect(event.messages).toEqual(expected)
      }),
    )

    expect(yield* compactManually(session, messages)).toEqual({ status: "completed" })
    expect(requests).toHaveLength(1)
    // Hooks read the checkpoint's stored metadata; the model request does not carry it.
    expect(expected[0]?.metadata).toEqual({ recent: "[User]: Previous exact request" })
    expect(requests[0].messages.slice(0, -1)).toEqual(expected.map((message) => Message.make({ ...message })))
    expect(requests[0].messages.at(-1)?.content).toEqual([{ type: "text", text: SessionCompaction.buildPrompt(true) }])
    const store = yield* SessionStore.Service
    expect(yield* store.context(session.id)).toMatchObject([
      { type: "compaction", metadata: { keepID: messages[1].id } },
    ])
  }),
)

it.effect("summary compaction past the ceiling keeps the conversation unchanged while the window fits", () =>
  Effect.gen(function* () {
    requests = []
    const session = yield* insertSession(Session.ID.make("ses_compaction_near_window"))
    // About 182k estimated tokens: past the 170k ceiling, within the 184k left after reserving room for the summary.
    const messages = ["first", "second"].map((label) =>
      SessionMessage.User.make({
        id: SessionMessage.ID.create(),
        type: "user",
        text: `${label} ${"x".repeat(364_000)}`,
        time: { created: DateTime.makeUnsafe(0) },
      }),
    )

    expect(yield* compactManually(session, messages)).toEqual({ status: "completed" })
    expect(requests).toHaveLength(1)
    expect(requests[0].messages).toHaveLength(3)
    expect(requests[0].messages[0].content).toEqual([{ type: "text", text: messages[0].text }])
    expect(requests[0].maxTokens).toBeLessThan(20_000)
  }),
)

it.effect(
  "summary compaction sends the history before the tail unchanged when the whole conversation does not fit",
  () =>
    Effect.gen(function* () {
      requests = []
      const compaction = yield* SessionCompaction.Service
      yield* compaction.transform((editor) => editor.configure({ keep: 32_000 }))
      const session = yield* insertSession(Session.ID.make("ses_compaction_older_fallback"))
      // About 190k estimated tokens in total, past the 184k left for the summary. The 160k before the retained
      // 30k latest exchange fits the 170k ceiling.
      const messages = [
        ["older", 640_000],
        ["latest", 120_000],
      ].map(([label, size]) =>
        SessionMessage.User.make({
          id: SessionMessage.ID.create(),
          type: "user",
          text: `${label} ${"x".repeat(Number(size))}`,
          time: { created: DateTime.makeUnsafe(0) },
        }),
      )

      expect(yield* compactManually(session, messages)).toEqual({ status: "completed" })
      expect(requests).toHaveLength(1)
      expect(requests[0].messages).toHaveLength(2)
      expect(requests[0].messages[0].content).toEqual([{ type: "text", text: messages[0].text }])
      expect(requests[0].messages[1].content).toEqual([{ type: "text", text: SessionCompaction.buildPrompt(false) }])
    }),
)

/** The completed compaction a manual compaction of these stored messages leaves. */
const compactStored = (id: Session.ID, messages: readonly SessionMessage.Info[]) =>
  Effect.gen(function* () {
    const session = yield* insertSession(id)
    yield* storeMessages(id, messages)
    expect(yield* compactManually(session, messages)).toEqual({ status: "completed" })
    const store = yield* SessionStore.Service
    const stored = (yield* store.context(id))[0]
    if (stored?.type !== "compaction" || stored.status !== "completed") return yield* Effect.die("compaction missing")
    return stored
  })

it.effect("a long run without user messages keeps only the newest messages within keep", () =>
  Effect.gen(function* () {
    requests = []
    // An earlier request, then one request followed by 60 tool steps of about 330 estimated tokens each with a synthetic note after every fifth:
    // about 20k tokens since the only user message, past the 15k allowance.
    const steps = Array.from({ length: 60 }, (_, index) => [
      Schema.decodeUnknownSync(SessionMessage.Assistant)({
        id: SessionMessage.ID.create(),
        type: "assistant",
        agent: Agent.defaultID,
        model: { id: "summary-model", providerID: "test" },
        content: [
          {
            type: "tool",
            id: `call_${index}`,
            name: "read",
            state: { status: "completed", input: { index }, content: [{ type: "text", text: "x".repeat(1_250) }] },
            time: { created: 0 },
          },
        ],
        time: { created: 0, completed: 0 },
      }),
      ...(index % 5 === 4
        ? [
            SessionMessage.Synthetic.make({
              id: SessionMessage.ID.create(),
              type: "synthetic",
              text: `Step ${index} checked`,
              time: { created: DateTime.makeUnsafe(0) },
            }),
          ]
        : []),
    ])
    const messages = [textUser("Earlier question"), textUser("Run the migration"), ...steps.flat()]

    const stored = yield* compactStored(Session.ID.make("ses_compaction_long_run"), messages)
    const kept = messages.findIndex((message) => message.id === stored.metadata?.keepID)
    expect(kept).toBeGreaterThan(1)
    const recent = SessionRecentText.kept(stored)
    expect(Token.estimate(recent)).toBeLessThanOrEqual(15_000)
    expect(Token.estimate(recent)).toBeGreaterThan(14_000)
    expect(recent).not.toContain("Run the migration")
  }),
)

it.effect("compaction keeps no tail when the newest message alone exceeds keep", () =>
  Effect.gen(function* () {
    requests = []
    const stored = yield* compactStored(Session.ID.make("ses_compaction_oversized_latest"), [
      textUser("Earlier question"),
      textUser(`Latest ${"x".repeat(80_000)}`),
    ])
    expect(stored.metadata?.keepID).toBeUndefined()
    expect(SessionRecentText.kept(stored)).toBe("")
  }),
)

it.effect("compaction lowers the output limit when it sends a request it could not shrink", () =>
  Effect.gen(function* () {
    requests = []
    const session = yield* insertSession(Session.ID.make("ses_unshrinkable_compaction"))
    // A previous summary estimated at 250k tokens, past the 200k window; it always stays whole.
    const messages = [
      SessionMessage.CompactionCompleted.make({
        id: SessionMessage.ID.create(),
        type: "compaction",
        status: "completed",
        reason: "manual",
        summary: "x".repeat(1_000_000),
        time: { created: DateTime.makeUnsafe(0) },
      }),
      textUser("Next question"),
    ]

    expect(yield* compactManually(session, messages)).toEqual({ status: "completed" })
    expect(requests).toHaveLength(1)
    expect(requests[0]?.maxTokens).toBe(1_024)
  }),
)

it.effect("compaction keeps the output limit for a request that fits its target", () =>
  Effect.gen(function* () {
    requests = []
    const session = yield* insertSession(Session.ID.make("ses_fitting_compaction"))
    // About 160k estimated tokens, under the 170k target, leaving 40k of the 200k window.
    const messages = [
      SessionMessage.User.make({
        id: SessionMessage.ID.create(),
        type: "user",
        text: "x".repeat(640_000),
        time: { created: DateTime.makeUnsafe(0) },
      }),
    ]

    expect(yield* compactManually(session, messages)).toEqual({ status: "completed" })
    expect(requests).toHaveLength(1)
    expect(requests[0]?.maxTokens).toBe(30_000)
  }),
)

it.effect("compaction hooks can supply the summary instead of the model", () =>
  Effect.gen(function* () {
    requests = []
    const db = (yield* Database.Service).db
    const hooks = yield* PluginHooks.Service
    const store = yield* SessionStore.Service
    const sessionID = Session.ID.make("ses_hooked_compaction")
    const session = yield* insertSession(sessionID)
    const messages = [
      {
        id: SessionMessage.ID.create(),
        type: "user" as const,
        text: "Hooked compaction should see this conversation.",
        time: { created: DateTime.makeUnsafe(0) },
      },
    ]
    let contexts = 0
    yield* hooks.register("session", "context", () => Effect.sync(() => contexts++))
    yield* hooks.register("session", "compaction", (event) =>
      Effect.sync(() => {
        expect(event.sessionID).toBe(sessionID)
        expect(event.agent).toBe(Agent.defaultID)
        expect(JSON.stringify(event.messages)).toContain("Hooked compaction should see this conversation.")
        event.result = { summary: "## Objective\n- hooked summary" }
      }),
    )

    expect(yield* compactManually(session, messages, SessionMessage.ID.make("msg_hooked_compaction"))).toEqual({
      status: "completed",
    })

    expect(contexts).toBe(0)
    expect(requests).toEqual([])
    expect(yield* store.context(sessionID)).toMatchObject([
      { type: "compaction", reason: "manual", summary: "## Objective\n- hooked summary" },
    ])
    expect(
      yield* db
        .select({ type: EventTable.type })
        .from(EventTable)
        .where(eq(EventTable.aggregate_id, sessionID))
        .orderBy(asc(EventTable.seq))
        .all()
        .pipe(Effect.orDie),
    ).toEqual([
      { type: Bus.versionedType(SessionEvent.Compaction.Started.type, 1) },
      { type: Bus.versionedType(SessionEvent.Compaction.Ended.type, 1) },
    ])
  }),
)

// The compaction agent's model never sees a window a hook supplies, so the window must replay on the session's model.
testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      Job.node,
      SessionProjector.node,
      SessionStore.node,
      SessionCompaction.node,
      SessionModelRequest.node,
      PluginHooks.node,
      Agent.node,
    ]),
    [
      Bus.node.replace(Bus.configured({ persist: true })),
      aiClient.replace(client),
      Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
      SessionRunnerModel.node.replace(
        Layer.succeed(
          SessionRunnerModel.Service,
          SessionRunnerModel.Service.of({
            select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
            resolve: () =>
              Effect.succeed(
                SessionRunnerModel.resolved(
                  languageModel({
                    id: "compaction-model",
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
      ),
    ],
  ),
).effect("a window supplied by a compaction hook replays on the session's model", () =>
  Effect.gen(function* () {
    requests = []
    const db = (yield* Database.Service).db
    const hooks = yield* PluginHooks.Service
    yield* Agent.Service.use((agents) =>
      agents.transform((editor) => {
        editor.update(Agent.ID.make("compaction"), (agent) => {
          agent.model = { providerID: Provider.ID.make("test"), id: Model.ID.make("compaction-model") }
        })
      }),
    )
    const sessionID = Session.ID.make("ses_hooked_window")
    const session = yield* insertSession(sessionID)
    yield* hooks.register("session", "compaction", (event) =>
      Effect.sync(() => {
        event.result = {
          summary: "hooked summary",
          native: { messages: [{ role: "user", content: [{ type: "text", text: "hooked window" }] }] },
        }
      }),
    )

    const messages = [textUser("old conversation")]
    yield* storeMessages(sessionID, messages)
    expect(yield* compactManually(session, messages)).toEqual({ status: "completed" })

    expect(requests).toEqual([])
    const history = yield* SessionHistory.load(db, sessionID, resolved)
    const sent = JSON.stringify(toLLMMessages(history, resolved.ref))
    expect(sent).toContain("hooked window")
    expect(sent).not.toContain("old conversation")
  }),
)

it.effect("native compaction fails without a model call on a route that cannot compact", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_native_unsupported"))
    const messages = [
      SessionMessage.User.make({
        id: SessionMessage.ID.create(),
        type: "user",
        text: "Compact this natively.",
        time: { created: DateTime.makeUnsafe(0) },
      }),
    ]
    expect(
      yield* compaction.compact({
        reason: "manual",
        context: { ...loaded(session, messages), model: { ...resolved, compaction: { type: "native" } } },
        inputID: SessionMessage.ID.create(),
      }),
    ).toEqual({
      status: "failed",
      error: {
        type: "provider.unsupported-operation",
        message: "Native compaction is not supported for test/chat-completions",
      },
    })
    expect(requests).toHaveLength(0)
  }),
)

it.effect("forked session compaction reuses the fork root prompt cache key", () =>
  Effect.gen(function* () {
    requests = []
    const sessionID = Session.ID.make("ses_fork_compaction")
    const rootID = Session.ID.make("ses_fork_compaction_root")
    const session = yield* insertSession(sessionID, {
      fork_session_id: rootID,
      fork_boundary: { type: "before", messageID: SessionMessage.ID.create() },
    })
    const messages = [
      SessionMessage.User.make({
        id: SessionMessage.ID.create(),
        type: "user",
        text: "Summarize the forked conversation.",
        time: { created: DateTime.makeUnsafe(0) },
      }),
    ]
    expect(yield* compactManually(session, messages, SessionMessage.ID.make("msg_fork_compaction"))).toEqual({
      status: "completed",
    })

    expect(requests).toHaveLength(1)
    expect(requests[0]?.affinity).toBe(rootID)
  }),
)

const measured = (text: string, input: number, created = 0) =>
  Schema.decodeUnknownSync(SessionMessage.Assistant)({
    id: SessionMessage.ID.create(),
    type: "assistant",
    agent: Agent.defaultID,
    model: { id: "summary-model", providerID: "test" },
    content: [{ type: "text", text }],
    tokens: { input, output: 100, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created, completed: created + 1 },
  })

/**
 * A 200k window compacts at 170k. The first response measured 80k, so a background summary starts half that room,
 * 45k, before the threshold, at 125k. `near` ends past that point; `due` continues it past the threshold.
 */
const precomputeHistory = () => {
  const near = [textUser("First question"), measured("First answer", 80_000), textUser("Second question")]
  const anchor = measured("Second answer", 156_000)
  const due = [...near, anchor, textUser("Third question"), measured("Third answer", 182_000)]
  return { near: [...near, anchor], due, anchor }
}

const summaryWindow = resolved.limit.context
const summaryBuffer = summaryWindow / 8
const summaryCeiling = summaryWindow - summaryBuffer
const summaryInput = summaryCeiling * 0.9 // Past precompute's trigger, below the compaction ceiling.
const tokenText = (tokens: number) => "text".repeat(Math.ceil(tokens / Token.estimate("text")))
const oldReasoning = (input = summaryInput) => ({
  ...measured("Earlier answer", input),
  content: [{ type: "reasoning" as const, text: tokenText(summaryWindow * 3) }],
})
const summaryFixture = Effect.fnUntraced(function* (messages: readonly SessionMessage.Info[]) {
  requests = []
  const context = {
    ...loaded(yield* insertSession(Session.ID.create()), messages),
    tools: {
      definitions: [ToolDefinition.make({ name: "read", description: "Read files", inputSchema: { type: "object" } })],
      execute: () => Effect.die("Compaction must not execute tools"),
    },
  }
  const compaction = yield* SessionCompaction.Service
  yield* compaction.transform((editor) => editor.configure({ buffer: summaryBuffer }))
  return {
    context,
    compaction,
    run: (input = context) =>
      compaction.compact({ reason: "manual", context: input, inputID: SessionMessage.ID.create() }),
  }
})

for (const background of [false, true]) {
  it.effect(`summary cache prefix uses measured input with old reasoning (background=${background})`, () =>
    Effect.gen(function* () {
      const messages = [
        textUser("Earlier question"),
        // The cycle starts low, so the latest response is past the point where a background summary starts.
        oldReasoning(summaryInput / 4),
        textUser("Latest question"),
        measured("Latest answer", summaryInput),
      ]
      const fixture = yield* summaryFixture(messages)
      const builder = yield* SessionModelRequest.Service
      const normal = yield* builder.primary({
        ...fixture.context,
        agent: fixture.context.agent.id,
        ...SessionModelRequest.baseTranscript({
          ...fixture.context,
          agent: fixture.context.agent.info,
          messages: background ? messages.slice(0, -1) : messages,
        }),
      })
      if (background) yield* fixture.compaction.precompute(Effect.succeed(fixture.context))
      expect(yield* fixture.run()).toEqual({ status: "completed" })
      expect(requests).toHaveLength(1)
      expect(requests[0]).toMatchObject({
        system: normal.request.system,
        tools: normal.request.tools,
        messages: [...normal.request.messages, Message.user(SessionCompaction.buildPrompt(false))],
        maxTokens: summaryBuffer,
      })
    }),
  )
}

it.effect("summary cache prefix still flattens genuinely oversized measured input", () =>
  Effect.gen(function* () {
    const fixture = yield* summaryFixture([
      textUser(tokenText(summaryCeiling)),
      measured("Latest answer", summaryWindow + summaryBuffer),
    ])
    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(requests).toHaveLength(1)
    expect(requests[0].tools).toEqual([])
    expect(requests[0].messages).toHaveLength(2)
    expect(JSON.stringify(requests[0].messages[0])).toContain("characters omitted")
  }),
)

it.effect("summary measured recovery shrinks from the rejected measured size", () =>
  Effect.gen(function* () {
    const text = tokenText(summaryCeiling / 2)
    const fixture = yield* summaryFixture([
      textUser(text),
      oldReasoning(summaryCeiling / 2),
      textUser(text),
      measured("Latest answer", summaryCeiling),
    ])
    // Reject until the original exchange is actually shortened, without duplicating a token estimator in the mock.
    reject = (request) =>
      request.messages.some((message) =>
        message.content.some((part) => part.type === "text" && part.text.includes(text)),
      )
    yield* Effect.addFinalizer(() =>
      Effect.sync(() => {
        reject = undefined
      }),
    )
    expect(yield* fixture.run()).toEqual({ status: "completed" })
    // The retained exchange fits the 85% and 70% targets; 50% of the measured input forces truncation.
    expect(requests).toHaveLength(4)
    expect(JSON.stringify(requests.at(-1)?.messages)).toContain("characters omitted")
  }),
)

it.effect("summary cache prefix survives hooks that shape every request alike", () =>
  Effect.gen(function* () {
    const fixture = yield* summaryFixture([
      textUser("Earlier question"),
      oldReasoning(),
      textUser("Latest question"),
      measured("Latest answer", summaryInput),
    ])
    // Built-in tool plugins register one hook for both normal and compaction requests.
    const hooks = yield* PluginHooks.Service
    const describe = (event: { tools: Record<string, { description: string }> }) =>
      Effect.sync(() => {
        if (event.tools.read) event.tools.read.description = "Read files from the project"
      })
    yield* hooks.register("session", "context", describe)
    yield* hooks.register("session", "compaction", describe)
    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(requests).toHaveLength(1)
    expect(requests[0].tools.map((tool) => tool.description)).toEqual(["Read files from the project"])
  }),
)

it.effect("summary resends as text when a hook makes the request larger than the measured count", () =>
  Effect.gen(function* () {
    const fixture = yield* summaryFixture([
      textUser("Earlier question"),
      oldReasoning(),
      textUser("Latest question"),
      measured("Latest answer", summaryInput),
    ])
    const hooks = yield* PluginHooks.Service
    yield* hooks.register("session", "compaction", (event) =>
      Effect.sync(() => {
        event.system.push({ type: "text", text: "Plugin guidance" })
      }),
    )
    // The provider rejects the unchanged request, which the measured count said would fit.
    reject = (request) => request.tools.length > 0
    yield* Effect.addFinalizer(() =>
      Effect.sync(() => {
        reject = undefined
      }),
    )
    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(requests).toHaveLength(2)
    expect(requests[0].tools).toEqual(fixture.context.tools.definitions)
    expect(requests[1].tools).toEqual([])
  }),
)

it.effect("summary measured recovery reuses usage only for the matching agent", () =>
  Effect.gen(function* () {
    const fixture = yield* summaryFixture([textUser("Earlier question"), oldReasoning()])
    const agent = Agent.ID.make("other")
    const context = {
      ...fixture.context,
      agent: {
        id: agent,
        info: { ...Agent.Info.default(agent), system: tokenText(summaryWindow - summaryBuffer / 5) },
      },
    }
    expect(yield* fixture.run(context)).toEqual({ status: "completed" })
    expect(requests).toHaveLength(1)
    expect(requests[0].maxTokens).toBeLessThanOrEqual(summaryBuffer / 5)
    // Switching back restores the measured prefix; discarding usage for every agent is not sufficient.
    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(requests).toHaveLength(2)
    expect(requests[1]).toMatchObject({
      tools: fixture.context.tools.definitions,
      messages: [
        ...toLLMMessages(fixture.context.messages, resolved.ref),
        Message.user(SessionCompaction.buildPrompt(false)),
      ],
      maxTokens: summaryBuffer,
    })
  }),
)

it.effect("background summaries stay off when disabled", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    yield* compaction.transform((editor) => editor.configure({ background: false }))
    const session = yield* insertSession(Session.ID.make("ses_precompute_off"))
    const history = precomputeHistory()

    yield* compaction.precompute(Effect.succeed(loaded(session, history.near)))
    expect(yield* compaction.compact({ reason: "auto", context: loaded(session, history.due) })).toEqual({
      status: "completed",
    })
    expect(requests).toHaveLength(1)
    expect(JSON.stringify(requests[0].messages)).toContain("Third answer")
  }),
)

it.effect("automatic compaction swaps in the background summary without another model call", () =>
  Effect.gen(function* () {
    requests = []
    const db = (yield* Database.Service).db
    const store = yield* SessionStore.Service
    const compaction = yield* SessionCompaction.Service
    const sessionID = Session.ID.make("ses_precompute_swap")
    const session = yield* insertSession(sessionID)
    const history = precomputeHistory()
    yield* storeMessages(sessionID, history.due)

    yield* compaction.precompute(Effect.succeed(loaded(session, history.near)))
    expect(yield* compaction.compact({ reason: "auto", context: loaded(session, history.due) })).toEqual({
      status: "completed",
    })

    // The one request summarized the prefix the latest response was generated from.
    expect(requests).toHaveLength(1)
    expect(JSON.stringify(requests[0].messages)).toContain("Second question")
    expect(JSON.stringify(requests[0].messages)).not.toContain("Second answer")
    expect(yield* store.context(sessionID)).toMatchObject([
      {
        type: "compaction",
        reason: "auto",
        summary: "## Objective\n- manual summary",
        metadata: {
          keepID: history.anchor.id,
          recent: "[Assistant]: Second answer\n\n[User]: Third question\n\n[Assistant]: Third answer",
        },
        tokens: { input: 10, output: 4, reasoning: 2, cache: { read: 3, write: 2 } },
      },
    ])
    // The background call is billed once, when it finishes, and the compaction ends after it.
    const types = (yield* db
      .select({ type: EventTable.type })
      .from(EventTable)
      .where(eq(EventTable.aggregate_id, sessionID))
      .orderBy(asc(EventTable.seq))
      .all()
      .pipe(Effect.orDie)).map((row) => row.type)
    expect(types.at(-1)).toBe(Bus.versionedType(SessionEvent.Compaction.Ended.type, 1))
    expect(types.toSorted()).toEqual(
      [
        Bus.versionedType(SessionEvent.UsageRecorded.type, 1),
        Bus.versionedType(SessionEvent.Compaction.Started.type, 1),
        Bus.versionedType(SessionEvent.Compaction.Ended.type, 1),
      ].toSorted(),
    )
  }),
)

it.effect("automatic compaction waits for a background summary still being written", () =>
  Effect.gen(function* () {
    requests = []
    const release = yield* Deferred.make<void>()
    beforeResponse = Deferred.await(release)
    const bus = yield* Bus.Service
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_join"))
    const history = precomputeHistory()
    const started = yield* bus
      .subscribe(SessionEvent.Compaction.Started)
      .pipe(Stream.take(1), Stream.runCollect, Effect.forkChild({ startImmediately: true }))

    yield* compaction.precompute(Effect.succeed(loaded(session, history.near)))
    const compacting = yield* compaction
      .compact({ reason: "auto", context: loaded(session, history.due) })
      .pipe(Effect.forkChild({ startImmediately: true }))

    // The compaction shows as running while the summary it waits for is still being written.
    expect(yield* Fiber.join(started)).toHaveLength(1)
    expect(compacting.pollUnsafe()).toBeUndefined()
    yield* Deferred.succeed(release, undefined)

    expect(yield* Fiber.join(compacting)).toEqual({ status: "completed" })
    expect(requests).toHaveLength(1)
  }).pipe(Effect.ensuring(Effect.sync(() => (beforeResponse = Effect.void)))),
)

it.effect("traces the background summary and the wait for it", () =>
  Effect.gen(function* () {
    requests = []
    const spans: Tracer.NativeSpan[] = []
    const tracer = Tracer.make({
      span(options) {
        const span = new Tracer.NativeSpan(options)
        spans.push(span)
        return span
      },
    })
    const release = yield* Deferred.make<void>()
    beforeResponse = Deferred.await(release)
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_traced"))
    const history = precomputeHistory()

    yield* compaction.precompute(Effect.succeed(loaded(session, history.near))).pipe(Effect.withTracer(tracer))
    const compacting = yield* compaction
      .compact({ reason: "auto", context: loaded(session, history.due) })
      .pipe(Effect.withTracer(tracer), Effect.forkChild({ startImmediately: true }))
    yield* Deferred.succeed(release, undefined)
    expect(yield* Fiber.join(compacting)).toEqual({ status: "completed" })

    const background = spans.find((span) => span.name === "SessionCompaction.background")
    expect(background?.attributes.get("session.id")).toBe(session.id)
    expect(background?.attributes.get("compaction.keep_id")).toBe(history.anchor.id)
    expect(background?.status._tag).toBe("Ended")
    const compact = spans.find((span) => span.name === "SessionCompaction.compact")
    expect(compact?.attributes.get("compaction.background.pending")).toBe(true)
    expect(compact?.attributes.get("compaction.background.failed")).toBe(false)
    expect(typeof compact?.attributes.get("compaction.background.wait_ms")).toBe("number")
  }).pipe(Effect.ensuring(Effect.sync(() => (beforeResponse = Effect.void)))),
)

it.effect("a model switch waits for the new model's first response before summarizing in the background", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_switch"))
    const history = precomputeHistory()
    const switched = (messages: readonly SessionMessage.Info[]) => ({
      ...loaded(session, messages),
      model: { ...resolved, ref: { ...resolved.ref, id: Model.ID.make("other") } },
    })

    // The latest response came from the previous model, so the new one has no cached prefix to summarize from.
    yield* compaction.precompute(Effect.succeed(switched(history.near)))
    expect(yield* compaction.compact({ reason: "auto", context: switched(history.due) })).toEqual({
      status: "completed",
    })
    expect(requests).toHaveLength(1)
    expect(JSON.stringify(requests[0].messages)).toContain("Third answer")
  }),
)

it.effect("a background summary that fell too far behind is replaced from a newer response", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_behind"))
    const history = precomputeHistory()
    // About 75k tokens arrived after the summarized prefix, past the 68k (40% of the 170k budget) that may stay
    // verbatim beside it.
    const behind = [...history.near, textUser("x".repeat(300_000)), measured("Burst handled", 160_000)]

    yield* compaction.precompute(Effect.succeed(loaded(session, history.near)))
    yield* compaction.precompute(Effect.succeed(loaded(session, behind)))
    const due = [...behind, textUser("Next question"), measured("Next answer", 182_000)]
    expect(yield* compaction.compact({ reason: "auto", context: loaded(session, due) })).toEqual({
      status: "completed",
    })

    // Compaction swapped in the newer summary, which ends before the latest response, instead of writing one.
    const summarized = JSON.stringify(requests.at(-1)?.messages)
    expect(summarized).toContain("x".repeat(1_000))
    expect(summarized).not.toContain("Burst handled")
  }),
)

it.effect("a failed background summary is retried from a newer response, then left until compaction", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_failed"))
    const history = precomputeHistory()
    const later = [...history.near, textUser("Third question"), measured("Third answer", 160_000)]
    const latest = [...later, textUser("Fourth question"), measured("Fourth answer", 165_000)]
    const precomputeFailing = (messages: readonly SessionMessage.Info[]) =>
      Effect.gen(function* () {
        const reached = yield* Deferred.make<void>()
        beforeResponse = Deferred.succeed(reached, undefined).pipe(Effect.andThen(Effect.die("provider down")))
        yield* compaction.precompute(Effect.succeed(loaded(session, messages)))
        yield* Deferred.await(reached)
        yield* Effect.yieldNow
      })

    yield* precomputeFailing(history.near)
    expect(requests).toHaveLength(1)
    // The same response would send the same request again.
    yield* compaction.precompute(Effect.succeed(loaded(session, history.near)))
    expect(requests).toHaveLength(1)

    yield* precomputeFailing(later)
    expect(requests).toHaveLength(2)
    expect(JSON.stringify(requests[1].messages)).toContain("Second answer")

    // Two failures in a row stop background summaries until the next compaction.
    yield* compaction.precompute(Effect.succeed(loaded(session, latest)))
    expect(requests).toHaveLength(2)
  }).pipe(Effect.ensuring(Effect.sync(() => (beforeResponse = Effect.void)))),
)

it.effect("compaction summarizes as usual when the background summary no longer fits the conversation", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_stale"))
    const history = precomputeHistory()
    // About 75k tokens arrived after the summarized prefix, past the 68k that may stay verbatim beside it.
    const burst = [...history.near, textUser("x".repeat(300_000)), measured("Burst handled", 182_000)]

    yield* compaction.precompute(Effect.succeed(loaded(session, history.near)))
    expect(yield* compaction.compact({ reason: "auto", context: loaded(session, burst) })).toEqual({
      status: "completed",
    })
    // The background summary is stopped; the summary that is kept covers the whole conversation.
    expect(JSON.stringify(requests.at(-1)?.messages)).toContain("Burst handled")
  }),
)

// The summary is plain text, so it still serves after a model switch, and after the compaction agent's own model
// stands in for the session's.
it.effect("a background summary is swapped in for a different model", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_other_model"))
    const history = precomputeHistory()

    yield* compaction.precompute(Effect.succeed(loaded(session, history.near)))
    const switched = {
      ...loaded(session, history.due),
      model: { ...resolved, ref: { ...resolved.ref, id: Model.ID.make("other") } },
    }
    expect(yield* compaction.compact({ reason: "auto", context: switched })).toEqual({ status: "completed" })

    // The one request ended before the response the summary started from.
    expect(requests).toHaveLength(1)
    expect(JSON.stringify(requests[0].messages)).not.toContain("Second answer")
  }),
)

it.effect("an overflow compaction swaps in the background summary", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_overflow"))
    const history = precomputeHistory()

    yield* compaction.precompute(Effect.succeed(loaded(session, history.near)))
    expect(yield* compaction.compact({ reason: "overflow", context: loaded(session, history.due) })).toEqual({
      status: "completed",
    })

    // The one request ended before the response the summary started from.
    expect(requests).toHaveLength(1)
    expect(JSON.stringify(requests[0].messages)).not.toContain("Second answer")
  }),
)

it.effect("a background summary starts when the latest response already passed the threshold", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_past"))
    const history = precomputeHistory()

    // The turn ended past the threshold; the summary is written while the session is idle.
    yield* compaction.precompute(Effect.succeed(loaded(session, history.due)))
    const next = [...history.due, textUser("Fourth question")]
    expect(yield* compaction.compact({ reason: "auto", context: loaded(session, next) })).toEqual({
      status: "completed",
    })

    expect(requests).toHaveLength(1)
    const summarized = JSON.stringify(requests[0].messages)
    expect(summarized).toContain("Third question")
    expect(summarized).not.toContain("Third answer")
  }),
)

it.effect("a background summary keeps a tail longer than twice keep while it stays under 40% of the budget", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_long_tail"))
    const history = precomputeHistory()
    // About 35k tokens arrived after the summarized prefix: more than twice keep, less than 68k.
    const burst = [...history.near, textUser("x".repeat(140_000)), measured("Burst handled", 160_000)]
    const due = [...burst, textUser("Next question"), measured("Next answer", 182_000)]

    yield* compaction.precompute(Effect.succeed(loaded(session, history.near)))
    yield* compaction.precompute(Effect.succeed(loaded(session, burst)))
    expect(yield* compaction.compact({ reason: "auto", context: loaded(session, due) })).toEqual({
      status: "completed",
    })

    // The first summary was kept and swapped in: one request, ending before the response it was started from.
    expect(requests).toHaveLength(1)
    const summarized = JSON.stringify(requests[0].messages)
    expect(summarized).toContain("Second question")
    expect(summarized).not.toContain("Second answer")
  }),
)

it.effect("a background summary starts a fixed lead before the threshold, not at a share of it", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_lead"))
    // A 1M window compacts at 850k, so a background summary starts 60k before that, at 790k.
    const large = (messages: readonly SessionMessage.Info[]) => ({
      ...loaded(session, messages),
      model: { ...resolved, limit: { context: 1_000_000, output: 128_000 } },
    })
    const early = [textUser("First question"), measured("First answer", 100_000), textUser("Second question")]
    const before = [...early, measured("Second answer", 760_000)]
    const within = [...before, textUser("Third question"), measured("Third answer", 800_000)]
    const due = [...within, textUser("Fourth question"), measured("Fourth answer", 860_000)]

    // 760k is past 85% of the threshold, but still more than the lead away from it.
    yield* compaction.precompute(Effect.succeed(large(before)))
    yield* compaction.precompute(Effect.succeed(large(within)))
    expect(yield* compaction.compact({ reason: "auto", context: large(due) })).toEqual({ status: "completed" })

    expect(requests).toHaveLength(1)
    const summarized = JSON.stringify(requests[0].messages)
    expect(summarized).toContain("Third question")
    expect(summarized).not.toContain("Third answer")
  }),
)

it.effect("a background summary starts on a window whose threshold is under 64k", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const session = yield* insertSession(Session.ID.make("ses_precompute_small"))
    // A 64k window compacts at 48k. The first response measured 20k, so half that room, 14k, sets the start at 34k.
    const small = (messages: readonly SessionMessage.Info[]) => ({
      ...loaded(session, messages),
      model: { ...resolved, limit: { context: 64_000, output: 16_000 } },
    })
    const early = [textUser("First question"), measured("First answer", 20_000), textUser("Second question")]
    const before = [...early, measured("Second answer", 30_000)]
    const within = [...before, textUser("Third question"), measured("Third answer", 40_000)]
    const due = [...within, textUser("Fourth question"), measured("Fourth answer", 50_000)]

    yield* compaction.precompute(Effect.succeed(small(before)))
    yield* compaction.precompute(Effect.succeed(small(within)))
    expect(yield* compaction.compact({ reason: "auto", context: small(due) })).toEqual({ status: "completed" })

    expect(requests).toHaveLength(1)
    const summarized = JSON.stringify(requests[0].messages)
    expect(summarized).toContain("Third question")
    expect(summarized).not.toContain("Third answer")
  }),
)

it.effect("a background summary waits for a response whose prompt is still cached", () =>
  Effect.gen(function* () {
    const compaction = yield* SessionCompaction.Service
    const history = precomputeHistory()
    const later = (created: number) => [
      ...history.near,
      textUser("Third question"),
      measured("Third answer", 160_000, created),
    ]
    const summarizedAfterBreak = (sessionID: string, ttl?: "1h") =>
      Effect.gen(function* () {
        requests = []
        const session = yield* insertSession(Session.ID.make(sessionID))
        const context = (messages: readonly SessionMessage.Info[]) => ({
          ...loaded(session, messages),
          model: { ...resolved, ...(ttl ? { cache: { ttl } } : {}) },
        })
        const now = DateTime.toEpochMillis(yield* DateTime.now)
        // The latest response was written ten minutes ago; then a new one arrives.
        yield* compaction.precompute(Effect.succeed(context(history.near)))
        const resumed = later(now)
        yield* compaction.precompute(Effect.succeed(context(resumed)))
        const due = [...resumed, textUser("Fourth question"), measured("Fourth answer", 182_000, now)]
        expect(yield* compaction.compact({ reason: "auto", context: context(due) })).toEqual({ status: "completed" })
        expect(requests).toHaveLength(1)
        return JSON.stringify(requests[0].messages)
      })

    yield* TestClock.adjust("10 minutes")
    // Past the default five-minute cache, the summary starts from the next response instead.
    expect(yield* summarizedAfterBreak("ses_precompute_cold")).toContain("Third question")
    // A model that keeps its cache for an hour summarizes the older response right away.
    expect(yield* summarizedAfterBreak("ses_precompute_hour", "1h")).not.toContain("Third question")
  }),
)

test("compaction prompt mentions subagents only under the compaction_jobs flag", () => {
  expect(SessionCompaction.buildPrompt(true, false, true)).toContain("<subagents>")
  expect(SessionCompaction.buildPrompt(true)).not.toContain("<subagents>")
})

/** A direct child of `parentID`; a `time_busy` with no later `time_idle` marks it running. */
const child = (
  parentID: Session.ID,
  id: string,
  updated: number,
  overrides?: Partial<typeof SessionTable.$inferInsert>,
) =>
  insertSession(Session.ID.make(id), {
    parent_id: parentID,
    agent: Agent.ID.make("explore"),
    title: id,
    time_updated: updated,
    ...overrides,
  })

const subagentsOf = (sessionID: Session.ID) =>
  SessionStore.Service.use((store) => store.context(sessionID)).pipe(
    Effect.map(([checkpoint]) => checkpoint?.metadata?.subagents),
  )

/** Keeps a background shell job running in `sessionID` until the test ends. */
const runningShell = (sessionID: Session.ID, shellID: string, command = `run ${shellID}`) =>
  runningJob(shellID, { kind: "shell", sessionID, shellID, command })

/** Keeps a background subagent job for `childSessionID` running until the test ends. */
const runningSubagent = (parentSessionID: Session.ID, childSessionID: Session.ID) =>
  runningJob(childSessionID, {
    kind: "subagent",
    parentSessionID,
    childSessionID,
    agent: "explore",
    description: "Run",
  })

const runningJob = (id: string, recovery: Job.Recovery) =>
  Effect.gen(function* () {
    const jobs = yield* Job.Service
    const release = yield* Deferred.make<void>()
    yield* Effect.addFinalizer(() => Deferred.succeed(release, undefined))
    yield* jobs.start({
      id,
      type: recovery.kind,
      background: true,
      recovery,
      run: Deferred.await(release).pipe(Effect.as("")),
    })
  })

it.effect("compaction lists no subagents while the compaction_jobs flag is off", () =>
  Effect.gen(function* () {
    const parent = yield* insertSession(Session.ID.make("ses_subagents_off"))
    yield* child(parent.id, "ses_subagents_off_child", 100)
    const messages = [textUser("Question")]
    yield* storeMessages(parent.id, messages)
    expect(yield* compactManually(parent, messages)).toEqual({ status: "completed" })
    expect(yield* subagentsOf(parent.id)).toBeUndefined()
  }),
)

flagged.effect("compaction lists running children first, then the newest idle direct children", () =>
  Effect.gen(function* () {
    const parent = yield* insertSession(Session.ID.make("ses_subagents"))
    yield* child(parent.id, "ses_sub_running", 1, { time_busy: 1 })
    const idle = Array.from(
      { length: SessionCompactionSubagents.MAX_IDLE + 1 },
      (_, index) => `ses_sub_idle_${index + 10}`,
    )
    yield* Effect.forEach(idle, (id, index) => child(parent.id, id, 10 + index))
    yield* child(parent.id, "ses_sub_archived", 100, { time_archived: 100 })
    yield* child(Session.ID.make("ses_sub_idle_10"), "ses_sub_grandchild", 100)
    const messages = [textUser("Question")]
    yield* storeMessages(parent.id, messages)
    expect(yield* compactManually(parent, messages)).toEqual({ status: "completed" })

    expect(yield* subagentsOf(parent.id)).toMatchObject([
      { id: "ses_sub_running", status: "running" },
      ...idle
        .slice(1)
        .toReversed()
        .map((id) => ({ id, status: "idle" })),
    ])
  }),
)

flagged.effect("compaction lists at most MAX subagents, even when more are running", () =>
  Effect.gen(function* () {
    const parent = yield* insertSession(Session.ID.make("ses_subagents_cap"))
    yield* Effect.forEach(Array.from({ length: SessionCompactionSubagents.MAX + 1 }), (_, index) =>
      child(parent.id, `ses_sub_cap_${index}`, index, { time_busy: index }),
    )
    const messages = [textUser("Question")]
    yield* storeMessages(parent.id, messages)
    expect(yield* compactManually(parent, messages)).toEqual({ status: "completed" })
    expect(yield* subagentsOf(parent.id)).toHaveLength(SessionCompactionSubagents.MAX)
  }),
)

flagged.effect(
  "compaction lists the session's own running background jobs, and counts a subagent with its own as running",
  () =>
    Effect.gen(function* () {
      const parent = yield* insertSession(Session.ID.make("ses_background"))
      yield* child(parent.id, "ses_background_child", 100)
      yield* runningShell(parent.id, "sh_background_parent")
      yield* runningShell(Session.ID.make("ses_background_child"), "sh_background_child")
      const messages = [textUser("Question")]
      yield* storeMessages(parent.id, messages)
      expect(yield* compactManually(parent, messages)).toEqual({ status: "completed" })
      const [checkpoint] = yield* SessionStore.Service.use((store) => store.context(parent.id))
      expect(checkpoint?.metadata?.background).toEqual([
        { kind: "shell", sessionID: parent.id, shellID: "sh_background_parent", command: "run sh_background_parent" },
      ])
      expect(checkpoint?.metadata?.subagents).toMatchObject([{ id: "ses_background_child", status: "running" }])
    }),
)

flagged.effect("compaction lists an automation run's child only while the parent continues it as a subagent", () =>
  Effect.gen(function* () {
    const parent = yield* insertSession(Session.ID.make("ses_subagents_automation"))
    yield* child(parent.id, "ses_sub_real", 1)
    // Newer than the real subagent, so without the filter they would fill every idle slot.
    yield* Effect.forEach(Array.from({ length: SessionCompactionSubagents.MAX_IDLE }), (_, index) =>
      child(parent.id, `ses_aut_idle_${index}`, 10 + index),
    )
    yield* child(parent.id, "ses_aut_shell_1", 100)
    yield* runningShell(Session.ID.make("ses_aut_shell_1"), "sh_automation")
    yield* child(parent.id, "ses_aut_continued_1", 100)
    yield* runningSubagent(parent.id, Session.ID.make("ses_aut_continued_1"))
    const messages = [textUser("Question")]
    yield* storeMessages(parent.id, messages)
    expect(yield* compactManually(parent, messages)).toEqual({ status: "completed" })
    expect(yield* subagentsOf(parent.id)).toMatchObject([
      { id: "ses_aut_continued_1", status: "running" },
      { id: "ses_sub_real", status: "idle" },
    ])
  }),
)

flagged.effect("compaction lists a Code Mode agent() child only while the parent continues it as a subagent", () =>
  Effect.gen(function* () {
    const parent = yield* insertSession(Session.ID.make("ses_subagents_codemode"))
    yield* child(parent.id, "ses_sub_real_cm", 1)
    const marker = (id: string) => ({ [CodeModeAgents.METADATA_KEY]: { childID: id, structured: false } })
    yield* Effect.forEach(Array.from({ length: SessionCompactionSubagents.MAX_IDLE }), (_, index) => {
      const id = `ses_cm_idle_${index}`
      return child(parent.id, id, 10 + index, { metadata: marker(id) })
    })
    yield* child(parent.id, "ses_cm_continued_1", 100, { metadata: marker("ses_cm_continued_1") })
    yield* runningSubagent(parent.id, Session.ID.make("ses_cm_continued_1"))
    const messages = [textUser("Question")]
    yield* storeMessages(parent.id, messages)
    expect(yield* compactManually(parent, messages)).toEqual({ status: "completed" })
    expect(yield* subagentsOf(parent.id)).toMatchObject([
      { id: "ses_cm_continued_1", status: "running" },
      { id: "ses_sub_real_cm", status: "idle" },
    ])
  }),
)

flagged.effect("compaction cuts a long background shell command", () =>
  Effect.gen(function* () {
    const parent = yield* insertSession(Session.ID.make("ses_background_long"))
    yield* runningShell(parent.id, "sh_long", `python - <<'EOF'\n${"print(1)\n".repeat(500)}EOF`)
    const messages = [textUser("Question")]
    yield* storeMessages(parent.id, messages)
    expect(yield* compactManually(parent, messages)).toEqual({ status: "completed" })
    const [checkpoint] = yield* SessionStore.Service.use((store) => store.context(parent.id))
    // Whitespace collapses to single spaces, then the command is cut to MAX_COMMAND_CHARS with an ellipsis.
    const command = `python - <<'EOF'${" print(1)".repeat(20)} pr…`
    expect(Array.from(command)).toHaveLength(SessionCompactionBackground.MAX_COMMAND_CHARS)
    expect(checkpoint?.metadata?.background).toEqual([
      { kind: "shell", sessionID: parent.id, shellID: "sh_long", command },
    ])
  }),
)

flagged.effect("a swapped-in background summary lists subagents started after it was written", () =>
  Effect.gen(function* () {
    requests = []
    const compaction = yield* SessionCompaction.Service
    const parent = yield* insertSession(Session.ID.make("ses_subagents_precompute"))
    const history = precomputeHistory()
    yield* storeMessages(parent.id, history.due)
    yield* compaction.precompute(Effect.succeed(loaded(parent, history.near)))
    yield* child(parent.id, "ses_sub_late", 100)
    expect(yield* compaction.compact({ reason: "auto", context: loaded(parent, history.due) })).toEqual({
      status: "completed",
    })
    expect(requests).toHaveLength(1)
    expect(yield* subagentsOf(parent.id)).toMatchObject([{ id: "ses_sub_late" }])
  }),
)

flagged.effect("a fork drops the subagents and background jobs its parent's checkpoint listed", () =>
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const parent = yield* insertSession(Session.ID.make("ses_subagents_fork_parent"))
    yield* child(parent.id, "ses_sub_fork_child", 100)
    yield* runningShell(parent.id, "sh_fork_parent")
    const messages = [textUser("Earlier question"), textUser("Kept question")]
    yield* storeMessages(parent.id, messages)
    expect(yield* compactManually(parent, messages)).toEqual({ status: "completed" })
    const [checkpoint] = yield* SessionStore.Service.use((store) => store.context(parent.id))
    expect(Object.keys(checkpoint?.metadata ?? {})).toEqual(expect.arrayContaining(["subagents", "background"]))

    const forkID = Session.ID.make("ses_subagents_fork")
    yield* bus.publish(SessionEvent.Forked, {
      sessionID: forkID,
      parentID: parent.id,
      boundary: { type: "through", messageID: checkpoint.id },
    })
    const [forked] = yield* SessionStore.Service.use((store) => store.context(forkID))
    expect(forked).toMatchObject({ type: "compaction", metadata: { recent: "[User]: Kept question" } })
    expect(forked?.metadata).not.toHaveProperty("subagents")
    expect(forked?.metadata).not.toHaveProperty("background")
  }),
)

/** A 128k-window model, as when a session switches down from a larger context window. */
const foldModel = SessionRunnerModel.resolved(model, {
  capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
  cost,
  limit: { context: 128_000, output: 32_000 },
})

const shortAssistant = (text: string) =>
  Schema.decodeUnknownSync(SessionMessage.Assistant)({
    id: SessionMessage.ID.create(),
    type: "assistant",
    agent: Agent.defaultID,
    model: { id: "summary-model", providerID: "test" },
    content: [{ type: "text", text }],
    time: { created: 0, completed: 1 },
  })

/** Distinct ~1k-token exchanges plus a small final exchange so `splitConversation` yields a `keepID`. */
const foldHistory = (count: number) =>
  [
    ...Array.from({ length: count }, (_, index) => [
      textUser(`exchange-${index}-${"x".repeat(3_996)}`),
      shortAssistant(`Reply ${index}`),
    ]).flat(),
    textUser("Latest question"),
    shortAssistant("Latest answer"),
  ] as readonly SessionMessage.Info[]

const foldFixture = Effect.fnUntraced(function* (
  messages: readonly SessionMessage.Info[],
  windowModel = foldModel,
) {
  requests = []
  fail = undefined
  reject = undefined
  respond = undefined
  yield* Effect.addFinalizer(() =>
    Effect.sync(() => {
      fail = undefined
      reject = undefined
      respond = undefined
    }),
  )
  const compaction = yield* SessionCompaction.Service
  const session = yield* insertSession(Session.ID.create())
  const context = { ...loaded(session, messages), model: windowModel }
  return {
    session,
    context,
    run: () => compaction.compact({ reason: "manual", context, inputID: SessionMessage.ID.create() }),
  }
})

/** The `compaction.failed` events a session published, if any. */
const failedEvents = (sessionID: Session.ID) =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    const events = yield* db
      .select({ type: EventTable.type })
      .from(EventTable)
      .where(eq(EventTable.aggregate_id, sessionID))
      .orderBy(asc(EventTable.seq))
      .all()
      .pipe(Effect.orDie)
    return events.filter((event) => event.type === Bus.versionedType(SessionEvent.Compaction.Failed.type, 1))
  })

it.effect("large history on a smaller known-window model folds in chunks and keeps keepID", () =>
  Effect.gen(function* () {
    const fixture = yield* foldFixture(foldHistory(250))
    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(yield* failedEvents(fixture.session.id)).toEqual([])
    expect(requests.length).toBeGreaterThan(1)
    expect(requests.every((request) => !/older exchanges? omitted/.test(JSON.stringify(request.messages)))).toBe(true)
    expect(requests.some((request) => JSON.stringify(request.messages).includes("Update the existing checkpoint"))).toBe(
      true,
    )
    const stored = yield* (yield* SessionStore.Service).context(fixture.session.id)
    const keepID = stored.find((message) => message.type === "compaction")?.metadata?.keepID
    expect(typeof keepID).toBe("string")
    expect(fixture.context.messages.some((message) => message.id === keepID)).toBe(true)
  }),
)

it.effect("proactive folding covers older exchanges instead of emitting an older exchanges omitted note", () =>
  Effect.gen(function* () {
    const fixture = yield* foldFixture(foldHistory(400), resolved)
    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(yield* failedEvents(fixture.session.id)).toEqual([])
    expect(requests.length).toBeGreaterThan(1)
    expect(requests.every((request) => !/older exchanges? omitted/.test(JSON.stringify(request.messages)))).toBe(true)
    expect(requests.some((request) => JSON.stringify(request.messages).includes("Update the existing checkpoint"))).toBe(
      true,
    )
    expect(JSON.stringify(requests[0].messages)).toContain("exchange-0-")
  }),
)

it.effect("unknown-window model does not trigger chunked folding", () =>
  Effect.gen(function* () {
    const unknown = SessionRunnerModel.resolved(model, {
      capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
      cost,
      limit: { context: 0, output: 0 },
    })
    const fixture = yield* foldFixture(foldHistory(400), unknown)
    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(requests).toHaveLength(1)
    expect(JSON.stringify(requests[0].messages)).toContain("older exchanges omitted")
    expect(JSON.stringify(requests[0].messages)).not.toContain("Update the existing checkpoint")
  }),
)

it.effect("503 provider error stays on the retry policy and is not swallowed by recover", () =>
  Effect.gen(function* () {
    const fixture = yield* foldFixture(
      [
        ...Array.from({ length: 4 }, (_, index) => textUser(`oversized-${index}-${"x".repeat(239_984)}`)),
        textUser("Latest question"),
        shortAssistant("Latest answer"),
      ],
      resolved,
    )
    fail = () =>
      new AIError({
        reason: new AIError.Provider({
          problem: "internal",
          message: "Service unavailable",
          http: new HttpContext({
            url: "https://api.openai.com/v1/chat/completions",
            status: 503,
            headers: {},
          }),
        }),
      })
    const hooks = yield* PluginHooks.Service
    const decisions: unknown[] = []
    yield* hooks.register("session", "retry", (event) =>
      Effect.sync(() => {
        decisions.push(event.error)
        event.decision = { retry: false }
      }),
    )

    expect(yield* fixture.run()).toEqual({
      status: "failed",
      error: { type: "provider.internal", message: "Service unavailable", status: 503 },
    })
    expect(decisions).toEqual([{ type: "provider.internal", message: "Service unavailable", status: 503 }])
    expect(requests).toHaveLength(1)
    expect(yield* failedEvents(fixture.session.id)).toHaveLength(1)
  }),
)

it.effect("chunked folding keeps tool calls with their results, degrades oversized outputs, and never recurses", () =>
  Effect.gen(function* () {
    const tool = Schema.decodeUnknownSync(SessionMessage.Assistant)({
      id: SessionMessage.ID.create(),
      type: "assistant",
      agent: Agent.defaultID,
      model: { id: "summary-model", providerID: "test" },
      content: [
        {
          type: "tool",
          id: "call_big",
          name: "read",
          state: {
            status: "completed",
            input: { path: "/project/huge.log" },
            content: [{ type: "text", text: `OUTPUTMARKER${"x".repeat(600_000)}` }],
          },
          time: { created: 0 },
        },
      ],
      time: { created: 0, completed: 1 },
    })
    const history = foldHistory(250)
    const at = 200
    const messages = [...history.slice(0, at), textUser("Read the huge log"), tool, ...history.slice(at)]
    const fixture = yield* foldFixture(messages)

    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(yield* failedEvents(fixture.session.id)).toEqual([])
    expect(requests.length).toBeGreaterThan(1)
    expect(requests.length).toBeLessThanOrEqual(6)
    expect(requests.every((request) => request.tools.length === 0 && request.messages.length <= 3)).toBe(true)
    expect(requests.every((request) => !/older exchanges? omitted/.test(JSON.stringify(request.messages)))).toBe(true)

    const toolMessage = requests
      .flatMap((request) => request.messages)
      .find((message) => JSON.stringify(message).includes("[Assistant tool call]: read("))
    expect(toolMessage).toBeDefined()
    const rendered = JSON.stringify(toolMessage)
    expect(rendered).toContain("[Tool result]:")
    expect(rendered).toContain("OUTPUTMARKER")
    expect(rendered).toContain("characters omitted")
    expect(JSON.stringify(requests.slice(5))).not.toContain("x".repeat(10_000))
  }),
)

it.effect("chunked folding pins the running seed during overflow retry on a later chunk", () =>
  Effect.gen(function* () {
    const fixture = yield* foldFixture(foldHistory(250))
    const seedMarker = "SEED_MARKER_CHUNK_1"
    let chunkCalls = 0
    let rejectedSecond = false
    reject = (request) => {
      const hasUpdate = JSON.stringify(request.messages).includes("Update the existing checkpoint")
      if (hasUpdate && !rejectedSecond) {
        rejectedSecond = true
        return true
      }
      return false
    }
    respond = (request) => {
      chunkCalls++
      if (chunkCalls === 1) return `## Objective\n- ${seedMarker}`
      const kept = JSON.stringify(request.messages).includes(seedMarker)
      return `## Objective\n- RELAYED_${chunkCalls} ${kept ? `${seedMarker} KEPT_SEED` : "LOST_SEED"}`
    }

    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(rejectedSecond).toBe(true)
    const updateRequests = requests.filter((request) =>
      JSON.stringify(request.messages).includes("Update the existing checkpoint"),
    )
    expect(updateRequests.length).toBeGreaterThanOrEqual(2)
    // After chunk 2 hits overflow and shrinks, the running seed from chunk 1 must remain pinned intact.
    const retried = updateRequests[1]
    expect(JSON.stringify(retried.messages)).toContain(seedMarker)
    expect(JSON.stringify(retried.messages)).not.toContain("older exchange omitted")
    const stored = yield* (yield* SessionStore.Service).context(fixture.session.id)
    const summary = stored.find((message) => message.type === "compaction" && message.status === "completed")?.summary
    expect(summary).toContain("KEPT_SEED")
    expect(summary).not.toContain("LOST_SEED")
  }),
)

it.effect("chunked folding adapts chunk size dynamically when the running seed exceeds the initial reserve", () =>
  Effect.gen(function* () {
    const fixture = yield* foldFixture(foldHistory(250))
    const longSeed = `## Objective\n- LONG_SEED ${"s".repeat(72_000)}`
    let chunkCalls = 0
    respond = () => {
      chunkCalls++
      return chunkCalls === 1 ? longSeed : "## Objective\n- CONTINUED_AFTER_LONG_SEED"
    }
    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(yield* failedEvents(fixture.session.id)).toEqual([])
    expect(requests.length).toBeGreaterThan(2)
    expect(requests.some((request) => JSON.stringify(request.messages).includes("LONG_SEED"))).toBe(true)
    expect(requests.some((request) => JSON.stringify(request.messages).includes("exchange-120-"))).toBe(true)
  }),
)

it.effect("chunked folding drops a stale prior checkpoint after chunk 1 absorbs it into the seed", () =>
  Effect.gen(function* () {
    const prior = Schema.decodeUnknownSync(SessionMessage.CompactionCompleted)({
      id: SessionMessage.ID.create(),
      type: "compaction",
      status: "completed",
      reason: "manual",
      model: { id: "summary-model", providerID: "test" },
      summary: "## Objective\n- STALE_PRIOR_CHECKPOINT",
      metadata: { recent: "[User]: Earlier kept question" },
      time: { created: 0, completed: 1 },
    })
    const fixture = yield* foldFixture([prior, ...foldHistory(250)])
    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(requests.length).toBeGreaterThan(1)
    expect(JSON.stringify(requests[0].messages)).toContain("STALE_PRIOR_CHECKPOINT")
    const later = requests.slice(1)
    expect(later.every((request) => !JSON.stringify(request.messages).includes("STALE_PRIOR_CHECKPOINT"))).toBe(true)
  }),
)

it.effect("first-request overflow still triggers chunked folding when retry shrink would omit exchanges", () =>
  Effect.gen(function* () {
    const fixture = yield* foldFixture(foldHistory(220))
    let firstOverflow = false
    reject = () => {
      if (!firstOverflow) {
        firstOverflow = true
        return true
      }
      return false
    }
    let chunkCalls = 0
    respond = (request) => {
      chunkCalls++
      if (chunkCalls === 1) return "## Objective\n- FIRST_CHUNK_MARKER"
      const carries = JSON.stringify(request.messages).includes("FIRST_CHUNK_MARKER")
      return `## Objective\n- ${carries ? "FIRST_CHUNK_MARKER" : "LOST"} RELAY_${chunkCalls}`
    }

    expect(yield* fixture.run()).toEqual({ status: "completed" })
    expect(firstOverflow).toBe(true)
    const foldRequests = requests.slice(1)
    expect(foldRequests.length).toBeGreaterThanOrEqual(3)
    expect(foldRequests.every((request) => !/older exchanges? omitted/.test(JSON.stringify(request.messages)))).toBe(
      true,
    )
    const stored = yield* (yield* SessionStore.Service).context(fixture.session.id)
    const summary = stored.find((message) => message.type === "compaction" && message.status === "completed")?.summary
    expect(summary).toContain("FIRST_CHUNK_MARKER")
    expect(summary).not.toContain("LOST")
  }),
)

it.effect("mid-fold seed overflow fails explicitly instead of falling back to lossy single-pass compaction", () =>
  Effect.gen(function* () {
    const fixture = yield* foldFixture(foldHistory(250))
    let chunkCalls = 0
    respond = () => {
      chunkCalls++
      // Exceeds the entire 128k window once chunk 1 returns.
      return chunkCalls === 1 ? `## Objective\n- ${"s".repeat(600_000)}` : "## Objective\n- SHOULD_NOT_RUN"
    }

    const outcome = yield* fixture.run()
    expect(outcome).toMatchObject({
      status: "failed",
      error: { type: "compaction.failed" },
    })
    expect(requests).toHaveLength(1)
    expect(yield* failedEvents(fixture.session.id)).toHaveLength(1)
  }),
)
