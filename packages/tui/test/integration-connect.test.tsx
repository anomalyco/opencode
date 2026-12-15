import { expect, test } from "bun:test"
import { InputRenderable, TextareaRenderable } from "@opentui/core"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

test.each([
  { source: "config", label: "Disabled in config", message: "your configuration." },
  { source: "organization", label: "Disabled by your organization", message: "your organization." },
  { source: undefined, label: undefined, message: "Loading models" },
])("connecting an integration without models (policy: $source)", async ({ source, label, message }) => {
  const location = { directory, project: { id: "project", directory, canonical: directory } }
  const integration = {
    id: "proxy",
    name: "Proxy",
    methods: [{ type: "key" }],
    connections: [],
    experimental: source ? { modelsDisabled: { source } } : undefined,
  }
  await using setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, keybinds: { "provider.connect": "f6" } },
    fetch: (url, request) => {
      if (url.pathname === "/api/integration") return json({ location, data: [integration] })
      if (url.pathname === "/api/integration/proxy/connect/key" && request.method === "POST")
        return new Response(null, { status: 204 })
    },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("commands"))
  setup.mockInput.pressKey("F6")
  await setup.waitForFrame(
    (frame) => frame.includes("Proxy") && setup.renderer.currentFocusedRenderable instanceof InputRenderable,
  )
  if (label) expect(setup.captureCharFrame()).toContain(label)
  if (!label) expect(setup.captureCharFrame()).not.toContain("Disabled")
  setup.mockInput.pressEnter()
  await setup.waitForFrame(
    (frame) => frame.includes("API key") && setup.renderer.currentFocusedRenderable instanceof TextareaRenderable,
  )
  await setup.mockInput.typeText("fixture")
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes(message))
  const frame = setup.captureCharFrame()
  if (!source) {
    expect(frame).toContain("Connected Proxy")
    expect(frame).not.toContain("disabled")
    return
  }
  expect(frame).toContain("Connected to Proxy")
  expect(frame).toContain("models are disabled")
  expect(frame).not.toContain("Loading models")
})
