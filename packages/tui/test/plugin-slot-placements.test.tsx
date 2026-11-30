import { expect, test } from "bun:test"
import { InputRenderable } from "@opentui/core"
import { createAppFixture } from "./fixture/app"
import { copyPlugin } from "./fixture/fixture"

// Every placement through the whole app.
test("a plugin's claims land at every placement", async () => {
  await using plugin = await copyPlugin("slot-placements")
  await using setup = await createAppFixture({
    config: { animations: false, plugins: [plugin.directory] },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("P-after") && frame.includes("P-replace"))
  await setup.waitForVisualIdle({ quietFrames: 3 })
  const frame = setup.captureCharFrame()
  const order = ["P-input", "P-replace", "P-before", "P-prepend", "P-append", "P-degraded", "P-after"]
  const positions = order.map((name) => frame.indexOf(name))
  expect(positions.every((position) => position >= 0)).toBe(true)
  expect(positions).toEqual([...positions].sort((a, b) => a - b))
  expect(frame).toContain("P-status#1")
  expect(frame).not.toContain("P-suppressed")
})

test("a reloaded plugin keeps its place in the slot order", async () => {
  await using a = await copyPlugin("slot-order-a")
  await using b = await copyPlugin("slot-order-b")
  await using setup = await createAppFixture({
    config: { animations: false, plugins: [a.directory, b.directory] },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("order-A-v1") && frame.includes("order-B-v1"))
  const before = setup.captureCharFrame()
  expect(before.indexOf("order-A-v1")).toBeLessThan(before.indexOf("order-B-v1"))
  await Bun.write(a.entry, (await Bun.file(a.entry).text()).replace("order-A-v1", "order-A-v2"))
  await setup.waitForFrame((frame) => frame.includes("order-A-v2"), {
    maxPasses: 200,
  })
  const after = setup.captureCharFrame()
  expect(after).not.toContain("order-A-v1")
  expect(after.indexOf("order-A-v2")).toBeLessThan(after.indexOf("order-B-v1"))
})

test("claims land on the session route's paths beside the built-in sidebar", async () => {
  await using plugin = await copyPlugin("slot-session")
  const session = {
    id: "ses_slots",
    projectID: "project",
    location: { directory: "/workspace" },
    agent: "build",
    model: { providerID: "fixture", id: "model" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 2 },
  }
  await using setup = await createAppFixture({
    width: 160,
    height: 40,
    config: {
      animations: false,
      tabs: { mode: "off" },
      plugins: [plugin.directory],
    },
    args: { sessionID: session.id },
    fetch: (url) => {
      if (url.pathname === `/api/session/${session.id}`) return Response.json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`)
        return Response.json({
          data: [
            {
              id: "msg_1",
              type: "assistant",
              agent: session.agent,
              model: session.model,
              time: { created: 2 },
              content: [{ type: "text", text: "hello" }],
              tokens: {
                input: 1234,
                output: 0,
                reasoning: 0,
                cache: { read: 0, write: 0 },
              },
            },
          ],
          cursor: {},
        })
      if (
        url.pathname === `/api/session/${session.id}/inbox` ||
        url.pathname === `/api/session/${session.id}/permission`
      )
        return Response.json({ data: [] })
      return undefined
    },
  })
  await setup.ready
  await setup.waitForFrame(
    (frame) =>
      frame.includes("S-append") &&
      frame.includes("S-composer") &&
      frame.includes("S-footer-replaced") &&
      frame.includes("1,234 tokens"),
    { maxPasses: 60 },
  )
  await setup.waitForVisualIdle({ quietFrames: 3 })
  const frame = setup.captureCharFrame()
  expect(frame).toContain("S-prepend ses_slots")
  expect(frame).toContain("S-composer ses_slots")
  expect(frame.indexOf("S-prepend")).toBeLessThan(frame.indexOf("Context"))
  expect(frame.indexOf("Context")).toBeLessThan(frame.indexOf("S-append"))
})

test("the built-in /btw command comes from its claim on app", async () => {
  await using setup = await createAppFixture({ config: { animations: false } })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("ctrl+p commands"))
  setup.mockInput.pressKey("p", { ctrl: true })
  // The palette focuses its filter on a timer; keys sent earlier are lost.
  await setup.waitForFrame(() => setup.renderer.currentFocusedRenderable instanceof InputRenderable)
  await setup.mockInput.typeText("side question")
  await setup.waitForFrame((frame) => frame.includes("Ask a side question"))
})

test("a nested claim mounts once when Home mounts after plugins are active", async () => {
  await using plugin = await copyPlugin("slot-placements")
  const session = {
    id: "ses_home",
    projectID: "project",
    location: { directory: "/workspace" },
    agent: "build",
    model: { providerID: "fixture", id: "model" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 2 },
  }
  await using setup = await createAppFixture({
    config: {
      animations: false,
      tabs: { mode: "off" },
      keybinds: { "session.new": "f6" },
      plugins: [plugin.directory],
    },
    args: { sessionID: session.id },
    fetch: (url) => {
      if (url.pathname === `/api/session/${session.id}`) return Response.json({ data: session })
      if (/^\/api\/session\/[^/]+\/(message|inbox|permission)$/.test(url.pathname))
        return Response.json({ data: [], cursor: {} })
      return undefined
    },
  })
  await setup.ready
  // The session route mounts prompt.footer, so its claims mean the plugin is active.
  await setup.waitForFrame((frame) => frame.includes("P-replace") && !frame.includes("P-before"), { maxPasses: 60 })
  setup.mockInput.pressKey("F6")
  await setup.waitForFrame((frame) => frame.includes("P-after") && frame.includes("P-status"), { maxPasses: 60 })
  await setup.waitForVisualIdle({ quietFrames: 3 })
  expect(setup.captureCharFrame()).toContain("P-status#1")
})
