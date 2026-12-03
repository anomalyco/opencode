/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import { agent, model, renderLocal } from "../../fixture/local"
import { directory, json } from "../../fixture/tui-client"

const lead = { ...agent("hive/hivemind/lead", { id: "opus", providerID: "acp-claude" }), name: "lead" }

test("a hive agent whose model is not in the catalog yet waits for it instead of falling back", async () => {
  let catalog = [model("first")]
  await using setup = await renderLocal({
    agents: [lead],
    fetch: (url) =>
      url.pathname === "/api/model" ? json({ location: { directory }, data: catalog }) : undefined,
  })

  // The catalog lacks the configured model: no other model is picked, and the user is told once.
  expect(setup.local.model.current()).toBeUndefined()
  expect(setup.toast.currentToast?.message).toBe("lead: model acp-claude/opus is not available yet")
  expect(setup.toast.currentToast?.variant).toBe("warning")

  // Re-reading the catalog while it is still missing shows nothing new.
  setup.events.emit({ id: "evt_model_1", created: 0, type: "model.updated", data: {} })
  await Bun.sleep(50)
  expect(setup.toast.pending).toBe(0)

  // Once the catalog has the model, the agent uses it.
  catalog = [model("first"), { ...model("opus"), providerID: "acp-claude" }]
  setup.events.emit({ id: "evt_model_2", created: 0, type: "model.updated", data: {} })
  await waitFor(() => setup.local.model.current()?.modelID === "opus")
  expect(setup.local.model.current()).toEqual({ providerID: "acp-claude", modelID: "opus" })
})

test("a hive agent with no route does not fall back to another model", async () => {
  await using setup = await renderLocal({
    agents: [{ ...agent("hive/hivemind/main"), name: "main" }],
    fetch: (url) => (url.pathname === "/api/model" ? json({ location: { directory }, data: [model("first")] }) : undefined),
  })

  expect(setup.local.model.current()).toBeUndefined()
  expect(setup.toast.currentToast?.message).toBe("main has no route — open /hive to choose a stack or model")
})

async function waitFor(ready: () => boolean) {
  const started = Date.now()
  while (!ready()) {
    if (Date.now() - started > 2_000) throw new Error("Timed out waiting for the hive model")
    await Bun.sleep(10)
  }
}
