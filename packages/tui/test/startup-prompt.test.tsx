import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { json } from "./fixture/tui-client"
import type { TuiInput } from "../src/app"
import { takeDraft } from "../src/component/prompt/draft-stash"

type SessionInput = {
  id?: string
  location?: { directory: string }
  model?: { providerID: string; id: string; variant?: string }
}

const location = {
  directory: "/tmp/opencode/packages/tui",
  project: { id: "project", directory: "/tmp/opencode", canonical: "/tmp/opencode" },
}

const activePlugin = {
  id: "opencode.config",
  source: { type: "builtin" as const },
  state: { status: "active" as const },
  features: { server: true as const },
}

function sessionInfo(record: SessionInput) {
  return {
    ...record,
    location: record.location ?? { directory: location.directory },
    projectID: "project",
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
  }
}

async function launch(
  args: TuiInput["args"],
  options?: {
    fetch?: (url: URL, request: Request) => Promise<Response | undefined> | Response | undefined
  },
) {
  // Other app tests can leave a home draft in the process-wide stash, which a later home view would restore.
  takeDraft(undefined)
  const sessions: SessionInput[] = [{ id: "ses_resume" }]
  const created: SessionInput[] = []
  const prompts: { sessionID: string; text: string }[] = []
  const setup = await createAppFixture({
    args,
    config: { animations: false, keybinds: { "session.new": "f6" } },
    fetch: async (url, request) => {
      const override = await options?.fetch?.(url, request)
      if (override) return override
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "demo", name: "Demo" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "model", providerID: "demo", name: "Demo Model", variants: [] }] })
      if (url.pathname === "/api/session" && request.method === "GET")
        return json({ data: sessions.map(sessionInfo), cursor: {} })
      if (url.pathname === "/api/session" && request.method === "POST") {
        const record: SessionInput = await request.json()
        sessions.push(record)
        created.push(record)
        return json({ data: sessionInfo(record) })
      }
      if (/^\/api\/session\/[^/]+\/prompt$/.test(url.pathname)) {
        const body: { text: string } = await request.json()
        prompts.push({ sessionID: url.pathname.split("/")[3] ?? "", text: body.text })
        return json({ data: {} })
      }
      if (/^\/api\/session\/[^/]+\/(message|inbox|permission)$/.test(url.pathname))
        return json({ data: [], cursor: {} })
      if (/^\/api\/session\/[^/]+\/(agent|model)$/.test(url.pathname)) return new Response(null, { status: 204 })
      if (/^\/api\/session\/[^/]+$/.test(url.pathname)) {
        const record = sessions.find((item) => item.id === url.pathname.split("/")[3])
        if (!record) return json({ message: "not found" }, { status: 404 })
        return json({ data: sessionInfo(record) })
      }
      return undefined
    },
  })
  return { setup, prompts, created }
}

test("a startup prompt sent to --session is not resubmitted by a later home view", async () => {
  const run = await launch({ sessionID: "ses_resume", prompt: "STARTUP_ONCE" })
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(run.prompts[0]).toEqual({ sessionID: "ses_resume", text: "STARTUP_ONCE" })

  setup.mockInput.pressKey("F6")
  await setup.waitForFrame((frame) => frame.includes("Demo Model") && !frame.includes("STARTUP_ONCE"))
  await setup.mockInput.typeText("NEXT_PROMPT")
  await setup.waitForFrame((frame) => frame.includes("NEXT_PROMPT"))
  setup.mockInput.pressEnter()
  await setup.waitForFrame(() => run.prompts.length === 2)
  expect(run.prompts[1]?.text).toBe("NEXT_PROMPT")
  expect(run.prompts[1]?.sessionID).not.toBe("ses_resume")
})

test("a home startup prompt is submitted once and not refilled by a later home view", async () => {
  const run = await launch({ prompt: "HOME_ONCE" })
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(run.prompts[0]?.text).toBe("HOME_ONCE")

  setup.mockInput.pressKey("F6")
  await setup.waitForFrame((frame) => frame.includes("Demo Model") && !frame.includes("HOME_ONCE"))
  await setup.mockInput.typeText("NEXT_PROMPT")
  await setup.waitForFrame((frame) => frame.includes("NEXT_PROMPT"))
  setup.mockInput.pressEnter()
  await setup.waitForFrame(() => run.prompts.length === 2)
  expect(run.prompts.map((item) => item.text)).toEqual(["HOME_ONCE", "NEXT_PROMPT"])
})

test("a home startup prompt waits for initial plugin activation before submitting", async () => {
  let activated = false
  let initialModelRead = false
  let initialPluginRead = false
  const bootModel = { id: "big-pickle", providerID: "opencode", name: "Big Pickle", variants: [] }
  const customModel = { id: "chat", providerID: "custom", name: "Custom Chat", variants: [] }

  const run = await launch(
    { prompt: "WAIT_FOR_PLUGINS" },
    {
      fetch: async (url) => {
        if (url.pathname === "/api/config") return json([{ type: "document", info: { model: "custom/chat" } }])
        if (url.pathname === "/api/plugin") {
          initialPluginRead = true
          return json({ location, data: activated ? [activePlugin] : [] })
        }
        if (url.pathname === "/api/provider") {
          return json({
            location,
            data: activated ? [{ id: "custom", name: "Custom" }] : [{ id: "opencode", name: "OpenCode" }],
          })
        }
        if (url.pathname === "/api/model") {
          initialModelRead = true
          return json({ location, data: activated ? [customModel] : [bootModel] })
        }
        return undefined
      },
    },
  )
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("WAIT_FOR_PLUGINS") && initialModelRead && initialPluginRead, {
    maxPasses: 120,
  })
  await setup.renderOnce()
  await setup.renderOnce()
  expect(run.created).toHaveLength(0)
  expect(run.prompts).toHaveLength(0)

  activated = true
  setup.events.emit({ id: "evt_plugins_ready", created: Date.now(), type: "plugin.updated", location, data: {} })
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(run.created).toHaveLength(1)
  expect(run.created[0]?.model).toEqual({ providerID: "custom", id: "chat" })
  expect(run.prompts[0]?.text).toBe("WAIT_FOR_PLUGINS")
})

test("a typed prompt submitted before plugin activation waits and sends on the configured model and variant", async () => {
  let activated = false
  let initialPluginRead = false
  const bootModel = { id: "big-pickle", providerID: "opencode", name: "Big Pickle", variants: [] }
  const customModel = { id: "chat", providerID: "custom", name: "Custom Chat", variants: [{ id: "high" }] }

  const run = await launch(
    {},
    {
      fetch: async (url) => {
        if (url.pathname === "/api/config") {
          return json([{ type: "document", info: { model: { providerID: "custom", model: "chat", variant: "high" } } }])
        }
        if (url.pathname === "/api/plugin") {
          initialPluginRead = true
          return json({ location, data: activated ? [activePlugin] : [] })
        }
        if (url.pathname === "/api/provider") {
          return json({
            location,
            data: activated ? [{ id: "custom", name: "Custom" }] : [{ id: "opencode", name: "OpenCode" }],
          })
        }
        if (url.pathname === "/api/model") {
          return json({ location, data: activated ? [customModel] : [bootModel] })
        }
        return undefined
      },
    },
  )
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame(() => initialPluginRead, { maxPasses: 120 })
  await setup.mockInput.typeText("TYPED_BEFORE_READY")
  await setup.waitForFrame((frame) => frame.includes("TYPED_BEFORE_READY"))
  setup.mockInput.pressEnter()
  await setup.renderOnce()
  await setup.renderOnce()
  expect(run.created).toHaveLength(0)
  expect(run.prompts).toHaveLength(0)

  activated = true
  setup.events.emit({ id: "evt_typed_ready", created: Date.now(), type: "plugin.updated", location, data: {} })
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(run.created).toHaveLength(1)
  expect(run.created[0]?.model).toEqual({ providerID: "custom", id: "chat", variant: "high" })
  expect(run.prompts[0]?.text).toBe("TYPED_BEFORE_READY")
})

test("a home startup prompt falls back cleanly when the configured default model is unavailable after activation", async () => {
  const fallback = { id: "available", providerID: "demo", name: "Available Fallback", variants: [] }
  const run = await launch(
    { prompt: "FALLBACK_AFTER_ACTIVATION" },
    {
      fetch: async (url) => {
        if (url.pathname === "/api/config") return json([{ type: "document", info: { model: "custom/disabled" } }])
        if (url.pathname === "/api/model") return json({ location, data: [fallback] })
        return undefined
      },
    },
  )
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(run.created).toHaveLength(1)
  expect(run.created[0]?.model).toEqual({ providerID: "demo", id: "available" })
  expect(run.prompts[0]?.text).toBe("FALLBACK_AFTER_ACTIVATION")
})

test("a deferred Enter is cancelled if the user switches mode to shell before activation settles", async () => {
  let activated = false
  let initialPluginRead = false
  let settledModelRead = false
  const bootModel = { id: "big-pickle", providerID: "opencode", name: "Big Pickle", variants: [] }
  const customModel = { id: "chat", providerID: "custom", name: "Custom Chat", variants: [] }

  const run = await launch(
    {},
    {
      fetch: async (url) => {
        if (url.pathname === "/api/config") return json([{ type: "document", info: { model: "custom/chat" } }])
        if (url.pathname === "/api/plugin") {
          initialPluginRead = true
          return json({ location, data: activated ? [activePlugin] : [] })
        }
        if (url.pathname === "/api/provider") {
          return json({
            location,
            data: activated ? [{ id: "custom", name: "Custom" }] : [{ id: "opencode", name: "OpenCode" }],
          })
        }
        if (url.pathname === "/api/model") {
          if (activated) settledModelRead = true
          return json({ location, data: activated ? [customModel] : [bootModel] })
        }
        return undefined
      },
    },
  )
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame(() => initialPluginRead, { maxPasses: 120 })
  await setup.mockInput.typeText("echo hi")
  await setup.waitForFrame((frame) => frame.includes("echo hi"))
  setup.mockInput.pressEnter()
  // Let the double-deferred Enter submit run and park while plugins are still cold.
  await Bun.sleep(20)
  await setup.renderOnce()
  // Shell mode requires an empty prompt. Restore the same text to test the mode change independently.
  setup.mockInput.pressKey("u", { ctrl: true })
  await setup.waitForFrame((frame) => !frame.includes("echo hi"))
  await setup.mockInput.typeText("!")
  await setup.waitForFrame((frame) => frame.includes("Shell"))
  await setup.mockInput.typeText("echo hi")
  await setup.waitForFrame((frame) => frame.includes("echo hi"))

  activated = true
  setup.events.emit({ id: "evt_mode_cancel", created: Date.now(), type: "plugin.updated", location, data: {} })
  await setup.waitForFrame(() => settledModelRead, { maxPasses: 120 })
  await setup.renderOnce()
  await setup.renderOnce()
  expect(run.created).toHaveLength(0)
  expect(run.prompts).toHaveLength(0)
})

test("initial location sync reads /api/plugin before /api/model so warm activation cannot interleave", async () => {
  const order: string[] = []
  const run = await launch(
    { prompt: "ORDERED_SYNC" },
    {
      fetch: async (url) => {
        if (url.pathname === "/api/plugin" || url.pathname === "/api/model") order.push(url.pathname)
        return undefined
      },
    },
  )
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(order.indexOf("/api/plugin")).toBeGreaterThanOrEqual(0)
  expect(order.indexOf("/api/model")).toBeGreaterThan(order.indexOf("/api/plugin"))
})

test("releasing a held boot /api/model reply after plugin.updated does not settle until the corrected reply lands", async () => {
  let activated = false
  let modelCalls = 0
  const bootModelRequested = Promise.withResolvers<void>()
  const bootModelGate = Promise.withResolvers<void>()
  const correctedModelRequested = Promise.withResolvers<void>()
  const correctedModelGate = Promise.withResolvers<void>()
  const activePluginRead = Promise.withResolvers<void>()
  const bootModel = { id: "big-pickle", providerID: "opencode", name: "Big Pickle", variants: [] }
  const customModel = { id: "chat", providerID: "custom", name: "Custom Chat", variants: [] }

  const run = await launch(
    { prompt: "NO_BOOT_SETTLE" },
    {
      fetch: async (url) => {
        if (url.pathname === "/api/config") return json([{ type: "document", info: { model: "custom/chat" } }])
        if (url.pathname === "/api/plugin") {
          if (activated) activePluginRead.resolve()
          return json({ location, data: activated ? [activePlugin] : [] })
        }
        if (url.pathname === "/api/provider") {
          return json({
            location,
            data: activated ? [{ id: "custom", name: "Custom" }] : [{ id: "opencode", name: "OpenCode" }],
          })
        }
        if (url.pathname === "/api/model") {
          const call = ++modelCalls
          if (call === 1) {
            bootModelRequested.resolve()
            await bootModelGate.promise
            return json({ location, data: [bootModel] })
          }
          correctedModelRequested.resolve()
          await correctedModelGate.promise
          return json({ location, data: [customModel] })
        }
        return undefined
      },
    },
  )
  await using setup = run.setup

  await setup.ready
  // Wait until cold plugin=[] completed and the initial boot /api/model request is in flight.
  await bootModelRequested.promise

  // Activation finishes while boot /api/model is still in flight; plugin.updated updates plugin to non-empty
  // and queues the corrective /api/model read behind the in-flight boot request.
  activated = true
  setup.events.emit({ id: "evt_interleaved", created: Date.now(), type: "plugin.updated", location, data: {} })
  await activePluginRead.promise

  // Release the stale boot /api/model reply while holding the corrected reply: must NOT settle or submit.
  bootModelGate.resolve()
  await correctedModelRequested.promise
  await setup.renderOnce()
  await setup.renderOnce()
  expect(run.created).toHaveLength(0)
  expect(run.prompts).toHaveLength(0)

  // Now release the corrected /api/model reply: must submit once on custom/chat.
  correctedModelGate.resolve()
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(run.created).toHaveLength(1)
  expect(run.created[0]?.model).toEqual({ providerID: "custom", id: "chat" })
  expect(run.prompts[0]?.text).toBe("NO_BOOT_SETTLE")
})

test("a parked Enter recovers on demand after a transient 500 during plugin.updated refresh", async () => {
  let activated = false
  let modelCalls = 0
  const failedRefresh = Promise.withResolvers<void>()
  const bootModel = { id: "big-pickle", providerID: "opencode", name: "Big Pickle", variants: [] }
  const customModel = { id: "chat", providerID: "custom", name: "Custom Chat", variants: [] }

  const run = await launch(
    {},
    {
      fetch: async (url) => {
        if (url.pathname === "/api/config") return json([{ type: "document", info: { model: "custom/chat" } }])
        if (url.pathname === "/api/plugin") {
          return json({ location, data: activated ? [activePlugin] : [] })
        }
        if (url.pathname === "/api/provider") {
          return json({
            location,
            data: activated ? [{ id: "custom", name: "Custom" }] : [{ id: "opencode", name: "OpenCode" }],
          })
        }
        if (url.pathname === "/api/model") {
          const call = ++modelCalls
          if (call === 1) return json({ location, data: [bootModel] })
          if (call === 2) {
            failedRefresh.resolve()
            return json({ message: "transient failure" }, { status: 500 })
          }
          return json({ location, data: [customModel] })
        }
        return undefined
      },
    },
  )
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame(() => modelCalls >= 1, { maxPasses: 120 })

  // Activation finishes, but the corrective /api/model refresh fails with 500.
  activated = true
  setup.events.emit({ id: "evt_fail_once", created: Date.now(), type: "plugin.updated", location, data: {} })
  await failedRefresh.promise
  await setup.renderOnce()

  // User types and presses Enter: on-demand recovery sync retries /api/model and submits on custom/chat.
  await setup.mockInput.typeText("RECOVER_AFTER_500")
  await setup.waitForFrame((frame) => frame.includes("RECOVER_AFTER_500"))
  setup.mockInput.pressEnter()
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(run.created).toHaveLength(1)
  expect(run.created[0]?.model).toEqual({ providerID: "custom", id: "chat" })
  expect(run.prompts[0]?.text).toBe("RECOVER_AFTER_500")
})

test("explicit newSessionID takes precedence over --continue for a startup prompt", async () => {
  const run = await launch({ continue: true, newSessionID: "ses_requested", prompt: "EXPLICIT_NEW" })
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(run.prompts).toEqual([{ sessionID: "ses_requested", text: "EXPLICIT_NEW" }])
})
