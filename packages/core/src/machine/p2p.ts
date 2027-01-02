export * as P2p from "./p2p.js"

import { Duplex } from "node:stream"
import { Context, Effect, Semaphore } from "effect"
import { Identity } from "./identity.js"
import { Link } from "./link.js"
import { Machines } from "./machines.js"
import loadBinding, {
  CloseReason,
  DEFAULT_RELAY_URL,
  MAX_FRAME_BYTES,
  SigAlg,
  TOKEN_PAIR_PROTOCOL,
  type Binding,
  type BunBinding,
  type CloseReasonCode,
  type EnrollReq,
  type EnrollResp,
  type PairPublished,
  type PairStatus,
  type PeerConn,
  type PeerEndpoint,
  type PeerStream,
  type TokenPairId,
  type TokenPairTable,
} from "./p2p-binding.js"

export { CloseReason, MAX_FRAME_BYTES, SigAlg, type CloseReasonCode, type EnrollReq, type EnrollResp }

export const PROTOCOL_PAIR = TOKEN_PAIR_PROTOCOL
export const PROTOCOL_LINK = "opencode-link/1"
export const PROTOCOL_HTTP = "opencode-http/1"

const PAIR_STREAM_DEADLINE_MS = 10_000
const LINK_STREAM_DEADLINE = "10 seconds"
const LINK_STALL = "60 seconds"
const MAX_LINK_HANDSHAKES = 32
const DEFAULT_SHUTDOWN_LINGER_MS = 150

/** Principal attached to each `opencode-http/1` `Duplex` socket via `httpPrincipals`. */
export interface DeviceHttpPrincipal {
  readonly id: string
  readonly role: string
  readonly key: string
  readonly name: string | null
  readonly platform: string | null
}

/** Authenticated device looked up by pinned Ed25519 peer key. */
export interface AuthenticatedDevice extends DeviceHttpPrincipal {}

/**
 * Associates each `opencode-http/1` `Duplex` socket with its authenticated P2P client device.
 * Auth middleware inspects this `WeakMap` instead of trusting request headers.
 */
export const httpPrincipals = new WeakMap<object, DeviceHttpPrincipal>()

/** Socket-shaped `Duplex` handed to `node:http` via `server.emit("connection", socket)`. */
export interface PeerHttpSocket extends Duplex {
  remoteAddress: string
  remoteFamily: string
  remotePort: number
  localAddress: string
  localPort: number
  setTimeout(msecs: number, callback?: () => void): this
  setNoDelay(noDelay?: boolean): this
  setKeepAlive(enable?: boolean, initialDelay?: number): this
  address(): { readonly address: string; readonly family: string; readonly port: number }
  ref(): this
  unref(): this
}

function toError(value: unknown): Error {
  return value instanceof Error ? value : new Error(String(value))
}

function sliceFrames(bytes: Uint8Array, maxFrameBytes: number): Uint8Array[] {
  if (bytes.byteLength <= maxFrameBytes) return [bytes]
  const out: Uint8Array[] = []
  for (let offset = 0; offset < bytes.byteLength; offset += maxFrameBytes) {
    out.push(bytes.subarray(offset, Math.min(offset + maxFrameBytes, bytes.byteLength)))
  }
  return out
}

function toBytes(chunk: unknown, encoding: BufferEncoding): Uint8Array {
  if (chunk instanceof Uint8Array) return chunk
  if (typeof chunk === "string") return Buffer.from(chunk, encoding)
  return Buffer.from(String(chunk))
}

/**
 * Wraps a `blood-p2p` `PeerStream` in a Node `Duplex({ allowHalfOpen: true })` suitable for
 * `http.Server.emit("connection", socket)`.
 *
 * - Chunks outbound writes to `<= maxFrameBytes` (`65,497` B carrier limit).
 * - Pulls from `stream.read()` only on `_read` demand for end-to-end RX backpressure.
 * - Preserves TCP half-close semantics (`allowHalfOpen: true`) so clients can half-close after sending a request
 *   while the server streams the response back.
 */
export function peerStreamToDuplex(
  stream: PeerStream,
  options?: { readonly maxFrameBytes?: number },
): PeerHttpSocket {
  const maxFrame = Math.min(Math.max(1, options?.maxFrameBytes ?? MAX_FRAME_BYTES), MAX_FRAME_BYTES)
  let pumping = false
  let eofPushed = false
  let localClosed = false
  let idleTimer: ReturnType<typeof setTimeout> | undefined
  let idleTimeoutMs = 0

  const resetIdleTimer = (socket: PeerHttpSocket) => {
    if (idleTimer !== undefined) {
      clearTimeout(idleTimer)
      idleTimer = undefined
    }
    if (idleTimeoutMs > 0 && !socket.destroyed) {
      idleTimer = setTimeout(() => {
        idleTimer = undefined
        if (!socket.destroyed) socket.emit("timeout")
      }, idleTimeoutMs)
      if (typeof idleTimer === "object" && "unref" in idleTimer && typeof idleTimer.unref === "function") {
        idleTimer.unref()
      }
    }
  }

  const writeFrames = async (frames: Uint8Array[]): Promise<void> => {
    if (frames.length === 0) return
    if (frames.length > 1 && typeof stream.writeMany === "function") {
      await stream.writeMany(frames)
      return
    }
    for (const frame of frames) {
      await stream.write(frame)
    }
  }

  const duplex = new Duplex({
    allowHalfOpen: true,
    read() {
      if (pumping || eofPushed || this.destroyed) return
      pumping = true
      void (async () => {
        try {
          while (!this.destroyed && !eofPushed) {
            const chunk = await stream.read()
            if (this.destroyed) break
            if (chunk === null) {
              eofPushed = true
              this.push(null)
              break
            }
            if (chunk.byteLength === 0) continue
            resetIdleTimer(socket)
            const ok = this.push(Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength))
            if (!ok) break
          }
        } catch (err) {
          if (!this.destroyed) this.destroy(toError(err))
        } finally {
          pumping = false
        }
      })()
    },
    write(chunk, encoding, callback) {
      const bytes = toBytes(chunk, encoding)
      if (bytes.byteLength === 0) {
        callback()
        return
      }
      resetIdleTimer(socket)
      const frames = sliceFrames(bytes, maxFrame)
      writeFrames(frames).then(
        () => callback(),
        (err) => callback(toError(err)),
      )
    },
    writev(chunks, callback) {
      const frames: Uint8Array[] = []
      for (const item of chunks) {
        const bytes = toBytes(item.chunk, item.encoding)
        if (bytes.byteLength === 0) continue
        if (bytes.byteLength <= maxFrame) frames.push(bytes)
        else frames.push(...sliceFrames(bytes, maxFrame))
      }
      if (frames.length === 0) {
        callback()
        return
      }
      resetIdleTimer(socket)
      writeFrames(frames).then(
        () => callback(),
        (err) => callback(toError(err)),
      )
    },
    final(callback) {
      if (!localClosed) {
        localClosed = true
        try {
          stream.close()
        } catch {
          // Stream may already be closed/reset.
        }
      }
      callback()
    },
    destroy(err, callback) {
      if (idleTimer !== undefined) {
        clearTimeout(idleTimer)
        idleTimer = undefined
      }
      if (!localClosed) {
        localClosed = true
        try {
          if (err && typeof stream.reset === "function") stream.reset(0)
          else stream.close()
        } catch {
          // Ignore close/reset errors during teardown.
        }
      }
      callback(err)
    },
  })

  const socket = duplex as PeerHttpSocket
  socket.remoteAddress = "blood-p2p"
  socket.remoteFamily = "IPv4"
  socket.remotePort = 0
  socket.localAddress = "blood-p2p"
  socket.localPort = 0
  socket.setTimeout = function (msecs: number, callback?: () => void) {
    idleTimeoutMs = msecs > 0 ? msecs : 0
    if (callback) this.once("timeout", callback)
    resetIdleTimer(this)
    return this
  }
  socket.setNoDelay = function () {
    return this
  }
  socket.setKeepAlive = function () {
    return this
  }
  socket.address = function () {
    return { address: "blood-p2p", family: "IPv4", port: 0 }
  }
  socket.ref = function () {
    return this
  }
  socket.unref = function () {
    return this
  }

  return socket
}

/**
 * Adapts a `blood-p2p` `PeerStream` into OpenCode's `Link.Carrier` using `@anomaly/p2p/bun`'s `toCarrier`,
 * slicing outbound writes into chunks of at most `min(conn.maxFrameBytes, MAX_FRAME_BYTES)` (`65,497` B).
 */
export function carrier(
  stream: PeerStream,
  conn: PeerConn,
  drop: () => void,
  toCarrierFn?: BunBinding["toCarrier"],
): Link.Carrier {
  const describe = () => conn.describe()
  const raw = toCarrierFn
    ? toCarrierFn(stream, describe)
    : typeof stream.toCarrier === "function"
      ? stream.toCarrier()
      : {
          send: (message: Uint8Array) => stream.write(message),
          receive: async () => {
            const msg = await stream.read()
            if (msg === null) throw new Error("remote closed")
            return msg
          },
          close: () => stream.close(),
          describe,
        }

  const maxFrame = () => Math.min(Math.max(1, conn.maxFrameBytes ?? MAX_FRAME_BYTES), MAX_FRAME_BYTES)

  return {
    describe: () => {
      const info = describe()
      return { type: "p2p", ...(info.route !== undefined ? { route: info.route } : {}) }
    },
    send: (message) => {
      if (message.byteLength === 0) return Effect.void
      const frames = sliceFrames(message, maxFrame())
      return Effect.tryPromise(async () => {
        for (const frame of frames) {
          await raw.send(frame)
        }
      }).pipe(
        Effect.timeout(LINK_STALL),
        Effect.catchCause(() => Effect.sync(drop)),
      )
    },
    receive: Effect.tryPromise(() => raw.receive()).pipe(Effect.mapError(() => new Link.Closed())),
  }
}

export interface EnrollCallbackInput {
  readonly pairId: TokenPairId
  readonly remotePeerId: Uint8Array
  readonly req: EnrollReq
}

export type EnrollCallbackResult =
  | {
      readonly ok: true
      readonly resp: EnrollResp
      /** Optional final commit invoked before `TokenResp` is written; returning `false` aborts without sending it. */
      readonly commit?: () => boolean | Promise<boolean>
      /** Optional rollback invoked if building or writing `TokenResp` fails (including after `commit` succeeded). */
      readonly rollback?: () => void | Promise<void>
    }
  | {
      readonly ok: false
      readonly reason: CloseReasonCode
      readonly message?: string
    }

export interface ListenOptions {
  /** Custom relay WebSocket URLs, `false` or `[]` for offline mode, or `undefined` for default `p2p.anoma.ly`. */
  readonly relays?: ReadonlyArray<string> | false
  /** STUN `host:port` or `false` to disable. */
  readonly stunAddr?: string | false
  /** Whether the `devices` feature is currently enabled (default `true`). */
  readonly isEnabled?: () => boolean | Promise<boolean>
  /** Whether managed policy allows device pairing & connections (default `true`). */
  readonly isPolicyAllowed?: () => boolean | Promise<boolean>
  /** Whether the HTTP server is booted and ready to accept `opencode-http/1` streams (default `true`). */
  readonly isServerReady?: () => boolean
  /** Looks up an authorized worker or client by 32-byte hashed blood-p2p v2 `peer_id`. */
  readonly lookupDevice?: (peerId: Uint8Array) => AuthenticatedDevice | undefined | Promise<AuthenticatedDevice | undefined>
  /** Host-side `TokenPairTable` handling `opencode-pair-token/2` sessions. */
  readonly pairTable?: TokenPairTable
  /** Enrollment callback invoked once `TokenPairTable.claim` verifies the joiner's `TokenReq`. */
  readonly onEnroll?: (input: EnrollCallbackInput) => Promise<EnrollCallbackResult>
  /** Hands each `opencode-http/1` `PeerHttpSocket` to `http.Server.emit("connection", socket)`. */
  readonly emitConnection?: (socket: PeerHttpSocket) => void
  /** Optional custom `opencode-link/1` handler (defaults to `Link.serve` + `Machines.connect`). */
  readonly onLink?: (
    device: AuthenticatedDevice,
    conn: PeerConn,
    stream: PeerStream,
    linkCarrier: Link.Carrier,
  ) => Effect.Effect<void>
  /** Optional callback for relay signaling errors. */
  readonly onSignalError?: (err: { readonly code: string; readonly message: string }) => void
}

export interface EndpointHandle {
  readonly endpoint: PeerEndpoint
  readonly binding: Binding
  readonly publicKey: Uint8Array
  readonly peerId: Uint8Array
  /** Aborts every live `PeerConn` (`CloseReason.Revoked`) and destroys every live `Duplex` for `deviceId`. */
  readonly revokeDevice: (deviceId: string) => Effect.Effect<void>
  /** Aborts every live connection (`CloseReason.PolicyDenied`), destroys all streams, and closes the endpoint. */
  readonly onPolicyDeny: () => Effect.Effect<void>
  /** Aborts every live connection (`CloseReason.Shutdown`, default 150ms linger), destroys streams, and closes the endpoint. */
  readonly shutdown: (lingerMs?: number) => Effect.Effect<void>
  /** Publishes a pairing rendezvous record to the relay. Non-blocking / fails fast (`undefined`) when offline. */
  readonly pairPublish: (
    lookupSeed: Uint8Array,
    seq: number,
    status: PairStatus,
    ttlSecs?: number,
    options?: { readonly timeoutMs?: number },
  ) => Effect.Effect<PairPublished | undefined>
  /** Updates the endpoint's relay URLs live. */
  readonly updateRelays: (urls: readonly string[]) => Effect.Effect<void>
  /** Number of currently tracked active connections for `deviceId`. */
  readonly activeConnections: (deviceId: string) => number
}

/**
 * Test seam for blood-p2p: `offline` disables relays and STUN, `load` replaces the native binding loader,
 * and `watch` observes the bound endpoint. Production never overrides this.
 */
export const Testing = Context.Reference<{
  readonly offline: boolean
  readonly load: () => Promise<Binding | undefined>
  readonly watch: (endpoint: PeerEndpoint) => void
}>("@opencode/MachineP2p/Testing", {
  defaultValue: () => ({ offline: false, load: loadBinding, watch: () => {} }),
})

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false
  let diff = 0
  for (let i = 0; i < a.byteLength; i++) diff |= a[i]! ^ b[i]!
  return diff === 0
}

async function withTimeout<T>(promise: Promise<T>, ms: number, label: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error(`${label} timed out after ${ms}ms`)), ms)
        if (typeof timer === "object" && "unref" in timer && typeof timer.unref === "function") timer.unref()
      }),
    ])
  } finally {
    if (timer !== undefined) clearTimeout(timer)
  }
}

/**
 * Binds the server's `blood-p2p` endpoint with the host's Ed25519 identity and dispatches
 * `opencode-pair-token/2`, `opencode-link/1`, and `opencode-http/1` connections until the scope closes or
 * `shutdown()` / `onPolicyDeny()` is called.
 *
 * Returns `undefined` cleanly when the native binding is permanently unavailable on this platform/runtime.
 */
export const listen = Effect.fn("P2p.listen")(function* (options: ListenOptions = {}) {
  const testing = yield* Testing
  const binding = yield* Effect.promise(() => testing.load())
  if (!binding) return undefined

  const identity = yield* Identity.Service
  const machines = yield* Effect.serviceOption(Machines.Service)
  const services = yield* Effect.context<Identity.Service>()
  const seed = yield* identity.seed()
  const serverKey = new Uint8Array(seed)

  let offline =
    testing.offline || options.relays === false || (Array.isArray(options.relays) && options.relays.length === 0)

  const checkPolicy = async (): Promise<boolean> => {
    if (!options.isPolicyAllowed) return true
    return await options.isPolicyAllowed()
  }

  const checkEnabled = async (): Promise<boolean> => {
    if (!options.isEnabled) return true
    return await options.isEnabled()
  }

  const isServerReady = (): boolean => (options.isServerReady ? options.isServerReady() : true)

  // Active connection & HTTP stream tracking per device ID + in-flight pairing connections.
  const deviceConns = new Map<string, Set<PeerConn>>()
  const deviceStreams = new Map<string, Set<PeerHttpSocket>>()
  const connStreams = new Map<PeerConn, Set<PeerHttpSocket>>()
  const pairConns = new Set<PeerConn>()
  const linkHandshakes = Semaphore.makeUnsafe(MAX_LINK_HANDSHAKES)
  let endpointClosed = false

  const trackConn = (deviceId: string, conn: PeerConn) => {
    let set = deviceConns.get(deviceId)
    if (!set) {
      set = new Set()
      deviceConns.set(deviceId, set)
    }
    set.add(conn)
    conn.onClose(() => {
      const current = deviceConns.get(deviceId)
      if (current) {
        current.delete(conn)
        if (current.size === 0) deviceConns.delete(deviceId)
      }
      const streams = connStreams.get(conn)
      if (streams) {
        connStreams.delete(conn)
        for (const sock of streams) {
          if (!sock.destroyed) sock.destroy(new Error("p2p connection closed"))
        }
      }
    })
  }

  const trackStream = (deviceId: string, conn: PeerConn, sock: PeerHttpSocket) => {
    let byDev = deviceStreams.get(deviceId)
    if (!byDev) {
      byDev = new Set()
      deviceStreams.set(deviceId, byDev)
    }
    byDev.add(sock)

    let byConn = connStreams.get(conn)
    if (!byConn) {
      byConn = new Set()
      connStreams.set(conn, byConn)
    }
    byConn.add(sock)

    const cleanup = () => {
      const d = deviceStreams.get(deviceId)
      if (d) {
        d.delete(sock)
        if (d.size === 0) deviceStreams.delete(deviceId)
      }
      const c = connStreams.get(conn)
      if (c) {
        c.delete(sock)
        if (c.size === 0) connStreams.delete(conn)
      }
    }
    sock.once("close", cleanup)
  }

  const abortAll = async (reason: CloseReasonCode, lingerMs?: number) => {
    const conns: PeerConn[] = []
    for (const set of deviceConns.values()) {
      for (const c of set) conns.push(c)
    }
    for (const c of pairConns) conns.push(c)
    deviceConns.clear()
    pairConns.clear()

    const socks: PeerHttpSocket[] = []
    for (const set of deviceStreams.values()) {
      for (const s of set) socks.push(s)
    }
    deviceStreams.clear()
    connStreams.clear()

    for (const sock of socks) {
      if (!sock.destroyed) sock.destroy(new Error(`p2p closed (${reason})`))
    }
    await Promise.allSettled(
      conns.map((c) => (c.closed ? Promise.resolve() : c.abort(reason, lingerMs ? { lingerMs } : undefined))),
    )
  }

  let boundEndpoint: PeerEndpoint | undefined

  const publishPairRecord = async (
    lookupSeed: Uint8Array,
    seq: number,
    status: PairStatus,
    ttlSecs = 300,
    timeoutMs = 2_500,
  ): Promise<PairPublished | undefined> => {
    if (endpointClosed || offline || !boundEndpoint) return undefined
    const started = Date.now()
    if (!boundEndpoint.signal.authed) {
      if (!boundEndpoint.signal.ready) return undefined
      try {
        await withTimeout(boundEndpoint.signal.ready(timeoutMs), timeoutMs, "signal ready")
      } catch {
        return undefined
      }
      if (endpointClosed || offline || !boundEndpoint.signal.authed) return undefined
    }
    const remainingMs = Math.max(1, timeoutMs - (Date.now() - started))
    try {
      return await boundEndpoint.signal.pairPublish({
        lookupKey: lookupSeed,
        seq,
        status,
        ttlSecs,
        timeoutMs: remainingMs,
      })
    } catch {
      return undefined
    }
  }

  const handlePairConnection = async (conn: PeerConn) => {
    if (!options.pairTable || !options.onEnroll) {
      await conn.abort(CloseReason.Transient).catch(() => {})
      return
    }
    pairConns.add(conn)
    conn.onClose(() => pairConns.delete(conn))

    let stream: PeerStream | null = null
    let claimedId: TokenPairId | undefined
    try {
      stream = await withTimeout(conn.acceptStream(), PAIR_STREAM_DEADLINE_MS, "pair acceptStream")
      if (!stream) {
        await conn.abort(CloseReason.Aborted).catch(() => {})
        return
      }
      const remotePeerId = conn.remotePeerId

      const reqFrame = await withTimeout(stream.read(), PAIR_STREAM_DEADLINE_MS, "pair req")
      if (!reqFrame) {
        await conn.abort(CloseReason.Aborted).catch(() => {})
        return
      }
      // `claim` only transitions Pending -> Claimed after decrypt + signature checks, so junk frames never burn a token.
      const claimed = await options.pairTable.claim(reqFrame)
      claimedId = claimed.id

      if (
        claimed.req.deviceSigAlg !== SigAlg.Ed25519 ||
        claimed.req.devicePub.byteLength !== 32 ||
        !bytesEqual(claimed.devicePeerId, remotePeerId)
      ) {
        options.pairTable.cancel(claimed.id)
        claimedId = undefined
        await conn.abort(CloseReason.IdentityMismatch).catch(() => {})
        return
      }

      if (!(await checkPolicy())) {
        options.pairTable.cancel(claimed.id)
        claimedId = undefined
        await conn.abort(CloseReason.PolicyDenied).catch(() => {})
        return
      }
      if (!(await checkEnabled())) {
        options.pairTable.cancel(claimed.id)
        claimedId = undefined
        await conn.abort(CloseReason.Transient).catch(() => {})
        return
      }

      const result = await options.onEnroll({ pairId: claimed.id, remotePeerId, req: claimed.req })
      if (!result.ok) {
        options.pairTable.cancel(claimed.id)
        claimedId = undefined
        await conn.abort(result.reason).catch(() => {})
        return
      }

      // Build TokenResp before committing because commit may settle and cancel the TokenPairTable slot;
      // commit before writing to the wire so a failed commit never leaves the joiner thinking it paired.
      let respFrame: Uint8Array
      try {
        respFrame = await options.pairTable.respond(claimed.id, serverKey, result.resp)
        claimedId = undefined
      } catch (err) {
        if (result.rollback) {
          await Promise.resolve(result.rollback()).catch(() => {})
        }
        throw err
      }
      if (result.commit) {
        const committed = await Promise.resolve(result.commit()).catch(async () => {
          if (result.rollback) await Promise.resolve(result.rollback()).catch(() => {})
          return false
        })
        if (!committed) {
          await conn.abort(CloseReason.Aborted).catch(() => {})
          return
        }
      }
      try {
        await withTimeout(stream.write(respFrame), PAIR_STREAM_DEADLINE_MS, "pair write resp")
      } catch (err) {
        if (result.rollback) {
          await Promise.resolve(result.rollback()).catch(() => {})
        }
        throw err
      }
      stream.close()

      // Allow `TokenResp` to flush and the peer to close cleanly before `finally` aborts and
      // evicts this pairing connection from `endpoint.conns`.
      if (!conn.closed) {
        await new Promise<void>((resolve) => {
          const timer = setTimeout(() => {
            unsub()
            resolve()
          }, 500)
          const unsub = conn.onClose(() => {
            clearTimeout(timer)
            resolve()
          })
          if (conn.closed) {
            clearTimeout(timer)
            unsub()
            resolve()
          }
        })
      }
    } catch {
      if (claimedId !== undefined) {
        try {
          options.pairTable.cancel(claimedId)
        } catch {
          // Ignore already-cancelled or completed slot.
        }
      }
      if (!conn.closed) await conn.abort(CloseReason.Aborted).catch(() => {})
    } finally {
      if (!conn.closed) await conn.abort(CloseReason.LocalClose, { lingerMs: 100 }).catch(() => {})
      pairConns.delete(conn)
    }
  }

  const handleLinkConnection = async (conn: PeerConn) => {
    const device = options.lookupDevice ? await options.lookupDevice(conn.remotePeerId) : undefined
    if (!device) {
      await conn.abort(CloseReason.Revoked).catch(() => {})
      return
    }
    if (device.role !== "worker") {
      await conn.abort(CloseReason.WrongRole).catch(() => {})
      return
    }
    trackConn(device.id, conn)

    const drop = () => {
      if (!conn.closed) void conn.abort(CloseReason.Aborted).catch(() => {})
    }

    const program: Effect.Effect<void> = Effect.gen(function* () {
      const stream = yield* Effect.tryPromise(() => conn.acceptStream()).pipe(Effect.timeout(LINK_STREAM_DEADLINE))
      if (!stream) {
        drop()
        return
      }
      const linkCarrier = carrier(stream, conn, drop, binding.bun.toCarrier)
      if (options.onLink) {
        yield* options.onLink(device, conn, stream, linkCarrier)
        return
      }
      if (machines._tag !== "Some") {
        drop()
        return
      }
      const machinesService = machines.value
      let helloRefused = false
      const admitted = yield* linkHandshakes
        .withPermitsIfAvailable(1)(
          Link.serve(linkCarrier, {
            peerKey: new Uint8Array(Buffer.from(device.key, "base64url")),
            openStream: () => conn.openStream(),
            maxFrameBytes: () => Math.min(Math.max(1, conn.maxFrameBytes ?? MAX_FRAME_BYTES), MAX_FRAME_BYTES),
            helloRefused: () => {
              helloRefused = true
              stream.close()
            },
          }),
        )
        .pipe(
          Effect.provideService(Machines.Service, machinesService),
          Effect.onError(() =>
            helloRefused
              ? Effect.promise(() =>
                  conn.closed ? Promise.resolve() : conn.abort(CloseReason.LocalClose, { lingerMs: 100 }).catch(() => {}),
                )
              : Effect.sync(drop),
          ),
        )
      if (admitted._tag !== "Some") {
        yield* Effect.promise(() => conn.abort(CloseReason.Busy).catch(() => {}))
        return
      }
      yield* machinesService.connect(admitted.value.machine, admitted.value.connection)
      if (!conn.closed) {
        yield* Effect.promise(() => conn.abort(CloseReason.LocalClose, { lingerMs: 100 }).catch(() => {}))
      }
    }).pipe(Effect.scoped, Effect.provide(services), Effect.catchCause(() => Effect.sync(drop)))

    void Effect.runPromise(program)
  }

  const handleHttpConnection = async (conn: PeerConn) => {
    if (!isServerReady() || !options.emitConnection) {
      await conn.abort(CloseReason.Transient).catch(() => {})
      return
    }
    const device = options.lookupDevice ? await options.lookupDevice(conn.remotePeerId) : undefined
    if (!device) {
      await conn.abort(CloseReason.Revoked).catch(() => {})
      return
    }
    if (device.role !== "client") {
      await conn.abort(CloseReason.WrongRole).catch(() => {})
      return
    }
    trackConn(device.id, conn)

    const principal: DeviceHttpPrincipal = {
      id: device.id,
      role: device.role,
      key: device.key,
      name: device.name,
      platform: device.platform,
    }

    try {
      while (!conn.closed && !endpointClosed) {
        const stream = await conn.acceptStream()
        if (stream === null) break
        if (!isServerReady()) {
          await conn.abort(CloseReason.Transient).catch(() => {})
          break
        }
        if (!(await checkPolicy())) {
          await conn.abort(CloseReason.PolicyDenied).catch(() => {})
          break
        }
        if (!(await checkEnabled())) {
          await conn.abort(CloseReason.Transient).catch(() => {})
          break
        }
        const socket = peerStreamToDuplex(stream, { maxFrameBytes: conn.maxFrameBytes ?? MAX_FRAME_BYTES })
        httpPrincipals.set(socket, principal)
        trackStream(device.id, conn, socket)
        options.emitConnection(socket)
      }
    } catch {
      if (!conn.closed) await conn.abort(CloseReason.Aborted).catch(() => {})
    }
  }

  const onAuthorize = async (
    peerId: Uint8Array,
    protocol: string | undefined,
  ): Promise<CloseReasonCode | null> => {
    if (endpointClosed) return CloseReason.Shutdown
    if (!(await checkPolicy())) return CloseReason.PolicyDenied
    if (!(await checkEnabled())) return CloseReason.Transient

    switch (protocol) {
      case PROTOCOL_PAIR:
        return options.pairTable && options.onEnroll ? null : CloseReason.Transient
      case PROTOCOL_LINK: {
        const device = options.lookupDevice ? await options.lookupDevice(peerId) : undefined
        if (!device) return CloseReason.Revoked
        if (device.role !== "worker") return CloseReason.WrongRole
        return null
      }
      case PROTOCOL_HTTP: {
        if (!isServerReady() || !options.emitConnection) return CloseReason.Transient
        const device = options.lookupDevice ? await options.lookupDevice(peerId) : undefined
        if (!device) return CloseReason.Revoked
        if (device.role !== "client") return CloseReason.WrongRole
        return null
      }
      default:
        return CloseReason.Aborted
    }
  }

  const onConnection = (conn: PeerConn) => {
    void (async () => {
      try {
        if (endpointClosed) {
          await conn.abort(CloseReason.Shutdown).catch(() => {})
          return
        }
        if (!(await checkPolicy())) {
          await conn.abort(CloseReason.PolicyDenied).catch(() => {})
          return
        }
        if (!(await checkEnabled())) {
          await conn.abort(CloseReason.Transient).catch(() => {})
          return
        }
        switch (conn.protocol) {
          case PROTOCOL_PAIR:
            await handlePairConnection(conn)
            break
          case PROTOCOL_LINK:
            await handleLinkConnection(conn)
            break
          case PROTOCOL_HTTP:
            await handleHttpConnection(conn)
            break
          default:
            await conn.abort(CloseReason.Aborted).catch(() => {})
            break
        }
      } catch {
        if (!conn.closed) await conn.abort(CloseReason.Aborted).catch(() => {})
      }
    })()
  }

  // Do not probe the default p2p.anoma.ly STUN server when only custom relays are configured.
  const usesDefaultRelay = !Array.isArray(options.relays) || options.relays.includes(DEFAULT_RELAY_URL)
  const stunAddr = options.stunAddr !== undefined ? options.stunAddr : usesDefaultRelay ? undefined : (false as const)
  const relayOpts = offline
    ? { relayUrl: false as const, stunAddr: false as const }
    : Array.isArray(options.relays)
      ? { relayUrls: [...options.relays], ...(stunAddr !== undefined ? { stunAddr } : {}) }
      : { ...(stunAddr !== undefined ? { stunAddr } : {}) }

  const closeEndpoint = async (reason: CloseReasonCode, lingerMs?: number) => {
    if (endpointClosed) return
    endpointClosed = true
    serverKey.fill(0)
    await abortAll(reason, lingerMs)
    if (boundEndpoint) {
      await boundEndpoint.close({ reason, ...(lingerMs !== undefined ? { lingerMs } : {}) }).catch(() => {})
    }
  }

  const endpoint = yield* Effect.acquireRelease(
    Effect.tryPromise(() =>
      binding.bun.bind({
        secretKey: seed,
        acceptPool: "opencode",
        ...relayOpts,
        onAuthorize,
        onConnection,
        ...(options.onSignalError ? { onSignalError: options.onSignalError } : {}),
      }),
    ),
    () => Effect.promise(() => closeEndpoint(CloseReason.Shutdown, DEFAULT_SHUTDOWN_LINGER_MS)),
  )

  boundEndpoint = endpoint
  testing.watch(endpoint)

  const handle: EndpointHandle = {
    endpoint,
    binding,
    publicKey: endpoint.publicKey,
    peerId: endpoint.peerId,
    revokeDevice: Effect.fn("P2p.revokeDevice")(function* (deviceId: string) {
      const conns = deviceConns.get(deviceId)
      deviceConns.delete(deviceId)
      const socks = deviceStreams.get(deviceId)
      deviceStreams.delete(deviceId)

      if (socks) {
        for (const sock of socks) {
          if (!sock.destroyed) sock.destroy(new Error("device revoked"))
        }
      }
      if (conns) {
        yield* Effect.promise(() =>
          Promise.allSettled(
            [...conns].map((conn) => {
              connStreams.delete(conn)
              return conn.closed ? Promise.resolve() : conn.abort(CloseReason.Revoked)
            }),
          ),
        )
      }
    }),
    onPolicyDeny: Effect.fn("P2p.onPolicyDeny")(function* () {
      yield* Effect.promise(() => closeEndpoint(CloseReason.PolicyDenied))
    }),
    shutdown: Effect.fn("P2p.shutdown")(function* (lingerMs = DEFAULT_SHUTDOWN_LINGER_MS) {
      yield* Effect.promise(() => closeEndpoint(CloseReason.Shutdown, lingerMs))
    }),
    pairPublish: Effect.fn("P2p.pairPublish")(function* (
      lookupSeed: Uint8Array,
      seq: number,
      status: PairStatus,
      ttlSecs = 300,
      publishOptions?: { readonly timeoutMs?: number },
    ) {
      return yield* Effect.promise(() =>
        publishPairRecord(lookupSeed, seq, status, ttlSecs, publishOptions?.timeoutMs ?? 2_500),
      )
    }),
    updateRelays: Effect.fn("P2p.updateRelays")(function* (urls: readonly string[]) {
      if (endpointClosed) return
      offline = testing.offline || urls.length === 0
      yield* Effect.tryPromise(() => endpoint.updateRelays(urls)).pipe(Effect.ignore)
    }),
    activeConnections: (deviceId: string) => deviceConns.get(deviceId)?.size ?? 0,
  }

  return handle
})