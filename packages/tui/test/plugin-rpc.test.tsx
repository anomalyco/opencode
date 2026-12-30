import { expect, test } from "bun:test"
import { Goal } from "@opencode/schema/goal"
import { createPluginClient, type Dispose } from "../src/plugin/api"
import { createApi, createEventStream, createFetch, directory } from "./fixture/tui-client"

test("unloading a plugin releases its RPC listeners and pending reads without disconnecting the host", async () => {
  const events = createEventStream()
  const streams: AbortSignal[] = []
  const connect = () =>
    createApi(
      createFetch((url, request) => {
        if (url.pathname === "/api/event") streams.push(request.signal)
        return undefined
      }, events).fetch,
    )
  const host = { api: connect() }
  const owned: Dispose[] = []
  const plugin = createPluginClient(host, owned)
  const rpc = plugin.api.rpc(Goal.Definition)
  expect(plugin.api.rpc.call).toBe(host.api.rpc.call)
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
  const shared = host.api.rpc(Goal.Definition).events.subscribe("changed")[Symbol.asyncIterator]()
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
    host.api = connect()
    expect(plugin.api.rpc.call).toBe(host.api.rpc.call)
    const reconnected = plugin.api.rpc(Goal.Definition).events.subscribe("changed")[Symbol.asyncIterator]().next()
    for (const dispose of owned.reverse()) await dispose()
    emit("after")
    expect(await shared.next()).toMatchObject({ value: { id: "after" } })
    expect(signal.aborted).toBe(false)
    expect((await pending).done).toBe(true)
    expect((await reconnected).done).toBe(true)
    expect(seen).toEqual(["before"])
    await shared.return?.()
    expect(streams.map((signal) => signal.aborted)).toEqual([true, true])
  } finally {
    off()
    events.disconnect()
  }
})
