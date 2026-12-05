import { describe, expect, test } from "bun:test"
import { probeContextLimits, type UsageProbe } from "../src/plugin/provider/antigravity/index.js"

function makeUsageProbe() {
  let current: number | undefined
  let seq = 0
  let notify: (() => void) | undefined
  const probe: UsageProbe = {
    current: () => current,
    seq: () => seq,
    wait: (afterSeq, ms, signal) => {
      if (seq > afterSeq || signal.aborted) return Promise.resolve()
      return new Promise<void>((resolve) => {
        const done = () => {
          clearTimeout(timer)
          signal.removeEventListener("abort", done)
          if (notify === done) notify = undefined
          resolve()
        }
        notify = done
        signal.addEventListener("abort", done, { once: true })
        const timer = setTimeout(done, ms)
      })
    },
  }
  return {
    probe,
    emit(size: number) {
      current = size
      seq++
      notify?.()
    },
  }
}

describe("ACP discovery context-limit probing", () => {
  test("times out a hanging select, closes the peer, stops further RPCs, and returns partial limits", async () => {
    const usage = makeUsageProbe()
    usage.emit(1_048_576)
    const selected: string[] = []
    let closed = 0
    const agent = {
      select: (id: string) => {
        selected.push(id)
        if (id === "model-hang") return new Promise<void>(() => {})
        return Promise.resolve()
      },
      close: async () => {
        closed++
      },
    }
    const limits = await probeContextLimits(
      agent,
      [
        { id: "a", modelID: "model-a" },
        { id: "hang", modelID: "model-hang" },
        { id: "after", modelID: "model-after" },
      ],
      usage.probe,
      new AbortController().signal,
      { initialMs: 10, modelMs: 10, timeoutMs: 40 },
    )
    expect(limits).toEqual({ a: 1_048_576 })
    expect(selected).toEqual(["model-a", "model-hang"])
    expect(closed).toBe(1)
  })

  test("propagates external cancellation, closes the peer, and stops further select RPCs", async () => {
    const usage = makeUsageProbe()
    usage.emit(1_048_576)
    const selected: string[] = []
    let closed = 0
    const controller = new AbortController()
    const agent = {
      select: (id: string) => {
        selected.push(id)
        if (id === "model-hang") {
          setTimeout(() => controller.abort(new Error("plugin stopped")), 15)
          return new Promise<void>(() => {})
        }
        return Promise.resolve()
      },
      close: async () => {
        closed++
      },
    }
    await expect(
      probeContextLimits(
        agent,
        [
          { id: "a", modelID: "model-a" },
          { id: "hang", modelID: "model-hang" },
          { id: "after", modelID: "model-after" },
        ],
        usage.probe,
        controller.signal,
        { initialMs: 10, modelMs: 10, timeoutMs: 500 },
      ),
    ).rejects.toThrow("plugin stopped")
    expect(selected).toEqual(["model-a", "model-hang"])
    expect(closed).toBe(1)
  })

  test("demonstrates best-effort attribution when a late usage_update arrives during the next model", async () => {
    // ACP usage_update carries no modelId, so a notification delayed past modelMs can be
    // attributed to the following model. Real turn usage_update values stay authoritative
    // and are stored separately so discovery probing never overwrites verified limits.
    const usage = makeUsageProbe()
    usage.emit(1_048_576)
    const agent = {
      select: async (id: string) => {
        if (id === "model-b") {
          setTimeout(() => usage.emit(1_000_000), 30)
        }
      },
      close: async () => {},
    }
    const limits = await probeContextLimits(
      agent,
      [
        { id: "a", modelID: "model-a" },
        { id: "b", modelID: "model-b" },
        { id: "c", modelID: "model-c" },
      ],
      usage.probe,
      new AbortController().signal,
      { initialMs: 10, modelMs: 15, timeoutMs: 500 },
    )
    expect(limits).toEqual({ a: 1_048_576, b: 1_048_576, c: 1_000_000 })
  })
})
