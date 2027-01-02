/**
 * Internal/experimental per-server remote browser tunnel gateway (not a locked-in stable API).
 * Proxies remote TCP streams (such as `localhost` dev servers) into OpenCode Desktop's in-app
 * browser over a ticket-authenticated, multiplexed binary WebSocket (`tunnel.ws.v1`).
 *
 * Consider moving this tunnel onto `machine` `mux-v1` (`packages/core/src/machine/mux.ts`).
 * Blocked on: `forward` channel implementation (only `bulk-read`/`bulk-write` exist today),
 * Desktop connecting as a `machine` node, and preserving `EgressPolicy` plus small-chunk
 * interleaving for interactive/HMR traffic.
 */
export * as BrowserTunnelGateway from "./index.js"

import { createHash, randomBytes, timingSafeEqual } from "node:crypto"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Clock, Context, Data, Duration, Effect, Layer } from "effect"
import { EgressPolicy } from "./egress-policy.js"
import { StreamMux } from "./stream-mux.js"
import { StreamWire } from "./stream-wire.js"
import { BrowserTunnelHost } from "./tunnel-host.js"

export { BrowserTunnelHost, EgressPolicy, StreamMux, StreamWire }
export type BinarySocket = BrowserTunnelHost.BinarySocket
export const MAX_WS_FRAME_BYTES = StreamWire.MAX_WS_FRAME_BYTES

const DEFAULT_TTL = Duration.seconds(30)
const MAX_PENDING_TICKETS = 2_048
const MAX_CONNECTIONS = 256

export class CapacityError extends Data.TaggedError("BrowserTunnelGateway.CapacityError")<{
  readonly message: string
}> {}

export class ConnectionNotFoundError extends Data.TaggedError("BrowserTunnelGateway.ConnectionNotFoundError")<{
  readonly connectionID: string
  readonly message: string
}> {}

export class GrantDeniedError extends Data.TaggedError("BrowserTunnelGateway.GrantDeniedError")<{
  readonly message: string
}> {}

export class ConnectionOwnedError extends Data.TaggedError("BrowserTunnelGateway.ConnectionOwnedError")<{
  readonly connectionID: string
  readonly message: string
}> {}

export interface IssueInput {
  readonly connectionID: string
  readonly protocol: 1
  readonly principalId?: string
}

export interface ConsumeInput {
  readonly ticket: string
  readonly connectionID: string
  readonly protocol: number
}

export interface ConsumedTicket {
  readonly connectionID: string
  readonly protocol: 1
  readonly principalId?: string
  /** Attaches the upgraded binary WebSocket and resolves once the stream mux closes. */
  readonly attach: (socket: BinarySocket) => Effect.Effect<void>
  /** Idempotently releases the in-flight upgrade reservation if the upgrade ends or aborts. */
  readonly release: () => void
}

export interface GrantInput {
  readonly connectionID: string
  readonly target: EgressPolicy.TunnelTarget
  readonly ports?: readonly number[]
  readonly principalId?: string
}

type TicketEntry = {
  readonly digest: Buffer
  readonly connectionID: string
  readonly protocol: 1
  readonly principalId?: string
  readonly expiresAt: number
}

type ConnectionEntry = {
  readonly principalId?: string
  readonly policy: EgressPolicy.AttachmentPolicy
  readonly pendingTickets: Set<string>
  pendingUpgrades: number
  stream?: StreamMux.ServerMux
}

export interface Interface {
  readonly issueTicket: (
    input: IssueInput,
  ) => Effect.Effect<BrowserTunnelHost.IssuedTicket, CapacityError | ConnectionOwnedError>
  readonly consumeTicket: (input: ConsumeInput) => Effect.Effect<ConsumedTicket | undefined>
  readonly grant: (input: GrantInput) => Effect.Effect<void, ConnectionNotFoundError | GrantDeniedError>
  readonly revokeConnection: (connectionID: string) => Effect.Effect<void>
  readonly revokePrincipal: (principalId: string) => Effect.Effect<number>
  readonly revokeMatching: (predicate: (principalId: string | undefined) => boolean) => Effect.Effect<number>
  readonly addReservedLocalPort: (port: number) => Effect.Effect<void>
  readonly removeReservedLocalPort: (port: number) => Effect.Effect<void>
  readonly reservedLocalPorts: () => ReadonlySet<number>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/BrowserTunnelGateway") {}

function hashTicket(ticket: string) {
  return createHash("sha256").update(ticket, "utf8").digest()
}

export const make = (ttl: Duration.Input = DEFAULT_TTL) =>
  Effect.gen(function* () {
    const ttlMs = Math.max(1_000, Duration.toMillis(Duration.fromInputUnsafe(ttl)))
    const expiresIn = Math.max(1, Math.round(ttlMs / 1_000))
    const tickets = new Map<string, TicketEntry>()
    const connections = new Map<string, ConnectionEntry>()
    const reservedPorts = new Set<number>()
    const pinStore = EgressPolicy.createPinStore()

    const pruneConnection = (connectionID: string) => {
      const entry = connections.get(connectionID)
      if (!entry) return
      if (entry.stream === undefined && entry.pendingTickets.size === 0 && entry.pendingUpgrades === 0) {
        connections.delete(connectionID)
      }
    }

    const removeTicket = (key: string) => {
      const entry = tickets.get(key)
      if (!entry) return undefined
      tickets.delete(key)
      const connection = connections.get(entry.connectionID)
      if (connection) {
        connection.pendingTickets.delete(key)
        pruneConnection(entry.connectionID)
      }
      return entry
    }

    const sweep = (now: number) => {
      for (const [key, entry] of tickets) {
        if (entry.expiresAt <= now) removeTicket(key)
      }
    }

    const issueTicket = Effect.fn("BrowserTunnelGateway.issueTicket")(function* (input: IssueInput) {
      const now = yield* Clock.currentTimeMillis
      sweep(now)
      if (tickets.size >= MAX_PENDING_TICKETS) {
        return yield* new CapacityError({ message: "Too many pending browser tunnel upgrade tickets." })
      }
      const existing = connections.get(input.connectionID)
      if (existing && existing.principalId !== input.principalId) {
        return yield* new ConnectionOwnedError({
          connectionID: input.connectionID,
          message: "Browser tunnel connection belongs to another principal.",
        })
      }
      if (!existing && connections.size >= MAX_CONNECTIONS) {
        return yield* new CapacityError({ message: "Too many active browser tunnel connections." })
      }
      const connection: ConnectionEntry = existing ?? {
        ...(input.principalId !== undefined ? { principalId: input.principalId } : {}),
        policy: EgressPolicy.makePolicy({
          reservedLocalPorts: () => reservedPorts,
          pinStore,
        }),
        pendingTickets: new Set(),
        pendingUpgrades: 0,
      }
      if (!existing) connections.set(input.connectionID, connection)

      const ticket = randomBytes(32).toString("base64url")
      const digest = hashTicket(ticket)
      const key = digest.toString("hex")
      tickets.set(key, {
        digest,
        connectionID: input.connectionID,
        protocol: input.protocol,
        ...(input.principalId !== undefined ? { principalId: input.principalId } : {}),
        expiresAt: now + ttlMs,
      })
      connection.pendingTickets.add(key)
      return {
        ticket,
        expiresIn,
        protocol: input.protocol,
        path: BrowserTunnelHost.BROWSER_TUNNEL_PATH,
      }
    })

    const consumeTicket = Effect.fn("BrowserTunnelGateway.consumeTicket")(function* (input: ConsumeInput) {
      const now = yield* Clock.currentTimeMillis
      sweep(now)
      const digest = hashTicket(input.ticket)
      const key = digest.toString("hex")
      const entry = tickets.get(key)
      if (!entry) return undefined
      if (entry.digest.byteLength !== digest.byteLength || !timingSafeEqual(entry.digest, digest)) {
        return undefined
      }
      if (entry.expiresAt <= now) {
        removeTicket(key)
        return undefined
      }
      if (entry.connectionID !== input.connectionID || entry.protocol !== input.protocol) {
        return undefined
      }
      const connection = connections.get(entry.connectionID)
      if (!connection || connection.principalId !== entry.principalId) {
        removeTicket(key)
        return undefined
      }

      // Reserve the connection across the async WebSocket handshake before removing the single-use ticket.
      connection.pendingUpgrades += 1
      removeTicket(key)

      let released = false
      const release = () => {
        if (released) return
        released = true
        connection.pendingUpgrades = Math.max(0, connection.pendingUpgrades - 1)
        pruneConnection(entry.connectionID)
      }

      const attach = (socket: BinarySocket) =>
        Effect.suspend(() => {
          if (connections.get(entry.connectionID) !== connection) {
            socket.close(BrowserTunnelHost.CLOSE_ATTACHMENT_CLOSED, "connection closed")
            release()
            return Effect.void
          }
          const previous = connection.stream
          const mux = StreamMux.createServerMux(socket, { policy: connection.policy })
          connection.stream = mux
          release()
          if (previous) previous.close(BrowserTunnelHost.CLOSE_ATTACHMENT_REPLACED, "replaced")
          return Effect.promise(() => mux.closed).pipe(
            Effect.asVoid,
            Effect.ensuring(
              Effect.sync(() => {
                if (connection.stream === mux) connection.stream = undefined
                mux.close(BrowserTunnelHost.CLOSE_ATTACHMENT_CLOSED, "connection closed")
                pruneConnection(entry.connectionID)
              }),
            ),
          )
        })

      return {
        connectionID: entry.connectionID,
        protocol: entry.protocol,
        ...(entry.principalId !== undefined ? { principalId: entry.principalId } : {}),
        attach,
        release,
      } satisfies ConsumedTicket
    })

    const grant = Effect.fn("BrowserTunnelGateway.grant")(function* (input: GrantInput) {
      const now = yield* Clock.currentTimeMillis
      sweep(now)
      const connection = connections.get(input.connectionID)
      if (!connection || connection.principalId !== input.principalId) {
        return yield* new ConnectionNotFoundError({
          connectionID: input.connectionID,
          message: "Browser tunnel connection is not active.",
        })
      }
      yield* Effect.try({
        try: () => connection.policy.grant(input.target.host, input.target.port, input.ports ?? []),
        catch: (error) => new GrantDeniedError({ message: error instanceof Error ? error.message : String(error) }),
      })
    })

    const closeConnection = (connectionID: string): boolean => {
      const connection = connections.get(connectionID)
      if (!connection) return false
      connections.delete(connectionID)
      for (const key of Array.from(connection.pendingTickets)) {
        tickets.delete(key)
      }
      connection.pendingTickets.clear()
      const stream = connection.stream
      connection.stream = undefined
      if (stream) stream.close(BrowserTunnelHost.CLOSE_ATTACHMENT_CLOSED, "connection closed")
      return true
    }

    const revokeConnection = Effect.fn("BrowserTunnelGateway.revokeConnection")(function* (connectionID: string) {
      closeConnection(connectionID)
    })

    const revokeMatching = Effect.fn("BrowserTunnelGateway.revokeMatching")(function* (
      predicate: (principalId: string | undefined) => boolean,
    ) {
      let revoked = 0
      for (const [connectionID, connection] of Array.from(connections.entries())) {
        if (!predicate(connection.principalId)) continue
        if (closeConnection(connectionID)) revoked += 1
      }
      for (const [key, entry] of Array.from(tickets.entries())) {
        if (predicate(entry.principalId)) removeTicket(key)
      }
      return revoked
    })

    const revokePrincipal = Effect.fn("BrowserTunnelGateway.revokePrincipal")(function* (principalId: string) {
      return yield* revokeMatching((id) => id === principalId)
    })

    return Service.of({
      issueTicket,
      consumeTicket,
      grant,
      revokeConnection,
      revokePrincipal,
      revokeMatching,
      addReservedLocalPort: (port) =>
        Effect.sync(() => {
          if (Number.isInteger(port) && port >= 1 && port <= 65_535) reservedPorts.add(port)
        }),
      removeReservedLocalPort: (port) =>
        Effect.sync(() => {
          reservedPorts.delete(port)
        }),
      reservedLocalPorts: () => reservedPorts,
    })
  })

const layer = Layer.effect(Service, make())

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
