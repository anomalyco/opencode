import { expect, test } from "bun:test"
import { InputRenderable, TextareaRenderable } from "@opentui/core"
import { directory, json } from "./fixture/tui-client"
import { tmpdir } from "./fixture/fixture"
import { createAppFixture } from "./fixture/app"

test("connecting through OAuth and picking a model adds no renderer resize listeners", async () => {
  await using state = await tmpdir()
  let authorized = false
  const session = {
    id: "ses_resize_listeners",
    projectID: "proj_test",
    title: "Resize listeners",
    agent: "build",
    model: { providerID: "opencode", id: "free" },
    location: { directory },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
  }
  const model = (id: string, providerID: string) => ({
    id,
    providerID,
    name: `${id} model`,
    variants: [],
    cost: [],
    time: { released: 0 },
  })
  await using setup = await createAppFixture({
    width: 140,
    height: 40,
    state: state.path,
    args: { sessionID: session.id },
    fetch: async (url, request) => {
      const location = { directory, project: { id: "proj_test", directory, canonical: directory } }
      if (url.pathname === "/api/location") return json(location)
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider")
        return json({
          location,
          data: [{ id: "opencode", name: "OpenCode Zen" }, ...(authorized ? [{ id: "acme", name: "Acme" }] : [])],
        })
      if (url.pathname === "/api/model")
        return json({ location, data: [model("free", "opencode"), ...(authorized ? [model("big", "acme")] : [])] })
      if (url.pathname === "/api/integration")
        return json({
          location,
          data: [
            {
              id: "acme",
              name: "Acme",
              methods: [{ id: "sso", type: "oauth", label: "Sign in with Acme SSO" }],
              connections: authorized ? [{ type: "credential", method: "oauth", id: "cred_acme", label: "Me" }] : [],
            },
          ],
        })
      if (url.pathname === "/api/integration/acme/connect/oauth" && request.method === "POST")
        return json({
          location,
          data: { attemptID: "attempt_acme", mode: "auto", url: "https://acme.test/sso", instructions: "Sign in" },
        })
      if (url.pathname === "/api/integration/acme/connect/oauth/attempt_acme") {
        if (request.method === "DELETE") return new Response(null, { status: 204 })
        authorized = true
        return json({ location, data: { status: "complete" } })
      }
      if (/^\/api\/session\/[^/]+\/(message|inbox|permission)$/.test(url.pathname))
        return json({ data: [], cursor: {} })
      return undefined
    },
  })
  await setup.ready
  await setup.waitForFrame(
    (frame) =>
      frame.includes("free model") && setup.renderer.currentFocusedRenderable instanceof TextareaRenderable,
  )
  const before = setup.renderer.listenerCount("resize")

  await setup.mockInput.typeText("/connect")
  setup.mockInput.pressEnter()
  // DialogSelect focuses its filter on a timer; an earlier Enter is dropped.
  await setup.waitForFrame(
    (frame) =>
      frame.includes("Connect an integration") &&
      frame.includes("Acme") &&
      setup.renderer.currentFocusedRenderable instanceof InputRenderable,
  )
  expect(setup.renderer.listenerCount("resize")).toBe(before)
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("Connected Acme") && frame.includes("big model"))
  expect(setup.renderer.listenerCount("resize")).toBe(before)
})
