import { afterEach, expect, jest, mock, test } from "bun:test"
import { createRoot, createSignal } from "solid-js"

// A draft opened while the server is unreachable waits on the Location's provider and model catalogs. When the
// request queue's 60 s headers timeout aborts those reads, the draft stays `loading`, so the composer holds its send
// forever (Enter does nothing). The catalogs must load again even while the connection still reports "connected" and
// no reconnect event arrives.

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

mock.module("@/runtime/server/current", () => ({ useData: () => data }))

mock.module("@/runtime/server/client", () => ({ useServerSDK: () => ({ connection: { status } }) }))

const { useProviders } = await import("./providers")

afterEach(() => {
  jest.useRealTimers()
  setStatus("connected")
})

test("a draft whose catalog read timed out loads the catalog again without reconnecting", async () => {
  jest.useFakeTimers()

  const root = createRoot((dispose) => {
    const catalog = useProviders(() => "/repo")

    return { catalog, dispose }
  })

  try {
    for (let i = 0; i < 5; i++) await Promise.resolve()

    expect(providerReads).toBe(1)
    expect(modelReads).toBe(1)
    expect(root.catalog.ready()).toBe(false)

    // The 60 s request timeout has passed; the connection is still "connected" as far as the app knows.
    jest.advanceTimersByTime(65_000)

    for (let i = 0; i < 5; i++) await Promise.resolve()

    expect(providerReads).toBeGreaterThan(1)
    expect(modelReads).toBeGreaterThan(1)
    expect(root.catalog.ready()).toBe(true)
  } finally {
    root.dispose()
  }
})
