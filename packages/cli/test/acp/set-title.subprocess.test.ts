import type { ListSessionsResponse, PromptResponse } from "@agentclientprotocol/sdk"
import { expect, test } from "bun:test"
import { createAcpFixture, expectOk, initialize, newSession } from "./subprocess"

test("renames a stored session through session/set_title", async () => {
  await using fixture = await createAcpFixture()
  const acp = fixture.spawn()
  await initialize(acp)
  const { sessionId } = await newSession(acp, fixture.home)

  // The prompt keeps the session past close. The rename then happens detached, so its echo cannot
  // race the response in the parity transcripts; the attached case is covered by the wire tests.
  const prompt = expectOk(
    await acp.request<PromptResponse>("session/prompt", { sessionId, prompt: [{ type: "text", text: "hello" }] }),
  )
  expect(prompt.stopReason).toBe("end_turn")
  expectOk(await acp.request("session/close", { sessionId }))

  const renamed = expectOk(
    await acp.request<{ title: string }>("session/set_title", { sessionId, title: "  Fix the login bug  " }),
  )
  expect(renamed).toEqual({ title: "Fix the login bug" })
  const list = expectOk(await acp.request<ListSessionsResponse>("session/list", { cwd: fixture.home }))
  expect(list.sessions.find((session) => session.sessionId === sessionId)?.title).toBe("Fix the login bug")

  const empty = await acp.request("session/set_title", { sessionId, title: "   " })
  expect(empty.error).toMatchObject({ code: -32602, data: { field: "title" } })
  const missing = await acp.request("session/set_title", { sessionId: "ses_missing", title: "Missing" })
  expect(missing.error).toMatchObject({ code: -32602, data: { sessionId: "ses_missing" } })
}, 60_000)
