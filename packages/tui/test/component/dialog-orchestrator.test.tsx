import { expect, test } from "bun:test"
import type { AgentInfo, ConfigEntry, ModelInfo } from "@opencode/client"
import { CliRenderEvents, InputRenderable } from "@opentui/core"
import { once } from "node:events"
import path from "node:path"
import {
  claimOrchestratorIntro,
  DialogOrchestrator,
  DialogOrchestratorWorker,
  orchestratorSettings,
  useOrchestrator,
} from "../../src/component/dialog-orchestrator"
import { createStorage } from "../../src/context/storage"
import { tmpdir } from "../fixture/fixture"
import { agent, model, renderLocal } from "../fixture/local"
import { directory, json } from "../fixture/tui-client"
import { until } from "../fixture/turn"

const paid = [{ input: 1, output: 2 }] as ModelInfo["cost"]
const free = [{ input: 0, output: 0 }] as ModelInfo["cost"]

const models: ModelInfo[] = [
  { ...model("deepseek-v4.1-flash"), providerID: "opencode-go", name: "DeepSeek V4.1 Flash", cost: paid },
  { ...model("kimi-k3.1-pro"), providerID: "opencode-go", name: "Kimi K3.1 Pro", cost: paid },
  { ...model("big-pickle-free"), providerID: "opencode", name: "Big Pickle Free", cost: paid },
  { ...model("zero"), providerID: "opencode", name: "Zero Cost Zen", cost: free },
  { ...model("llama"), providerID: "ollama", name: "Local Llama", cost: free },
  { ...model("sonnet"), providerID: "anthropic", name: "Claude Sonnet", cost: paid },
]

const providers = [
  { id: "opencode-go", name: "OpenCode Go", activation: "enabled", package: "opencode" },
  { id: "opencode", name: "OpenCode Zen", activation: "enabled", package: "opencode" },
  { id: "ollama", name: "Ollama", activation: "enabled", package: "openai-compatible" },
  { id: "anthropic", name: "Anthropic", activation: "enabled", package: "anthropic" },
]

const flash = { providerID: "opencode-go", id: "deepseek-v4.1-flash" }

const orchestrator = (worker?: { providerID: string; id: string }): AgentInfo => ({
  ...agent("orchestrator", { providerID: "opencode-go", id: "kimi-k3.1-pro" }),
  name: "Orchestrator",
  description: "Coordinates the work and hands most of it to subagents.",
  ...(worker ? { experimental: { subagent_model: worker } } : {}),
})

const document = (info: Extract<ConfigEntry, { type: "document" }>["info"]): ConfigEntry => ({ type: "document", info })

type Patch = {
  experimental?: { orchestrator?: boolean }
  agents?: { orchestrator?: { experimental?: { subagent_model?: string } } }
}
type Server = { agents: AgentInfo[]; config: ConfigEntry[]; flag: boolean }

/** Applies a config write the way Core does: one global document, the flag from it, the agent from the flag. */
function core(patch: Patch, server: Server) {
  const previous = server.config[0]?.type === "document" ? server.config[0].info : {}
  const enabled = patch.experimental?.orchestrator ?? previous.experimental?.orchestrator
  const worker =
    patch.agents?.orchestrator?.experimental?.subagent_model ??
    (previous.agents?.orchestrator?.experimental?.subagent_model as string | undefined)
  server.config = [
    document({
      ...(enabled === undefined ? {} : { experimental: { orchestrator: enabled } }),
      ...(worker === undefined ? {} : { agents: { orchestrator: { experimental: { subagent_model: worker } } } }),
    }),
  ]
  server.flag = enabled ?? server.flag
  const ref = worker === undefined || worker === "inherit" ? undefined : worker.split("/")
  server.agents = server.flag
    ? [agent("build"), orchestrator(ref ? { providerID: ref[0], id: ref[1] } : undefined)]
    : [agent("build")]
}

async function render(input: {
  agents?: AgentInfo[]
  config?: ConfigEntry[]
  flag?: boolean
  tuiConfig?: Record<string, boolean>
  storage?: boolean
  /** Changes what the server returns next after a config write. Defaults to {@link core}. */
  apply?: (patch: Patch, server: Server) => void
  /** Answers the config write instead of 204. */
  respond?: (patch: Patch, server: Server) => Response | Promise<Response>
}) {
  const patches: unknown[] = []
  const agents = input.agents ?? [agent("build")]
  const server: Server = {
    agents,
    config: input.config ?? [],
    flag: input.flag ?? agents.some((item) => item.id === "orchestrator"),
  }
  const setup = await renderLocal({
    models,
    storage: input.storage,
    config: { experimental: { "new-designs": true, ...input.tuiConfig } },
    fetch: async (url, request) => {
      if (url.pathname === "/api/provider") return json({ location: { directory }, data: providers })
      if (url.pathname === "/api/agent") return json({ location: { directory }, data: server.agents })
      if (url.pathname === "/api/config") return json(server.config)
      if (url.pathname === "/api/experimental/flag")
        return json({ location: { directory }, data: { orchestrator: server.flag } })
      if (url.pathname === "/api/experimental/config" && request.method === "PATCH") {
        const patch = (await request.json()) as Patch
        patches.push(patch)
        if (input.respond) return input.respond(patch, server)
        ;(input.apply ?? core)(patch, server)
        return new Response(null, { status: 204 })
      }
    },
  })
  await setup.data.location.config.sync()
  const frame = async (matches: (frame: string) => boolean) => {
    await until(async () => {
      await setup.renderOnce()
      return matches(setup.captureCharFrame())
    })
    return setup.captureCharFrame()
  }
  /** Waits for the worker picker and its search focus, which a timer sets after the first paint. */
  const picker = async (matches: (frame: string) => boolean = (frame) => frame.includes("Recommended")) => {
    await frame(matches)
    if (!(setup.renderer.currentFocusedRenderable instanceof InputRenderable))
      await once(setup.renderer, CliRenderEvents.FOCUSED_RENDERABLE)
  }
  return Object.assign(setup, { patches, frame, picker })
}

test("reads the flag and worker settings from the last config that sets them", () => {
  expect(orchestratorSettings(undefined)).toEqual({ enabled: undefined, worker: undefined, configured: false })
  expect(
    orchestratorSettings([
      document({ experimental: { orchestrator: false }, agents: { orchestrator: { model: "a/b" } } }),
      document({ experimental: { orchestrator: true } }),
      document({ agents: { orchestrator: { experimental: { subagent_model: "inherit" } } } }),
    ]),
  ).toEqual({ enabled: true, worker: "inherit", configured: true })
  expect(orchestratorSettings([document({ agents: { orchestrator: { model: "a/b" } } })]).configured).toBe(true)
  expect(orchestratorSettings([document({ agents: { build: { model: "a/b" } } })]).configured).toBe(false)
})

test("shows the availability notice once per state directory", async () => {
  await using temporary = await tmpdir()
  const first = createStorage(temporary.path, "test")
  try {
    expect(await claimOrchestratorIntro(first.storage)).toBe(true)
    expect(await claimOrchestratorIntro(first.storage)).toBe(false)
  } finally {
    first.close()
  }
  const second = createStorage(temporary.path, "test")
  try {
    expect(await claimOrchestratorIntro(second.storage)).toBe(false)
  } finally {
    second.close()
  }
})

test("offers /orchestrator only when a flag or the server config turns it on", async () => {
  const cases = [
    { input: {}, available: false },
    { input: { tuiConfig: { orchestrator: true } }, available: true },
    { input: { flag: true }, available: true },
    { input: { config: [document({ experimental: { orchestrator: false } })] }, available: true },
    // A user's own orchestrator agent on a build where the flag is off.
    { input: { agents: [agent("build"), orchestrator()], flag: false }, available: false },
  ]
  for (const item of cases) {
    await using setup = await render(item.input)
    let state!: ReturnType<typeof useOrchestrator>
    setup.dialog.replace(() => {
      state = useOrchestrator()
      return <box />
    })
    await setup.renderOnce()
    expect(state.available()).toBe(item.available)
  }
})

test("treats only Core's default agent with OpenCode Go as appearing on its own", async () => {
  const own = { ...orchestrator(), system: "My own orchestrator prompt" }
  const cases = [
    { input: { agents: [agent("build"), orchestrator(flash)] }, automatic: true },
    // agents/orchestrator.md: the markdown body becomes the agent's system prompt.
    { input: { agents: [agent("build"), own] }, automatic: false },
    { input: { agents: [agent("build"), orchestrator(flash)], flag: false }, automatic: false },
    {
      input: {
        agents: [agent("build"), orchestrator(flash)],
        config: [document({ agents: { orchestrator: { experimental: { subagent_model: "inherit" } } } })],
      },
      automatic: false,
    },
  ]
  for (const item of cases) {
    await using setup = await render(item.input)
    let state!: ReturnType<typeof useOrchestrator>
    setup.dialog.replace(() => {
      state = useOrchestrator()
      return <box />
    })
    await setup.renderOnce()
    expect(state.automatic()).toBe(item.automatic)
  }
})

test("shows the resolved default worker while the agent is on", async () => {
  await using setup = await render({ agents: [agent("build"), orchestrator(flash)] })
  setup.dialog.replace(() => <DialogOrchestrator />)
  const frame = await setup.frame((frame) => frame.includes("Worker model"))
  expect(frame).toMatch(/Enabled\s+‹ On ›/)
  expect(frame).toMatch(/Worker model\s+DeepSeek V4\.1 Flash · OpenCode Go/)
  expect(frame.replace(/\s+/g, " ")).toContain(
    "Your main model coordinates and reviews, and subagents do most of the hands-on work.",
  )
})

test("shows Same as main model for an inherited or missing worker", async () => {
  {
    await using setup = await render({
      agents: [agent("build"), orchestrator()],
      config: [document({ agents: { orchestrator: { experimental: { subagent_model: "inherit" } } } })],
    })
    setup.dialog.replace(() => <DialogOrchestrator />)
    expect(await setup.frame((frame) => frame.includes("Worker model"))).toMatch(/Worker model\s+Same as main model/)
  }
  {
    await using setup = await render({ agents: [agent("build"), orchestrator()] })
    setup.dialog.replace(() => <DialogOrchestrator />)
    expect(await setup.frame((frame) => frame.includes("Worker model"))).toMatch(/Worker model\s+Same as main model/)
  }
})

test("lists the worker choices without OpenCode's free models or repeats, and searches them", async () => {
  await using setup = await render({ agents: [agent("build"), orchestrator()] })
  setup.resize(100, 60)
  setup.dialog.replace(() => <DialogOrchestratorWorker />)
  await setup.picker((frame) => frame.includes("Local Llama"))
  const frame = setup.captureCharFrame()
  expect(frame).toContain("Same as main model")
  expect(frame).toContain("Recommended")
  expect(frame).toContain("DeepSeek V4.1 Flash · OpenCode Go")
  expect(frame.match(/DeepSeek V4\.1 Flash/g)).toHaveLength(1)
  expect(frame).toContain("Kimi K3.1 Pro")
  expect(frame).toContain("Claude Sonnet")
  expect(frame).not.toContain("Big Pickle Free")
  expect(frame).not.toContain("Zero Cost Zen")
  await setup.mockInput.typeText("sonnet")
  const searched = await setup.frame((frame) => !frame.includes("Local Llama"))
  expect(searched).toContain("Claude Sonnet")
  expect(searched).not.toContain("Kimi K3.1 Pro")
})

test("turning it on picks a worker, waits for the agent and says how to switch", async () => {
  await using setup = await render({ storage: true })
  setup.dialog.replace(() => <DialogOrchestrator />)
  await setup.frame((frame) => /Enabled\s+‹ Off ›/.test(frame))
  setup.mockInput.pressEnter()
  await setup.picker()
  // The picker opens on Core's default worker.
  setup.mockInput.pressEnter()
  await until(() => setup.dialog.stack.length === 0)
  expect(setup.patches).toEqual([
    {
      experimental: { orchestrator: true },
      agents: { orchestrator: { experimental: { subagent_model: "opencode-go/deepseek-v4.1-flash" } } },
    },
  ])
  expect(setup.data.location.agent.list()?.some((item) => item.id === "orchestrator")).toBe(true)
  expect(setup.toast.currentToast).toMatchObject({ title: "Orchestrator is on", message: "shift+tab to switch" })
  // Enabling it here is the user's own choice, so the "available" notice can never follow.
  expect(await Bun.file(path.join(setup.state, "test", "tui", "orchestrator-intro.json")).json()).toEqual({
    shown: true,
  })
})

test("turning it off saves false and waits for the agent to go", async () => {
  await using setup = await render({ agents: [agent("build"), orchestrator()] })
  setup.dialog.replace(() => <DialogOrchestrator />)
  await setup.frame((frame) => /Enabled\s+‹ On ›/.test(frame))
  setup.mockInput.pressArrow("right")
  await setup.frame((frame) => /Enabled\s+‹ Off ›/.test(frame))
  expect(setup.patches).toEqual([{ experimental: { orchestrator: false } }])
  expect(setup.dialog.stack).toHaveLength(1)
})

test("a failed write keeps the picker open and reports the error", async () => {
  await using setup = await render({
    respond: () => json({ name: "ConfigError", message: "config is read-only" }, { status: 400 }),
  })
  setup.dialog.replace(() => <DialogOrchestratorWorker enabling />)
  await setup.picker()
  setup.mockInput.pressEnter()
  await until(() => setup.toast.currentToast !== null)
  expect(setup.toast.currentToast?.variant).toBe("error")
  expect(setup.patches).toHaveLength(1)
  expect(await setup.frame((frame) => frame.includes("Recommended"))).toContain("Search worker models")
})

test("warns when the server keeps the old state, as with a project override", async () => {
  await using setup = await render({ apply: () => {} })
  setup.dialog.replace(() => <DialogOrchestratorWorker enabling timeout={0} />)
  await setup.picker()
  setup.mockInput.pressEnter()
  await until(() => setup.toast.currentToast !== null)
  expect(setup.toast.currentToast).toMatchObject({ title: "Orchestrator is still off", variant: "warning" })
  expect(setup.dialog.stack).toHaveLength(1)
})

test("Escape in the picker goes back to the Orchestrator dialog", async () => {
  await using setup = await render({ agents: [agent("build"), orchestrator(flash)] })
  setup.dialog.replace(() => <DialogOrchestrator focus="worker" />)
  await setup.frame((frame) => frame.includes("Enabled"))
  setup.mockInput.pressEnter()
  await setup.picker()
  setup.mockInput.pressEscape()
  const frame = await setup.frame((frame) => frame.includes("Enabled"))
  expect(frame).not.toContain("Recommended")
  expect(setup.patches).toEqual([])
})

test("Same as main model round-trips through inherit", async () => {
  await using setup = await render({ agents: [agent("build"), orchestrator(flash)] })
  setup.dialog.replace(() => <DialogOrchestratorWorker />)
  await setup.picker((frame) => frame.includes("▪ DeepSeek V4.1 Flash · OpenCode Go"))
  setup.mockInput.pressArrow("up")
  await setup.renderOnce()
  setup.mockInput.pressEnter()
  await setup.frame((frame) => /Worker model\s+Same as main model/.test(frame))
  expect(setup.patches).toEqual([{ agents: { orchestrator: { experimental: { subagent_model: "inherit" } } } }])
  setup.mockInput.pressEnter()
  await setup.picker()
  // Move off the row so the marker shows the current value rather than the selection.
  setup.mockInput.pressArrow("down")
  await setup.renderOnce()
  const frame = setup.captureCharFrame()
  expect(frame).toContain("▪ Same as main model")
  expect(frame).not.toContain("▪ DeepSeek")
})


test("a save that finishes after Escape leaves the open dialog alone", async () => {
  const release = Promise.withResolvers<void>()
  const received = Promise.withResolvers<void>()
  await using setup = await render({
    agents: [agent("build"), orchestrator(flash)],
    respond: async (patch, server) => {
      received.resolve()
      await release.promise
      core(patch, server)
      return new Response(null, { status: 204 })
    },
  })
  setup.dialog.replace(() => <DialogOrchestratorWorker />)
  await setup.picker((frame) => frame.includes("▪ DeepSeek V4.1 Flash · OpenCode Go"))
  setup.mockInput.pressArrow("up")
  await setup.renderOnce()
  setup.mockInput.pressEnter()
  await received.promise
  setup.mockInput.pressEscape()
  await setup.frame((frame) => frame.includes("Enabled"))
  setup.dialog.clear()
  await setup.renderOnce()
  release.resolve()
  // The save has finished once the agent drops its worker.
  await until(
    () => setup.data.location.agent.list()?.find((item) => item.id === "orchestrator")?.experimental === undefined,
  )
  await setup.renderOnce()
  expect(setup.dialog.stack).toHaveLength(0)
})
