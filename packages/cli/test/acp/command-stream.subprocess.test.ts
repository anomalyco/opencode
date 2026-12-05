import type { PromptResponse } from "@agentclientprotocol/sdk"
import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { createAcpFixture, expectOk, initialize, newSession } from "./subprocess"

const sessionUpdate = Schema.decodeUnknownSync(Schema.Struct({ update: Schema.Record(Schema.String, Schema.Unknown) }))

describe("acp slash-command streaming subprocess", () => {
  test("a slash command that spawns work streams its kickoff output", async () => {
    await using fixture = await createAcpFixture()
    const acp = fixture.spawn()
    await initialize(acp)
    const session = await newSession(acp, fixture.home)

    const response = expectOk(
      await acp.request<PromptResponse>("session/prompt", {
        sessionId: session.sessionId,
        prompt: [{ type: "text", text: "/goal keep the pool healthy" }],
      }),
    )
    expect(response.stopReason).toBe("end_turn")
    const message = await acp.waitForMessage(
      (message) => message.method === "session/update" && JSON.stringify(message.params).includes('"agent_message_chunk"'),
      "the goal kickoff agent_message_chunk",
    )
    const update = sessionUpdate(message.params).update
    expect(update).toMatchObject({ sessionUpdate: "agent_message_chunk", content: { type: "text" } })
    expect(JSON.stringify(update)).toContain("accepted")
  }, 60_000)

  test("a slash command that spawns no work ends the turn within the command idle timeout", async () => {
    await using fixture = await createAcpFixture()
    const acp = fixture.spawn()
    await initialize(acp)
    const session = await newSession(acp, fixture.home)

    const activated = expectOk(
      await acp.request<PromptResponse>("session/prompt", {
        sessionId: session.sessionId,
        prompt: [{ type: "text", text: "/goal keep the pool healthy" }],
      }),
    )
    expect(activated.stopReason).toBe("end_turn")

    const cleared = expectOk(
      await acp.request<PromptResponse>("session/prompt", {
        sessionId: session.sessionId,
        prompt: [{ type: "text", text: "/goal clear" }],
      }),
    )
    expect(cleared.stopReason).toBe("end_turn")
  }, 60_000)
})
