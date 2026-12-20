import { expect, test } from "bun:test"
import type { AgentInfo, ConfigEntry, ModelInfo } from "@opencode/client"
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

const orchestrator = (worker?: { providerID: string; id: string }): AgentInfo => ({
  ...agent("orchestrator", { providerID: "opencode-go", id: "kimi-k3.1-pro" }),
  name: "Orchestrator",
  description: "Coordinates the work and hands most of it to subagents.",
  ...(worker ? { experimental: { subagent_model: worker } } : {}),
})

const document = (info: Extract<ConfigEntry, { type: "document" }>["info"]): ConfigEntry => ({ type: "document", info })

type Server = { agents: AgentInfo[]; config: ConfigEntry[] }

async function render(input: {
  agents?: AgentInfo[]
  config?: ConfigEntry[]
  tuiConfig?: Record<string, boolean>
  /** Applies a config PATCH to what the server returns next, as Core would. */
  apply?: (patch: unknown, server: Server) => void
}) {
  const patches: unknown[] = []
  const server: Server = { agents: input.agents ?? [agent("build")], config: input.config ?? [] }
  const setup = await renderLocal({
    models,
    config: { experimental: { "new-designs": true, ...input.tuiConfig } },
    fetch: async (url, request) => {
      if (url.pathname === "/api/provider") return json({ location: { directory }, data: providers })
      if (url.pathname === "/api/agent") return json({ location: { directory }, data: server.agents })
      if (url.pathname === "/api/config") return json(server.config)
      if (url.pathname === "/api/experimental/config" && request.method === "PATCH") {
        const patch = await request.json()
        patches.push(patch)
        input.apply?.(patch, server)
        return new Response(null, { status: 204 })
      }
    },
  })
  await setup.data.location.config.sync()
  return Object.assign(setup, { patches })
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
  expect(await claimOrchestratorIntro(first.storage)).toBe(true)
  expect(await claimOrchestratorIntro(first.storage)).toBe(false)
  first.close()
  const second = createStorage(temporary.path, "test")
  expect(await claimOrchestratorIntro(second.storage)).toBe(false)
  second.close()
})

test("offers /orchestrator only when the flag, the server config or the agent says so", async () => {
  const cases = [
    { input: {}, available: false },
    { input: { tuiConfig: { orchestrator: true } }, available: true },
    { input: { config: [document({ experimental: { orchestrator: false } })] }, available: true },
    { input: { agents: [agent("build"), orchestrator()] }, available: true },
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

test("shows the resolved default worker while the agent is on", async () => {
  await using setup = await render({
    agents: [agent("build"), orchestrator({ providerID: "opencode-go", id: "deepseek-v4.1-flash" })],
  })
  setup.dialog.replace(() => <DialogOrchestrator />)
  await setup.renderOnce()
  const frame = setup.captureCharFrame()
  expect(frame).toContain("Orchestrator")
  expect(frame).toMatch(/Enabled\s+‹ On ›/)
  expect(frame).toMatch(/Worker model\s+DeepSeek V4\.1 Flash · OpenCode Go/)
  expect(frame.replace(/\s+/g, " ")).toContain(
    "Your main model coordinates and reviews, and subagents do most of the hands-on work.",
  )
})

test("shows Same as main model for an inherited or missing worker", async () => {
  {
    await using setup = await render({
      agents: [agent("build"), orchestrator({ providerID: "opencode-go", id: "deepseek-v4.1-flash" })],
      config: [document({ agents: { orchestrator: { experimental: { subagent_model: "inherit" } } } })],
    })
    setup.dialog.replace(() => <DialogOrchestrator />)
    await setup.renderOnce()
    expect(setup.captureCharFrame()).toMatch(/Worker model\s+Same as main model/)
  }
  {
    await using setup = await render({ agents: [agent("build"), orchestrator()] })
    setup.dialog.replace(() => <DialogOrchestrator />)
    await setup.renderOnce()
    expect(setup.captureCharFrame()).toMatch(/Worker model\s+Same as main model/)
  }
})

test("lists the worker choices without OpenCode's free models or repeats", async () => {
  await using setup = await render({ agents: [agent("build"), orchestrator()] })
  setup.resize(100, 60)
  setup.dialog.replace(() => <DialogOrchestratorWorker />)
  await until(async () => {
    await setup.renderOnce()
    return setup.captureCharFrame().includes("Local Llama")
  })
  const frame = setup.captureCharFrame()
  expect(frame).toContain("Same as main model")
  expect(frame).toContain("Recommended")
  expect(frame).toContain("DeepSeek V4.1 Flash · OpenCode Go")
  expect(frame.match(/DeepSeek V4\.1 Flash/g)).toHaveLength(1)
  expect(frame).toContain("Kimi K3.1 Pro")
  expect(frame).toContain("Local Llama")
  expect(frame).toContain("Claude Sonnet")
  expect(frame).not.toContain("Big Pickle Free")
  expect(frame).not.toContain("Zero Cost Zen")
})

test("turning it on picks a worker, saves both and says how to switch", async () => {
  await using setup = await render({})
  setup.dialog.replace(() => <DialogOrchestrator />)
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toMatch(/Enabled\s+‹ Off ›/)
  setup.mockInput.pressEnter()
  await until(async () => {
    await setup.renderOnce()
    return setup.captureCharFrame().includes("Worker model") && setup.captureCharFrame().includes("Recommended")
  })
  // The picker opens on Core's default worker.
  setup.mockInput.pressEnter()
  await until(() => setup.dialog.stack.length === 0)
  expect(setup.patches).toEqual([
    {
      experimental: { orchestrator: true },
      agents: { orchestrator: { experimental: { subagent_model: "opencode-go/deepseek-v4.1-flash" } } },
    },
  ])
  expect(setup.toast.currentToast).toMatchObject({ title: "Orchestrator is on", message: "shift+tab to switch" })
})

test("turning it off saves false without opening the picker", async () => {
  await using setup = await render({ agents: [agent("build"), orchestrator()] })
  setup.dialog.replace(() => <DialogOrchestrator />)
  await setup.renderOnce()
  setup.mockInput.pressArrow("right")
  await until(() => setup.patches.length > 0)
  expect(setup.patches).toEqual([{ experimental: { orchestrator: false } }])
  expect(setup.dialog.stack).toHaveLength(1)
})

test("picking Same as main model writes inherit", async () => {
  await using setup = await render({
    agents: [agent("build"), orchestrator({ providerID: "opencode-go", id: "deepseek-v4.1-flash" })],
  })
  setup.dialog.replace(() => <DialogOrchestrator focus="worker" />)
  await setup.renderOnce()
  setup.mockInput.pressEnter()
  await until(async () => {
    await setup.renderOnce()
    return setup.captureCharFrame().includes("Recommended")
  })
  setup.mockInput.pressArrow("up")
  await setup.renderOnce()
  setup.mockInput.pressEnter()
  await until(() => setup.patches.length > 0)
  expect(setup.patches).toEqual([{ agents: { orchestrator: { experimental: { subagent_model: "inherit" } } } }])
})

test("Same as main model round-trips through inherit", async () => {
  await using setup = await render({
    agents: [agent("build"), orchestrator({ providerID: "opencode-go", id: "deepseek-v4.1-flash" })],
    // Core keeps "inherit" in config and drops the built-in worker from the agent.
    apply: (_patch, server) => {
      server.config = [document({ agents: { orchestrator: { experimental: { subagent_model: "inherit" } } } })]
      server.agents = [agent("build"), orchestrator()]
    },
  })
  setup.dialog.replace(() => <DialogOrchestratorWorker />)
  await until(async () => {
    await setup.renderOnce()
    return setup.captureCharFrame().includes("▪ DeepSeek V4.1 Flash · OpenCode Go")
  })
  setup.mockInput.pressArrow("up")
  await setup.renderOnce()
  setup.mockInput.pressEnter()
  await until(async () => {
    await setup.renderOnce()
    return /Worker model\s+Same as main model/.test(setup.captureCharFrame())
  })
  expect(setup.patches).toEqual([{ agents: { orchestrator: { experimental: { subagent_model: "inherit" } } } }])
  setup.mockInput.pressEnter()
  await until(async () => {
    await setup.renderOnce()
    return setup.captureCharFrame().includes("Recommended")
  })
  // Move off the row so the marker shows the current value rather than the selection.
  setup.mockInput.pressArrow("down")
  await setup.renderOnce()
  const frame = setup.captureCharFrame()
  expect(frame).toContain("▪ Same as main model")
  expect(frame).not.toContain("▪ DeepSeek")
})
