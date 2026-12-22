import { expect, test } from "bun:test"
import { ScrollBoxRenderable, type Renderable } from "@opentui/core"
import type { SessionMessageInfo } from "@opencode/client"
import { createAppFixture } from "./fixture/app"
import { tmpdir } from "./fixture/fixture"
import { directory, json } from "./fixture/tui-client"
import { waitForHighlightedFrame } from "./fixture/frame"

// Message navigation mounts the whole transcript. A resize must not keep re-laying it all out (#54112):
// the reader's rows stay where they are and the rest unmount, then mount again on the way back.
test("a resize away from the bottom unmounts rows far from the viewport", async () => {
  await using state = await tmpdir()
  const session = {
    id: "ses_resize_window",
    title: "Resize window",
    projectID: "proj_test",
    location: { directory },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
  }
  const id = (turn: number, role: number) => `msg_${String(turn).padStart(6, "0")}_${role}`
  const messages: SessionMessageInfo[] = Array.from({ length: 120 }, (_, turn) => [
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
      session: { verbosity: "medium" },
      tabs: { enabled: false },
      keybinds: {
        "session.messages_last_user": "ctrl+shift+u",
        "session.message.user.previous": "ctrl+shift+p",
        "session.page.up": "ctrl+shift+k",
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
    node instanceof ScrollBoxRenderable && node.getRenderable(id(119, 0))
      ? node
      : node.getChildren().map(find).find(Boolean)
  const anchor = () =>
    app
      .captureCharFrame()
      .split("\n")
      .flatMap((line, y) => {
        const match = line.match(/Prompt \d+/)
        return match ? [{ text: match[0], y }] : []
      })[0]

  await app.ready
  await waitForHighlightedFrame(app, (frame) => frame.includes("Answer 119"))
  await app.waitForVisualIdle({ quietFrames: 3 })
  const transcript = find(app.renderer.root)
  if (!transcript) throw new Error("Missing transcript")
  // Booleans keep a failure message from serializing the renderable graph.
  const mounted = (turn: number) => transcript.getRenderable(id(turn, 0)) !== undefined
  app.mockInput.pressKey("u", { ctrl: true, shift: true })
  await app.waitFor(() => mounted(0))
  await app.waitForVisualIdle({ quietFrames: 3 })
  // Step above the last turn's bottom navigation slack so clearing it on the first page-up
  // does not clamp scrollTop back to max and let awayTimer reset to the tail window.
  for (let step = 0; step < 10 && app.captureCharFrame().includes("Prompt 119"); step++) {
    app.mockInput.pressKey("p", { ctrl: true, shift: true })
    await app.renderOnce()
  }
  await waitForHighlightedFrame(app, (frame) => !frame.includes("Prompt 119"))
  // Page halfway up the fully mounted transcript; every row stays mounted on the way.
  for (let page = 0; page < 40; page++) {
    app.mockInput.pressKey("k", { ctrl: true, shift: true })
    await app.renderOnce()
  }
  await app.waitForVisualIdle({ quietFrames: 3 })
  expect(mounted(0)).toBe(true)
  const total = transcript.getChildren().length
  const before = anchor()
  expect(before).toBeDefined()
  const turn = Number(before!.text.split(" ")[1])

  app.resize(72, 30)
  await app.renderOnce()
  await app.waitForVisualIdle({ quietFrames: 3 })
  // The rows on screen stay put; the window around them is a fraction of the transcript.
  expect(anchor()).toEqual(before)
  expect(mounted(turn)).toBe(true)
  expect(mounted(0)).toBe(false)
  expect(mounted(119)).toBe(false)
  expect(transcript.getChildren().length).toBeLessThan(total / 2)

  // Scrolling back up mounts the older rows again, and session.last returns to the latest turn.
  // With the composer focused End moves its cursor, so the key is the session.last default.
  for (let page = 0; page < 200 && !app.captureCharFrame().includes("Prompt 0\n"); page++) {
    app.mockInput.pressKey("k", { ctrl: true, shift: true })
    await app.renderOnce()
  }
  await waitForHighlightedFrame(app, (frame) => /Prompt 0\s/.test(frame))
  app.mockInput.pressKey("G", { ctrl: true, meta: true })
  await waitForHighlightedFrame(app, (frame) => frame.includes("Answer 119") && !frame.includes("Jump to latest"))
})
