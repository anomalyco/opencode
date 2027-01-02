import { expect, test } from "bun:test"
import { Cause, Deferred, Effect, Exit, Fiber, Schema } from "effect"
import { eq } from "drizzle-orm"
import { StreamEvent } from "@opencode/ai/effect"
import { Money } from "@opencode/schema/money"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { EventTable } from "@opencode/core/event/sql"
import { Event } from "@opencode/schema/event"
import { Agent } from "@opencode/core/agent"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { Session } from "@opencode/core/session"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { SessionHistory } from "@opencode/core/session/history"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath, RelativePath } from "@opencode/core/schema"
import { Snapshot } from "@opencode/core/snapshot"
import { createStreamEventPublisher } from "@opencode/core/session/runner/publish-stream-event"
import { HOSTED_JSON_RESULT_KEY } from "@opencode/core/session/runner/to-llm-message"
import { SessionUsage } from "@opencode/core/session/usage"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { it, testEffect } from "./lib/effect"
import { TestClock } from "effect/testing"

const sessionID = Session.ID.make("ses_tool_event_test")
const base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"

const capture = (
  metadataKey = "anthropic",
  options?: {
    readonly interruptProgress?: boolean
    readonly beforeTextDelta?: Effect.Effect<void>
    readonly pendingSnapshot?: Effect.Effect<Snapshot.ID | undefined>
  },
) => {
  const published: Array<{ readonly type: string; readonly data: unknown }> = []
  const bus: Pick<Bus.Interface, "publish"> = {
    publish: (definition, data) => {
      const publish = Effect.sync(() => {
        const event = { id: Event.ID.create(), type: definition.type, data } as Event.Payload<typeof definition>
        published.push({
          type: definition.durable ? Bus.versionedType(definition.type, definition.durable.version) : definition.type,
          data,
        })
        return event
      })
      if (definition.type === SessionEvent.Text.Delta.type && options?.beforeTextDelta)
        return options.beforeTextDelta.pipe(Effect.andThen(publish))
      return definition.type === SessionEvent.Tool.Progress.type && options?.interruptProgress
        ? publish.pipe(Effect.andThen(Effect.interrupt))
        : publish
    },
  }
  return {
    published,
    publisher: createStreamEventPublisher(bus, {
      sessionID,
      agent: Agent.ID.make("build"),
      model: {
        id: Model.ID.make("model"),
        providerID: Provider.ID.opencode,
      },
      metadataKey,
      pendingSnapshot: options?.pendingSnapshot,
      started: 0,
      assistantMessageID: SessionMessage.ID.create(),
    }),
  }
}

test("ignores a repeated tool input start before any input arrives", async () => {
  const { published, publisher } = capture()
  const start = StreamEvent.toolInputStart({ id: "call-repeat", name: "read" })
  await Effect.runPromise(publisher.publish(start))
  await Effect.runPromise(publisher.publish(start))
  await Effect.runPromise(
    publisher.publish(StreamEvent.toolInputDelta({ id: "call-repeat", name: "read", text: '{"path":"a"}' })),
  )
  await Effect.runPromise(publisher.publish(StreamEvent.toolInputEnd({ id: "call-repeat", name: "read" })))
  await Effect.runPromise(
    publisher.publish(StreamEvent.toolCall({ id: "call-repeat", name: "read", input: { path: "a" } })),
  )

  const types = published.map((event) => event.type)
  expect(types.filter((type) => type === "session.tool.input.started.1")).toHaveLength(1)
  expect(published.find((event) => event.type === "session.tool.input.ended.1")?.data).toMatchObject({
    text: '{"path":"a"}',
  })
  expect(published.find((event) => event.type === "session.tool.called.1")?.data).toMatchObject({
    input: { path: "a" },
  })
})

test("rejects a repeated tool input start after input arrives", async () => {
  const { publisher } = capture()
  const start = StreamEvent.toolInputStart({ id: "call-repeat", name: "read" })
  await Effect.runPromise(publisher.publish(start))
  await Effect.runPromise(
    publisher.publish(StreamEvent.toolInputDelta({ id: "call-repeat", name: "read", text: '{"path":"a"}' })),
  )

  const exit = await Effect.runPromiseExit(publisher.publish(start))
  expect(Exit.isFailure(exit) && Cause.hasDies(exit.cause)).toBe(true)
  if (!Exit.isFailure(exit)) return
  const defect = Cause.squash(exit.cause)
  expect(defect instanceof Error && defect.message).toBe("Duplicate tool input start: call-repeat")
})

const call = StreamEvent.toolCall({ id: "call-image", name: "read", input: { path: "pixel.png" } })
const hostedResult = StreamEvent.toolResult({
  id: "call-image",
  name: "read",
  result: {
    type: "content",
    value: [
      { type: "text", text: "Image read successfully" },
      { type: "file", uri: `data:image/png;base64,${base64}`, mime: "image/png", name: "pixel.png" },
    ],
  },
})

test("local tool success serializes media base64 once through canonical content", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(publisher.publish(call))
  await Effect.runPromise(
    publisher.toolExecution(call.id, call.name, {
      output: { type: "media", mime: "image/png" },
      content: [
        { type: "text", text: "Image read successfully" },
        { type: "file", uri: `data:image/png;base64,${base64}`, mime: "image/png", name: "pixel.png" },
      ],
    }),
  )

  const success = published.find((event) => event.type === "session.tool.success.2")
  expect(success).toBeDefined()
  const serialized = JSON.stringify(success)
  expect(serialized.split(base64)).toHaveLength(2)
  expect(success?.data).not.toHaveProperty("result")
  expect(success?.data).not.toHaveProperty("output")

  expect(success?.data).toMatchObject({
    content: [
      { type: "text", text: "Image read successfully" },
      { type: "file", uri: `data:image/png;base64,${base64}`, mime: "image/png" },
    ],
  })
})

test("provider-executed success derives content and retains provider result state", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(publisher.publish(StreamEvent.toolCall({ ...call, providerExecuted: true })))
  await Effect.runPromise(
    publisher.publish(
      StreamEvent.toolResult({
        ...hostedResult,
        providerExecuted: true,
        native: { anthropic: { result: { type: "content", value: [] } } },
      }),
    ),
  )
  const success = published.find((event) => event.type === "session.tool.success.2")
  expect(success?.data).not.toHaveProperty("result")
  expect(success?.data).toMatchObject({
    executed: true,
    content: [
      { type: "text", text: "Image read successfully" },
      { type: "file", uri: `data:image/png;base64,${base64}`, mime: "image/png" },
    ],
    native: { result: { type: "content" } },
  })
})

test("provider-executed JSON success encodes canonical JSON once and marks native for replay", async () => {
  const { published, publisher } = capture()
  const item = { type: "web_search_call", id: "ws_1", status: "completed", action: { type: "search", query: "Paris" } }
  await Effect.runPromise(
    publisher.publish(
      StreamEvent.toolCall({
        id: "ws_1",
        name: "web_search",
        input: item.action,
        providerExecuted: true,
        native: { anthropic: { itemId: "ws_1" } },
      }),
    ),
  )
  await Effect.runPromise(
    publisher.publish(
      StreamEvent.toolResult({
        id: "ws_1",
        name: "web_search",
        result: { type: "json", value: item },
        providerExecuted: true,
        native: { anthropic: { itemId: "ws_1" } },
      }),
    ),
  )
  const success = published.find((event) => event.type === "session.tool.success.2")
  expect(success?.data).toMatchObject({
    executed: true,
    content: [{ type: "text", text: JSON.stringify(item) }],
    native: { itemId: "ws_1", [HOSTED_JSON_RESULT_KEY]: true },
  })
  expect(JSON.stringify(success).split("web_search_call")).toHaveLength(2)

  // JSON string values must stay JSON-quoted so replay restores a string instead of failing to parse.
  await Effect.runPromise(
    publisher.publish(StreamEvent.toolCall({ id: "str_1", name: "clock", input: {}, providerExecuted: true })),
  )
  await Effect.runPromise(
    publisher.publish(
      StreamEvent.toolResult({
        id: "str_1",
        name: "clock",
        result: { type: "json", value: "2026-12-12T00:00:00Z" },
        providerExecuted: true,
      }),
    ),
  )
  const strSuccess = published.find(
    (event) => event.type === "session.tool.success.2" && (event.data as { id?: string }).id === "str_1",
  )
  expect(strSuccess?.data).toMatchObject({
    executed: true,
    content: [{ type: "text", text: '"2026-12-12T00:00:00Z"' }],
    native: { [HOSTED_JSON_RESULT_KEY]: true },
  })
})

testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, SessionProjector.node]), [
    Bus.node.replace(Bus.configured({ persist: true })),
  ]),
).effect("commits a hosted tool result when cancellation races with the aggregate lock", () =>
  Effect.gen(function* () {
    const database = yield* Database.Service
    const bus = yield* Bus.Service
    const held = yield* Deferred.make<void>()
    const release = yield* Deferred.make<void>()
    const queued = yield* Deferred.make<void>()
    const assistantMessageID = SessionMessage.ID.create()
    yield* database.db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
      .run()
    yield* database.db
      .insert(SessionTable)
      .values({ id: sessionID, project_id: Project.ID.global, slug: "publish", directory: "/project", version: "test" })
      .run()
    const publisher = createStreamEventPublisher(
      {
        publish: (definition, data, options) =>
          (definition.type === SessionEvent.Tool.Success.type ? Deferred.succeed(queued, undefined) : Effect.void).pipe(
            Effect.andThen(bus.publish(definition, data, options)),
          ),
      },
      {
        sessionID,
        assistantMessageID,
        agent: Agent.defaultID,
        model: { id: Model.ID.make("test-model"), providerID: Provider.ID.opencode },
        metadataKey: "openai",
        started: 0,
      },
    )
    yield* publisher.publish(StreamEvent.toolCall({ ...call, providerExecuted: true }))
    yield* Effect.acquireRelease(
      bus.listen((event) =>
        event.type === SessionEvent.Renamed.type
          ? Deferred.succeed(held, undefined).pipe(Effect.andThen(Deferred.await(release)))
          : Effect.void,
      ),
      (unsubscribe) => unsubscribe,
    )
    // Listener delivery holds the aggregate lock after this unrelated event commits.
    const holder = yield* bus
      .publish(SessionEvent.Renamed, { sessionID, title: "Hold publication" })
      .pipe(Effect.forkScoped({ startImmediately: true }))
    yield* Deferred.await(held)
    const publication = yield* publisher
      .publish(StreamEvent.toolResult({ ...hostedResult, providerExecuted: true }))
      .pipe(Effect.forkScoped({ startImmediately: true }))
    yield* Effect.addFinalizer(() => Deferred.succeed(release, undefined))
    yield* Deferred.await(queued)
    const cancellation = yield* Fiber.interrupt(publication).pipe(Effect.forkChild({ startImmediately: true }))
    yield* Effect.yieldNow

    expect(cancellation.pollUnsafe()).toBeUndefined()
    yield* Deferred.succeed(release, undefined)
    yield* Fiber.join(holder)
    yield* Fiber.join(cancellation)
    expect(Exit.hasInterrupts(yield* Fiber.await(publication))).toBe(true)
    expect(yield* publisher.failUnsettledTools({ type: "aborted", message: "Interrupted" })).toBe(false)

    const events = yield* database.db
      .select({ type: EventTable.type })
      .from(EventTable)
      .where(eq(EventTable.aggregate_id, sessionID))
      .all()
    expect(events.filter((event) => event.type === "session.tool.success.2")).toHaveLength(1)
    expect(events.some((event) => event.type === "session.tool.failed.2")).toBe(false)
    const [message] = yield* SessionHistory.withParts(
      database.db,
      yield* database.db.select().from(SessionMessageTable).where(eq(SessionMessageTable.id, assistantMessageID)).all(),
    )
    expect(message?.data).toMatchObject({
      content: [{ type: "tool", id: call.id, executed: true, state: { status: "completed" } }],
    })
  }),
)

test("interrupted progress metadata remains in the terminal failure snapshot", async () => {
  const { published, publisher } = capture("anthropic", { interruptProgress: true })
  await Effect.runPromise(publisher.publish(call))
  const exit = await Effect.runPromiseExit(publisher.progress(call.id, { phase: "visible" }))
  expect(Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)).toBe(true)
  await Effect.runPromise(publisher.failUnsettledTools({ type: "aborted", message: "interrupted" }))

  expect(published.find((event) => event.type === "session.tool.failed.2")?.data).toMatchObject({
    metadata: { phase: "visible" },
  })
})

test("interrupted subagent failures expose their existing child session to the model", async () => {
  const { published, publisher } = capture("anthropic", { interruptProgress: true })
  const subagent = StreamEvent.toolCall({
    id: "call-subagent",
    name: "subagent",
    input: { agent: "general", description: "Recover child", prompt: "Continue working" },
  })
  await Effect.runPromise(publisher.publish(subagent))
  await Effect.runPromiseExit(publisher.progress(subagent.id, { sessionID: "ses_existing_child", status: "running" }))
  await Effect.runPromise(publisher.failUnsettledTools({ type: "aborted", message: "Tool execution interrupted" }))

  expect(published.find((event) => event.type === "session.tool.failed.2")?.data).toMatchObject({
    error: { type: "aborted", message: "Tool execution interrupted (sessionID: ses_existing_child)" },
    metadata: { sessionID: "ses_existing_child", status: "running" },
  })
})

test("interrupted non-subagent failures do not expose their progress session IDs", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(publisher.publish(call))
  await Effect.runPromise(publisher.progress(call.id, { sessionID: "ses_private", status: "running" }))
  await Effect.runPromise(publisher.failUnsettledTools({ type: "aborted", message: "Tool execution interrupted" }))

  expect(published.find((event) => event.type === "session.tool.failed.2")?.data).toMatchObject({
    error: { type: "aborted", message: "Tool execution interrupted" },
    metadata: { sessionID: "ses_private", status: "running" },
  })
})

test("local failure metadata completes the progress snapshot", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(publisher.publish(call))
  await Effect.runPromise(publisher.progress(call.id, { phase: "running", provider: "old" }))
  await Effect.runPromise(
    publisher.failTool(call.id, { type: "tool.execution", message: "failed" }, { provider: "exa" }),
  )

  expect(published.find((event) => event.type === "session.tool.failed.2")?.data).toMatchObject({
    metadata: { phase: "running", provider: "exa" },
  })
})

test("failure and progress metadata are stored as JSON", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(publisher.publish(call))
  await Effect.runPromise(publisher.progress(call.id, { phase: "running", detail: undefined }))
  await Effect.runPromise(publisher.progress(call.id, { phase: "skipped", count: 1n }))
  await Effect.runPromise(
    publisher.failTool(call.id, { type: "tool.execution", message: "failed" }, { advisor: { question: undefined } }),
  )

  expect(
    published.filter((event) => event.type === SessionEvent.Tool.Progress.type).map((event) => event.data),
  ).toEqual([expect.objectContaining({ metadata: { phase: "running" } })])
  expect(published.find((event) => event.type === "session.tool.failed.2")?.data).toMatchObject({
    metadata: { phase: "running", advisor: {} },
  })
  expect(() => Schema.encodeUnknownSync(SessionEvent.Tool.Failed.data)(published.at(-1)?.data)).not.toThrow()
})

test("cyclic progress and error metadata cannot prevent a failed call from settling", async () => {
  const { published, publisher } = capture()
  const cycle: Record<string, unknown> = {}
  cycle.self = cycle
  await Effect.runPromise(publisher.publish(call))
  await Effect.runPromise(publisher.progress(call.id, cycle))
  await Effect.runPromise(publisher.failTool(call.id, { type: "tool.execution", message: "failed" }, cycle))
  expect(published.some((event) => event.type === SessionEvent.Tool.Progress.type)).toBe(false)
  expect(published.at(-1)?.type).toBe("session.tool.failed.2")
  expect(published.at(-1)?.data).not.toHaveProperty("metadata")
})

test("failure snapshot retains canonical progress above the default byte limit", async () => {
  const { published, publisher } = capture("anthropic", { interruptProgress: true })
  await Effect.runPromise(publisher.publish(call))
  const detail = "x".repeat(60 * 1024)
  await Effect.runPromiseExit(publisher.progress(call.id, { detail }))
  await Effect.runPromise(publisher.failUnsettledTools({ type: "aborted", message: "interrupted" }))

  expect(published.find((event) => event.type === "session.tool.failed.2")?.data).toMatchObject({
    metadata: { detail },
  })
})

test("failure before progress omits partial output fields", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(publisher.publish(call))
  await Effect.runPromise(publisher.failUnsettledTools({ type: "aborted", message: "interrupted" }))

  const failed = published.find((event) => event.type === "session.tool.failed.2")?.data
  expect(failed).not.toHaveProperty("content")
  expect(failed).not.toHaveProperty("metadata")
})

test("reasoning state from start, empty delta, and end is merged", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(
    publisher.publish(
      StreamEvent.reasoningStart({ id: "reasoning", native: { anthropic: { blockType: "thinking" } } }),
    ),
  )
  await Effect.runPromise(
    publisher.publish(
      StreamEvent.reasoningDelta({
        id: "reasoning",
        text: "",
        native: { anthropic: { signature: "signed" }, gateway: { traceID: "trace" } },
      }),
    ),
  )
  await Effect.runPromise(
    publisher.publish(StreamEvent.reasoningEnd({ id: "reasoning", native: { anthropic: { stopReason: "tool_use" } } })),
  )

  expect(published.find((event) => event.type === "session.reasoning.ended.1")?.data).toMatchObject({
    native: { blockType: "thinking", signature: "signed", stopReason: "tool_use" },
  })
})

for (const kind of ["text", "reasoning"] as const) {
  it.effect(`publishes the trailing ${kind} chunk while the provider is paused`, () =>
    Effect.gen(function* () {
      const { published, publisher } = capture()
      yield* publisher.publish(StreamEvent[kind === "text" ? "textStart" : "reasoningStart"]({ id: kind }))
      yield* publisher.publish(
        StreamEvent[kind === "text" ? "textDelta" : "reasoningDelta"]({ id: kind, text: "Running the comm" }),
      )
      yield* TestClock.adjust("100 millis")
      expect(
        published.filter((event) => event.type === `session.${kind}.delta`).map((event) => event.data),
      ).toMatchObject([{ delta: "Running the comm" }])

      yield* publisher.publish(
        StreamEvent[kind === "text" ? "textDelta" : "reasoningDelta"]({ id: kind, text: "and." }),
      )
      yield* TestClock.adjust("100 millis")
      expect(
        published.filter((event) => event.type === `session.${kind}.delta`).map((event) => event.data),
      ).toMatchObject([{ delta: "Running the comm" }, { delta: "and." }])
      expect(published.some((event) => event.type === `session.${kind}.ended.1`)).toBe(false)
      yield* publisher.flush()
    }),
  )
}

it.effect("batches text deltas and flushes pending text before the terminal event", () =>
  Effect.gen(function* () {
    const { published, publisher } = capture()
    yield* Effect.forEach(
      [
        StreamEvent.textStart({ id: "text" }),
        StreamEvent.textDelta({ id: "text", text: "one" }),
        StreamEvent.textDelta({ id: "text", text: " two" }),
        StreamEvent.textDelta({ id: "text", text: " three" }),
      ],
      publisher.publish,
      { discard: true },
    )

    // The leading chunk publishes without waiting for the interval; the rest batch behind it.
    expect(published.filter((event) => event.type === "session.text.delta").map((event) => event.data)).toMatchObject([
      { delta: "one" },
    ])
    yield* TestClock.adjust("99 millis")
    expect(published.filter((event) => event.type === "session.text.delta")).toHaveLength(1)
    yield* TestClock.adjust("1 millis")
    expect(published.filter((event) => event.type === "session.text.delta").map((event) => event.data)).toMatchObject([
      { delta: "one" },
      { delta: " two three" },
    ])

    yield* publisher.publish(StreamEvent.textDelta({ id: "text", text: " four" }))
    yield* publisher.publish(StreamEvent.textDelta({ id: "text", text: " five" }))
    yield* publisher.publish(StreamEvent.textEnd({ id: "text" }))
    expect(published.slice(-2).map((event) => event.type)).toEqual(["session.text.delta", "session.text.ended.1"])
    expect(published.at(-2)?.data).toMatchObject({ delta: " four five" })
    const count = published.length
    yield* TestClock.adjust("1 second")
    expect(published).toHaveLength(count)
  }),
)

it.effect("publishes batched deltas before the next block starts", () =>
  Effect.gen(function* () {
    const { published, publisher } = capture()
    const types = () =>
      published
        .map((event) => event.type)
        .filter((type) => type !== "session.step.started.1" && type !== "session.step.first-token.1")
    yield* Effect.forEach(
      [
        StreamEvent.reasoningStart({ id: "reasoning" }),
        StreamEvent.reasoningDelta({ id: "reasoning", text: "Plan the edits." }),
        StreamEvent.textStart({ id: "text" }),
        StreamEvent.textDelta({ id: "text", text: "Now the edits:" }),
        StreamEvent.toolInputStart({ id: "call", name: "edit" }),
      ],
      publisher.publish,
      { discard: true },
    )
    expect(types()).toEqual([
      "session.reasoning.started.1",
      "session.reasoning.delta",
      "session.text.started.1",
      "session.text.delta",
      "session.tool.input.started.1",
    ])
    // The first generated token is recorded once, before any of the blocks it belongs to.
    expect(published.filter((event) => event.type === "session.step.first-token.1")).toHaveLength(1)

    // Blocks stay open: later chunks still batch, and nothing is published twice.
    yield* publisher.publish(StreamEvent.textDelta({ id: "text", text: " more" }))
    yield* TestClock.adjust("1 second")
    yield* publisher.publish(StreamEvent.textEnd({ id: "text" }))
    expect(published.filter((event) => event.type === "session.text.delta").map((event) => event.data)).toMatchObject([
      { delta: "Now the edits:" },
      { delta: " more" },
    ])
    expect(published.find((event) => event.type === "session.text.ended.1")?.data).toMatchObject({
      text: "Now the edits: more",
    })
  }),
)

it.effect("retains new chunks and orders text-end behind an in-flight timer publication", () =>
  Effect.gen(function* () {
    const entered = yield* Deferred.make<void>()
    const release = yield* Deferred.make<void>()
    let deltas = 0
    const { published, publisher } = capture("anthropic", {
      // Let the leading chunk through, then hold the timer's publication.
      beforeTextDelta: Effect.suspend(() =>
        ++deltas === 1
          ? Effect.void
          : Deferred.succeed(entered, undefined).pipe(Effect.andThen(Deferred.await(release))),
      ),
    })
    yield* publisher.publish(StreamEvent.textStart({ id: "text" }))
    yield* publisher.publish(StreamEvent.textDelta({ id: "text", text: "co" }))
    yield* publisher.publish(StreamEvent.textDelta({ id: "text", text: "mm" }))
    yield* TestClock.adjust("100 millis")
    yield* Deferred.await(entered)
    yield* publisher.publish(StreamEvent.textDelta({ id: "text", text: "and." }))
    const ending = yield* publisher
      .publish(StreamEvent.textEnd({ id: "text" }))
      .pipe(Effect.forkChild({ startImmediately: true }))
    expect(published.some((event) => event.type === "session.text.ended.1")).toBe(false)
    yield* Deferred.succeed(release, undefined)
    yield* Fiber.join(ending)
    expect(published.slice(-4)).toMatchObject([
      { type: "session.text.delta", data: { delta: "co" } },
      { type: "session.text.delta", data: { delta: "mm" } },
      { type: "session.text.delta", data: { delta: "and." } },
      { type: "session.text.ended.1", data: { text: "command." } },
    ])
  }),
)

test("authoritative end values replace accumulated deltas in the durable ended events", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(
    Effect.forEach(
      [
        StreamEvent.textStart({ id: "text" }),
        StreamEvent.textDelta({ id: "text", text: "Hel" }),
        StreamEvent.textEnd({ id: "text", text: "Hello!" }),
        StreamEvent.reasoningStart({ id: "reasoning" }),
        StreamEvent.reasoningDelta({ id: "reasoning", text: "Thin" }),
        StreamEvent.reasoningEnd({ id: "reasoning", text: "Thinking done." }),
      ],
      publisher.publish,
      { discard: true },
    ),
  )

  expect(published.find((event) => event.type === "session.text.ended.1")?.data).toMatchObject({ text: "Hello!" })
  expect(published.find((event) => event.type === "session.reasoning.ended.1")?.data).toMatchObject({
    text: "Thinking done.",
  })
})

test("tool input deltas are accumulated without being published", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(
    Effect.forEach(
      [
        StreamEvent.toolInputStart({ id: "call", name: "read" }),
        StreamEvent.toolInputDelta({ id: "call", name: "read", text: '{"path":' }),
        StreamEvent.toolInputDelta({ id: "call", name: "read", text: '"file.txt"}' }),
        StreamEvent.toolInputEnd({ id: "call", name: "read" }),
      ],
      publisher.publish,
      { discard: true },
    ),
  )

  expect(published.some((event) => event.type === "session.tool.input.delta")).toBe(false)
  expect(published.find((event) => event.type === "session.tool.input.ended.1")?.data).toMatchObject({
    text: '{"path":"file.txt"}',
  })
})

test("flush publishes malformed tool input as text and still terminalizes the call", async () => {
  const { published, publisher } = capture()
  const raw = '{"path":'
  await Effect.runPromise(
    Effect.forEach(
      [
        StreamEvent.toolInputStart({ id: "call-leak", name: "read" }),
        StreamEvent.toolInputDelta({ id: "call-leak", name: "read", text: raw }),
        StreamEvent.toolInputEnd({ id: "call-leak", name: "read" }),
        StreamEvent.toolInputError({ id: "call-leak", name: "read", raw }),
      ],
      publisher.publish,
      { discard: true },
    ),
  )
  await Effect.runPromise(publisher.flush())

  // The raw input is published as a text part so the model sees its own prose.
  expect(published.find((event) => event.type === "session.text.ended.1")?.data).toMatchObject({ text: raw })
  // The call terminalizes as failed, so replay never sees a dangling streaming tool call.
  expect(published.find((event) => event.type === "session.tool.failed.2")?.data).toMatchObject({
    id: "call-leak",
    error: { type: "tool.input-json" },
  })
})

test("flush handles malformed tool input edge cases", async () => {
  // Empty raw input: still terminalizes, no text part published.
  const emptyCase = capture()
  await Effect.runPromise(
    Effect.forEach(
      [
        StreamEvent.toolInputStart({ id: "call-empty", name: "read" }),
        StreamEvent.toolInputError({ id: "call-empty", name: "read", raw: "" }),
      ],
      emptyCase.publisher.publish,
      { discard: true },
    ),
  )
  await Effect.runPromise(emptyCase.publisher.flush())
  expect(emptyCase.published.some((event) => event.type === "session.text.ended.1")).toBe(false)
  expect(emptyCase.published.find((event) => event.type === "session.tool.failed.2")?.data).toMatchObject({
    id: "call-empty",
  })

  // Large raw input: truncated to 2048 chars in the text part, full length in the error.
  const largeCase = capture()
  const largeRaw = "x".repeat(3000)
  await Effect.runPromise(
    Effect.forEach(
      [
        StreamEvent.toolInputStart({ id: "call-large", name: "read" }),
        StreamEvent.toolInputError({ id: "call-large", name: "read", raw: largeRaw }),
      ],
      largeCase.publisher.publish,
      { discard: true },
    ),
  )
  await Effect.runPromise(largeCase.publisher.flush())
  const largeText = largeCase.published.find((event) => event.type === "session.text.ended.1")?.data
  expect((largeText as { text: string }).text).toHaveLength(2048)
  expect(largeCase.published.find((event) => event.type === "session.tool.failed.2")?.data).toMatchObject({
    error: { message: expect.stringContaining("first 2048 of 3000 characters") },
  })

  // Multiple malformed tools: each gets its own text part and terminalization.
  const multiCase = capture()
  await Effect.runPromise(
    Effect.forEach(
      [
        StreamEvent.toolInputStart({ id: "call-a", name: "read" }),
        StreamEvent.toolInputError({ id: "call-a", name: "read", raw: '{"a":' }),
        StreamEvent.toolInputStart({ id: "call-b", name: "write" }),
        StreamEvent.toolInputError({ id: "call-b", name: "write", raw: '{"b":' }),
      ],
      multiCase.publisher.publish,
      { discard: true },
    ),
  )
  await Effect.runPromise(multiCase.publisher.flush())
  const textParts = multiCase.published.filter((event) => event.type === "session.text.ended.1")
  expect(textParts).toHaveLength(2)
  expect(textParts[0]?.data).toMatchObject({ text: '{"a":' })
  expect(textParts[1]?.data).toMatchObject({ text: '{"b":' })
  const failedCalls = multiCase.published.filter((event) => event.type === "session.tool.failed.2")
  expect(failedCalls).toHaveLength(2)
  expect(failedCalls.map((event) => (event.data as { id: string }).id)).toEqual(["call-a", "call-b"])

  // Double flush: idempotent, no duplicate events.
  const doubleCase = capture()
  await Effect.runPromise(
    Effect.forEach(
      [
        StreamEvent.toolInputStart({ id: "call-once", name: "read" }),
        StreamEvent.toolInputError({ id: "call-once", name: "read", raw: '{"x":' }),
      ],
      doubleCase.publisher.publish,
      { discard: true },
    ),
  )
  await Effect.runPromise(doubleCase.publisher.flush())
  const countAfterFirst = doubleCase.published.length
  await Effect.runPromise(doubleCase.publisher.flush())
  expect(doubleCase.published).toHaveLength(countAfterFirst)
})

test("provider-executed tool metadata is flattened using the route key", async () => {
  const { published, publisher } = capture("openai")
  await Effect.runPromise(
    publisher.publish(
      StreamEvent.toolCall({
        id: "hosted",
        name: "web_search",
        input: { query: "Effect" },
        providerExecuted: true,
        native: { openai: { itemId: "call" } },
      }),
    ),
  )
  await Effect.runPromise(
    publisher.publish(
      StreamEvent.toolResult({
        id: "hosted",
        name: "web_search",
        result: { type: "json", value: { found: true } },
        providerExecuted: true,
        native: { openai: { itemId: "result" } },
      }),
    ),
  )

  expect(published.find((event) => event.type === "session.tool.called.1")?.data).toMatchObject({
    native: { itemId: "call" },
  })
  expect(published.find((event) => event.type === "session.tool.success.2")?.data).toMatchObject({
    native: { itemId: "result" },
  })
})

test("binary failure emits no success event", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(publisher.publish(call))
  await Effect.runPromise(publisher.failTool(call.id, { type: "tool.execution", message: "Cannot read binary file" }))
  expect(published.some((event) => event.type === "session.tool.success.2")).toBe(false)
  expect(published.some((event) => event.type === "session.tool.failed.2")).toBe(true)
})

test("step start waits for the pending start snapshot", async () => {
  const snapshot = Effect.runSync(Deferred.make<Snapshot.ID | undefined>())
  const { published, publisher } = capture("anthropic", { pendingSnapshot: Deferred.await(snapshot) })
  const started = Effect.runFork(publisher.startAssistant())
  await Effect.runPromise(Effect.yieldNow)
  expect(published).toEqual([])

  Effect.runSync(Deferred.succeed(snapshot, Snapshot.ID.make("tree-start")))
  await Effect.runPromise(Fiber.join(started))
  expect(published.map((event) => [event.type, (event.data as { snapshot?: string }).snapshot])).toEqual([
    ["session.step.started.1", "tree-start"],
  ])
})

test("finish records settlement without publishing step ended", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(publisher.startAssistant())
  await Effect.runPromise(publisher.publish(StreamEvent.finish({ reason: "stop" })))

  expect(published.map((event) => event.type)).toEqual(["session.step.started.1"])
  expect(publisher.record().finish).toMatchObject({ finish: "stop" })
})

test("content-filter finish retains failure evidence until step closeout", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(publisher.startAssistant())
  await Effect.runPromise(
    publisher.publish(
      StreamEvent.finish({
        reason: "content-filter",
        raw: "refusal",
        native: {
          anthropic: {
            stopDetails: { type: "refusal", category: "safety", explanation: "Blocked" },
          },
        },
        usage: {
          nonCachedInputTokens: 8,
          outputTokens: 3,
          reasoningTokens: 1,
        },
      }),
    ),
  )

  expect(published.map((event) => event.type)).toEqual(["session.step.started.1"])
  const settlement = publisher.record().finish
  expect(settlement).toMatchObject({
    finish: "content-filter",
    rawFinish: "refusal",
    native: {
      stopDetails: { type: "refusal", category: "safety", explanation: "Blocked" },
    },
    usage: { nonCachedInputTokens: 8, outputTokens: 3, reasoningTokens: 1 },
  })
  if (!settlement) throw new Error("Expected content-filter settlement")
  await Effect.runPromise(
    publisher.publishStepFailure({
      cost: Money.USD.make(1.25),
      tokens: SessionUsage.tokens(settlement.usage),
      snapshot: Snapshot.ID.make("tree-end"),
      files: [RelativePath.make("src/changed.ts")],
    }),
  )
  expect(published.map((event) => event.type)).toEqual(["session.step.started.1", "session.step.failed.1"])
  expect(published.at(-1)?.data).toMatchObject({
    error: { type: "provider.content-filter", message: "Provider blocked the response" },
    finish: "content-filter",
    rawFinish: "refusal",
    native: {
      stopDetails: { type: "refusal", category: "safety", explanation: "Blocked" },
    },
    cost: 1.25,
    tokens: { input: 8, output: 2, reasoning: 1 },
    snapshot: "tree-end",
    files: ["src/changed.ts"],
  })
})

test("content-filter finish preserves partial streamed text and never ends the step successfully", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(
    Effect.forEach(
      [
        StreamEvent.textStart({ id: "text" }),
        StreamEvent.textDelta({ id: "text", text: "Partial" }),
        StreamEvent.finish({ reason: "content-filter" }),
      ],
      (event) => publisher.publish(event),
      { discard: true },
    ),
  )
  await Effect.runPromise(publisher.publishStepFailure())

  expect(published.some((event) => event.type === "session.step.ended.1")).toBe(false)
  expect(published.find((event) => event.type === "session.text.ended.1")?.data).toMatchObject({ text: "Partial" })
  expect(published.find((event) => event.type === "session.step.failed.1")?.data).toMatchObject({
    error: { type: "provider.content-filter" },
  })
})

test("content-filter failure explains the refusal when the provider gives a reason", async () => {
  const { published, publisher } = capture()
  await Effect.runPromise(publisher.startAssistant())
  await Effect.runPromise(
    publisher.publish(
      StreamEvent.finish({
        reason: "content-filter",
        raw: "refusal",
        detail: "This request was declined because it could enable cyber harm.",
      }),
    ),
  )
  await Effect.runPromise(publisher.publishStepFailure())

  expect(published.at(-1)?.data).toMatchObject({
    error: {
      type: "provider.content-filter",
      message: "Provider blocked the response: This request was declined because it could enable cyber harm.",
    },
  })
})
