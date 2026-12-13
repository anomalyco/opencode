import { describe, expect, test } from "bun:test"
import type { StreamMux } from "@opencode/plugin-browser/experimental/stream"
import {
  canGrantPrivateTarget,
  initialNetworkState,
  isStreamActive,
  MAX_PREWARM_ATTEMPTS,
  prewarmBackoffMs,
  transitionNetwork,
  type NetworkState,
} from "./network-machine"
import { TunnelUpgradeError } from "./tunnel-client"

function stubMux(): StreamMux.ClientMux {
  let closed = false

  return {
    openStream: () => Promise.reject(new Error("unused")),
    close: () => {
      closed = true
    },
    isClosed: () => closed,
    activeStreams: () => 0,
    bufferedBytes: () => 0,
    ping: () => Promise.resolve(0),
    closed: new Promise(() => undefined),
  }
}

describe("network-machine prewarm retry and lifecycle", () => {
  test("retries transient prewarm failures in-place and resolves waiting callers once connected", async () => {
    let state: NetworkState = initialNetworkState()
    const ready = state.status === "pending" ? state.ready : undefined

    if (!ready) throw new Error("expected pending state")

    const act = transitionNetwork(state, { type: "activated", advertised: true, forcedLegacy: false })
    state = act.state
    expect(state.status).toBe("prewarming")
    expect(canGrantPrivateTarget(state)).toBe(true)

    const transient = new TunnelUpgradeError("transport", "HTTP 502", 502)
    const fail1 = transitionNetwork(state, { type: "prewarm.failed", attempt: 1, error: transient })
    state = fail1.state
    expect(state.status).toBe("retrying")
    expect(fail1.effects).toContainEqual({ type: "schedule-retry", attempt: 1, delayMs: prewarmBackoffMs(1) })
    expect(fail1.effects.some((e) => e.type === "reject-ready" || e.type === "end-stream")).toBe(false)

    // Stale failure or retry timer from wrong attempt is ignored.
    const stale = transitionNetwork(state, { type: "retry.due", attempt: 99 })
    expect(stale.state).toBe(state)
    expect(stale.effects).toEqual([])

    const retry = transitionNetwork(state, { type: "retry.due", attempt: 1 })
    state = retry.state
    expect(state.status).toBe("prewarming")
    expect(retry.effects).toContainEqual({ type: "prewarm", attempt: 2 })

    const mux = stubMux()
    const ok = transitionNetwork(state, { type: "prewarm.succeeded", attempt: 2, mux })
    state = ok.state
    expect(state.status).toBe("stream")
    expect(isStreamActive(state)).toBe(true)
    expect(ok.effects).toContainEqual({ type: "resolve-ready", ready })
    ready.resolve()
    await ready.promise
  })

  test("permanent auth/tls/blocked/protocol errors latch failed immediately without retry or end-stream", () => {
    const permanentKinds = ["auth", "tls", "blocked", "protocol"] as const

    for (const kind of permanentKinds) {
      let state = initialNetworkState()
      state = transitionNetwork(state, { type: "activated", advertised: true, forcedLegacy: false }).state
      const error = new TunnelUpgradeError(kind, "permanent failure")
      const failed = transitionNetwork(state, { type: "prewarm.failed", attempt: 1, error })
      expect(failed.state.status).toBe("failed")
      expect(failed.effects.some((e) => e.type === "schedule-retry")).toBe(false)
      expect(failed.effects.some((e) => e.type === "end-stream")).toBe(false)
      expect(failed.effects.some((e) => e.type === "reject-ready")).toBe(true)
    }
  })

  test("exhausting transient prewarm retries fails and emits end-stream so the window can re-register", () => {
    let state = initialNetworkState()
    state = transitionNetwork(state, { type: "activated", advertised: true, forcedLegacy: false }).state
    const transient = new TunnelUpgradeError("transport", "HTTP 503", 503)

    for (let attempt = 1; attempt < MAX_PREWARM_ATTEMPTS; attempt += 1) {
      const f = transitionNetwork(state, { type: "prewarm.failed", attempt, error: transient })
      expect(f.state.status).toBe("retrying")
      state = transitionNetwork(f.state, { type: "retry.due", attempt }).state
    }

    const final = transitionNetwork(state, { type: "prewarm.failed", attempt: MAX_PREWARM_ATTEMPTS, error: transient })
    expect(final.state.status).toBe("failed")
    expect(final.effects).toContainEqual({ type: "end-stream", outcome: "closed" })
    expect(final.effects.some((e) => e.type === "reject-ready")).toBe(true)
  })

  test("dispose during retrying clears timers, rejects waiters, and closes late prewarm sockets", () => {
    let state = initialNetworkState()
    state = transitionNetwork(state, { type: "activated", advertised: true, forcedLegacy: false }).state
    state = transitionNetwork(state, {
      type: "prewarm.failed",
      attempt: 1,
      error: new TunnelUpgradeError("transport", "reset"),
    }).state
    expect(state.status).toBe("retrying")

    const disposed = transitionNetwork(state, { type: "disposed" })
    state = disposed.state
    expect(state.status).toBe("disposed")
    expect(disposed.effects.some((e) => e.type === "clear-retry")).toBe(true)
    expect(disposed.effects.some((e) => e.type === "reject-ready")).toBe(true)

    const lateMux = stubMux()
    const late = transitionNetwork(state, { type: "prewarm.succeeded", attempt: 1, mux: lateMux })
    expect(late.effects).toEqual([{ type: "close-mux", mux: lateMux, code: 1000, reason: "stale prewarm" }])
  })
})
