import { expect, test } from "bun:test"
import type { IntegrationInfo, ProviderInfo } from "@opencode/client"
import { TextareaRenderable } from "@opentui/core"
import { ManualClock } from "@opentui/core/testing"
import { DialogIntegration } from "../../src/component/dialog-integration"
import { DialogModel, openAfterSignIn } from "../../src/component/dialog-model"
import { model, renderLocal } from "../fixture/local"
import { directory, json } from "../fixture/tui-client"
import { until } from "../fixture/turn"

test("lists models of a provider declared only in config", async () => {
  await using setup = await renderLocal({
    config: { experimental: { "new-designs": true } },
    models: [
      {
        ...model("free"),
        providerID: "opencode",
        name: "Free Model",
        cost: [freeCost],
      },
      { ...model("local"), providerID: "ollama", name: "Local Model" },
    ],
    fetch: (url) => {
      if (url.pathname === "/api/integration")
        return json({
          location: { directory },
          data: [
            {
              id: "ollama",
              name: "Ollama",
              methods: [{ type: "key" }],
              connections: [],
            },
          ],
        })
      if (url.pathname === "/api/provider")
        return json({
          location: { directory },
          data: [
            {
              id: "opencode",
              name: "OpenCode",
              activation: "auto",
              package: "opencode",
            },
            {
              id: "ollama",
              name: "Ollama",
              activation: "enabled",
              package: "openai-compatible",
            },
          ],
        })
    },
  })
  setup.dialog.replace(() => <DialogModel />)
  await setup.renderOnce()
  const frame = setup.captureCharFrame()
  expect(frame).not.toContain("Free models")
  expect(frame).toContain("Local Model")
})

test("opens the free models list without a connection or a configured provider", async () => {
  await using setup = await renderLocal({
    config: { experimental: { "new-designs": true } },
    models: [
      {
        ...model("free"),
        providerID: "opencode",
        name: "Free Model",
        cost: [freeCost],
      },
    ],
    fetch: (url) => {
      if (url.pathname === "/api/provider")
        return json({
          location: { directory },
          data: [
            {
              id: "opencode",
              name: "OpenCode",
              activation: "auto",
              package: "opencode",
            },
          ],
        })
    },
  })
  setup.dialog.replace(() => <DialogModel />)
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("Free models")
})

test("checks the connection in the session location instead of the launch directory", async () => {
  const sessionDirectory = `${directory}/session`
  await using setup = await renderLocal({
    config: { experimental: { "new-designs": true } },
    fetch: (url) => {
      const location = { directory: url.searchParams.get("location[directory]") ?? directory }
      const inSession = location.directory === sessionDirectory
      if (url.pathname === "/api/model")
        return json({
          location,
          data: [
            { ...model("free"), providerID: "opencode", name: "Free Model", cost: [freeCost] },
            ...(inSession ? [{ ...model("paid"), providerID: "deepseek", name: "Paid Model" }] : []),
          ],
        })
      if (url.pathname === "/api/integration")
        return json({
          location,
          data: inSession
            ? [
                {
                  id: "deepseek",
                  name: "DeepSeek",
                  methods: [{ type: "key" }],
                  connections: [{ type: "credential", id: "cred_1", label: "Key", active: true }],
                },
              ]
            : [],
        })
      if (url.pathname === "/api/provider")
        return json({
          location,
          data: [
            { id: "opencode", name: "OpenCode", activation: "auto", package: "opencode" },
            ...(inSession
              ? [
                  {
                    id: "deepseek",
                    name: "DeepSeek",
                    integrationID: "deepseek",
                    activation: "enabled",
                    package: "deepseek",
                  },
                ]
              : []),
          ],
        })
    },
  })
  setup.location.set({ directory: sessionDirectory })
  await setup.data.location.sync({ directory: sessionDirectory })
  setup.dialog.replace(() => <DialogModel />)
  await setup.renderOnce()
  const frame = setup.captureCharFrame()
  expect(frame).not.toContain("Free models")
  expect(frame).toContain("Paid Model")
})

test("lists every provider of the integration just connected", async () => {
  await using setup = await renderLocal({
    config: { experimental: { "new-designs": true } },
    models: [
      { ...model("zen"), providerID: "opencode", name: "Zen Model" },
      { ...model("go"), providerID: "opencode-go", name: "Go Model" },
      { ...model("local"), providerID: "ollama", name: "Local Model" },
    ],
    fetch: (url) => {
      if (url.pathname === "/api/integration")
        return json({
          location: { directory },
          data: [
            {
              id: "opencode",
              name: "OpenCode",
              methods: [{ type: "oauth", label: "OpenCode account" }],
              connections: [{ type: "credential", id: "cred_1", label: "Personal", active: true }],
            },
          ],
        })
      if (url.pathname === "/api/provider")
        return json({
          location: { directory },
          data: [
            {
              id: "opencode",
              name: "Personal / OpenCode",
              integrationID: "opencode",
              activation: "enabled",
              package: "opencode",
            },
            {
              id: "opencode-go",
              name: "OpenCode Go",
              integrationID: "opencode",
              activation: "enabled",
              package: "opencode",
            },
            { id: "ollama", name: "Ollama", activation: "enabled", package: "openai-compatible" },
          ],
        })
    },
  })
  setup.dialog.replace(() => <DialogModel integrationID="opencode" />)
  await setup.renderOnce()
  const frame = setup.captureCharFrame()
  expect(frame).toContain("Zen Model")
  expect(frame).toContain("Go Model")
  expect(frame).not.toContain("Local Model")
})

test("keeps a first sign-in scoped until the gateway publishes its providers and models", async () => {
  const location = { directory }
  const models = [model("Unrelated Model")]
  const providers: ProviderInfo[] = [
    { id: "provider", name: "Other", activation: "enabled", package: "openai-compatible" },
  ]
  const integration: IntegrationInfo = { id: "gateway", name: "Gateway", methods: [{ type: "key" }], connections: [] }
  await using setup = await renderLocal({
    fetch: (url) => {
      if (url.pathname === "/api/model") return json({ location, data: models })
      if (url.pathname === "/api/provider") return json({ location, data: providers })
      if (url.pathname === "/api/integration") return json({ location, data: [integration] })
      if (url.pathname === "/api/integration/gateway/connect/key") {
        integration.connections.push({ type: "credential", method: "key", id: "cred_gateway", label: "Gateway" })
        return new Response(null, { status: 204 })
      }
    },
  })
  const connected = Promise.withResolvers<void>()
  setup.dialog.replace(() => (
    <DialogIntegration
      onConnected={(id) => {
        openAfterSignIn(setup.local, setup.dialog, id)
        connected.resolve()
      }}
    />
  ))
  await setup.renderOnce()
  setup.mockInput.pressEnter()
  await until(() => setup.renderer.currentFocusedEditor instanceof TextareaRenderable)
  await setup.mockInput.typeText("test-key")
  setup.mockInput.pressEnter()
  await connected.promise
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("Loading models…")
  expect(setup.captureCharFrame()).not.toContain("Unrelated Model")

  providers.push({ ...providers[0], id: "deployment", name: "Deployment", integrationID: "gateway" })
  models.push({ ...model("Gateway Model"), providerID: "deployment" })
  setup.events.emit({ id: "evt_provider", created: 0, type: "provider.updated", data: {}, location })
  setup.events.emit({ id: "evt_model", created: 0, type: "model.updated", data: {}, location })
  await until(async () => {
    await setup.renderOnce()
    return setup.captureCharFrame().includes("Gateway Model")
  })
  expect(setup.captureCharFrame()).not.toContain("Loading models…")
  expect(setup.captureCharFrame()).not.toContain("Unrelated Model")
})

test("offers all models after signing in to an integration without a model provider", async () => {
  const clock = new ManualClock()
  await using setup = await renderLocal({ clock, models: [model("Existing Model")] })
  openAfterSignIn(setup.local, setup.dialog, "search")
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("View all models")
  clock.advance(10_000)
  await setup.renderOnce()
  expect(setup.captureCharFrame()).not.toContain("Loading models…")
  expect(setup.captureCharFrame()).not.toContain("No items available")
  setup.mockInput.pressEnter()
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("Existing Model")
})

test.each([true, false])(
  "says the models are loading right after a sign-in until the provider discovers them (new designs: %p)",
  async (newDesigns) => {
    const discovered = { value: false }
    await using setup = await renderLocal({
      config: { experimental: { "new-designs": newDesigns } },
      fetch: (url) => {
        if (url.pathname === "/api/model")
          return json({
            location: { directory },
            data: discovered.value ? [{ ...model("proxy-model"), providerID: "litellm", name: "Proxy Model" }] : [],
          })
        if (url.pathname === "/api/integration") return json({ location: { directory }, data: [litellm] })
        if (url.pathname === "/api/provider") return json({ location: { directory }, data: [litellmProvider] })
      },
    })
    setup.dialog.replace(() => <DialogModel integrationID="litellm" />)
    await setup.renderOnce()
    expect(setup.captureCharFrame()).toContain("Loading models…")
    expect(setup.captureCharFrame()).not.toContain("No items available")

    discovered.value = true
    setup.events.emit({ id: "evt_model", created: 0, type: "model.updated", data: {}, location: { directory } })
    await until(async () => {
      await setup.renderOnce()
      return setup.captureCharFrame().includes("Proxy Model")
    })
    expect(setup.captureCharFrame()).not.toContain("Loading models…")
  },
)

test("says the list is empty when the provider discovers no models in time", async () => {
  const clock = new ManualClock()
  await using setup = await renderLocal({
    clock,
    models: [],
    fetch: (url) => {
      if (url.pathname === "/api/integration") return json({ location: { directory }, data: [litellm] })
      if (url.pathname === "/api/provider") return json({ location: { directory }, data: [litellmProvider] })
    },
  })
  setup.dialog.replace(() => <DialogModel integrationID="litellm" />)
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("Loading models…")
  clock.advance(10_000)
  await setup.renderOnce()
  expect(setup.captureCharFrame()).not.toContain("Loading models…")
  expect(setup.captureCharFrame()).toContain("No items available")
})

const litellm = {
  id: "litellm",
  name: "LiteLLM",
  methods: [{ type: "oauth", label: "Sign in" }],
  connections: [{ type: "credential", id: "cred_1", label: "LiteLLM", active: true }],
}

const litellmProvider = {
  id: "litellm",
  name: "LiteLLM",
  integrationID: "litellm",
  activation: "enabled",
  package: "openai-compatible",
}

const freeCost = {
  input: 0,
  output: 0,
  cache: { read: 0, write: 0 },
}

test("selects Gemini 4 Hydrogen at high right after a Google AI plan sign-in", async () => {
  await using setup = await renderLocal({
    models: [
      { ...model("gemini-4-neon", ["low", "high"]), providerID: "google-ai-plan" },
      { ...model("gemini-4-hydrogen", ["low", "high"]), providerID: "google-ai-plan" },
    ],
  })
  openAfterSignIn(setup.local, setup.dialog, "google-ai-plan")
  expect(setup.local.model.current()).toEqual({ providerID: "google-ai-plan", modelID: "gemini-4-hydrogen" })
  expect(setup.local.model.variant.current()).toBe("high")
  expect(setup.dialog.stack).toHaveLength(0)
})
