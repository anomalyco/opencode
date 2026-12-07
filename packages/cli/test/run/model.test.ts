import { expect, test } from "bun:test"
import { OpenCode } from "@opencode/client/promise"
import { waitForRunModel } from "../../src/run/model"

const directory = "/project"
const providerID = "antigravity"
const model = { providerID, id: "gemini-high" }

function client(read: (route: URL, signal?: AbortSignal | null) => Response | Promise<Response>) {
  return OpenCode.make({
    baseUrl: "https://opencode.test",
    fetch: Object.assign(
      async (url: URL | RequestInfo, init?: RequestInit) => {
        const route = new URL(String(url))
        expect(route.searchParams.get("location[directory]")).toBe(directory)
        return read(route, init?.signal)
      },
      { preconnect: fetch.preconnect },
    ),
  })
}

test("waits for cold Antigravity discovery and accepts a legacy model ID", async () => {
  let reads = 0
  const sdk = client((route) => {
    if (route.pathname === "/api/provider/antigravity")
      return reads === 0
        ? Response.json({ _tag: "ProviderNotFoundError", providerID, message: "Provider not found" }, { status: 404 })
        : Response.json({ data: { id: providerID, package: "" } })
    expect(route.pathname).toBe("/api/model")
    if (++reads === 1) throw new Error("catalog temporarily unavailable")
    return Response.json({
      data: [{ providerID, id: "gemini", package: "", variants: [{ settings: { acpModelID: model.id } }] }],
    })
  })
  await waitForRunModel(sdk, directory, model, new AbortController().signal, { timeoutMs: 1000, pollMs: 1 })
  expect(reads).toBe(2)
})

test("bounds a stalled Antigravity model catalog request", async () => {
  const sdk = client((route, signal) => {
    if (route.pathname === "/api/provider/antigravity") return Response.json({ data: { id: providerID, package: "" } })
    expect(route.pathname).toBe("/api/model")
    return new Promise((_, reject) => {
      if (signal?.aborted) reject(signal.reason)
      else signal?.addEventListener("abort", () => reject(signal.reason), { once: true })
    })
  })
  await expect(
    waitForRunModel(sdk, directory, model, new AbortController().signal, { timeoutMs: 100 }),
  ).rejects.toThrow("Model antigravity/gemini-high is unavailable; check agy")
})

test("reports definitive catalog errors without retrying", async () => {
  let reads = 0
  const sdk = client((route) => {
    if (route.pathname === "/api/provider/antigravity") return Response.json({ data: { id: providerID, package: "" } })
    expect(route.pathname).toBe("/api/model")
    reads++
    return new Response(null, { status: 403 })
  })
  await expect(
    waitForRunModel(sdk, directory, model, new AbortController().signal, { timeoutMs: 1000 }),
  ).rejects.toThrow("UnexpectedStatus: 403")
  expect(reads).toBe(1)
})
