import { expect, test } from "bun:test"
import { ScrollBoxRenderable, type Renderable } from "@opentui/core"
import type { SessionMessageInfo } from "@opencode/client"
import { createAppFixture } from "./fixture/app"
import { tmpdir } from "./fixture/fixture"
import { directory, json } from "./fixture/tui-client"
import { waitForHighlightedFrame } from "./fixture/frame"

test.each([0, 1, 100])("transcript paging with %i rows of overlap", async (overlap) => {
  await using state = await tmpdir()
  const session = {
    id: "ses_page_scroll",
    title: "Page scroll",
    projectID: "proj_test",
    location: { directory },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
  }
  const id = (turn: number, role: number) => `msg_${String(turn).padStart(6, "0")}_${role}`
  const messages: SessionMessageInfo[] = Array.from({ length: 20 }, (_, turn) => [
    { type: "user" as const, id: id(turn, 0), text: `Prompt ${turn}`, time: { created: turn * 10 } },
    {
      type: "assistant" as const,
      id: id(turn, 1),
      agent: "build",
      model: { providerID: "fixture", id: "fixture" },
      finish: "stop" as const,
      time: { created: turn * 10 + 1, completed: turn * 10 + 2 },
      content: [{ type: "text" as const, text: `Answer ${turn}` }],
    },
  ]).flat()
  await using app = await createAppFixture({
    width: 100,
    height: 30,
    state: state.path,
    args: { sessionID: session.id },
    config: {
      animations: false,
      scroll: overlap === 0 ? undefined : { page_overlap: overlap },
      tabs: { enabled: false },
      keybinds: {
        "session.page.up": "ctrl+shift+k",
        "session.page.down": "ctrl+shift+j",
        "session.half.page.up": "ctrl+shift+u",
        "session.half.page.down": "ctrl+shift+d",
      },
    },
    fetch: (url) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`)
        return json({ data: messages.toReversed(), cursor: {} })
      if (url.pathname.endsWith("/inbox") || url.pathname.endsWith("/permission")) return json({ data: [] })
    },
  })
  const find = (node: Renderable): ScrollBoxRenderable | undefined =>
    node instanceof ScrollBoxRenderable && node.getRenderable(id(19, 0))
      ? node
      : node.getChildren().map(find).find(Boolean)

  await app.ready
  await waitForHighlightedFrame(app, (frame) => frame.includes("Answer 19"))
  await app.waitForVisualIdle({ quietFrames: 3 })
  const transcript = find(app.renderer.root)
  if (!transcript) throw new Error("Missing transcript")
  const move = async (key: string) => {
    const before = transcript.scrollTop
    app.mockInput.pressKey(key, { ctrl: true, shift: true })
    await app.renderOnce()
    await app.waitForVisualIdle({ quietFrames: 3 })
    return before - transcript.scrollTop
  }
  const page = transcript.height
  // The first page up from the bottom also clears the bottom navigation slack; measure from the second.
  await move("k")
  const distance = overlap === 100 ? 1 : page - overlap
  expect(await move("k")).toBe(distance)
  expect(await move("j")).toBe(-distance)
  expect(await move("u")).toBe(Math.floor(page / 2))
  expect(await move("d")).toBe(-Math.floor(page / 2))
})
