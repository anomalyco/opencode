export * as DeviceStreamTracker from "./stream-tracker"

import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Fiber, Layer, Scope } from "effect"
import { PASSWORD_PRINCIPAL_ID } from "./auth"

export { PASSWORD_PRINCIPAL_ID }

const LEGACY_TOKEN_HASH_REGEX = /^[0-9a-f]{64}$/

/** Namespaces a worker machine ID so a worker named `password` cannot collide with `PASSWORD_PRINCIPAL_ID`. */
export function workerPrincipalId(machineId: string): string {
  return `worker:${machineId}`
}

/** Whether a tracked principal is gated by the `devices` flag (excludes server password and legacy sessions). */
export function isDevicePrincipal(principalId: string): boolean {
  return (
    principalId !== PASSWORD_PRINCIPAL_ID &&
    !principalId.startsWith("old_") &&
    !LEGACY_TOKEN_HASH_REGEX.test(principalId)
  )
}

export interface TrackedHandle {
  readonly close: () => void
}

/** Wraps a Node Duplex / net.Socket / stream handle for immediate destruction on revocation or shutdown. */
export function fromStream(stream: { readonly destroy: () => unknown }): TrackedHandle {
  return {
    close: () => {
      stream.destroy()
    },
  }
}

/** Wraps an upgraded WebSocket handle (preferring immediate `terminate()` when available). */
export function fromWebSocket(
  socket: {
    readonly terminate?: () => unknown
    readonly close?: (code?: number, reason?: string) => unknown
  },
  code = 1008,
  reason = "revoked",
): TrackedHandle {
  return {
    close: () => {
      if (socket.terminate) {
        socket.terminate()
        return
      }
      socket.close?.(code, reason)
    },
  }
}

/** Wraps a running Effect Fiber (e.g. SSE stream, MCP/PTY loop) so revocation interrupts it immediately. */
export function fromFiber(fiber: Fiber.Fiber<unknown, unknown>): TrackedHandle {
  return {
    close: () => {
      Effect.runFork(Fiber.interrupt(fiber))
    },
  }
}

export interface Interface {
  /** Registers a live stream/socket/fiber handle for `principalId` and returns an idempotent unregister callback. */
  readonly register: (principalId: string, handle: TrackedHandle) => () => void
  /** Scoped helper that registers `handle` for the lifetime of the current `Scope`. */
  readonly track: (principalId: string, handle: TrackedHandle) => Effect.Effect<void, never, Scope.Scope>
  /** Closes every tracked handle for `principalId` immediately and removes them from tracking. */
  readonly revoke: (principalId: string) => number
  /** Closes every tracked handle whose `principalId` matches `predicate` and removes them from tracking. */
  readonly revokeMatching: (predicate: (principalId: string) => boolean) => number
  /** Closes every non-password-principal handle (for live `experimental.server.pair: deny` policy flips). */
  readonly revokeAllPaired: () => number
  /** Closes every tracked handle across all principals (used on server shutdown). */
  readonly closeAll: () => number
  /** Returns the number of currently tracked handles (overall or for a single `principalId`). */
  readonly activeCount: (principalId?: string) => number
}

export class Service extends Context.Service<Service, Interface>()("@opencode/DeviceStreamTracker") {}

function closeSafely(handles: Iterable<TrackedHandle>): number {
  let closed = 0
  for (const handle of handles) {
    closed += 1
    try {
      handle.close()
    } catch {
      // Best-effort close: one broken handle must not block tearing down the rest.
    }
  }
  return closed
}

export function make(): Interface {
  const byPrincipal = new Map<string, Set<TrackedHandle>>()

  const register = (principalId: string, handle: TrackedHandle): (() => void) => {
    let set = byPrincipal.get(principalId)
    if (set === undefined) {
      set = new Set<TrackedHandle>()
      byPrincipal.set(principalId, set)
    }
    set.add(handle)

    let active = true
    return () => {
      if (!active) return
      active = false
      const current = byPrincipal.get(principalId)
      if (current === undefined) return
      current.delete(handle)
      if (current.size === 0) {
        byPrincipal.delete(principalId)
      }
    }
  }

  const track = (principalId: string, handle: TrackedHandle): Effect.Effect<void, never, Scope.Scope> =>
    Effect.asVoid(
      Effect.acquireRelease(
        Effect.sync(() => register(principalId, handle)),
        (unregister) => Effect.sync(unregister),
      ),
    )

  const revoke = (principalId: string): number => {
    const set = byPrincipal.get(principalId)
    if (set === undefined) return 0
    byPrincipal.delete(principalId)
    return closeSafely(set)
  }

  const revokeMatching = (predicate: (principalId: string) => boolean): number => {
    const handles: Array<TrackedHandle> = []
    for (const [principalId, set] of [...byPrincipal.entries()]) {
      if (!predicate(principalId)) continue
      byPrincipal.delete(principalId)
      for (const handle of set) handles.push(handle)
    }
    return closeSafely(handles)
  }

  const revokeAllPaired = (): number => revokeMatching((principalId) => principalId !== PASSWORD_PRINCIPAL_ID)

  const closeAll = (): number => {
    const handles: Array<TrackedHandle> = []
    for (const set of byPrincipal.values()) {
      for (const handle of set) handles.push(handle)
    }
    byPrincipal.clear()
    return closeSafely(handles)
  }

  const activeCount = (principalId?: string): number => {
    if (principalId !== undefined) return byPrincipal.get(principalId)?.size ?? 0
    let total = 0
    for (const set of byPrincipal.values()) total += set.size
    return total
  }

  return Service.of({
    register,
    track,
    revoke,
    revokeMatching,
    revokeAllPaired,
    closeAll,
    activeCount,
  })
}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const tracker = make()
    yield* Effect.addFinalizer(() => Effect.sync(() => void tracker.closeAll()))
    return tracker
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
