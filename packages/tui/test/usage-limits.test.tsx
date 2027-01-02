import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { tmpdir } from "./fixture/fixture"
import { directory, json } from "./fixture/tui-client"

const location = { directory, project: { id: "proj_test", directory, canonical: directory } }

const model = (id: string, name: string, input: number) => ({
  id,
  modelID: id,
  providerID: "opencode",
  name,
  status: "active",
  enabled: true,
  cost: [{ input, output: input * 5, cache: { read: 0, write: 0 } }],
  capabilities: { input: ["text"], output: ["text"], reasoning: false, toolCall: true, attachment: false },
  limit: { context: 1_000_000, output: 64_000 },
  variants: [],
  time: { released: 1 },
})

test("shows what the workspace's limits leave and why a refused turn stopped", async () => {
  await using state = await tmpdir()
  const session = {
    id: "ses_usage_limits",
    projectID: "proj_test",
    location: { directory },
    title: "Usage limits",
    agent: "build",
    model: { providerID: "opencode", id: "gpt-5.6-sol" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 1 },
  }
  const resetsAt = "2026-11-01T00:00:00.000Z"
  // One request that fills Sol's context costs $4, so the $6 left won't cover three.
  const limits = {
    workspace: { id: "wrk_1", name: "Acme", usageURL: "https://opencode.ai/wrk_1/activity/overview" },
    budgets: [
      {
        id: "picked",
        limit: 50,
        spent: 44,
        scope: "each",
        per: "set",
        coverage: "models",
        models: [
          { providerID: "opencode", modelID: "gpt-5.6-sol", name: "GPT 5.6 Sol" },
          { providerID: "opencode", modelID: "claude-opus-5", name: "Claude Opus 5" },
        ],
        vendors: [],
        picked: true,
        shared: false,
        resetsAt: Date.parse(resetsAt),
      },
    ],
  }
  await using setup = await createAppFixture({
    width: 110,
    height: 36,
    state: state.path,
    args: { sessionID: session.id },
    config: { animations: false, tabs: { mode: "off" }, experimental: { "new-designs": true } },
    fetch: (url) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`)
        return json({
          data: [
            {
              id: "msg_refused",
              type: "assistant",
              agent: "build",
              model: session.model,
              content: [],
              finish: "error",
              error: {
                type: "provider.model-budget-limit",
                message: "You've reached the spend limit for this model. Switch models to keep going.",
                status: 429,
                response: {
                  body: JSON.stringify({
                    type: "error",
                    error: { type: "BudgetLimitError", message: "A budget policy for this model has been reached." },
                    metadata: { coverage: "models", resetsAt },
                  }),
                },
              },
              time: { created: 2, completed: 3 },
            },
            { id: "msg_user", type: "user", text: "Refactor the parser", time: { created: 1 } },
          ],
          cursor: {},
        })
      if ([`/api/session/${session.id}/inbox`, `/api/session/${session.id}/permission`].includes(url.pathname))
        return json({ data: [] })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider")
        return json({ location, data: [{ id: "opencode", integrationID: "opencode", name: "OpenCode" }] })
      if (url.pathname === "/api/model")
        return json({
          location,
          data: [model("gpt-5.6-sol", "GPT 5.6 Sol", 4), model("claude-opus-5", "Claude Opus 5", 5)],
        })
      if (url.pathname === "/api/integration")
        return json({
          location,
          data: [
            {
              id: "opencode",
              name: "OpenCode Console",
              methods: [],
              connections: [{ type: "credential", method: "oauth", id: "cred_console", label: "Acme" }],
            },
          ],
        })
      if (url.pathname === "/api/experimental/usage/limits") return json({ location, data: limits })
      return undefined
    },
  })

  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Refactor the parser"))
  // The refused turn says which limit stopped it and how to keep going, and the composer warns as the model runs low.
  await setup.waitForFrame(
    (frame) =>
      frame.includes("GPT 5.6 Sol usage limit reached") &&
      frame.includes("Switch model with") &&
      /GPT 5\.6 Sol OpenCode +\$6 left/.test(frame) &&
      frame.includes("Running low on GPT 5.6 Sol"),
  )

  await setup.mockInput.typeText("/usage")
  setup.mockInput.pressEnter()
  // Shared money would look counted twice on every row, so only the selected model shows its amount.
  await setup.waitForFrame(
    (frame) =>
      frame.includes("Workspace: Acme") &&
      /Claude Opus 5 +\$6 left/.test(frame) &&
      !/GPT 5\.6 Sol +\$6 left/.test(frame),
  )

  setup.mockInput.pressEnter()
  await setup.waitForFrame(
    (frame) =>
      frame.includes("Usage › Claude Opus 5") &&
      frame.includes("$6 remaining") &&
      frame.includes("$44 used of $50") &&
      frame.includes("Only you · GPT 5.6 Sol, Claude Opus 5"),
  )

  // The model picker has no usage action and no per-model detail line; /usage is the way to the full list.
  setup.mockInput.pressEscape()
  await setup.waitForFrame((frame) => !frame.includes("Usage › Claude Opus 5"))
  await setup.mockInput.typeText("/models")
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("Search models") && frame.includes("favorite ctrl+f"))
  const picker = setup.captureCharFrame()
  expect(picker).not.toContain("usage ctrl+u")
  expect(picker).not.toContain("per 1M")
})

test("a Go-active refusal points at the model picker", async () => {
  await using state = await tmpdir()
  const session = {
    id: "ses_go_active",
    projectID: "proj_test",
    location: { directory },
    title: "Go active",
    agent: "build",
    model: { providerID: "opencode", id: "gpt-5.6-sol" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 1 },
  }
  await using setup = await createAppFixture({
    width: 110,
    height: 30,
    state: state.path,
    args: { sessionID: session.id },
    config: { animations: false, tabs: { mode: "off" }, experimental: { "new-designs": true } },
    fetch: (url) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`)
        return json({
          data: [
            {
              id: "msg_go_active",
              type: "assistant",
              agent: "build",
              model: session.model,
              content: [],
              finish: "error",
              error: {
                type: "provider.go-active",
                message: "Free usage limit reached. Switch to an OpenCode Go model to keep going.",
                status: 429,
              },
              time: { created: 2, completed: 3 },
            },
            { id: "msg_user", type: "user", text: "Refactor the parser", time: { created: 1 } },
          ],
          cursor: {},
        })
      if ([`/api/session/${session.id}/inbox`, `/api/session/${session.id}/permission`].includes(url.pathname))
        return json({ data: [] })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider")
        return json({ location, data: [{ id: "opencode", integrationID: "opencode", name: "OpenCode" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [model("gpt-5.6-sol", "GPT 5.6 Sol", 4)] })
      if (url.pathname === "/api/experimental/usage/limits")
        return json({
          location,
          data: {
            workspace: { id: "wrk_1", name: "Acme", usageURL: "https://opencode.ai/wrk_1/activity/overview" },
            budgets: [],
          },
        })
      return undefined
    },
  })

  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Refactor the parser"))
  await setup.waitForFrame((frame) => frame.includes("Free usage limit reached"))
  const frame = setup.captureCharFrame()
  expect(frame).toContain("Switch to an OpenCode Go model with")
  expect(frame).toContain("to continue.")
})

test("/usage lists the Go allowance above the Console limits once the workspace reports one", async () => {
  const session = {
    id: "ses_go_usage",
    projectID: "proj_test",
    location: { directory },
    title: "Go usage",
    agent: "build",
    model: { providerID: "opencode-go", id: "glm-5-go" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 1 },
  }
  const resetsAt = Date.parse("2026-11-01T00:00:00Z")
  const go = {
    rolling: { percent: 100, limited: true, resetsAt },
    weekly: { percent: 61.6, limited: false, resetsAt },
    monthly: { percent: 30, limited: false, resetsAt },
  }
  const open = async (withGo: boolean) => {
    await using state = await tmpdir()
    await using setup = await createAppFixture({
      width: 110,
      height: 30,
      state: state.path,
      args: { sessionID: session.id },
      config: { animations: false, tabs: { mode: "off" }, experimental: { "new-designs": true } },
      fetch: (url) => {
        if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
        if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
        if (url.pathname === `/api/session/${session.id}/message`)
          return json({
            data: [{ id: "msg_user", type: "user", text: "Refactor the parser", time: { created: 1 } }],
            cursor: {},
          })
        if ([`/api/session/${session.id}/inbox`, `/api/session/${session.id}/permission`].includes(url.pathname))
          return json({ data: [] })
        if (url.pathname === "/api/agent")
          return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
        if (url.pathname === "/api/provider")
          return json({ location, data: [{ id: "opencode-go", integrationID: "opencode", name: "OpenCode Go" }] })
        if (url.pathname === "/api/model")
          return json({ location, data: [{ ...model("glm-5-go", "GLM-5", 1), providerID: "opencode-go" }] })
        if (url.pathname === "/api/experimental/usage/limits")
          return json({
            location,
            data: {
              workspace: { id: "wrk_1", name: "Acme", usageURL: "https://opencode.ai/wrk_1/activity/overview" },
              ...(withGo ? { go } : {}),
              budgets: [],
            },
          })
        return undefined
      },
    })
    await setup.ready
    await setup.waitForFrame((frame) => frame.includes("Refactor the parser"))
    await setup.mockInput.typeText("/usage")
    setup.mockInput.pressEnter()
    await setup.waitForFrame((frame) => frame.includes("Workspace: Acme"))
    return setup.captureCharFrame()
  }

  const on = await open(true)
  expect(on).toContain("Search limits")
  expect(on).toContain("OpenCode Go")
  // The list holds Go windows as well as models, so the search names neither.
  expect(on).toContain("Search limits")
  expect(on).not.toContain("Search models")
  expect(on).toMatch(/5-hour resets .+100% used/)
  expect(on).toMatch(/Weekly resets .+62% used/)
  expect(on).toMatch(/Monthly resets .+30% used/)
  expect(on).not.toContain("No limits apply")
  // The prompt stays as it was: the allowance shows only in /usage.
  expect(on).not.toMatch(/OpenCode Go +\d+% used/)

  const off = await open(false)
  expect(off).not.toContain("5-hour")
  expect(off).toContain("No limits apply to your models")
  expect(off).toContain("runs out of balance")
})

test("signed-out home shows free-tier cues and /usage opens connect on enter", async () => {
  await using state = await tmpdir()
  await using setup = await createAppFixture({
    width: 100,
    height: 30,
    state: state.path,
    config: { animations: false, tabs: { mode: "off" }, experimental: { "new-designs": true } },
    fetch: (url) => {
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider")
        return json({ location, data: [{ id: "opencode", name: "OpenCode", activation: "auto", package: "opencode" }] })
      if (url.pathname === "/api/model")
        return json({
          location,
          data: [model("big-pickle", "Big Pickle", 0), model("iceman-free", "Iceman Free", 0)],
        })
      if (url.pathname === "/api/integration")
        return json({
          location,
          data: [{ id: "opencode", name: "OpenCode", methods: [{ type: "oauth", label: "Sign in" }], connections: [] }],
        })
      if (url.pathname === "/api/experimental/usage/limits") return json({ location, data: null })
      return undefined
    },
  })

  await setup.ready
  await setup.waitForFrame(
    (frame) =>
      frame.includes("Big Pickle OpenCode · Free") &&
      frame.includes("● Run /connect to add a provider and start coding"),
  )

  // Clicking the model segment opens the model picker.
  const modelSegment = setup.renderer.root.findDescendantById("prompt.metadata.model")!
  await setup.mockMouse.click(modelSegment.x, modelSegment.y)
  await setup.waitForFrame((frame) => frame.includes("Free models"))
  setup.mockInput.pressEscape()
  await setup.waitForFrame((frame) => !frame.includes("Free models"))

  // Clicking the connect tip opens the integration dialog.
  const tip = setup.renderer.root.findDescendantById("home.connect-tip")!
  await setup.mockMouse.click(tip.x, tip.y)
  await setup.waitForFrame((frame) => frame.includes("Connect an integration") || frame.includes("Search integrations"))
  setup.mockInput.pressEscape()
  await setup.waitForFrame((frame) => !frame.includes("Connect an integration") && !frame.includes("Search integrations"))

  // Signed-out /usage offers a sign-in action bound to Enter.
  await setup.mockInput.typeText("/usage")
  setup.mockInput.pressEnter()
  await setup.waitForFrame(
    (frame) => frame.includes("Sign in to OpenCode Console") && frame.includes("sign in enter"),
  )
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => !frame.includes("Sign in to OpenCode Console") && frame.includes("OpenCode"))
})

test("402 fallback on an OpenCode Console model mentions balance, switching models, and the Console link", async () => {
  await using state = await tmpdir()
  const session = {
    id: "ses_402_fallback",
    projectID: "proj_test",
    location: { directory },
    title: "Out of balance",
    agent: "build",
    model: { providerID: "opencode", id: "gpt-5.6-sol" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 1 },
  }
  await using setup = await createAppFixture({
    width: 110,
    height: 30,
    state: state.path,
    args: { sessionID: session.id },
    config: { animations: false, tabs: { mode: "off" }, experimental: { "new-designs": true } },
    fetch: (url) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`)
        return json({
          data: [
            {
              id: "msg_402",
              type: "assistant",
              agent: "build",
              model: session.model,
              content: [],
              finish: "error",
              error: { type: "provider.error", message: "Payment required", status: 402 },
              time: { created: 2, completed: 3 },
            },
            { id: "msg_user", type: "user", text: "Refactor the parser", time: { created: 1 } },
          ],
          cursor: {},
        })
      if ([`/api/session/${session.id}/inbox`, `/api/session/${session.id}/permission`].includes(url.pathname))
        return json({ data: [] })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider")
        return json({ location, data: [{ id: "opencode", integrationID: "opencode", name: "OpenCode" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [model("gpt-5.6-sol", "GPT 5.6 Sol", 4)] })
      if (url.pathname === "/api/experimental/usage/limits")
        return json({
          location,
          data: {
            workspace: { id: "wrk_1", name: "Acme", usageURL: "https://opencode.ai/wrk_1/activity/overview" },
            budgets: [],
          },
        })
      return undefined
    },
  })

  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Acme is out of balance"))
  const frame = setup.captureCharFrame()
  expect(frame).toContain("adds balance in OpenCode Console.")
  expect(frame).toContain("Switch to a free model with")
  expect(frame).toContain("https://opencode.ai/console")
})
