import { expect, test } from "bun:test"
import { TextBufferRenderable, type Renderable } from "@opentui/core"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"
import { until } from "./fixture/turn"
import { takeDraft } from "../src/component/prompt/draft-stash"

const session = {
  id: "ses_autocomplete_mount",
  title: "Autocomplete",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}

async function mount(autocompleteRows?: number) {
  // Earlier cases in this process can leave a draft for the shared session id in the process-wide stash.
  takeDraft(session.id)
  const setup = await createAppFixture({
    width: 100,
    height: 30,
    config: {
      animations: false,
      tabs: { mode: "off" },
      ...(autocompleteRows === undefined ? {} : { prompt: { autocomplete_rows: autocompleteRows } }),
    },
    args: { sessionID: session.id },
    fetch: (url) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: [], cursor: {} })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
    },
  })
  // Counts mounted text renderables, hidden or not, so the hidden popup's rows show up.
  const count = (node: Renderable, text: string): number =>
    (node instanceof TextBufferRenderable && node.plainText.includes(text) ? 1 : 0) +
    node.getChildren().reduce((total, child) => total + count(child, text), 0)
  // Command rows render their padded display (`/sessions   `) in one text renderable; other slash text has more segments.
  const slashRows = (node: Renderable): number =>
    (node instanceof TextBufferRenderable && /^\/[a-z][a-z0-9-]*$/.test(node.plainText.trim()) ? 1 : 0) +
    node.getChildren().reduce((total, child) => total + slashRows(child), 0)
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("commands"))
  await setup.waitForVisualIdle({ quietFrames: 3 })
  return Object.assign(setup, {
    mounted: (text: string) => count(setup.renderer.root, text),
    slashRows: () => slashRows(setup.renderer.root),
  })
}

test("the hidden autocomplete popup mounts no option rows", async () => {
  await using setup = await mount()
  expect(setup.mounted("Switch theme")).toBe(0)

  await setup.mockInput.typeText("/theme")
  await setup.waitForFrame((frame) => frame.includes("Switch theme"))
  expect(setup.mounted("Switch theme")).toBe(1)

  setup.mockInput.pressEscape()
  await setup.waitForFrame((frame) => !frame.includes("Switch theme"))
  expect(setup.mounted("Switch theme")).toBe(0)

  setup.mockInput.pressBackspace()
  await setup.waitForFrame((frame) => frame.includes("Switch theme"))
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("Themes"))
})

test("slash autocomplete lists a command once and shows the alias the search names", async () => {
  await using setup = await mount()

  await setup.mockInput.typeText("/")
  await setup.waitForFrame((frame) => frame.includes("/agents"))
  expect(setup.mounted("Switch session")).toBe(1)
  expect(setup.mounted("Exit the app")).toBe(1)

  await setup.mockInput.typeText("resu")
  await setup.waitForFrame((frame) => frame.includes("/resume") && frame.includes("Switch session"))
  expect(setup.mounted("Switch session")).toBe(1)
  expect(setup.captureCharFrame()).not.toContain("/sessions")

  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("Sessions"))
})

test("command autocomplete offers 10 matches by default", async () => {
  await using setup = await mount()
  await setup.mockInput.typeText("/e")
  await until(() => setup.captureCharFrame().includes("/sessions"))
  expect(setup.slashRows()).toBe(10)
  expect(setup.captureCharFrame()).not.toContain("/agents")
})

test("prompt.autocomplete_rows raises the number of offered matches", async () => {
  await using setup = await mount(20)
  await setup.mockInput.typeText("/e")
  await until(() => setup.captureCharFrame().includes("/agents") && setup.slashRows() === 20)
  expect(setup.slashRows()).toBe(20)
  expect(setup.captureCharFrame()).toContain("/sessions")
})
