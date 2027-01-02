/**
 * Direct HTTP pairing (`POST /api/experimental/pair/join`) and WebSocket worker transport
 * (`GET /api/experimental/device/direct`) for `opencode-link --server <url>`.
 *
 * Bypasses `blood-p2p`, relays, STUN, and UDP entirely. Control connections authenticate with a
 * 1-RTT mutual Ed25519 challenge-response and then carry the standard `opencode-link/1`
 * 4-byte-BE length-prefixed JSON stream over binary WebSocket frames, plus `{ type: "bulk", token }`
 * text frames to ask the worker to open one short-lived WebSocket per bulk file stream
 * (`?bulk=<token>`). On bulk WebSockets, binary frames carry raw `Link.ByteStream` bytes, text
 * `"fin"` signals half-close (EOF), and text `"rst:<code>"` (or close before `"fin"`) signals reset.
 */
import { NodeHttpServerRequest } from "@effect/platform-node"
import { type WebSocket, WebSocketServer } from "@effect/platform-node-shared/NodeWS"
import { Devices } from "@opencode/core/device"
import { Identity } from "@opencode/core/machine/identity"
import { Link } from "@opencode/core/machine/link"
import { Machines } from "@opencode/core/machine/machines"
import {
  ConflictError,
  ForbiddenError,
  InvalidRequestError,
  ServiceUnavailableError,
  UnauthorizedError,
} from "@opencode/protocol/errors"
import { DEVICE_DIRECT_BULK_QUERY, isWebSocketUpgrade } from "@opencode/protocol/groups/device"
import type { Device } from "@opencode/schema/device"
import { Cause, Deferred, Effect, Exit, Option, Queue, Schema, Scope } from "effect"
import { HttpEffect, HttpMiddleware, type HttpServerRequest, HttpServerResponse } from "effect/http"
import { randomBytes } from "node:crypto"
import { IncomingMessage } from "node:http"
import { CorsConfig, isAllowedRequestOrigin } from "../cors"
import { ServerPairing } from "../pairing"
import { RemoteAccess } from "../remote-access"
import { DeviceStreamTracker } from "../stream-tracker"
import { devicesEnabled } from "./device"

const PAIR_JOIN_DOMAIN = Buffer.from("opencode-link-direct.v1.pair-join\0", "utf8")
const WORKER_AUTH_DOMAIN = Buffer.from("opencode-link-direct.v1.worker-auth\0", "utf8")
const SERVER_AUTH_DOMAIN = Buffer.from("opencode-link-direct.v1.server-auth\0", "utf8")

const MAX_WS_PAYLOAD = 1024 * 1024
const MAX_FRAME_BYTES = 65_497
const BULK_HIGH_WATER = 512 * 1024
const BULK_LOW_WATER = 256 * 1024
const CONTROL_HIGH_WATER = 512 * 1024
const CONTROL_LOW_WATER = 256 * 1024
const CONTROL_MAX_QUEUED_BYTES = 4 * 1024 * 1024
const MAX_UNAUTHED_UPGRADES = 64
const AUTH_TIMEOUT_MS = 10_000
const BULK_ATTACH_TIMEOUT_MS = 10_000
const PING_INTERVAL_MS = 20_000
const PONG_TIMEOUT_MS = 20_000
const CLOSE_GRACE_MS = 200
const STOPPING = "1 second"
const CLOSING = "5 seconds"

export const CLOSE_AUTH_FAILED = 4400
export const CLOSE_REVOKED = 4401
export const CLOSE_WRONG_ROLE = 4402
export const CLOSE_POLICY = 4403
export const CLOSE_HELLO_REFUSED = 4409
export const CLOSE_BULK_RESET = 4410

const HEX_64 = /^[0-9a-f]{64}$/
const HEX_128 = /^[0-9a-f]{128}$/

const WorkerAuthMessage = Schema.Struct({
  type: Schema.Literal("auth"),
  key: Schema.String.check(Schema.isPattern(HEX_64)),
  nonce: Schema.String.check(Schema.isPattern(HEX_64)),
  sig: Schema.String.check(Schema.isPattern(HEX_128)),
})
const decodeWorkerAuth = Schema.decodeUnknownOption(Schema.fromJsonString(WorkerAuthMessage))

function pairJoinMessage(code: string): Uint8Array {
  return Buffer.concat([PAIR_JOIN_DOMAIN, Buffer.from(code, "utf8")])
}

function workerAuthMessage(serverNonce: Uint8Array, workerNonce: Uint8Array, serverPub: Uint8Array): Uint8Array {
  return Buffer.concat([WORKER_AUTH_DOMAIN, serverNonce, workerNonce, serverPub])
}

function serverAuthMessage(workerNonce: Uint8Array, serverNonce: Uint8Array, workerPub: Uint8Array): Uint8Array {
  return Buffer.concat([SERVER_AUTH_DOMAIN, workerNonce, serverNonce, workerPub])
}

function toUint8Array(data: unknown): Uint8Array {
  if (data instanceof Uint8Array) return data
  if (data instanceof ArrayBuffer) return new Uint8Array(data)
  if (Array.isArray(data)) {
    return Buffer.concat(data.map((part) => (part instanceof Uint8Array ? part : new Uint8Array(part))))
  }
  return new Uint8Array()
}

function closeWithFallback(ws: WebSocket, code: number, reason: string) {
  if (ws.readyState === ws.CLOSED) return
  if (ws.readyState === ws.OPEN || ws.readyState === ws.CONNECTING) {
    try {
      ws.close(code, reason)
    } catch {
      ws.terminate()
      return
    }
  }
  const timer = setTimeout(() => {
    if (ws.readyState !== ws.CLOSED) ws.terminate()
  }, CLOSE_GRACE_MS)
  timer.unref()
  ws.once("close", () => clearTimeout(timer))
}

function sendBinary(ws: WebSocket, data: Uint8Array): Promise<void> {
  return new Promise((resolve, reject) => {
    if (ws.readyState !== ws.OPEN) {
      reject(new Error("WebSocket is not open"))
      return
    }
    ws.send(data, { binary: true, compress: false }, (error) => {
      if (error) {
        reject(error)
        return
      }
      resolve()
    })
  })
}

function sendText(ws: WebSocket, text: string): Promise<void> {
  return new Promise((resolve, reject) => {
    if (ws.readyState !== ws.OPEN) {
      reject(new Error("WebSocket is not open"))
      return
    }
    ws.send(text, { binary: false, compress: false }, (error) => {
      if (error) {
        reject(error)
        return
      }
      resolve()
    })
  })
}

function startKeepalive(ws: WebSocket): () => void {
  let pongTimer: ReturnType<typeof setTimeout> | undefined
  let stopped = false

  const clearPong = () => {
    if (pongTimer !== undefined) {
      clearTimeout(pongTimer)
      pongTimer = undefined
    }
  }

  const onPong = () => clearPong()
  ws.on("pong", onPong)

  const pingTimer = setInterval(() => {
    if (stopped || ws.readyState !== ws.OPEN || pongTimer !== undefined) return
    pongTimer = setTimeout(() => {
      pongTimer = undefined
      if (!stopped && ws.readyState !== ws.CLOSED) ws.terminate()
    }, PONG_TIMEOUT_MS)
    pongTimer.unref()
    try {
      ws.ping()
    } catch {
      clearPong()
      ws.terminate()
    }
  }, PING_INTERVAL_MS)
  pingTimer.unref()

  const stop = () => {
    if (stopped) return
    stopped = true
    clearInterval(pingTimer)
    clearPong()
    ws.off("pong", onPong)
  }
  ws.once("close", stop)
  return stop
}

function waitForClose(ws: WebSocket): Effect.Effect<void> {
  return Effect.callback<void>((resume) => {
    if (ws.readyState === ws.CLOSED) return resume(Effect.void)
    const onClose = () => resume(Effect.void)
    ws.once("close", onClose)
    return Effect.sync(() => {
      ws.off("close", onClose)
    })
  })
}

function upgradeSocket(sockets: WebSocketServer, incoming: IncomingMessage, skipClose?: () => boolean) {
  return Effect.acquireRelease(
    Effect.callback<WebSocket, Error>((resume) => {
      const refused = () => resume(Effect.fail(new Error("WebSocket upgrade closed before completion.")))
      if (incoming.socket.destroyed) return refused()
      incoming.socket.once("close", refused)
      sockets.handleUpgrade(incoming, incoming.socket, Buffer.alloc(0), (ws) => {
        incoming.socket.off("close", refused)
        incoming.socket.setNoDelay(true)
        // Pause until the handler attaches its message listener so early frames are never lost.
        ws.pause()
        resume(Effect.succeed(ws))
      })
    }),
    (ws) =>
      Effect.gen(function* () {
        if (ws.readyState === ws.CLOSED) return
        if (!skipClose?.() && (ws.readyState === ws.OPEN || ws.readyState === ws.CONNECTING)) {
          ws.close(1001, "server closing")
        }
        if (Option.isNone(yield* Effect.timeoutOption(waitForClose(ws), CLOSING))) {
          ws.terminate()
        }
      }),
  )
}

function parseResetCode(raw: string): Link.ResetCode {
  const value = Number(raw)
  if (Number.isInteger(value) && value >= Link.ResetCode.Cancel && value <= Link.ResetCode.Superseded) {
    return value as Link.ResetCode
  }
  return Link.ResetCode.IoError
}

interface PendingBulk {
  readonly principalId: string
  readonly attach: (ws: WebSocket) => void
  readonly cancel: (reason: string) => void
}

/**
 * Creates a `Link.ByteStream` backed by a worker-dialed bulk WebSocket that attaches once the
 * worker receives `{ type: "bulk", token }` on its control WebSocket.
 */
function createBulkStream(options: {
  readonly token: string
  readonly principalId: string
  readonly onRemovePending: () => void
  readonly onSocketOpen: (ws: WebSocket) => void
  readonly onSocketClose: (ws: WebSocket) => void
}): { readonly stream: Link.ByteStream; readonly pending: PendingBulk } {
  type ReadWaiter = {
    readonly resolve: (chunk: Uint8Array | null) => void
    readonly reject: (error: Error) => void
  }

  let socket: WebSocket | undefined
  let attachResolve: ((ws: WebSocket) => void) | undefined
  let attachReject: ((error: Error) => void) | undefined
  const attached = new Promise<WebSocket>((resolve, reject) => {
    attachResolve = resolve
    attachReject = reject
  })
  // Avoid unhandled rejection if the stream is reset before any write/read awaits `attached`.
  attached.catch(() => {})

  const queue: Uint8Array[] = []
  let queuedBytes = 0
  let paused = false
  const waiters: ReadWaiter[] = []
  let localFin = false
  let remoteFin = false
  let failure: Error | undefined
  let finished = false
  let writeChain: Promise<void> = Promise.resolve()

  const maybeCloseClean = () => {
    if (finished || !localFin || !remoteFin || !socket) return
    finished = true
    closeWithFallback(socket, 1000, "done")
  }

  const fail = (error: Error, closeCode?: number) => {
    if (failure !== undefined) return
    failure = error
    clearTimeout(attachTimer)
    options.onRemovePending()
    attachReject?.(error)
    attachResolve = undefined
    attachReject = undefined
    while (waiters.length > 0) {
      waiters.shift()!.reject(error)
    }
    if (socket && !finished) {
      finished = true
      if (closeCode !== undefined) {
        closeWithFallback(socket, closeCode, "reset")
      } else {
        socket.terminate()
      }
    }
  }

  const attachTimer = setTimeout(() => {
    fail(new Link.BulkError({ code: Link.ResetCode.IoError, message: "bulk stream attach timed out" }))
  }, BULK_ATTACH_TIMEOUT_MS)
  attachTimer.unref()

  const sendFin = (ws: WebSocket) => {
    writeChain = writeChain
      .then(() => {
        if (failure !== undefined || ws.readyState !== ws.OPEN) return
        return sendText(ws, "fin")
      })
      .then(
        () => maybeCloseClean(),
        (error) => {
          if (!remoteFin) {
            fail(new Link.BulkError({ code: Link.ResetCode.IoError, message: String(error) }))
          }
        },
      )
  }

  const attach = (ws: WebSocket) => {
    clearTimeout(attachTimer)
    options.onRemovePending()
    if (failure !== undefined) {
      closeWithFallback(ws, CLOSE_BULK_RESET, "cancelled")
      return
    }
    socket = ws
    options.onSocketOpen(ws)

    ws.on("message", (raw: unknown, isBinary: boolean) => {
      if (failure !== undefined) return
      if (!isBinary) {
        const text = String(raw)
        if (text === "fin") {
          remoteFin = true
          while (waiters.length > 0) {
            waiters.shift()!.resolve(null)
          }
          maybeCloseClean()
          return
        }
        if (text.startsWith("rst:")) {
          const code = parseResetCode(text.slice(4))
          fail(new Link.BulkError({ code, message: `bulk stream reset (${code})` }), CLOSE_BULK_RESET)
          return
        }
        fail(
          new Link.BulkError({ code: Link.ResetCode.ProtocolError, message: "unexpected bulk control frame" }),
          CLOSE_BULK_RESET,
        )
        return
      }
      if (remoteFin) return
      const chunk = toUint8Array(raw)
      if (chunk.byteLength === 0) return
      const waiter = waiters.shift()
      if (waiter) {
        waiter.resolve(chunk)
        return
      }
      queue.push(chunk)
      queuedBytes += chunk.byteLength
      if (!paused && queuedBytes >= BULK_HIGH_WATER) {
        paused = true
        ws.pause()
      }
    })

    ws.on("error", (error) => {
      if (!remoteFin) {
        fail(new Link.BulkError({ code: Link.ResetCode.IoError, message: error.message }))
      }
    })

    ws.on("close", (code, reason) => {
      options.onSocketClose(ws)
      finished = true
      if (remoteFin) {
        while (waiters.length > 0) {
          waiters.shift()!.resolve(null)
        }
        return
      }
      const detail = reason.length > 0 ? reason.toString("utf8") : `code ${code}`
      fail(new Link.BulkError({ code: Link.ResetCode.IoError, message: `bulk stream closed before EOF (${detail})` }))
    })

    ws.resume()
    attachResolve?.(ws)
    attachResolve = undefined
    attachReject = undefined
    if (localFin) sendFin(ws)
  }

  const stream: Link.ByteStream = {
    write(bytes: Uint8Array): Promise<void> {
      if (failure !== undefined) return Promise.reject(failure)
      if (localFin) return Promise.reject(new Error("bulk stream already closed for writing"))
      const copy = bytes.byteLength === 0 ? bytes : new Uint8Array(bytes)
      const next = writeChain.then(async () => {
        if (failure !== undefined) throw failure
        if (copy.byteLength === 0) return
        const ws = await attached
        if (failure !== undefined) throw failure
        await sendBinary(ws, copy)
      })
      writeChain = next.catch(() => {})
      return next
    },
    read(): Promise<Uint8Array | null> {
      if (queue.length > 0) {
        const chunk = queue.shift()!
        queuedBytes -= chunk.byteLength
        if (paused && queuedBytes <= BULK_LOW_WATER && socket) {
          paused = false
          socket.resume()
        }
        return Promise.resolve(chunk)
      }
      if (failure !== undefined) return Promise.reject(failure)
      if (remoteFin) return Promise.resolve(null)
      return new Promise((resolve, reject) => {
        waiters.push({ resolve, reject })
      })
    },
    close() {
      if (localFin || failure !== undefined) return
      localFin = true
      if (socket) sendFin(socket)
    },
    reset(code = Link.ResetCode.Cancel) {
      if (finished || failure !== undefined) return
      const resetCode = parseResetCode(String(code))
      if (socket && socket.readyState === socket.OPEN) {
        void sendText(socket, `rst:${resetCode}`).catch(() => {})
      }
      fail(new Link.BulkError({ code: resetCode, message: `bulk stream reset (${resetCode})` }), CLOSE_BULK_RESET)
    },
  }

  return {
    stream,
    pending: {
      principalId: options.principalId,
      attach,
      cancel: (reason) => {
        fail(new Link.BulkError({ code: Link.ResetCode.Superseded, message: reason }), CLOSE_BULK_RESET)
      },
    },
  }
}

function readWorkerAuth(ws: WebSocket): Effect.Effect<typeof WorkerAuthMessage.Type | undefined> {
  return Effect.callback<typeof WorkerAuthMessage.Type | undefined>((resume) => {
    let settled = false
    const done = (value: typeof WorkerAuthMessage.Type | undefined) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      ws.off("message", onMessage)
      ws.off("close", onClose)
      ws.off("error", onClose)
      resume(Effect.succeed(value))
    }
    const onMessage = (raw: unknown, isBinary: boolean) => {
      if (isBinary) return done(undefined)
      const decoded = decodeWorkerAuth(String(raw))
      // Pause again until the control carrier attaches its message listener.
      ws.pause()
      done(Option.getOrUndefined(decoded))
    }
    const onClose = () => done(undefined)
    const timer = setTimeout(() => done(undefined), AUTH_TIMEOUT_MS)
    timer.unref()
    ws.on("message", onMessage)
    ws.once("close", onClose)
    ws.once("error", onClose)
    ws.resume()
    return Effect.sync(() => {
      settled = true
      clearTimeout(timer)
      ws.off("message", onMessage)
      ws.off("close", onClose)
      ws.off("error", onClose)
    })
  })
}

export const makeDeviceDirect = Effect.gen(function* () {
  const enabled = yield* devicesEnabled
  const devices = yield* Devices.Service
  const machines = yield* Machines.Service
  const identity = yield* Identity.Service
  const pairing = yield* ServerPairing.Service
  const streamTracker = yield* DeviceStreamTracker.Service
  const cors = yield* CorsConfig
  const policyDenied = yield* RemoteAccess.make
  const scope = yield* Effect.scope

  const pendingBulks = new Map<string, PendingBulk>()
  let unauthedUpgrades = 0

  const server = yield* Effect.cached(
    Effect.acquireRelease(
      Effect.sync(
        () =>
          new WebSocketServer({
            noServer: true,
            perMessageDeflate: false,
            maxPayload: MAX_WS_PAYLOAD,
          }),
      ),
      (sockets) =>
        Effect.gen(function* () {
          for (const entry of [...pendingBulks.values()]) entry.cancel("server stopping")
          pendingBulks.clear()
          sockets.clients.forEach((ws) => ws.close(1012, "server stopping"))
          const empty = Effect.callback<void>((resume) => sockets.close(() => resume(Effect.void)))
          if (Option.isNone(yield* Effect.timeoutOption(empty, STOPPING))) {
            sockets.clients.forEach((ws) => ws.terminate())
          }
        }),
    ).pipe(Scope.provide(scope)),
  )

  const checkAllowed = Effect.gen(function* () {
    if (!(yield* enabled)) {
      return yield* new ForbiddenError({ message: "Devices are disabled; enable experimental.devices" })
    }
    const denied = yield* policyDenied
    if (denied !== undefined) {
      return yield* new ForbiddenError({ message: denied })
    }
  })

  const pairJoin = Effect.fn("DeviceDirectHandler.pairJoin")(function* (payload: Device.PairJoinPayload) {
    yield* HttpEffect.appendPreResponseHandler((_request, response) =>
      Effect.succeed(HttpServerResponse.setHeader(response, "cache-control", "private, no-store")),
    )
    yield* checkAllowed

    const code = pairing.normalizeCodeForRedirect(payload.code)
    if (!ServerPairing.PAIR_TOKEN_REGEX.test(code)) {
      return yield* new UnauthorizedError({ message: "Pairing code is invalid, expired, or already used" })
    }

    const keyBytes = new Uint8Array(Buffer.from(payload.key, "hex"))
    const sigBytes = new Uint8Array(Buffer.from(payload.sig, "hex"))
    if (!Identity.verify(keyBytes, pairJoinMessage(code), sigBytes)) {
      return yield* new UnauthorizedError({ message: "Invalid pairing signature" })
    }

    const serverPubBytes = yield* identity.publicKey().pipe(
      Effect.mapError((error) => new ServiceUnavailableError({ message: error.message, service: "identity" })),
    )

    const reserved = yield* pairing.reserveByCode(code)
    if (!reserved) {
      return yield* new UnauthorizedError({ message: "Pairing code is invalid, expired, or already used" })
    }

    const preDenied = yield* policyDenied
    if (preDenied !== undefined || !(yield* enabled)) {
      yield* pairing.cancel(reserved.id, preDenied !== undefined ? "policy" : "cancelled")
      return yield* new ForbiddenError({
        message: preDenied ?? "Devices are disabled; enable experimental.devices",
      })
    }

    const enrolled = yield* devices
      .enrollP2pDevice({
        key: keyBytes,
        role: "worker",
        name: payload.name,
        platform: payload.platform,
        ...(reserved.workerName !== undefined ? { fixedWorkerName: reserved.workerName } : {}),
      })
      .pipe(
        Effect.tapError(() => pairing.cancel(reserved.id, "cancelled")),
        Effect.catchTags({
          "Devices.KeyAlreadyPaired": () =>
            Effect.fail(
              new ConflictError({
                message: "This worker key is already paired with a different device or name.",
                resource: payload.key,
              }),
            ),
          "Devices.InvalidKey": () =>
            Effect.fail(
              new InvalidRequestError({
                message: "Invalid Ed25519 worker public key.",
                kind: "invalid_key",
                field: "key",
              }),
            ),
          "Devices.InvalidRole": () =>
            Effect.fail(
              new InvalidRequestError({
                message: "Invalid device role.",
                kind: "invalid_role",
                field: "role",
              }),
            ),
        }),
      )

    const rollback = enrolled.alreadyEnrolled ? Effect.void : devices.remove(enrolled.id).pipe(Effect.ignore)

    const postDenied = yield* policyDenied
    if (postDenied !== undefined || !(yield* enabled)) {
      yield* rollback
      yield* pairing.cancel(reserved.id, postDenied !== undefined ? "policy" : "cancelled")
      return yield* new ForbiddenError({
        message: postDenied ?? "Devices are disabled; enable experimental.devices",
      })
    }

    const consumed = yield* pairing.consumeP2p(
      reserved.id,
      { id: enrolled.id, name: enrolled.assignedName, capability: "worker" },
      reserved.claimId,
    )
    if (!consumed) {
      yield* rollback
      return yield* new UnauthorizedError({ message: "Pairing code is invalid, expired, or already used" })
    }

    return {
      data: {
        id: enrolled.id,
        name: enrolled.assignedName,
        serverPub: Buffer.from(serverPubBytes).toString("hex"),
      },
    }
  })

  const connectBulk = Effect.fnUntraced(function* (
    request: HttpServerRequest.HttpServerRequest,
    incoming: IncomingMessage,
    token: string,
  ) {
    const pending = pendingBulks.get(token)
    if (!pending) return HttpServerResponse.empty({ status: 404 })
    pendingBulks.delete(token)

    let attached = false
    return yield* Effect.gen(function* () {
      if (!(yield* enabled) || (yield* policyDenied) !== undefined) {
        return HttpServerResponse.empty({ status: 403 })
      }
      if (Option.isNone(yield* Effect.option(request.upgrade))) {
        return HttpServerResponse.empty({ status: 400 })
      }
      const sockets = yield* server
      const ws = yield* upgradeSocket(sockets, incoming)
      yield* HttpMiddleware.withLoggerDisabled(Effect.void)
      yield* streamTracker.track(pending.principalId, {
        close: () => ws.terminate(),
      })
      if (!(yield* enabled) || (yield* policyDenied) !== undefined) {
        ws.terminate()
        return HttpServerResponse.empty()
      }
      attached = true
      pending.attach(ws)
      yield* waitForClose(ws)
      return HttpServerResponse.empty()
    }).pipe(
      Effect.scoped,
      Effect.ensuring(
        Effect.sync(() => {
          if (!attached) pending.cancel("bulk stream upgrade failed")
        }),
      ),
      Effect.orElseSucceed(() => HttpServerResponse.empty()),
    )
  })

  const connect = Effect.fn("DeviceDirectHandler.connect")(function* (request: HttpServerRequest.HttpServerRequest) {
    if (request.headers.origin !== undefined && !isAllowedRequestOrigin(request.headers.origin, request.headers.host, cors)) {
      return HttpServerResponse.empty({ status: 403 })
    }
    const incoming = NodeHttpServerRequest.toIncomingMessage(request)
    if (!(incoming instanceof IncomingMessage) || !isWebSocketUpgrade(request)) {
      return HttpServerResponse.empty({ status: 400 })
    }
    if (!(yield* enabled) || (yield* policyDenied) !== undefined) {
      return HttpServerResponse.empty({ status: 403 })
    }

    const url = new URL(request.url, "http://localhost")
    const bulkToken = url.searchParams.get(DEVICE_DIRECT_BULK_QUERY)
    if (bulkToken !== null) {
      if (!HEX_64.test(bulkToken)) return HttpServerResponse.empty({ status: 400 })
      return yield* connectBulk(request, incoming, bulkToken)
    }

    const serverPubOpt = yield* identity.publicKey().pipe(Effect.option)
    if (Option.isNone(serverPubOpt)) {
      return HttpServerResponse.empty({ status: 503 })
    }
    const serverPub = serverPubOpt.value

    if (unauthedUpgrades >= MAX_UNAUTHED_UPGRADES) {
      return HttpServerResponse.empty({ status: 503 })
    }

    return yield* Effect.gen(function* () {
      let unauthedHeld = true
      unauthedUpgrades += 1
      const releaseUnauthed = () => {
        if (!unauthedHeld) return
        unauthedHeld = false
        unauthedUpgrades = Math.max(0, unauthedUpgrades - 1)
      }
      yield* Effect.addFinalizer(() => Effect.sync(releaseUnauthed))

      if (Option.isNone(yield* Effect.option(request.upgrade))) {
        return HttpServerResponse.empty({ status: 400 })
      }
      let closingByTracker = false
      const sockets = yield* server
      const ws = yield* upgradeSocket(sockets, incoming, () => closingByTracker)
      yield* HttpMiddleware.withLoggerDisabled(Effect.void)

      // 1. Server -> Worker challenge
      const serverNonce = new Uint8Array(randomBytes(32))
      const challenge = JSON.stringify({
        type: "challenge",
        nonce: Buffer.from(serverNonce).toString("hex"),
        serverPub: Buffer.from(serverPub).toString("hex"),
      })
      const sentChallenge = yield* Effect.tryPromise(() => sendText(ws, challenge)).pipe(
        Effect.as(true),
        Effect.orElseSucceed(() => false),
      )
      if (!sentChallenge) return HttpServerResponse.empty()

      // 2. Worker -> Server signed auth + worker nonce
      const auth = yield* readWorkerAuth(ws)
      if (!auth) {
        closeWithFallback(ws, CLOSE_AUTH_FAILED, "auth-failed")
        return HttpServerResponse.empty()
      }
      const peerKey = new Uint8Array(Buffer.from(auth.key, "hex"))
      const workerNonce = new Uint8Array(Buffer.from(auth.nonce, "hex"))
      const workerSig = new Uint8Array(Buffer.from(auth.sig, "hex"))
      if (!Identity.verify(peerKey, workerAuthMessage(serverNonce, workerNonce, serverPub), workerSig)) {
        closeWithFallback(ws, CLOSE_AUTH_FAILED, "auth-failed")
        return HttpServerResponse.empty()
      }

      // 3. Authorize worker against live flag, policy, and device registry.
      if (!(yield* enabled)) {
        closeWithFallback(ws, CLOSE_POLICY, "disabled")
        return HttpServerResponse.empty()
      }
      if ((yield* policyDenied) !== undefined) {
        closeWithFallback(ws, CLOSE_POLICY, "policy-denied")
        return HttpServerResponse.empty()
      }
      const machineIdOpt = yield* machines.identify(peerKey).pipe(Effect.option)
      if (Option.isNone(machineIdOpt)) {
        const client = yield* devices.lookupByKey(peerKey)
        if (client) {
          closeWithFallback(ws, CLOSE_WRONG_ROLE, "wrong-role")
        } else {
          closeWithFallback(ws, CLOSE_REVOKED, "revoked")
        }
        return HttpServerResponse.empty()
      }
      releaseUnauthed()
      const machineId = machineIdOpt.value
      const principalId = DeviceStreamTracker.workerPrincipalId(machineId)

      // 4. Server -> Worker mutual-auth proof
      const serverSigOpt = yield* identity.sign(serverAuthMessage(workerNonce, serverNonce, peerKey)).pipe(Effect.option)
      if (Option.isNone(serverSigOpt)) {
        closeWithFallback(ws, 1011, "identity-error")
        return HttpServerResponse.empty()
      }

      const inbox = yield* Queue.unbounded<Uint8Array, Cause.Done>()
      let inboxBytes = 0
      let inboxPaused = false
      const closed = yield* Deferred.make<void>()
      const sessionPendingTokens = new Set<string>()
      const sessionBulkSockets = new Set<WebSocket>()
      const stopKeepalive = startKeepalive(ws)
      let ended = false

      const closeAllBulks = () => {
        for (const token of [...sessionPendingTokens]) {
          sessionPendingTokens.delete(token)
          const pending = pendingBulks.get(token)
          if (pending) {
            pendingBulks.delete(token)
            pending.cancel("control connection closed")
          }
        }
        for (const bulkWs of [...sessionBulkSockets]) {
          sessionBulkSockets.delete(bulkWs)
          bulkWs.terminate()
        }
      }

      const endControl = () => {
        if (ended) return
        ended = true
        stopKeepalive()
        Queue.endUnsafe(inbox)
        Deferred.doneUnsafe(closed, Exit.void)
      }

      yield* Effect.addFinalizer(() =>
        Effect.sync(() => {
          endControl()
          closeAllBulks()
        }),
      )

      yield* streamTracker.track(principalId, {
        close: () => {
          closingByTracker = true
          endControl()
          closeAllBulks()
          const fallback = setTimeout(() => {
            if (ws.readyState !== ws.CLOSED) ws.terminate()
          }, CLOSE_GRACE_MS)
          fallback.unref()
          Effect.runFork(
            machines.identify(peerKey).pipe(
              Effect.match({
                onFailure: () => closeWithFallback(ws, CLOSE_REVOKED, "revoked"),
                onSuccess: () => closeWithFallback(ws, CLOSE_POLICY, "disconnected"),
              }),
              Effect.catchCause(() => Effect.sync(() => closeWithFallback(ws, CLOSE_POLICY, "disconnected"))),
              Effect.ensuring(Effect.sync(() => clearTimeout(fallback))),
            ),
          )
        },
      })

      // Re-check after tracker registration to close the revocation/policy race window.
      if (!(yield* enabled) || (yield* policyDenied) !== undefined) {
        closeWithFallback(ws, CLOSE_POLICY, "policy-denied")
        return HttpServerResponse.empty()
      }
      if (Option.isNone(yield* machines.identify(peerKey).pipe(Effect.option))) {
        closeWithFallback(ws, CLOSE_REVOKED, "revoked")
        return HttpServerResponse.empty()
      }

      ws.on("message", (raw: unknown, isBinary: boolean) => {
        if (ended || !isBinary) return
        const chunk = toUint8Array(raw)
        if (chunk.byteLength === 0) return
        if (inboxBytes + chunk.byteLength > CONTROL_MAX_QUEUED_BYTES) {
          closeWithFallback(ws, 1009, "control rx overflow")
          endControl()
          closeAllBulks()
          return
        }
        inboxBytes += chunk.byteLength
        Queue.offerUnsafe(inbox, chunk)
        if (!inboxPaused && inboxBytes >= CONTROL_HIGH_WATER) {
          inboxPaused = true
          ws.pause()
        }
      })
      ws.on("close", () => {
        endControl()
        closeAllBulks()
      })
      ws.on("error", () => {
        endControl()
        closeAllBulks()
      })
      ws.resume()

      let sendChain: Promise<void> = Promise.resolve()
      const enqueueSend = (fn: () => Promise<void>): Promise<void> => {
        const next = sendChain.then(fn)
        sendChain = next.catch(() => {})
        return next
      }

      const authed = JSON.stringify({
        type: "authed",
        sig: Buffer.from(serverSigOpt.value).toString("hex"),
      })
      const sentAuthed = yield* Effect.tryPromise(() => enqueueSend(() => sendText(ws, authed))).pipe(
        Effect.as(true),
        Effect.orElseSucceed(() => false),
      )
      if (!sentAuthed) return HttpServerResponse.empty()

      const carrier: Link.Carrier = {
        describe: () => ({ type: "http" }),
        send: (bytes) =>
          Effect.tryPromise(() =>
            enqueueSend(async () => {
              for (let offset = 0; offset < bytes.byteLength; offset += MAX_FRAME_BYTES) {
                const slice = bytes.subarray(offset, Math.min(offset + MAX_FRAME_BYTES, bytes.byteLength))
                await sendBinary(ws, slice)
              }
            }),
          ).pipe(
            Effect.catch(() =>
              Effect.sync(() => {
                endControl()
              }),
            ),
          ),
        receive: Queue.take(inbox).pipe(
          Effect.tap((chunk) =>
            Effect.sync(() => {
              inboxBytes = Math.max(0, inboxBytes - chunk.byteLength)
              if (inboxPaused && !ended && inboxBytes <= CONTROL_LOW_WATER) {
                inboxPaused = false
                ws.resume()
              }
            }),
          ),
          Effect.mapError(() => new Link.Closed()),
        ),
      }

      const openStream = (): Link.ByteStream => {
        if (ended || ws.readyState !== ws.OPEN) {
          throw new Link.BulkError({ code: Link.ResetCode.Superseded, message: "control connection closed" })
        }
        const token = randomBytes(32).toString("hex")
        const created = createBulkStream({
          token,
          principalId,
          onRemovePending: () => {
            sessionPendingTokens.delete(token)
            pendingBulks.delete(token)
          },
          onSocketOpen: (bulkWs) => {
            sessionBulkSockets.add(bulkWs)
          },
          onSocketClose: (bulkWs) => {
            sessionBulkSockets.delete(bulkWs)
          },
        })
        sessionPendingTokens.add(token)
        pendingBulks.set(token, created.pending)
        void enqueueSend(() => sendText(ws, JSON.stringify({ type: "bulk", token }))).catch(() => {
          created.pending.cancel("failed to signal bulk stream")
        })
        return created.stream
      }

      let helloRefused = false
      const admitted = yield* Link.serve(carrier, {
        peerKey,
        openStream,
        maxFrameBytes: () => MAX_FRAME_BYTES,
        helloRefused: () => {
          helloRefused = true
          closeWithFallback(ws, CLOSE_HELLO_REFUSED, "hello-refused")
        },
      }).pipe(
        Effect.provideService(Machines.Service, machines),
        Effect.option,
      )

      if (Option.isNone(admitted)) {
        if (!helloRefused && !closingByTracker) {
          closeWithFallback(ws, CLOSE_AUTH_FAILED, "refused")
        }
        return HttpServerResponse.empty()
      }

      yield* machines.connect(admitted.value.machine, admitted.value.connection).pipe(
        Effect.raceFirst(Deferred.await(closed)),
      )
      return HttpServerResponse.empty()
    }).pipe(
      Effect.scoped,
      Effect.orElseSucceed(() => HttpServerResponse.empty()),
    )
  })

  return { pairJoin, connect }
})
