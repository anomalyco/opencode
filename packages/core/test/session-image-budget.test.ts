import { expect } from "bun:test"
import { Media, Message, ToolResultPart } from "@opencode/ai/effect"
import { OpenAIChat } from "@opencode/ai/protocols"
import { Agent } from "@opencode/schema/agent"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionBlob } from "@opencode/core/session/blob"
import { SessionHistory } from "@opencode/core/session/history"
import { fromRow } from "@opencode/core/session/info"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelRequest } from "@opencode/core/session/model-request"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionImageBudgetTable, SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { DateTime, Effect, Schema } from "effect"
import { eq } from "drizzle-orm"
import { testEffect } from "./lib/effect"

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, SessionProjector.node, SessionModelRequest.node])),
)
const model = SessionRunnerModel.resolved(OpenAIChat.route.model({ id: "vision", provider: "test" }), {
  capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
  cost: [],
  limit: { context: 200_000, output: 32_000 },
})
const agent = Agent.Info.make(Agent.Info.default(Agent.ID.make("build")))
const time = { created: DateTime.makeUnsafe(0), completed: DateTime.makeUnsafe(1) }
const encode = Schema.encodeSync(SessionMessage.Info)
const payload = "a".repeat(9 * 1024 * 1024)
// Tool URIs can use non-canonical base64; forks that externalize blobs normalize whitespace and padding.
const toolPayload = payload.slice(0, -1) + "\n"
const file = { source: { type: "inline" as const }, mime: "image/png", data: payload }
const user = (id: string) =>
  SessionMessage.User.make({ id: SessionMessage.ID.make(id), type: "user", text: "", files: [file], time })
const tool = (id: string, call: string) =>
  SessionMessage.Assistant.make({
    id: SessionMessage.ID.make(id),
    type: "assistant",
    agent: agent.id,
    model: model.ref,
    finish: "tool-calls",
    time,
    content: [
      {
        type: "tool",
        id: call,
        name: "read",
        time,
        state: {
          status: "completed",
          input: {},
          content: [{ type: "file", mime: file.mime, uri: `data:${file.mime};name=shot.png;base64,${toolPayload}` }],
        },
      },
    ],
  })

const setup = Effect.fnUntraced(function* () {
  const db = (yield* Database.Service).db
  const requests = yield* SessionModelRequest.Service
  const bus = yield* Bus.Service
  const sessionID = SessionSchema.ID.make("ses_image_budget")
  yield* db
    .insert(ProjectTable)
    .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
    .run()
  yield* db
    .insert(SessionTable)
    .values({ id: sessionID, project_id: Project.ID.global, slug: "budget", directory: "/project", version: "test" })
    .run()
  const store = (messages: SessionMessage.Info[]) =>
    Effect.forEach(messages, (message, seq) => {
      const { id, type, ...data } = encode(message)
      return db
        .insert(SessionMessageTable)
        .values({ id: SessionMessage.ID.make(id), type, data, seq, session_id: sessionID, time_created: seq })
        .run()
    })
  const prepare = Effect.fnUntraced(function* (id = sessionID, selected = model) {
    const row = yield* db.select().from(SessionTable).where(eq(SessionTable.id, id)).get()
    const history = yield* SessionHistory.load(db, id, selected.ref)
    return yield* requests.primary({
      session: fromRow(row!),
      agent: agent.id,
      model: selected,
      ...SessionModelRequest.baseTranscript({
        agent,
        model: selected,
        initial: [],
        tools: { definitions: [], execute: () => Effect.die("unused") },
        messages: history,
      }),
    })
  })
  const fork = Effect.fnUntraced(function* (id: string, messageID: SessionMessage.ID) {
    const childID = SessionSchema.ID.make(id)
    yield* bus.publish(SessionEvent.Forked, {
      sessionID: childID,
      parentID: sessionID,
      boundary: { type: "through", messageID },
    })
    return childID
  })
  return { db, bus, sessionID, store, prepare, fork }
})

const removed = (messages: ReadonlyArray<Message>) =>
  JSON.stringify(messages).split("This image was removed").length - 1

it.effect("identical copies in one message are replaced together, but a new attachment remains visible", () =>
  Effect.gen(function* () {
    const fixture = yield* setup()
    yield* fixture.store([{ ...user("msg_duplicates"), files: [file, file, file] }])
    const first = (yield* fixture.prepare()).request.messages
    expect(removed(first)).toBe(3)
    expect((yield* fixture.prepare()).request.messages).toEqual(first)
    expect(yield* fixture.db.select().from(SessionImageBudgetTable).all()).toHaveLength(1)
    const { id, type, ...data } = encode(user("msg_new_attachment"))
    yield* fixture.db
      .insert(SessionMessageTable)
      .values({ id: SessionMessage.ID.make(id), type, data, seq: 1, session_id: fixture.sessionID, time_created: 1 })
      .run()
    const continued = (yield* fixture.prepare()).request.messages
    expect(removed(continued)).toBe(3)
    expect(continued.at(-1)?.content[0]?.type).toBe("media")
  }),
)

it.effect("tool images stay removed after a fork and undo; rereading the same bytes remains visible", () =>
  Effect.gen(function* () {
    const fixture = yield* setup()
    const messages = [tool("msg_tool_1", "call_0"), tool("msg_tool_2", "call_0"), tool("msg_tool_3", "call_0")]
    yield* fixture.store(messages)
    expect(removed((yield* fixture.prepare()).request.messages)).toBe(2)
    const childID = yield* fixture.fork("ses_tool_fork", messages[1]!.id)
    expect(removed((yield* fixture.prepare(childID)).request.messages)).toBe(2)

    yield* fixture.bus.publish(SessionEvent.RevertEvent.Committed, {
      sessionID: fixture.sessionID,
      to: messages[1]!.id,
    })
    const reread = tool("msg_reread", "call_0")
    const { id, type, ...data } = encode(reread)
    yield* fixture.db
      .insert(SessionMessageTable)
      .values({ id: SessionMessage.ID.make(id), type, data, seq: 10, session_id: fixture.sessionID, time_created: 10 })
      .run()
    const result = (yield* fixture.prepare()).request.messages
    expect(removed(result)).toBe(1)
    const last = result.at(-1)?.content[0]
    expect(last).toMatchObject({ type: "tool-result", result: { type: "content", value: [{ type: "file" }] } })
  }).pipe(Effect.provideService(SessionBlob.ForkMedia, true)),
)

it.effect("forks inherit only copied attachments and deleting a session releases its removals", () =>
  Effect.gen(function* () {
    const fixture = yield* setup()
    const messages = [user("msg_user_1"), user("msg_user_2"), user("msg_user_3")]
    yield* fixture.store(messages)
    expect(removed((yield* fixture.prepare()).request.messages)).toBe(2)
    const childID = yield* fixture.fork("ses_user_fork", messages[0]!.id)
    expect(removed((yield* fixture.prepare(childID)).request.messages)).toBe(1)
    expect(
      yield* fixture.db
        .select()
        .from(SessionImageBudgetTable)
        .where(eq(SessionImageBudgetTable.session_id, childID))
        .all(),
    ).toHaveLength(1)
    yield* fixture.db.delete(SessionTable).where(eq(SessionTable.id, childID)).run()
    expect(
      yield* fixture.db
        .select()
        .from(SessionImageBudgetTable)
        .where(eq(SessionImageBudgetTable.session_id, childID))
        .all(),
    ).toHaveLength(0)
  }).pipe(Effect.provideService(SessionBlob.ForkMedia, true)),
)

it.effect("native windows, model fallback, malformed windows and forks retain separate image epochs", () =>
  Effect.gen(function* () {
    const fixture = yield* setup()
    const originals = [user("msg_original_1"), user("msg_original_2"), user("msg_original_3")]
    yield* fixture.store(originals)
    expect(removed((yield* fixture.prepare()).request.messages)).toBe(2)
    const checkpoint = SessionMessage.CompactionCompleted.make({
      id: SessionMessage.ID.make("msg_checkpoint"),
      type: "compaction",
      status: "completed",
      reason: "manual",
      summary: "",
      model: model.ref,
      time,
      native: {
        messages: Schema.encodeSync(SessionHistory.NativeWindow)([
          ...Array.from({ length: 2 }, () =>
            Message.make({
              id: "duplicate",
              role: "tool",
              content: [
                ToolResultPart.make({
                  id: "native_call",
                  name: "read",
                  result: {
                    type: "content",
                    value: [{ type: "file", mime: file.mime, uri: `data:${file.mime};base64,${payload}` }],
                  },
                }),
              ],
            }),
          ),
          Message.user({ type: "media", media: Media.base64("aGVsbG8=", file.mime) }),
        ]),
      },
    })
    const { id, type, ...data } = encode(checkpoint)
    yield* fixture.db
      .insert(SessionMessageTable)
      .values({ id: SessionMessage.ID.make(id), type, data, seq: 10, session_id: fixture.sessionID, time_created: 10 })
      .run()
    expect(removed((yield* fixture.prepare()).request.messages)).toBe(0)
    const fresh = user("msg_post_checkpoint")
    const { id: freshID, type: freshType, ...freshData } = encode(fresh)
    yield* fixture.db
      .insert(SessionMessageTable)
      .values({
        id: SessionMessage.ID.make(freshID),
        type: freshType,
        data: freshData,
        seq: 11,
        session_id: fixture.sessionID,
        time_created: 11,
      })
      .run()
    const native = (yield* fixture.prepare()).request.messages
    expect(removed(native)).toBe(2)
    const childID = yield* fixture.fork("ses_native_fork", fresh.id)
    expect(removed((yield* fixture.prepare(childID)).request.messages)).toBe(2)
    const alternate = SessionRunnerModel.resolved(OpenAIChat.route.model({ id: "other", provider: "test" }), {
      capabilities: model.capabilities,
      cost: [],
      limit: model.limit,
    })
    expect(removed((yield* fixture.prepare(fixture.sessionID, alternate)).request.messages)).toBe(2)
    expect(removed((yield* fixture.prepare(childID, alternate)).request.messages)).toBe(2)
    expect((yield* fixture.prepare()).request.messages).toEqual(native)

    yield* fixture.db
      .update(SessionMessageTable)
      .set({ data: { ...data, native: { messages: "invalid" } } })
      .where(eq(SessionMessageTable.id, checkpoint.id))
      .run()
    expect(removed((yield* fixture.prepare()).request.messages)).toBe(2)
  }),
)
