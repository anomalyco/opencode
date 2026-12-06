import type { StreamMux } from "@opencode/plugin-browser/experimental/stream"
import { isRetryableUpgradeError, TunnelUpgradeError } from "./tunnel-client"

export const MAX_PREWARM_ATTEMPTS = 6

const RETRY_BASE_MS = 1_000

const RETRY_MAX_MS = 30_000

export type ReadyWaiter = {
  readonly promise: Promise<void>
  readonly resolve: () => void
  readonly reject: (error: Error) => void
}

export type NetworkState =
  | { readonly status: "pending"; readonly ready: ReadyWaiter }
  | { readonly status: "prewarming"; readonly ready: ReadyWaiter; readonly attempt: number }
  | {
      readonly status: "retrying"
      readonly ready: ReadyWaiter
      readonly attempt: number
      readonly error: TunnelUpgradeError
    }
  | { readonly status: "stream"; readonly mux: StreamMux.ClientMux }
  | { readonly status: "failed"; readonly advertised: boolean; readonly error: TunnelUpgradeError }
  | { readonly status: "legacy"; readonly advertised: boolean }
  | { readonly status: "disposed" }

export type NetworkEvent =
  | { readonly type: "activated"; readonly advertised: boolean; readonly forcedLegacy: boolean }
  | { readonly type: "prewarm.succeeded"; readonly attempt: number; readonly mux: StreamMux.ClientMux }
  | { readonly type: "prewarm.failed"; readonly attempt: number; readonly error: TunnelUpgradeError }
  | { readonly type: "retry.due"; readonly attempt: number }
  | { readonly type: "mux.closed"; readonly code: number; readonly replaced: boolean }
  | { readonly type: "disposed" }

export type NetworkEffect =
  | { readonly type: "prewarm"; readonly attempt: number }
  | { readonly type: "schedule-retry"; readonly attempt: number; readonly delayMs: number }
  | { readonly type: "clear-retry" }
  | { readonly type: "resolve-ready"; readonly ready: ReadyWaiter }
  | { readonly type: "reject-ready"; readonly ready: ReadyWaiter; readonly error: Error }
  | { readonly type: "close-mux"; readonly mux: StreamMux.ClientMux; readonly code: number; readonly reason: string }
  | { readonly type: "reset-pools" }
  | { readonly type: "end-stream"; readonly outcome: "closed" | "replaced" }
  | {
      readonly type: "log"
      readonly event: "prewarm.started" | "prewarm.succeeded" | "prewarm.retrying" | "prewarm.failed" | "mux.closed"
      readonly attempt?: number
      readonly delayMs?: number
      readonly error?: TunnelUpgradeError
      readonly code?: number
      readonly replaced?: boolean
      readonly retryable?: boolean
    }

export function createReadyWaiter(): ReadyWaiter {
  const deferred = Promise.withResolvers<void>()
  // Prewarm may settle before any request waits on it; attach a sink to prevent unhandled rejection.
  void deferred.promise.catch(() => undefined)

  return deferred
}

export function initialNetworkState(): NetworkState {
  return { status: "pending", ready: createReadyWaiter() }
}

export function prewarmBackoffMs(attempt: number): number {
  const shift = Math.min(5, Math.max(0, attempt - 1))

  return Math.min(RETRY_MAX_MS, RETRY_BASE_MS * 2 ** shift)
}

export function canGrantPrivateTarget(state: NetworkState): boolean {
  switch (state.status) {
    case "prewarming":
    case "retrying":
    case "stream":
      return true
    case "failed":
    case "legacy":
      return state.advertised
    case "pending":
    case "disposed":
      return false
  }
}

export function isStreamActive(state: NetworkState): boolean {
  return state.status === "stream" && !state.mux.isClosed()
}

export function networkModeLabel(state: NetworkState): NetworkState["status"] {
  return state.status
}

/**
 * Pure transition for a remote attachment's browser tunnel transport.
 *
 * Unlike the previous one-shot latch, transient prewarm failures retry in-place with capped
 * exponential backoff without tearing down the attachment or rotating the loopback proxy.
 * If retries are exhausted, `end-stream` lets the window re-register cleanly even when no
 * reverse-proxy idle timeout exists on the held `attach` HTTP request. Permanent failures
 * (`auth`, `tls`, `blocked`, `protocol`) remain terminal and never downgrade to legacy RPC.
 */
export type NetworkTransition = {
  readonly state: NetworkState
  readonly effects: readonly NetworkEffect[]
}

export function transitionNetwork(state: NetworkState, event: NetworkEvent): NetworkTransition {
  switch (event.type) {
    case "activated": {
      if (state.status !== "pending") return { state, effects: [] }

      if (event.forcedLegacy || !event.advertised) {
        return {
          state: { status: "legacy", advertised: event.advertised },
          effects: [{ type: "resolve-ready", ready: state.ready }],
        }
      }

      return {
        state: { status: "prewarming", ready: state.ready, attempt: 1 },
        effects: [
          { type: "log", event: "prewarm.started", attempt: 1 },
          { type: "prewarm", attempt: 1 },
        ],
      }
    }

    case "prewarm.succeeded": {
      if (state.status !== "prewarming" || state.attempt !== event.attempt) {
        return {
          state,
          effects: [{ type: "close-mux", mux: event.mux, code: 1000, reason: "stale prewarm" }],
        }
      }

      return {
        state: { status: "stream", mux: event.mux },
        effects: [
          { type: "log", event: "prewarm.succeeded", attempt: event.attempt },
          { type: "resolve-ready", ready: state.ready },
        ],
      }
    }

    case "prewarm.failed": {
      if (state.status !== "prewarming" || state.attempt !== event.attempt) {
        return { state, effects: [] }
      }

      const retryable = isRetryableUpgradeError(event.error)

      if (retryable && event.attempt < MAX_PREWARM_ATTEMPTS) {
        const delayMs = prewarmBackoffMs(event.attempt)

        return {
          state: { status: "retrying", ready: state.ready, attempt: event.attempt, error: event.error },
          effects: [
            {
              type: "log",
              event: "prewarm.retrying",
              attempt: event.attempt,
              delayMs,
              error: event.error,
              retryable: true,
            },
            { type: "schedule-retry", attempt: event.attempt, delayMs },
          ],
        }
      }

      const effects: NetworkEffect[] = [
        { type: "log", event: "prewarm.failed", attempt: event.attempt, error: event.error, retryable },
        { type: "reject-ready", ready: state.ready, error: event.error },
      ]

      if (retryable) {
        effects.push({ type: "end-stream", outcome: "closed" })
      }

      return {
        state: { status: "failed", advertised: true, error: event.error },
        effects,
      }
    }

    case "retry.due": {
      if (state.status !== "retrying" || state.attempt !== event.attempt) {
        return { state, effects: [] }
      }

      const nextAttempt = state.attempt + 1

      return {
        state: { status: "prewarming", ready: state.ready, attempt: nextAttempt },
        effects: [
          { type: "log", event: "prewarm.started", attempt: nextAttempt },
          { type: "prewarm", attempt: nextAttempt },
        ],
      }
    }

    case "mux.closed": {
      if (state.status !== "stream") return { state, effects: [] }

      const error = new TunnelUpgradeError(
        "transport",
        event.replaced ? "Browser attachment was replaced." : "Browser stream tunnel disconnected.",
      )

      return {
        state: { status: "failed", advertised: true, error },
        effects: [
          { type: "reset-pools" },
          { type: "log", event: "mux.closed", code: event.code, replaced: event.replaced },
          { type: "end-stream", outcome: event.replaced ? "replaced" : "closed" },
        ],
      }
    }

    case "disposed": {
      if (state.status === "disposed") return { state, effects: [] }

      const effects: NetworkEffect[] = [{ type: "clear-retry" }]

      if (state.status === "stream") {
        effects.push({ type: "close-mux", mux: state.mux, code: 1000, reason: "desktop detached" })
      }

      if (state.status === "pending" || state.status === "prewarming" || state.status === "retrying") {
        effects.push({ type: "reject-ready", ready: state.ready, error: new Error("Browser attachment closed.") })
      }

      effects.push({ type: "end-stream", outcome: "closed" })

      return { state: { status: "disposed" }, effects }
    }
  }
}
