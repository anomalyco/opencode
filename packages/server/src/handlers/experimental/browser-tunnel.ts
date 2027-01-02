/**
 * Internal/experimental HTTP and WebSocket handlers for the per-server remote browser tunnel.
 * Not a locked-in stable API; may change without compatibility guarantees.
 */
import { NodeHttpServerRequest } from "@effect/platform-node"
import { type WebSocket, WebSocketServer } from "@effect/platform-node-shared/NodeWS"
import { Devices } from "@opencode/core/device"
import { BrowserTunnelGateway } from "@opencode/core/experimental/browser-tunnel/index"
import { ForbiddenError, ServiceUnavailableError } from "@opencode/protocol/errors"
import {
  BROWSER_TUNNEL_CONNECTION_HEADER,
  BROWSER_TUNNEL_PROTOCOL_HEADER,
  BROWSER_TUNNEL_PROTOCOL_VERSION,
  BROWSER_TUNNEL_TICKET_HEADER,
} from "@opencode/protocol/groups/experimental/browser-tunnel"
import { isWebSocketUpgrade } from "@opencode/protocol/groups/device"
import { PTY_CONNECT_TOKEN_HEADER, PTY_CONNECT_TOKEN_HEADER_VALUE } from "@opencode/protocol/groups/pty"
import { Effect, Option, Scope } from "effect"
import { HttpMiddleware, type HttpServerRequest, HttpServerResponse } from "effect/http"
import { IncomingMessage } from "node:http"
import { ServerAuth } from "../../auth"
import { CorsConfig, isAllowedRequestOrigin } from "../../cors"
import { isPrincipalRevoked, principalKey, resolvePrincipal } from "../../middleware/authorization"
import { RemoteAccess } from "../../remote-access"
import { DeviceStreamTracker } from "../../stream-tracker"
import { devicesEnabled } from "../device"

const STOPPING = "1 second"
const CLOSING = "5 seconds"

function toUint8Array(data: unknown): Uint8Array {
  if (data instanceof Uint8Array) return data
  if (data instanceof ArrayBuffer) return new Uint8Array(data)
  if (Array.isArray(data)) {
    const buffers = data.map((part) => (part instanceof Uint8Array ? part : new Uint8Array(part)))
    return Buffer.concat(buffers)
  }
  return new Uint8Array()
}

function adaptWebSocket(ws: WebSocket): BrowserTunnelGateway.BinarySocket {
  return {
    get readyState() {
      return ws.readyState
    },
    get bufferedAmount() {
      return ws.bufferedAmount
    },
    send(data, onWritten) {
      ws.send(data, { binary: true, compress: false }, (error) => onWritten?.(error ?? undefined))
    },
    ping() {
      if (ws.readyState === ws.OPEN) ws.ping()
    },
    close(code, reason) {
      if (ws.readyState === ws.OPEN || ws.readyState === ws.CONNECTING) {
        ws.close(code, reason)
      }
    },
    terminate() {
      ws.terminate()
    },
    onMessage(listener) {
      const handler = (raw: unknown, isBinary: boolean) => {
        if (!isBinary) {
          listener(String(raw))
          return
        }
        listener(toUint8Array(raw))
      }
      ws.on("message", handler)
      // Resume after the mux listener is attached so frames sent immediately after 101 are never lost.
      ws.resume()
      return () => {
        ws.off("message", handler)
      }
    },
    onClose(listener) {
      const handler = (code: number, reason: Buffer) => listener(code, reason.toString("utf8"))
      ws.on("close", handler)
      return () => {
        ws.off("close", handler)
      }
    },
    onError(listener) {
      ws.on("error", listener)
      return () => {
        ws.off("error", listener)
      }
    },
    onPong(listener) {
      ws.on("pong", listener)
      return () => {
        ws.off("pong", listener)
      }
    },
  }
}

const upgradeSocket = (sockets: WebSocketServer, incoming: IncomingMessage) =>
  Effect.acquireRelease(
    Effect.callback<WebSocket, Error>((resume) => {
      const refused = () => resume(Effect.fail(new Error("WebSocket upgrade closed before completion.")))
      if (incoming.socket.destroyed) return refused()
      incoming.socket.once("close", refused)
      sockets.handleUpgrade(incoming, incoming.socket, Buffer.alloc(0), (ws) => {
        incoming.socket.off("close", refused)
        incoming.socket.setNoDelay(true)
        // Pause until the connection's mux installs its message listener.
        ws.pause()
        resume(Effect.succeed(ws))
      })
    }),
    (ws) =>
      Effect.gen(function* () {
        if (ws.readyState === ws.CLOSED) return
        const gone = Effect.callback<void>((resume) => {
          if (ws.readyState === ws.CLOSED) return resume(Effect.void)
          ws.once("close", () => resume(Effect.void))
        })
        ws.close(1001, "server closing")
        if (Option.isNone(yield* Effect.timeoutOption(gone, CLOSING))) ws.terminate()
      }),
  )

/**
 * Narrow experimental routes for per-server remote desktop browser streaming.
 * Mints single-use connection-bound tickets, applies explicit egress grants to an active or
 * pending connection's policy, and upgrades authenticated binary WebSockets into the gateway.
 */
export const makeBrowserTunnel = Effect.gen(function* () {
  const gateway = yield* BrowserTunnelGateway.Service
  const cors = yield* CorsConfig
  const auth = yield* ServerAuth.Config
  const devices = Option.getOrUndefined(yield* Effect.serviceOption(Devices.Service))
  const streamTracker = Option.getOrUndefined(yield* Effect.serviceOption(DeviceStreamTracker.Service))
  const enabled = yield* devicesEnabled
  const policyDenied = yield* RemoteAccess.make
  const scope = yield* Effect.scope

  const requirePrincipalId = Effect.fnUntraced(function* (request: HttpServerRequest.HttpServerRequest) {
    if (!ServerAuth.required(auth)) return undefined
    const principal = yield* resolvePrincipal(request, auth, devices, enabled)
    if (!principal) {
      return yield* new ForbiddenError({ message: "Authentication required" })
    }
    return principalKey(principal)
  })

  const validatePrincipal = Effect.fnUntraced(function* (principalId: string | undefined) {
    if (ServerAuth.required(auth) && principalId === undefined) return 401 as const
    if (principalId === undefined || principalId === ServerAuth.PASSWORD_PRINCIPAL_ID) return undefined
    if (devices && !devices.ready()) return 503 as const
    if (isPrincipalRevoked(principalId, devices)) return 401 as const
    if ((yield* policyDenied) !== undefined) return 403 as const
    if (DeviceStreamTracker.isDevicePrincipal(principalId) && !(yield* enabled)) return 403 as const
    return undefined
  })

  const server = yield* Effect.cached(
    Effect.acquireRelease(
      Effect.sync(
        () =>
          new WebSocketServer({
            noServer: true,
            perMessageDeflate: false,
            maxPayload: BrowserTunnelGateway.MAX_WS_FRAME_BYTES,
          }),
      ),
      (sockets) =>
        Effect.gen(function* () {
          sockets.clients.forEach((ws) => ws.close(1012, "server stopping"))
          const empty = Effect.callback<void>((resume) => sockets.close(() => resume(Effect.void)))
          if (Option.isNone(yield* Effect.timeoutOption(empty, STOPPING))) {
            sockets.clients.forEach((ws) => ws.terminate())
          }
        }),
    ).pipe(Scope.provide(scope)),
  )

  const token = Effect.fn("BrowserTunnelHandler.token")(function* (
    headers: { readonly [PTY_CONNECT_TOKEN_HEADER]?: string | undefined },
    payload: { readonly connectionID: string; readonly protocol: 1 },
    request: HttpServerRequest.HttpServerRequest,
  ) {
    // The custom header forces a CORS preflight, so cross-origin pages cannot mint tickets.
    if (
      headers[PTY_CONNECT_TOKEN_HEADER] !== PTY_CONNECT_TOKEN_HEADER_VALUE ||
      !isAllowedRequestOrigin(request.headers.origin, request.headers.host, cors)
    ) {
      return yield* new ForbiddenError({ message: "Invalid browser tunnel token request" })
    }
    const principalId = yield* requirePrincipalId(request)
    return yield* gateway
      .issueTicket({
        connectionID: payload.connectionID,
        protocol: payload.protocol,
        ...(principalId !== undefined ? { principalId } : {}),
      })
      .pipe(
        Effect.catchTags({
          "BrowserTunnelGateway.CapacityError": (error) =>
            Effect.fail(new ServiceUnavailableError({ message: error.message, service: "browser-tunnel" })),
          "BrowserTunnelGateway.ConnectionOwnedError": (error) =>
            Effect.fail(new ForbiddenError({ message: error.message })),
        }),
      )
  })

  const grant = Effect.fn("BrowserTunnelHandler.grant")(function* (
    payload: {
      readonly connectionID: string
      readonly target: { readonly host: string; readonly port: number }
      readonly ports?: readonly number[] | undefined
    },
    request: HttpServerRequest.HttpServerRequest,
  ) {
    if (!isAllowedRequestOrigin(request.headers.origin, request.headers.host, cors)) {
      return yield* new ForbiddenError({ message: "Invalid browser tunnel grant request" })
    }
    const principalId = yield* requirePrincipalId(request)
    yield* gateway
      .grant({
        connectionID: payload.connectionID,
        target: payload.target,
        ports: payload.ports,
        ...(principalId !== undefined ? { principalId } : {}),
      })
      .pipe(
        Effect.catchTags({
          "BrowserTunnelGateway.ConnectionNotFoundError": (error) =>
            Effect.fail(new ForbiddenError({ message: error.message })),
          "BrowserTunnelGateway.GrantDeniedError": (error) =>
            Effect.fail(new ForbiddenError({ message: error.message })),
        }),
      )
  })

  const connect = Effect.fn("BrowserTunnelHandler.connect")(function* (request: HttpServerRequest.HttpServerRequest) {
    if (!isAllowedRequestOrigin(request.headers.origin, request.headers.host, cors)) {
      return HttpServerResponse.empty({ status: 403 })
    }
    const incoming = NodeHttpServerRequest.toIncomingMessage(request)
    if (!(incoming instanceof IncomingMessage) || !isWebSocketUpgrade(request)) {
      return HttpServerResponse.empty({ status: 400 })
    }

    const url = new URL(request.url, "http://localhost")
    // Ticket must travel exclusively in the upgrade header, never in URLs or query strings.
    if (url.searchParams.has("ticket")) {
      return HttpServerResponse.empty({ status: 403 })
    }
    const ticket = request.headers[BROWSER_TUNNEL_TICKET_HEADER]?.trim()
    if (!ticket) {
      return HttpServerResponse.empty({ status: 403 })
    }

    const connectionID = request.headers[BROWSER_TUNNEL_CONNECTION_HEADER]?.trim()
    const rawProtocol = request.headers[BROWSER_TUNNEL_PROTOCOL_HEADER]?.trim()
    const protocol = rawProtocol ? Number(rawProtocol) : NaN
    if (!connectionID || protocol !== BROWSER_TUNNEL_PROTOCOL_VERSION) {
      return HttpServerResponse.empty({ status: 403 })
    }

    const binding = yield* gateway.consumeTicket({
      ticket,
      connectionID,
      protocol,
    })
    if (!binding) {
      return HttpServerResponse.empty({ status: 403 })
    }

    return yield* Effect.gen(function* () {
      const rejected = yield* validatePrincipal(binding.principalId)
      if (rejected !== undefined) {
        if (rejected === 401 || rejected === 403) {
          yield* gateway.revokeConnection(binding.connectionID)
        }
        return HttpServerResponse.empty({ status: rejected })
      }
      if (Option.isNone(yield* Effect.option(request.upgrade))) {
        return HttpServerResponse.empty({ status: 400 })
      }
      const sockets = yield* server
      const ws = yield* upgradeSocket(sockets, incoming)
      yield* HttpMiddleware.withLoggerDisabled(Effect.void)
      if (streamTracker && binding.principalId !== undefined) {
        yield* streamTracker.track(binding.principalId, {
          close: () => {
            Effect.runFork(gateway.revokeConnection(binding.connectionID))
            ws.terminate()
          },
        })
      }
      // Re-check after the async upgrade and tracker registration to close the revocation race window.
      const postRejected = yield* validatePrincipal(binding.principalId)
      if (postRejected !== undefined) {
        yield* gateway.revokeConnection(binding.connectionID)
        ws.terminate()
        return HttpServerResponse.empty()
      }
      yield* binding.attach(adaptWebSocket(ws))
      return HttpServerResponse.empty()
    }).pipe(
      Effect.scoped,
      Effect.ensuring(Effect.sync(binding.release)),
      Effect.orElseSucceed(() => HttpServerResponse.empty()),
    )
  })

  return { token, grant, connect }
})
