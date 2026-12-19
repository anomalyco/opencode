import { expect, test } from "bun:test"
import { Goal } from "@opencode/schema/goal"
import { createPluginContext, type Dispose, type Registry, type usePluginHost } from "../src/plugin/api"
import { createApi, createEventStream, createFetch, directory } from "./fixture/tui-client"

test("unloading a plugin releases its RPC listeners and pending reads without disconnecting the host", async () => {
  const events = createEventStream()
  const streams: AbortSignal[] = []
  const api = createApi(
    createFetch((url, request) => {
      if (url.pathname === "/api/event") streams.push(request.signal)
      return undefined
    }, events).fetch,
  )
  const host = {
    app: {},
    client: { api },
    keymap: {},
    shortcuts: {},
    keymapState: {},
    sessionTabs: {},
  } as unknown as ReturnType<typeof usePluginHost>
  const owned: Dispose[] = []
  const registry: Registry = { has: () => false, set() {}, remove() {}, active: () => true }
  const context = createPluginContext({ host, id: "test", options: undefined, owned, registry })
  const rpc = context.client.rpc(Goal.Definition)
  expect(context.client.rpc.call).toBe(api.rpc.call)
  expect(await rpc.get({ sessionID: "session" })).toBeNull()
  const emit = (id: string) =>
    events.emit({
      id,
      created: 1,
      type: "rpc.opencode.goal.changed",
      location: { directory },
      data: { sessionID: "session", goal: null },
    })
  const seen: string[] = []
  const off = rpc.events.on("changed", (event) => {
    seen.push(event.id)
  })
  const shared = api.rpc(Goal.Definition).events.subscribe("changed")[Symbol.asyncIterator]()
  try {
    const caller = new AbortController()
    const first = shared.next()
    const cancelled = rpc.events.subscribe("changed", { signal: caller.signal })[Symbol.asyncIterator]().next()
    caller.abort()
    emit("before")
    expect(await first).toMatchObject({ value: { id: "before" } })
    expect((await cancelled).done).toBe(true)

    const signal = new AbortController().signal
    const pending = rpc.events.subscribe("changed", { signal })[Symbol.asyncIterator]().next()
    for (const dispose of owned.reverse()) await dispose()
    emit("after")
    expect(await shared.next()).toMatchObject({ value: { id: "after" } })
    expect(signal.aborted).toBe(false)
    expect((await pending).done).toBe(true)
    expect(seen).toEqual(["before"])
    await shared.return?.()
    expect(streams.map((signal) => signal.aborted)).toEqual([true])
  } finally {
    off()
    events.disconnect()
  }
})
