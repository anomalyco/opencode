import { expect, test } from "bun:test"
import { TextBufferRenderable, type Renderable } from "@opentui/core"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const base = {
  title: "Autocomplete",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}

const location = { directory, project: { id: "proj_test", directory, canonical: directory } }
const model = (providerID: string, id: string, name: string, variants: string[] = [], status = "active") => ({
  id,
  providerID,
  name,
  variants: variants.map((variant) => ({ id: variant })),
  status,
  time: { released: 0 },
})

async function mount(experimental?: Record<string, boolean>, files: string[] = []) {
  // A draft is stored per session, so a shared ID would leak one test's text into the next.
  const session = { ...base, id: `ses_autocomplete_mount_${crypto.randomUUID()}` }
  const setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { mode: "off" }, experimental },
    args: { sessionID: session.id },
    fetch: (url) => {
      if (url.pathname === "/api/model")
        return json({
          location,
          data: [
            model("acme", "swift-1", "Swift One", ["low", "high"]),
            model("acme", "swift-0", "Swift Zero", [], "deprecated"),
            model("other", "slow-1", "Slow One"),
          ],
        })
      if (url.pathname === "/api/fs/find")
        return json({ location, data: files.map((path) => ({ path, type: "file" })) })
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

test("@ lists no models unless the experiment is on", async () => {
  await using setup = await mount(undefined, ["swift.md"])
  await setup.mockInput.typeText("@swift")
  await setup.waitForFrame((frame) => frame.includes("swift.md"))
  expect(setup.captureCharFrame()).not.toContain("@acme/swift-1")
})

test("@ lists models after files, and first once the query names their provider", async () => {
  await using setup = await mount(
    { "model-mentions": true },
    Array.from({ length: 12 }, (_, index) => `swift-${index}.md`),
  )
  await setup.mockInput.typeText("@swift")
  const byName = await setup.waitForFrame((frame) => frame.includes("swift-0.md") && frame.includes("@acme/swift-1"))
  const frame = byName ?? setup.captureCharFrame()
  expect(frame.indexOf("swift-0.md")).toBeLessThan(frame.indexOf("@acme/swift-1"))
  expect(frame).not.toContain("@acme/swift-0")

  for (const _ of "swift") setup.mockInput.pressBackspace()
  await setup.mockInput.typeText("acme/sw")
  await setup.waitForFrame((frame) => {
    const at = frame.indexOf("@acme/swift-1")
    return at !== -1 && at < frame.indexOf("swift-0.md")
  })
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("@acme/swift-1") && !frame.includes("swift-0.md"))
})

test("@ lists a model's variants after #", async () => {
  await using setup = await mount({ "model-mentions": true })
  await setup.mockInput.typeText("@acme/swift-1#hi")
  await setup.waitForFrame((frame) => frame.includes("@acme/swift-1#high") && !frame.includes("#low"))
  setup.mockInput.pressEnter()
  await setup.mockInput.typeText("review this")
  await setup.waitForFrame((frame) => frame.includes("@acme/swift-1#high review this"))
})
