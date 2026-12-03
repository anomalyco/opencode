export * as McpLifecycle from "./lifecycle.js"

import { absurd, type Latch } from "effect"
import type { McpResilience } from "./resilience.js"

export type Starting = {
  readonly _tag: "Starting"
  readonly started: number
  readonly settled: Latch.Latch
  readonly retained?: McpResilience.Retained
  readonly retry?: McpResilience.Retry
}

/**
 * Pure server lifecycle state. Invalid combinations are unrepresentable:
 * - `Disabled` cannot carry retained tools or retry backoff.
 * - `Idle` and `NeedsAuth` cannot carry retry backoff.
 * - `Failed` owns its error alongside optional retained tools and retry backoff.
 */
export type Phase =
  | Starting
  | { readonly _tag: "Idle"; readonly retained?: McpResilience.Retained }
  | { readonly _tag: "Disabled" }
  | { readonly _tag: "NeedsAuth"; readonly error: string; readonly retained?: McpResilience.Retained }
  | {
      readonly _tag: "Failed"
      readonly error: string
      readonly retained?: McpResilience.Retained
      readonly retry?: McpResilience.Retry
    }

export type Transition =
  | { readonly _tag: "Connecting"; readonly started: number; readonly settled: Latch.Latch }
  | { readonly _tag: "Connected" }
  | { readonly _tag: "Settled" }
  | { readonly _tag: "Loaded"; readonly retained: McpResilience.Retained }
  | { readonly _tag: "Retain"; readonly retained?: McpResilience.Retained }
  | { readonly _tag: "ClearRetained" }
  | { readonly _tag: "Reset" }
  | { readonly _tag: "Disabled" }
  | { readonly _tag: "NeedsAuth"; readonly error: string; readonly retained?: McpResilience.Retained }
  | {
      readonly _tag: "Failed"
      readonly error: string
      readonly retained?: McpResilience.Retained
      readonly retry?: McpResilience.Retry
    }

export type OfflineStatus =
  | { readonly status: "pending" }
  | { readonly status: "disabled" }
  | { readonly status: "needs_auth"; readonly error: string }
  | { readonly status: "failed"; readonly error: string }

export const next = (phase: Phase, transition: Transition): Phase => {
  switch (transition._tag) {
    case "Connecting":
      // A server still starting keeps the startup window it began with.
      return (
        starting(phase) ?? {
          _tag: "Starting",
          started: transition.started,
          settled: transition.settled,
          retained: retained(phase),
          retry: retry(phase),
        }
      )
    case "Connected":
      return { _tag: "Idle" }
    case "Settled":
      return phase._tag === "Starting" ? { _tag: "Idle", retained: phase.retained } : phase
    case "Loaded":
      if (phase._tag === "Idle") return { _tag: "Idle", retained: transition.retained }
      if (phase._tag === "Starting") return { ...phase, retained: transition.retained }
      return phase
    case "Retain":
      return { _tag: "Idle", retained: transition.retained }
    case "ClearRetained":
      switch (phase._tag) {
        case "Starting":
          return { ...phase, retained: undefined }
        case "Idle":
          return { _tag: "Idle" }
        case "Failed":
          return { ...phase, retained: undefined }
        case "NeedsAuth":
          return { _tag: "NeedsAuth", error: phase.error }
        case "Disabled":
          return phase
        default:
          return absurd<Phase>(phase)
      }
    case "Reset":
      return { _tag: "Idle" }
    case "Disabled":
      return { _tag: "Disabled" }
    case "NeedsAuth":
      return { _tag: "NeedsAuth", error: transition.error, retained: transition.retained }
    case "Failed":
      return {
        _tag: "Failed",
        error: transition.error,
        retained: transition.retained,
        retry: transition.retry,
      }
    default:
      return absurd<Phase>(transition)
  }
}

/** Leaving an attempt opens its latch, so no one waits out its startup window for nothing. */
export const settle = (phase: Phase): void => {
  switch (phase._tag) {
    case "Starting":
      phase.settled.openUnsafe()
      return
    case "Idle":
    case "Disabled":
    case "NeedsAuth":
    case "Failed":
      return
    default:
      return absurd<void>(phase)
  }
}

export const starting = (phase: Phase): Starting | undefined => {
  switch (phase._tag) {
    case "Starting":
      return phase
    case "Idle":
    case "Disabled":
    case "NeedsAuth":
    case "Failed":
      return undefined
    default:
      return absurd<undefined>(phase)
  }
}

export const disabled = (phase: Phase): boolean => {
  switch (phase._tag) {
    case "Disabled":
      return true
    case "Starting":
    case "Idle":
    case "NeedsAuth":
    case "Failed":
      return false
    default:
      return absurd<boolean>(phase)
  }
}

export const needsAuth = (phase: Phase): boolean => {
  switch (phase._tag) {
    case "NeedsAuth":
      return true
    case "Starting":
    case "Idle":
    case "Disabled":
    case "Failed":
      return false
    default:
      return absurd<boolean>(phase)
  }
}

export const retained = (phase: Phase): McpResilience.Retained | undefined => {
  switch (phase._tag) {
    case "Starting":
    case "Idle":
    case "NeedsAuth":
    case "Failed":
      return phase.retained
    case "Disabled":
      return undefined
    default:
      return absurd<McpResilience.Retained | undefined>(phase)
  }
}

export const retry = (phase: Phase): McpResilience.Retry | undefined => {
  switch (phase._tag) {
    case "Starting":
    case "Failed":
      return phase.retry
    case "Idle":
    case "Disabled":
    case "NeedsAuth":
      return undefined
    default:
      return absurd<McpResilience.Retry | undefined>(phase)
  }
}

export const offline = (phase: Phase): OfflineStatus => {
  switch (phase._tag) {
    case "Starting":
    case "Idle":
      return { status: "pending" }
    case "Disabled":
      return { status: "disabled" }
    case "NeedsAuth":
      return { status: "needs_auth", error: phase.error }
    case "Failed":
      return { status: "failed", error: phase.error }
    default:
      return absurd<OfflineStatus>(phase)
  }
}

export const unavailable = (server: string, phase: Phase): string => {
  switch (phase._tag) {
    case "Failed":
      if (phase.retry)
        return `MCP server "${server}" lost its connection: ${phase.error}. It reconnects on the next call; try again shortly.`
      return `MCP server "${server}" is not connected: ${phase.error}. Reconnect it from /mcps.`
    case "NeedsAuth":
      return `MCP server "${server}" needs authentication: ${phase.error}. Sign in from /mcps.`
    case "Disabled":
      return `MCP server "${server}" is disabled.`
    case "Starting":
    case "Idle":
      return `MCP server "${server}" is not connected.`
    default:
      return absurd<string>(phase)
  }
}
