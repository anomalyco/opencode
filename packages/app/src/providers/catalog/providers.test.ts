import { afterEach, expect, jest, mock, test } from "bun:test"
import { createRoot, createSignal } from "solid-js"

// A draft opened while the server is unreachable waits on the Location's provider and model catalogs. When the
// request queue's 60 s headers timeout aborts those reads, the draft stays `loading`, so the composer holds its send
// forever (Enter does nothing). The catalogs must load again even while the connection still reports "connected" and
// no reconnect event arrives.
//
// The hook reads the app's server contexts, so these two modules stand in for them. The package unit runner isolates
// each file, which keeps the process-global mocks from reaching another test.

const [status, setStatus] = createSignal<"connected" | "reconnecting">("connected")

let providerReads = 0

let modelReads = 0

let providersReady = false

let modelsReady = false

const providerList = {
  all: new Map([["p", { id: "p", name: "P", models: { m: { id: "m", name: "M", providerID: "p" } } }]]),
  connected: ["p"],
  default: {},
}

const data = {
  location: {
    syncInfo: async () => undefined,
    default: () => ({ directory: "/repo" }),
    provider: {
      sync: async () => {
        providerReads++

        if (providerReads === 1) throw new DOMException("Timed out waiting for the server to respond", "TimeoutError")
        providersReady = true
      },
      invalidate: () => undefined,
      list: () => (providersReady ? providerList : undefined),
    },
    model: {
      sync: async () => {
        modelReads++

        if (modelReads === 1) throw new DOMException("Timed out waiting for the server to respond", "TimeoutError")
        modelsReady = true
      },
      invalidate: () => undefined,
      list: () => (modelsReady ? [] : undefined),
    },
    integration: {
      sync: async () => undefined,
      list: () => [],
    },
  },
}

// Yields microtasks until a condition holds, so a load chain with one more await does not need another fixed loop.
async function flush(condition: () => boolean) {
  for (let i = 0; i < 100 && !condition(); i++) await Promise.resolve()

  expect(condition()).toBe(true)
}

mock.module("@/runtime/server/current", () => ({ useData: () => data }))

mock.module("@/runtime/server/client", () => ({ useServerSDK: () => ({ connection: { status } }) }))

const { useProviders } = await import("./providers")

afterEach(() => {
  jest.useRealTimers()
  setStatus("connected")
})

test("a draft whose catalog read timed out loads the catalog again without reconnecting", async () => {
  providerReads = 0
  modelReads = 0
  providersReady = false
  modelsReady = false
  jest.useFakeTimers()

  const root = createRoot((dispose) => {
    const catalog = useProviders(() => "/repo")

    return { catalog, dispose }
  })

  try {
    await flush(() => providerReads === 1 && modelReads === 1)

    expect(root.catalog.ready()).toBe(false)

    // The retry is waiting on its backoff timer; the connection still reports "connected".
    await flush(() => jest.getTimerCount() === 1)

    jest.advanceTimersByTime(65_000)
    await flush(() => root.catalog.ready())

    expect(providerReads).toBeGreaterThan(1)
    expect(modelReads).toBeGreaterThan(1)
  } finally {
    root.dispose()
  }
})
