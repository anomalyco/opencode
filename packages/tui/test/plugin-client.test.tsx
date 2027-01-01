import { expect, test } from "bun:test"
import { createPluginContext, type Registry, type usePluginHost } from "../src/plugin/api"

test("plugin client follows the host client after a reconnect", () => {
  const first = { name: "first" }
  const second = { name: "second" }
  const client = { api: first }
  const host = {
    app: {},
    client,
    keymap: {},
    shortcuts: {},
    keymapState: {},
    sessionTabs: {},
  } as unknown as ReturnType<typeof usePluginHost>
  const registry: Registry = { has: () => false, set() {}, remove() {}, active: () => true }
  const context = createPluginContext({ host, id: "test", options: undefined, owned: [], registry })

  expect(context.client as unknown).toBe(first)
  // The client context swaps its API when it reconnects to a restarted service.
  client.api = second
  expect(context.client as unknown).toBe(second)
})
