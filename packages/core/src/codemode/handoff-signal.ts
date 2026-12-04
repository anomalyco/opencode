export * as ServerHandoff from "./handoff-signal.js"

import { Context, Duration, Effect, Layer } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { CodeModeTool } from "./tool.js"

/** The process daemon's ticket lifetime; a Code Mode handoff lasts as long as the ticket it replaces. */
export const TTL = Duration.seconds(120)

/**
 * "This server is handing its Code Mode scripts to the next one." Set by the persistent PTY handoff endpoint whether
 * or not a process daemon exists, so a script with no terminals is still saved instead of being interrupted. Separate
 * from `PersistentPty.handoffPrepared`, which only says a daemon ticket was issued.
 */
export interface Interface {
  /** Starts a handoff whose signal stays active until it expires or is cleared. */
  begin(): void
  clear(): void
  active(): boolean
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ServerHandoff") {}

/** Visible for tests so the clock and lifetime can be controlled. */
export const make = (options: { readonly ttl?: Duration.Input; readonly now?: () => number } = {}) =>
  Effect.sync(() => {
    const ttl = Duration.toMillis(Duration.fromInputUnsafe(options.ttl ?? TTL))
    const now = options.now ?? Date.now
    let expiresAt = 0
    return Service.of({
      begin: () => {
        expiresAt = now() + ttl
      },
      clear: () => {
        expiresAt = 0
      },
      active: () => now() < expiresAt,
    })
  })

const layer = Layer.effect(Service, make())

export const node = makeGlobalNode({ service: Service, layer, deps: [] })

/**
 * Prepares a planned handoff's Code Mode work: every running full Code Mode run gets one attempt to save itself for
 * the next server. The endpoint begins the signal first, so no new full script starts during the pass. Returns
 * whether there were scripts to save, which leaves the daemon the rest of the client's request budget.
 */
// Lazy: this module and the Code Mode tool import each other.
export const prepare: Effect.Effect<boolean> = Effect.suspend(() => CodeModeTool.suspendAll)

/** A failed or abandoned handoff: the snapshots just written have no next server coming, so cancel those runs. */
export const discard: Effect.Effect<void> = Effect.suspend(() => CodeModeTool.discardSaved)
