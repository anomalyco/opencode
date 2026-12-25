import { expect, test } from "bun:test"
import { InputRenderable } from "@opentui/core"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const location = { directory, project: { id: "project", directory, canonical: directory } }

function session(id: string, title: string, updated: number) {
  return {
    id,
    title,
    projectID: "project",
    location: { directory },
    agent: "build",
    model: { providerID: "provider", id: "model" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated },
  }
}

const first = session("ses_first", "First conversation", 1)
const second = session("ses_second", "Second conversation", 2)
const messages: Record<string, unknown[]> = {
  ses_first: [{ id: "msg_first", type: "user", text: "Message in first", time: { created: 1 } }],
  ses_second: [{ id: "msg_second", type: "user", text: "Message in second", time: { created: 2 } }],
}

function render() {
  return createAppFixture({
    width: 140,
    height: 30,
    args: { sessionID: first.id },
    config: { animations: false, tabs: { mode: "on" } },
    fetch: (url) => {
      if (url.pathname === "/api/fs/list") return json({ location, data: [] })
      if (url.pathname === "/api/location") return json(location)
      if (url.pathname === "/api/session") return json({ data: [first, second], cursor: {} })
      if (url.pathname === `/api/session/${first.id}`) return json({ data: first })
      if (url.pathname === `/api/session/${second.id}`) return json({ data: second })
      const message = url.pathname.match(/^\/api\/session\/([^/]+)\/message$/)
      if (message) {
        const id = message[1] ?? ""
        return json({ data: (messages[id] ?? []).toReversed(), cursor: {} })
      }
      if (/^\/api\/session\/[^/]+\/(inbox|permission)$/.test(url.pathname)) return json({ data: [], cursor: {} })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "provider", name: "Provider" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "model", providerID: "provider", name: "Model", variants: [] }] })
      return undefined
    },
  })
}

async function openSecondConversation(setup: Awaited<ReturnType<typeof render>>) {
  await setup.waitForFrame((frame) => frame.includes("Message in first"))
  setup.mockInput.pressKey("x", { ctrl: true })
  setup.mockInput.pressKey("l")
  await setup.waitFor(() => setup.renderer.currentFocusedRenderable instanceof InputRenderable)
  await setup.waitForFrame((frame) => frame.includes("Second conversation"))
  await setup.renderOnce()
  setup.mockInput.pressArrow("down")
  await setup.renderOnce()
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("Message in second"))
}

test("goes back and forward between conversations with the session history keybinds", async () => {
  await using setup = await render()
  await openSecondConversation(setup)

  // Back to the previous conversation, then forward again.
  setup.mockInput.pressKey("x", { ctrl: true })
  setup.mockInput.pressKey("[")
  await setup.waitForFrame((frame) => frame.includes("Message in first"))
  setup.mockInput.pressKey("x", { ctrl: true })
  setup.mockInput.pressKey("]")
  await setup.waitForFrame((frame) => frame.includes("Message in second"))
  expect(setup.captureCharFrame()).toContain("First conversation")
})

test("lists the session history commands in the command palette and runs them", async () => {
  await using setup = await render()
  await openSecondConversation(setup)

  // The palette finds both history commands.
  setup.mockInput.pressKey("p", { ctrl: true })
  await setup.waitFor(() => setup.renderer.currentFocusedRenderable instanceof InputRenderable)
  setup.mockInput.typeText("history")
  const list = await setup.waitForFrame(
    (frame) => frame.includes("Back in tab history") && frame.includes("Forward in tab history"),
  )
  expect(list).toContain("Back in tab history")
  expect(list).toContain("Forward in tab history")
  setup.mockInput.pressEscape()
  await setup.waitForFrame(
    (frame) =>
      frame.includes("Message in second") &&
      !frame.includes("Back in tab history") &&
      !frame.includes("Forward in tab history"),
  )

  // Run "back" from the palette.
  setup.mockInput.pressKey("p", { ctrl: true })
  await setup.waitFor(() => setup.renderer.currentFocusedRenderable instanceof InputRenderable)
  setup.mockInput.typeText("history.back")
  await setup.waitForFrame(
    (frame) => frame.includes("Back in tab history") && !frame.includes("Forward in tab history"),
  )
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("Message in first"))

  // Run "forward" from the palette.
  setup.mockInput.pressKey("p", { ctrl: true })
  await setup.waitFor(() => setup.renderer.currentFocusedRenderable instanceof InputRenderable)
  setup.mockInput.typeText("history.forward")
  await setup.waitForFrame(
    (frame) => frame.includes("Forward in tab history") && !frame.includes("Back in tab history"),
  )
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("Message in second"))
})
