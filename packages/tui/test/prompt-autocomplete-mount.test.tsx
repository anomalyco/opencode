import { expect, onTestFinished, test } from "bun:test"
import { TextBufferRenderable, type Renderable } from "@opentui/core"
import { resolveThemeDocument } from "@opencode/theme/tui"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { allThemes, parseTheme } from "../src/theme"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const session = {
  id: "ses_autocomplete_mount",
  title: "Autocomplete",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}

async function mount() {
  const setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { mode: "off" } },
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
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("commands"))
  await setup.waitForVisualIdle({ quietFrames: 3 })
  return Object.assign(setup, { mounted: (text: string) => count(setup.renderer.root, text) })
}

test("keeps the focused slash command visible on Everforest's light menu", async () => {
  takeDraft(undefined)
  onTestFinished(() => {
    takeDraft(undefined)
  })
  await using setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, theme: { name: "everforest", mode: "light" }, experimental: { "new-designs": true } },
  })
  const theme = resolveThemeDocument(parseTheme(allThemes().everforest, "everforest", { newDesigns: true }), "light")
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("commands"))
  await setup.mockInput.typeText("/se")
  await setup.waitForFrame((frame) => frame.includes("Open settings"))
  const command = (text: string) =>
    setup
      .captureSpans()
      .lines.flatMap((line) => line.spans)
      .find((span) => span.text.includes(text))
  expect(command("/settings")?.bg.toInts()).toEqual(theme.text.action.primary.focused.toInts())
  expect(command("Open settings")?.fg.toInts()).toEqual(theme.background.action.primary.focused.toInts())
  expect(command("/sessions")?.bg.toInts()).toEqual(theme.background.raised.high.toInts())
})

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
