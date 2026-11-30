import type { InitializeResponse, PromptResponse } from "@agentclientprotocol/sdk"
import { expect, test } from "bun:test"
import { Schema } from "effect"
import { createAcpFixture, expectOk, newSession, toolCallStream } from "./subprocess"

const modelRequest = Schema.decodeUnknownSync(Schema.Struct({ messages: Schema.Array(Schema.Unknown) }))
const sessionUpdate = Schema.decodeUnknownSync(Schema.Struct({ update: Schema.Record(Schema.String, Schema.Unknown) }))

const todos = [
  { content: "First", status: "pending" },
  { content: "Second", status: "in_progress" },
  { content: "Third", status: "completed" },
]

test("emits a plan update when todowrite succeeds and the client supports plans", async () => {
  await using fixture = await createAcpFixture({
    respond(request) {
      const last = JSON.stringify(modelRequest(request).messages.at(-1))
      if (last.includes("track the plan")) return toolCallStream("call_todo", "todowrite", { todos })
      return "done"
    },
  })
  // The todowrite tool is behind the opt-in todo flag.
  const acp = fixture.spawn({ OPENCODE_FLAGS: "todo,-full_codemode" })
  await acp
    .request<InitializeResponse>(
      "initialize",
      {
        protocolVersion: 1,
        clientCapabilities: { plan: {} },
        clientInfo: { name: "opencode-local-acp", version: "0.1.0" },
      },
      50_000,
    )
    .then(expectOk)
  const { sessionId } = await newSession(acp, fixture.home)
  const plan = acp.waitForMessage(
    (message) =>
      message.method === "session/update" && sessionUpdate(message.params).update.sessionUpdate === "plan_update",
    "the todowrite plan update",
  )
  const response = expectOk(
    await acp.request<PromptResponse>("session/prompt", {
      sessionId,
      prompt: [{ type: "text", text: "track the plan" }],
    }),
  )
  expect(response.stopReason).toBe("end_turn")
  expect((await plan).params).toMatchObject({
    sessionId,
    update: {
      sessionUpdate: "plan_update",
      plan: {
        type: "items",
        planId: sessionId,
        entries: [
          { content: "First", priority: "medium", status: "pending" },
          { content: "Second", priority: "medium", status: "in_progress" },
          { content: "Third", priority: "medium", status: "completed" },
        ],
      },
    },
  })
}, 60_000)
