import { expect } from "bun:test"
import { ai, AI } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Credential } from "@opencode/core/credential"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { EventTable } from "@opencode/core/event/sql"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionHistory } from "@opencode/core/session/history"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionStep } from "@opencode/core/session/runner/step"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { Snapshot } from "@opencode/core/snapshot"
import { ToolOutput } from "@opencode/core/tool-output"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Cause, Effect, Exit, Layer } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { eq } from "drizzle-orm"
import { testEffect } from "./lib/effect"
import { languageModel } from "../../ai/test/lib/model"

const chunk = (delta: object, finish: string | null = null) => ({
  id: "chatcmpl-test",
  choices: [{ delta, finish_reason: finish }],
  usage: null,
})
const toolChunk = (id: string, name: string, args: string, index: number) =>
  chunk({ role: "assistant", tool_calls: [{ index, id, function: { name, arguments: args } }] })
const sse = (...chunks: ReadonlyArray<unknown>) =>
  `${chunks.map((value) => `data: ${JSON.stringify(value)}\n\n`).join("")}data: [DONE]\n\n`

// An OpenAI-compatible provider that repeats one tool call id at two stream indexes.
const duplicateToolId = sse(
  toolChunk("call_1", "write", '{"path":"a"}', 0),
  toolChunk("call_1", "write", '{"path":"b"}', 1),
  chunk({}, "tool_calls"),
)

const layers = (body: string) => {
  const http = Layer.succeed(
    HttpClient.HttpClient,
    HttpClient.make((request) =>
      Effect.succeed(
        HttpClientResponse.fromWeb(request, new Response(body, { headers: { "content-type": "text/event-stream" } })),
      ),
    ),
  )
  return Layer.merge(
    Layer.merge(
      AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, SessionProjector.node, ToolOutput.node]), [
        Bus.node.replace(Bus.configured({ persist: true })),
      ]),
      AI.layer.pipe(Layer.provide(http)),
    ),
    Layer.mock(Credential.Service, { markRejected: () => Effect.void }),
  )
}

const model = SessionRunnerModel.resolved(
  languageModel({
    id: "test-model",
    provider: "test",
    api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
  }),
  {
    capabilities: { tools: true, input: ["text"], output: ["text"] },
    limit: { context: 100_000, output: 1_000 },
    cost: [],
  },
)

const it = testEffect(layers(duplicateToolId))

it.effect("settles a step whose provider repeats a tool call id", () =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    const sessionID = Session.ID.create()
    const assistantMessageID = SessionMessage.ID.create()
    const steps = yield* SessionStep.make.pipe(
      Effect.provide(
        Layer.mock(Snapshot.Service)({
          capture: () => Effect.succeed(undefined),
          files: () => Effect.succeed([]),
        }),
      ),
    )
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
      .onConflictDoNothing()
      .run()
    yield* db
      .insert(SessionTable)
      .values({ id: sessionID, project_id: Project.ID.global, slug: "step", directory: "/project", version: "test" })
      .run()
    const result = yield* steps
      .attempt({
        isLocationClosed: () => false,
        sessionID,
        assistantMessageID,
        agent: Agent.defaultID,
        model,
        prepared: {
          retry: () => Effect.void,
          request: ai.request({ model: model.model, prompt: "Write two files" }),
          options: {},
          executeTool: () => Effect.succeed({ content: [{ type: "text", text: "ok" }] }),
        },
        retry: () => Effect.succeed({ retry: false }),
        recoverContinuation: true,
        recoverOverflow: Effect.succeed(false),
        recoverSignature: Effect.succeed(false),
      })
      .pipe(Effect.exit)

    const [message] = yield* SessionHistory.withParts(
      db,
      yield* db.select().from(SessionMessageTable).where(eq(SessionMessageTable.id, assistantMessageID)).all(),
    )
    const events = yield* db
      .select({ type: EventTable.type })
      .from(EventTable)
      .where(eq(EventTable.aggregate_id, sessionID))
      .all()
    const types = events.map((event) => event.type)
    const data = message?.data as
      | { finish?: string; error?: unknown; content?: ReadonlyArray<{ type: string; state?: { status: string } }> }
      | undefined
    // The provider stream may defect, but the step must record what happened before it leaves:
    // a closed assistant message, no tool left streaming, and a step failure event.
    expect(Exit.isFailure(result) && Cause.hasDies(result.cause)).toBe(true)
    expect(data?.error).toEqual({ type: "unknown", message: expect.stringContaining("Duplicate tool input") })
    expect(data?.finish).toBe("error")
    expect(data?.content).toMatchObject([{ type: "tool", id: "call_1", state: { status: "error" } }])
    expect(types).toContain("session.step.failed.1")
  }),
)
