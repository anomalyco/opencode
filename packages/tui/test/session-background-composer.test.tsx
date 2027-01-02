import { expect, test } from "bun:test"
import type { SessionMessageInfo } from "@opencode/client"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const session = {
  id: "ses_background_composer",
  parentID: "ses_parent",
  title: "Background composer",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}

const messages = [
  { type: "user", id: "user-1", text: "Run it", time: { created: 0 } },
  {
    type: "assistant",
    id: "assistant-1",
    agent: "build",
    model: { providerID: "fixture", id: "fixture" },
    time: { created: 1 },
    content: [
      {
        type: "tool",
        id: "call-1",
        name: "shell",
        time: { created: 1, ran: 1 },
        state: {
          status: "running",
          input: { command: "sleep 30" },
          metadata: {},
        },
      },
    ],
  },
] as SessionMessageInfo[]

test("ctrl+b backgrounds running work in a subagent view", async () => {
  const backgrounded: string[] = []
  await using setup = await createAppFixture({
    width: 100,
    height: 30,
    args: { sessionID: session.id },
    config: { animations: false, tabs: { mode: "off" } },
    fetch: (url, request) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`)
        return json({ data: messages.toReversed(), cursor: {} })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/permission`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/background` && request.method === "POST") {
        backgrounded.push(session.id)
        return new Response(null, { status: 204 })
      }
    },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Subagents") && frame.includes("ctrl+b"))

  setup.mockInput.pressKey("b", { ctrl: true })
  await setup.waitFor(() => backgrounded.length > 0)
  expect(backgrounded).toEqual([session.id])
}, 30000)
