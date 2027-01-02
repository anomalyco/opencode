import { expect, test } from "bun:test"
import type { SessionMessageInfo } from "@opencode/client"
import { contrast } from "@opencode/theme/tui"
import opencode from "../src/theme/assets/v2/opencode.json"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const session = {
  id: "ses_user_badge",
  title: "User badge",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const messages = [
  {
    type: "user",
    id: "msg_badge",
    text: "Look at these",
    skills: [{ id: "demo", name: "demo-skill" }],
    files: [
      { data: "", mime: "text/plain", name: "value.ts", source: { type: "uri", uri: "file:///value.ts" } },
      { data: "", mime: "application/x-directory", name: "src", source: { type: "uri", uri: "file:///src" } },
    ],
    time: { created: 1 },
  },
] as unknown as SessionMessageInfo[]

function withPanel(color: string) {
  const theme = structuredClone(opencode)
  theme.base.background.raised.base = color
  return theme
}

test.each([
  { panel: "transparent", expected: undefined },
  { panel: "#1a1b26", expected: [26, 27, 38, 255] },
])("user message badge labels are readable with a $panel panel", async (item) => {
  await using setup = await createAppFixture({
    width: 80,
    height: 30,
    themes: { custom: withPanel(item.panel) },
    config: { animations: false, theme: { name: "custom", mode: "dark" }, tabs: { enabled: false } },
    args: { sessionID: session.id },
    fetch: (request) => {
      if (request.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (request.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (request.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (request.pathname !== `/api/session/${session.id}/message`) return
      return json({ data: messages, cursor: {} })
    },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("demo-skill") && frame.includes("value.ts"))
  const spans = setup.captureSpans().lines.flatMap((line) => line.spans)
  for (const label of [" skill ", " file ", " dir "]) {
    const badge = spans.find((span) => span.text === label)!
    expect(badge.bg.toInts()).toEqual([147, 162, 183, 255])
    expect(contrast(badge.fg, badge.bg)).toBeGreaterThanOrEqual(4.5)
    if (item.expected) expect(badge.fg.toInts()).toEqual(item.expected as [number, number, number, number])
  }
})
