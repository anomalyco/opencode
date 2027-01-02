import { describe, expect } from "bun:test"
import { createECDH, randomBytes } from "node:crypto"
import { createServer } from "node:http"
import { NodeHttpServer } from "@effect/platform-node"
import { Bus } from "@opencode/core/bus"
import { Devices } from "@opencode/core/device"
import { BrowserTunnelGateway } from "@opencode/core/experimental/browser-tunnel/index"
import { Identity } from "@opencode/core/machine/identity"
import { Machine } from "@opencode/core/machine/index"
import { Link } from "@opencode/core/machine/link"
import { CloseReason, type CloseReasonCode, P2p } from "@opencode/core/machine/p2p"
import {
  MAX_FRAME_BYTES,
  type Binding,
  type BindOptions,
  type EnrollReq,
  type PeerConn,
  type PeerEndpoint,
  type PeerStream,
  type TokenLookupKey,
  type TokenPairId,
  type TokenPairTable,
} from "@opencode/core/machine/p2p-binding"
import { Event as ConfigEvent } from "@opencode/schema/config"
import { ServerAuth } from "@opencode/server/auth"
import { ServerPairing } from "@opencode/server/pairing"
import { createRoutes } from "@opencode/server/routes"
import { DeviceStreamTracker } from "@opencode/server/stream-tracker"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import type { LayerNode } from "@opencode/util/effect/layer-node"
import { Cause, Context, Effect, Exit, Layer, Option, Queue, Scope, Stream, Tracer } from "effect"
import { HttpRouter, HttpServer } from "effect/http"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { DeviceP2p, DevicesFlag } from "../src/handlers/device"
import { ServerProcess } from "../src/process"

const PASSWORD = "integration-secret-password"
const PASSWORD_AUTH = `Basic ${btoa(`opencode:${PASSWORD}`)}`

const basicAuth = (secret: string) => `Basic ${btoa(`opencode:${secret}`)}`

/** In-memory bidirectional `PeerStream` pair for exercising `P2p.peerStreamToDuplex` over `NodeHttpServer`. */
class MemoryPeerStream implements PeerStream {
  readonly id: number
  private readonly rxQueue: Array<Uint8Array | null> = []
  private readonly rxWaiters: Array<(val: Uint8Array | null) => void> = []
  private remoteClosed = false
  localClosed = false
  peer?: MemoryPeerStream

  constructor(id: number) {
    this.id = id
  }

  static pair(id = 0): [MemoryPeerStream, MemoryPeerStream] {
    const a = new MemoryPeerStream(id)
    const b = new MemoryPeerStream(id)
    a.peer = b
    b.peer = a
    return [a, b]
  }

  _deliver(chunk: Uint8Array | null) {
    if (this.remoteClosed) return
    if (chunk === null) this.remoteClosed = true
    const waiter = this.rxWaiters.shift()
    if (waiter) {
      waiter(chunk)
      return
    }
    this.rxQueue.push(chunk)
  }

  async write(bytes: Uint8Array): Promise<void> {
    if (bytes.byteLength > MAX_FRAME_BYTES) {
      throw new RangeError(`frame length ${bytes.byteLength} exceeds MAX_FRAME_BYTES`)
    }
    if (this.localClosed) throw new Error("stream closed")
    this.peer?._deliver(new Uint8Array(bytes))
  }

  async writeMany(chunks: readonly Uint8Array[]): Promise<void> {
    for (const chunk of chunks) await this.write(chunk)
  }

  read(): Promise<Uint8Array | null> {
    if (this.rxQueue.length > 0) return Promise.resolve(this.rxQueue.shift()!)
    if (this.remoteClosed) return Promise.resolve(null)
    return new Promise<Uint8Array | null>((resolve) => {
      this.rxWaiters.push(resolve)
    })
  }

  close(): void {
    if (this.localClosed) return
    this.localClosed = true
    this.peer?._deliver(null)
  }

  reset(): void {
    this.localClosed = true
    this._deliver(null)
    this.peer?._deliver(null)
  }
}

/** Reads a single HTTP/1.1 response (status line, headers, and body by Content-Length or EOF) from a `PeerStream`. */
async function readHttpResponse(stream: PeerStream): Promise<{
  status: number
  headers: Record<string, string>
  body: string
}> {
  let buf = Buffer.alloc(0)
  let headerEnd = -1
  while (headerEnd === -1) {
    const chunk = await stream.read()
    if (chunk === null) break
    buf = Buffer.concat([buf, Buffer.from(chunk)])
    headerEnd = buf.indexOf("\r\n\r\n")
  }
  if (headerEnd === -1) {
    throw new Error(`Incomplete HTTP response headers: ${JSON.stringify(buf.toString("utf8"))}`)
  }
  const headText = buf.subarray(0, headerEnd).toString("utf8")
  const [statusLine, ...headerLines] = headText.split("\r\n")
  const statusMatch = /^HTTP\/1\.[01]\s+(\d{3})/.exec(statusLine ?? "")
  if (!statusMatch) throw new Error(`Invalid HTTP status line: ${JSON.stringify(statusLine)}`)
  const status = Number(statusMatch[1])
  const headers: Record<string, string> = {}
  for (const line of headerLines) {
    const colon = line.indexOf(":")
    if (colon === -1) continue
    headers[line.slice(0, colon).trim().toLowerCase()] = line.slice(colon + 1).trim()
  }

  if (status === 204 || status === 304) {
    return { status, headers, body: "" }
  }

  let bodyBuf = buf.subarray(headerEnd + 4)
  const contentLengthHeader = headers["content-length"]
  const transferEncoding = headers["transfer-encoding"]?.toLowerCase()

  if (contentLengthHeader !== undefined) {
    const expected = Number(contentLengthHeader)
    while (bodyBuf.byteLength < expected) {
      const chunk = await stream.read()
      if (chunk === null) break
      bodyBuf = Buffer.concat([bodyBuf, Buffer.from(chunk)])
    }
    return { status, headers, body: bodyBuf.subarray(0, expected).toString("utf8") }
  }

  if (transferEncoding?.includes("chunked")) {
    let raw = bodyBuf.toString("utf8")
    while (!raw.includes("0\r\n\r\n")) {
      const chunk = await stream.read()
      if (chunk === null) break
      raw += Buffer.from(chunk).toString("utf8")
    }
    const decoded: string[] = []
    let cursor = 0
    while (cursor < raw.length) {
      const nl = raw.indexOf("\r\n", cursor)
      if (nl === -1) break
      const size = Number.parseInt(raw.slice(cursor, nl).trim(), 16)
      if (!Number.isFinite(size) || size === 0) break
      decoded.push(raw.slice(nl + 2, nl + 2 + size))
      cursor = nl + 2 + size + 2
    }
    return { status, headers, body: decoded.join("") }
  }

  while (true) {
    const chunk = await stream.read()
    if (chunk === null) break
    bodyBuf = Buffer.concat([bodyBuf, Buffer.from(chunk)])
  }
  return { status, headers, body: bodyBuf.toString("utf8") }
}

/**
 * Boots the real Effect HTTP stack (`NodeHttpServer` + `createRoutes` + `Devices` + `ServerPairing` +
 * `DeviceStreamTracker`) on an ephemeral loopback port, returning the underlying `node:http` `Server`
 * so tests can also emit `opencode-http/1` `Duplex` sockets via `server.emit("connection", duplex)`.
 */
const bootRealEffectServer = Effect.fnUntraced(function* (options?: {
  readonly devicesFlag?: boolean
  readonly policyDeny?: boolean
  readonly overrides?: LayerNode.Replacements
}) {
  const tmp = yield* tmpdirScoped("opencode-devices-integration-")
  const devicesEnabled = options?.devicesFlag ?? true
  const configObj: Record<string, unknown> = {
    experimental: { devices: devicesEnabled },
    ...(options?.policyDeny
      ? { policies: [{ action: "experimental.server.pair", resource: "*", effect: "deny" }] }
      : {}),
  }

  const parentScope = yield* Scope.Scope
  const serverScope = yield* Scope.fork(parentScope)
  const rawServer = createServer()
  const httpServer = yield* NodeHttpServer.make(() => rawServer, { port: 0, host: "127.0.0.1" }).pipe(
    Effect.provideService(Scope.Scope, serverScope),
  )
  yield* Effect.addFinalizer(() =>
    Effect.sync(() => rawServer.closeAllConnections()).pipe(Effect.andThen(Scope.close(serverScope, Exit.void))),
  )

  const base = HttpServer.formatAddress(httpServer.address)
  const context = yield* Layer.buildWithScope(
    createRoutes(
      {
        password: PASSWORD,
        app: { version: "test-devices" },
        database: { path: ":memory:" },
        models: { fetch: false },
        fs: { filewatcher: false },
        config: { directory: tmp.path, project: false, content: JSON.stringify(configObj) },
      },
      () => [base],
      options?.overrides ?? [],
    ).pipe(Layer.provideMerge(NodeHttpServer.layerHttpServices)),
    serverScope,
  )

  const router = Context.get(context, HttpRouter.HttpRouter)
  yield* httpServer
    .serve(router.asHttpEffect())
    .pipe(Effect.provide(NodeHttpServer.layerHttpServices), Effect.provideService(Scope.Scope, serverScope))

  return {
    base,
    rawServer,
    context,
    devices: Context.get(context, Devices.Service),
    pairing: Context.get(context, ServerPairing.Service),
    streamTracker: Context.get(context, DeviceStreamTracker.Service),
    req: (pathname: string, init?: RequestInit) =>
      Effect.promise(() => fetch(new URL(pathname, base), { redirect: "manual", ...init })),
  }
})

describe("Devices Phase 1 real Effect server integration", () => {
  it.live(
    "1. POST /api/pair (22-char token) -> GET /auth/connect/<token> -> ocdev_ token -> device list -> DELETE revokes (401) & kills tracked streams",
    () =>
      Effect.gen(function* () {
        const srv = yield* bootRealEffectServer({ devicesFlag: true })

        // Verify /api/info advertises devices capabilities & relays when devices flag is on.
        const infoRes = yield* srv.req("/api/info", { headers: { authorization: PASSWORD_AUTH } })
        expect(infoRes.status).toBe(200)
        const info = (yield* Effect.promise(() => infoRes.json())) as {
          capabilities?: { devices?: { management?: boolean; p2pPairing?: boolean; relays?: string[] } }
          relays?: string[]
        }
        expect(info.capabilities?.devices?.management).toBe(true)
        expect(typeof info.capabilities?.devices?.p2pPairing).toBe("boolean")
        expect(Array.isArray(info.relays)).toBe(true)

        // Issue 22-char pairing token.
        const pairRes = yield* srv.req("/api/pair", {
          method: "POST",
          headers: { authorization: PASSWORD_AUTH },
        })
        expect(pairRes.status).toBe(200)
        const pair = (yield* Effect.promise(() => pairRes.json())) as {
          id: string
          code: string
          expires_in: number
        }
        expect(pair.id).toMatch(/^pair_/)
        expect("words" in pair).toBe(false)
        expect(pair.expires_in).toBe(300)
        expect(pair.code).toMatch(/^[A-Za-z0-9_-]{21}[AQgw]$/)

        // HTML navigation trims surrounding ASCII whitespace and preserves case without consuming the token.
        const messy = `  ${pair.code}  `
        const redirectRes = yield* srv.req(`/auth/connect/${encodeURIComponent(messy)}`, {
          headers: { accept: "text/html" },
        })
        expect(redirectRes.status).toBe(302)
        expect(redirectRes.headers.get("location")).toBe(`/#pair=${encodeURIComponent(pair.code)}`)

        // Redeem as JSON -> issues per-device ocdev_ token independent of server password.
        const connectRes = yield* srv.req(`/auth/connect/${pair.code}?name=${encodeURIComponent("Test Phone")}`, {
          headers: { accept: "application/json", "user-agent": "OpenCodeTest/1.0" },
        })
        expect(connectRes.status).toBe(200)
        const { token } = (yield* Effect.promise(() => connectRes.json())) as { token: string }
        expect(token).toMatch(/^ocdev_/)

        // Use the ocdev_ token to list devices.
        const listRes = yield* srv.req("/api/experimental/device", {
          headers: { authorization: basicAuth(token) },
        })
        expect(listRes.status).toBe(200)
        const listBody = (yield* Effect.promise(() => listRes.json())) as {
          data: Array<{ id: string; name: string | null; role: string; kind: string; current: boolean }>
        }
        const clientEntry = listBody.data.find((d) => d.kind === "client")
        expect(clientEntry).toBeDefined()
        expect(clientEntry!.id).toMatch(/^dev_/)
        expect(clientEntry!.name).toBe("Test Phone")
        expect(clientEntry!.role).toBe("client")
        expect(clientEntry!.current).toBe(true)

        // Register a live stream handle for this client in DeviceStreamTracker.
        let streamClosed = false
        srv.streamTracker.register(clientEntry!.id, {
          close: () => {
            streamClosed = true
          },
        })
        expect(srv.streamTracker.activeCount(clientEntry!.id)).toBe(1)

        // Delete the client device -> 204, tracked stream killed immediately, token immediately returns 401.
        const delRes = yield* srv.req(`/api/experimental/device/${clientEntry!.id}`, {
          method: "DELETE",
          headers: { authorization: PASSWORD_AUTH },
        })
        expect(delRes.status).toBe(204)
        expect(streamClosed).toBe(true)
        expect(srv.streamTracker.activeCount(clientEntry!.id)).toBe(0)

        const afterRevoke = yield* srv.req("/api/experimental/device", {
          headers: { authorization: basicAuth(token) },
        })
        expect(afterRevoke.status).toBe(401)
      }),
  )

  it.live(
    "2. GET /api/experimental/pair/:id shows pending -> paired (with device summary) and DELETE transitions to cancelled",
    () =>
      Effect.gen(function* () {
        const srv = yield* bootRealEffectServer({ devicesFlag: true })

        // First invitation: pending -> paired.
        const pair1Res = yield* srv.req("/api/pair", {
          method: "POST",
          headers: { authorization: PASSWORD_AUTH },
        })
        const pair1 = (yield* Effect.promise(() => pair1Res.json())) as { id: string; code: string }

        const pendingRes = yield* srv.req(`/api/experimental/pair/${pair1.id}`, {
          headers: { authorization: PASSWORD_AUTH },
        })
        expect(pendingRes.status).toBe(200)
        expect(yield* Effect.promise(() => pendingRes.json())).toEqual({
          data: { id: pair1.id, status: "pending" },
        })

        const redeemRes = yield* srv.req(`/auth/connect/${pair1.code}?name=Tablet`, {
          headers: { accept: "application/json" },
        })
        expect(redeemRes.status).toBe(200)

        const pairedRes = yield* srv.req(`/api/experimental/pair/${pair1.id}`, {
          headers: { authorization: PASSWORD_AUTH },
        })
        expect(pairedRes.status).toBe(200)
        const pairedBody = (yield* Effect.promise(() => pairedRes.json())) as {
          data: { id: string; status: string; device?: { id: string; name: string | null; role: string; kind: string } }
        }
        expect(pairedBody.data.status).toBe("paired")
        expect(pairedBody.data.device?.id).toMatch(/^dev_/)
        expect(pairedBody.data.device?.name).toBe("Tablet")
        expect(pairedBody.data.device?.role).toBe("client")
        expect(pairedBody.data.device?.kind).toBe("client")

        // Second invitation: pending -> cancelled via DELETE.
        const pair2Res = yield* srv.req("/api/pair", {
          method: "POST",
          headers: { authorization: PASSWORD_AUTH },
        })
        const pair2 = (yield* Effect.promise(() => pair2Res.json())) as { id: string; code: string }

        const cancelRes = yield* srv.req(`/api/experimental/pair/${pair2.id}`, {
          method: "DELETE",
          headers: { authorization: PASSWORD_AUTH },
        })
        expect(cancelRes.status).toBe(204)

        const cancelledRes = yield* srv.req(`/api/experimental/pair/${pair2.id}`, {
          headers: { authorization: PASSWORD_AUTH },
        })
        expect(cancelledRes.status).toBe(200)
        expect(yield* Effect.promise(() => cancelledRes.json())).toEqual({
          data: { id: pair2.id, status: "cancelled" },
        })

        // Cancelled code can no longer be redeemed.
        const tryRedeem = yield* srv.req(`/auth/connect/${pair2.code}`, {
          headers: { accept: "application/json" },
        })
        expect(tryRedeem.status).toBe(401)
      }),
  )

  it.live(
    "3. POST /api/experimental/pair issues worker-only and normal codes with ms-epoch expires",
    () =>
      Effect.gen(function* () {
        const srv = yield* bootRealEffectServer({ devicesFlag: true })

        // Issue a normal client-redeemable code alongside the worker-only code.
        const normalRes = yield* srv.req("/api/experimental/pair", {
          method: "POST",
          headers: { authorization: PASSWORD_AUTH, "content-type": "application/json" },
          body: JSON.stringify({}),
        })
        expect(normalRes.status).toBe(200)
        const normal = ((yield* Effect.promise(() => normalRes.json())) as { data: { id: string; code: string; expires: number } }).data

        // Issue a pre-named worker-only code.
        const before = Date.now()
        const addRes = yield* srv.req("/api/experimental/pair", {
          method: "POST",
          headers: { authorization: PASSWORD_AUTH, "content-type": "application/json" },
          body: JSON.stringify({ name: "gpu-box", workerOnly: true }),
        })
        const after = Date.now()
        expect(addRes.status).toBe(200)
        const added = (yield* Effect.promise(() => addRes.json())) as {
          data: { id: string; code: string; expires: number }
        }
        expect(added.data.id).toMatch(/^pair_/)
        expect(added.data.code).toMatch(/^[A-Za-z0-9_-]{21}[AQgw]$/)
        expect(Number.isInteger(added.data.expires)).toBe(true)
        expect(added.data.expires).toBeGreaterThanOrEqual(before + 300_000)
        expect(added.data.expires).toBeLessThanOrEqual(after + 300_000)

        // Repeated /auth/connect attempts with the worker-only token return 401 without consuming
        // either the worker invitation or the normal invitation.
        for (let i = 0; i < 12; i++) {
          const attempt = yield* srv.req(`/auth/connect/${added.data.code}`, {
            headers: { accept: "application/json" },
          })
          expect(attempt.status).toBe(401)
        }

        const workerStatus = yield* srv.req(`/api/experimental/pair/${added.data.id}`, {
          headers: { authorization: PASSWORD_AUTH },
        })
        expect(yield* Effect.promise(() => workerStatus.json())).toEqual({
          data: { id: added.data.id, status: "pending" },
        })

        // The normal code is still active and redeemable.
        const redeemNormal = yield* srv.req(`/auth/connect/${normal.code}`, {
          headers: { accept: "application/json" },
        })
        expect(redeemNormal.status).toBe(200)
      }),
  )

  it.live(
    "4. Legacy password-derived session token appears as old_ in GET /api/experimental/device and removing it revokes it (401)",
    () =>
      Effect.gen(function* () {
        const srv = yield* bootRealEffectServer({ devicesFlag: true })

        const legacyToken = ServerAuth.issueSession({
          password: Option.some(PASSWORD),
          username: "opencode",
        })!
        const legacyHash = ServerAuth.hashToken(legacyToken)

        // Legacy session token authenticates and automatically records itself as an old_ device.
        const listRes = yield* srv.req("/api/experimental/device", {
          headers: { authorization: basicAuth(legacyToken), "user-agent": "LegacyClient/1.0" },
        })
        expect(listRes.status).toBe(200)
        const listBody = (yield* Effect.promise(() => listRes.json())) as {
          data: Array<{ id: string; kind: string; platform: string | null; current: boolean }>
        }
        const oldEntry = listBody.data.find((d) => d.kind === "legacy")
        expect(oldEntry).toBeDefined()
        expect(oldEntry!.id).toMatch(/^old_/)
        expect(oldEntry!.platform).toBe("LegacyClient/1.0")
        expect(oldEntry!.current).toBe(true)

        // Track a stream under the legacy principal's tokenHash and verify deletion kills it.
        let legacyStreamClosed = false
        srv.streamTracker.register(legacyHash, {
          close: () => {
            legacyStreamClosed = true
          },
        })

        const delRes = yield* srv.req(`/api/experimental/device/${oldEntry!.id}`, {
          method: "DELETE",
          headers: { authorization: PASSWORD_AUTH },
        })
        expect(delRes.status).toBe(204)
        expect(legacyStreamClosed).toBe(true)

        // Revoked legacy token immediately fails with 401.
        const afterRevoke = yield* srv.req("/api/info", {
          headers: { authorization: basicAuth(legacyToken) },
        })
        expect(afterRevoke.status).toBe(401)

        // Revoked legacy device no longer appears in the active device list.
        const listAfterRes = yield* srv.req("/api/experimental/device", {
          headers: { authorization: PASSWORD_AUTH },
        })
        const listAfter = (yield* Effect.promise(() => listAfterRes.json())) as {
          data: Array<{ id: string }>
        }
        expect(listAfter.data.some((d) => d.id === oldEntry!.id)).toBe(false)
      }),
  )

  it.live(
    "5. opencode-http/1 Duplex with P2p.httpPrincipals emitted via server.emit('connection', duplex) serves GET /api/info with NO Authorization header and fails immediately after removal",
    () =>
      Effect.gen(function* () {
        const srv = yield* bootRealEffectServer({ devicesFlag: true })

        // Enroll a P2P client device in the real Devices registry.
        const peerKey = new Uint8Array(randomBytes(32))
        const enrolled = yield* srv.devices.enrollP2pDevice({
          key: peerKey,
          role: "client",
          name: "P2P Phone",
          platform: "ios",
        })
        const encodedKey = Devices.encodePublicKey(peerKey)

        // Wrap a PeerStream pair in P2p.peerStreamToDuplex, attach P2p.httpPrincipals, and emit onto the real http.Server.
        const [clientStream, serverStream] = MemoryPeerStream.pair(1)
        const duplex = P2p.peerStreamToDuplex(serverStream)
        P2p.httpPrincipals.set(duplex, {
          id: enrolled.id,
          role: "client",
          key: encodedKey,
          name: "P2P Phone",
          platform: "ios",
        })
        srv.streamTracker.register(enrolled.id, DeviceStreamTracker.fromStream(duplex))
        srv.rawServer.emit("connection", duplex)

        // Request 1: GET /api/info with NO Authorization header over keep-alive P2P Duplex.
        const infoResp = yield* Effect.promise(async () => {
          await clientStream.write(
            Buffer.from("GET /api/info HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n"),
          )
          return await readHttpResponse(clientStream)
        })
        expect(infoResp.status).toBe(200)
        const infoJson = JSON.parse(infoResp.body) as {
          version: string
          capabilities?: { devices?: { management?: boolean } }
        }
        expect(infoJson.version).toBe("test-devices")
        expect(infoJson.capabilities?.devices?.management).toBe(true)

        // Request 2 on the SAME keep-alive P2P Duplex: GET /api/experimental/device reports current: true.
        const listResp = yield* Effect.promise(async () => {
          await clientStream.write(
            Buffer.from("GET /api/experimental/device HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n"),
          )
          return await readHttpResponse(clientStream)
        })
        expect(listResp.status).toBe(200)
        const listJson = JSON.parse(listResp.body) as {
          data: Array<{ id: string; name: string | null; current: boolean; status: { type: string } }>
        }
        const p2pEntry = listJson.data.find((d) => d.id === enrolled.id)
        expect(p2pEntry).toBeDefined()
        expect(p2pEntry!.name).toBe("P2P Phone")
        expect(p2pEntry!.current).toBe(true)
        expect(p2pEntry!.status.type).toBe("online")

        // Remove the P2P client device -> live Duplex is destroyed immediately!
        const delRes = yield* srv.req(`/api/experimental/device/${enrolled.id}`, {
          method: "DELETE",
          headers: { authorization: PASSWORD_AUTH },
        })
        expect(delRes.status).toBe(204)
        expect(duplex.destroyed).toBe(true)

        // Even a fresh P2P Duplex carrying the removed device's principal AND a valid server-password Authorization header
        // is rejected with 401 (no escalation to the server password on opencode-http/1 streams).
        const [clientStream2, serverStream2] = MemoryPeerStream.pair(2)
        const duplex2 = P2p.peerStreamToDuplex(serverStream2)
        P2p.httpPrincipals.set(duplex2, {
          id: enrolled.id,
          role: "client",
          key: encodedKey,
          name: "P2P Phone",
          platform: "ios",
        })
        srv.rawServer.emit("connection", duplex2)

        const postDeleteResp = yield* Effect.promise(async () => {
          await clientStream2.write(
            Buffer.from(
              `GET /api/info HTTP/1.1\r\nHost: localhost\r\nAuthorization: ${PASSWORD_AUTH}\r\nConnection: close\r\n\r\n`,
            ),
          )
          return await readHttpResponse(clientStream2)
        })
        expect(postDeleteResp.status).toBe(401)
      }),
  )

  it.live("flag off preserves legacy pairing and gates /api/experimental/device with 403", () =>
    Effect.gen(function* () {
      const srv = yield* bootRealEffectServer({ devicesFlag: false })

      const listRes = yield* srv.req("/api/experimental/device", {
        headers: { authorization: PASSWORD_AUTH },
      })
      expect(listRes.status).toBe(403)

      const pairRes = yield* srv.req("/api/pair", {
        method: "POST",
        headers: { authorization: PASSWORD_AUTH },
      })
      expect(pairRes.status).toBe(200)
      const pair = (yield* Effect.promise(() => pairRes.json())) as {
        id?: string
        code: string
        expires_in: number
      }
      expect(pair.id).toBeUndefined()
      expect(pair.code).toMatch(/^[A-Za-z0-9_-]{22}$/)

      const connectRes = yield* srv.req(`/auth/connect/${pair.code}`, {
        headers: { accept: "application/json" },
      })
      expect(connectRes.status).toBe(200)
      const { token } = (yield* Effect.promise(() => connectRes.json())) as { token: string }
      expect(token.startsWith("ocdev_")).toBe(false)
      expect(ServerAuth.verifySession(token, { password: Option.some(PASSWORD), username: "opencode" })).toBe(true)
    }),
  )

  it.live("redacts /auth/connect/* pairing codes in ServerProcess tracing spans", () => {
    const spans: Tracer.NativeSpan[] = []
    const tracer = Tracer.make({
      span(options) {
        const span = new Tracer.NativeSpan(options)
        spans.push(span)
        return span
      },
    })
    return Effect.gen(function* () {
      const tmp = yield* tmpdirScoped("opencode-devices-trace-")
      const server = yield* ServerProcess.start<never, never>({
        hostname: "127.0.0.1",
        port: 0,
        password: PASSWORD,
        app: { version: "test-trace" },
        database: { path: ":memory:" },
        models: { fetch: false },
        fs: { filewatcher: false },
        config: { directory: tmp.path, project: false, content: JSON.stringify({ experimental: { devices: true } }) },
      })
      const base = HttpServer.formatAddress(server.address)
      const secretCode = "ABEiM0RVZneImaq7zN3u_w"
      const res = yield* Effect.promise(() =>
        fetch(new URL(`/auth/connect/${secretCode}`, base), {
          headers: { accept: "application/json" },
        }),
      )
      expect(res.status).toBe(401)

      const connectSpans = spans.filter((s) => {
        const p = s.attributes.get("url.path")
        return typeof p === "string" && p.includes("/auth/connect/")
      })
      expect(connectSpans.length).toBeGreaterThan(0)
      for (const span of connectSpans) {
        expect(span.attributes.get("url.path")).toBe("/auth/connect/<redacted>")
        const full = span.attributes.get("url.full")
        if (typeof full === "string") {
          expect(full).not.toContain(secretCode)
          expect(full).toContain("/auth/connect/<redacted>")
        }
      }
    }).pipe(Effect.withTracer(tracer), Effect.scoped)
  })

  it.live("removing a paired client closes its live /api/event SSE stream and deletes its push registration", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped("opencode-devices-sse-push-")
      const server = yield* ServerProcess.start<never, never>({
        hostname: "127.0.0.1",
        port: 0,
        password: PASSWORD,
        app: { version: "test-sse-push" },
        database: { path: ":memory:" },
        models: { fetch: false },
        fs: { filewatcher: false },
        config: { directory: tmp.path, project: false, content: JSON.stringify({ experimental: { devices: true } }) },
      })
      const base = HttpServer.formatAddress(server.address)
      const adminHeaders = { authorization: `Basic ${Buffer.from(`opencode:${PASSWORD}`).toString("base64")}` }

      const pairRes = yield* Effect.promise(() =>
        fetch(new URL("/api/pair", base), { method: "POST", headers: adminHeaders }),
      )
      expect(pairRes.status).toBe(200)
      const { code } = (yield* Effect.promise(() => pairRes.json())) as { code: string }

      const connectRes = yield* Effect.promise(() =>
        fetch(new URL(`/auth/connect/${code}?name=Pixel`, base), { headers: { accept: "application/json" } }),
      )
      expect(connectRes.status).toBe(200)
      const { token } = (yield* Effect.promise(() => connectRes.json())) as { token: string }
      expect(token.startsWith("ocdev_")).toBe(true)
      const clientHeaders = { authorization: `Basic ${Buffer.from(`opencode:${token}`).toString("base64")}` }

      const sseRes = yield* Effect.promise(() => fetch(new URL("/api/event", base), { headers: clientHeaders }))
      expect(sseRes.status).toBe(200)
      const reader = sseRes.body!.getReader()
      const firstChunk = yield* Effect.promise(() => reader.read())
      expect(firstChunk.done).toBe(false)
      expect(new TextDecoder().decode(firstChunk.value)).toContain("server.connected")

      const listBeforeRes = yield* Effect.promise(() =>
        fetch(new URL("/api/experimental/device", base), { headers: adminHeaders }),
      )
      expect(listBeforeRes.status).toBe(200)
      const listBefore = (yield* Effect.promise(() => listBeforeRes.json())) as {
        data: Array<{ id: string; name: string | null; status: { type: string } }>
      }
      const paired = listBefore.data.find((d) => d.name === "Pixel")
      expect(paired).toBeDefined()
      expect(paired!.status.type).toBe("online")

      const pushId = "12345678-1234-1234-1234-123456789abc"
      const ecdh = createECDH("prime256v1")
      ecdh.generateKeys()
      const regRes = yield* Effect.promise(() =>
        fetch(new URL(`/api/experimental/push/device/${pushId}`, base), {
          method: "PUT",
          headers: { ...clientHeaders, "content-type": "application/json" },
          body: JSON.stringify({
            callbackURL: "https://relay.example.com/v2/notify/sealed",
            expiresAt: Date.now() + 86_400_000,
            publicKey: ecdh.getPublicKey("base64"),
            platform: "android",
            name: "Pixel",
            formats: [1],
          }),
        }),
      )
      expect(regRes.status).toBe(200)

      const pushBeforeRes = yield* Effect.promise(() =>
        fetch(new URL("/api/experimental/push", base), { headers: adminHeaders }),
      )
      const pushBefore = (yield* Effect.promise(() => pushBeforeRes.json())) as { data: { devices: Array<{ id: string }> } }
      expect(pushBefore.data.devices.map((d) => d.id)).toEqual([pushId])

      const delRes = yield* Effect.promise(() =>
        fetch(new URL(`/api/experimental/device/${paired!.id}`, base), { method: "DELETE", headers: adminHeaders }),
      )
      expect(delRes.status).toBe(204)

      const ended = yield* Effect.promise(async () => {
        const deadline = Date.now() + 2_000
        while (Date.now() < deadline) {
          const chunk = await Promise.race([
            reader.read(),
            new Promise<never>((_, reject) => setTimeout(() => reject(new Error("SSE stream stayed open")), 2_000)),
          ])
          if (chunk.done) return true
        }
        return false
      })
      expect(ended).toBe(true)

      const pushAfterRes = yield* Effect.promise(() =>
        fetch(new URL("/api/experimental/push", base), { headers: adminHeaders }),
      )
      const pushAfter = (yield* Effect.promise(() => pushAfterRes.json())) as { data: { devices: Array<{ id: string }> } }
      expect(pushAfter.data.devices).toEqual([])

      const afterRes = yield* Effect.promise(() => fetch(new URL("/api/info", base), { headers: clientHeaders }))
      expect(afterRes.status).toBe(401)
    }).pipe(Effect.scoped),
  )

  const attachDesktopP2p = Effect.fnUntraced(function* (
    srv: Effect.Success<ReturnType<typeof bootRealEffectServer>>,
    name = "Dax MacBook",
  ) {
    const clientKey = new Uint8Array(randomBytes(32))
    const enrolled = yield* srv.devices.enrollP2pDevice({
      key: clientKey,
      role: "desktop",
      name,
      platform: "darwin/arm64",
    })
    const [clientStream, serverStream] = MemoryPeerStream.pair(30)
    const duplex = P2p.peerStreamToDuplex(serverStream)
    P2p.httpPrincipals.set(duplex, {
      id: enrolled.id,
      role: "desktop",
      key: Devices.encodePublicKey(clientKey),
      name,
      platform: "darwin/arm64",
    })
    srv.streamTracker.register(enrolled.id, DeviceStreamTracker.fromStream(duplex))
    srv.rawServer.emit("connection", duplex)

    const send = (method: string, path: string, body?: unknown) =>
      Effect.promise(async () => {
        const rawBody = body === undefined ? "" : JSON.stringify(body)
        const headers = [
          `${method} ${path} HTTP/1.1`,
          "Host: localhost",
          "Connection: keep-alive",
          ...(body !== undefined
            ? ["Content-Type: application/json", `Content-Length: ${Buffer.byteLength(rawBody)}`]
            : []),
        ].join("\r\n")
        await clientStream.write(Buffer.from(`${headers}\r\n\r\n${rawBody}`))
        return await readHttpResponse(clientStream)
      })

    return { id: enrolled.id, clientKey, duplex, send }
  })

  it.live("6. POST /api/experimental/device/self/worker validates principal/key, registers idempotently, and unifies device list", () =>
    Effect.gen(function* () {
      const srv = yield* bootRealEffectServer({ devicesFlag: true })
      const workerKey1 = new Uint8Array(randomBytes(32))
      const workerKey2 = new Uint8Array(randomBytes(32))

      // Password-only and legacy session callers are rejected with 403.
      const pwRes = yield* srv.req("/api/experimental/device/self/worker", {
        method: "POST",
        headers: { authorization: PASSWORD_AUTH, "content-type": "application/json" },
        body: JSON.stringify({ key: Devices.encodePublicKey(workerKey1) }),
      })
      expect(pwRes.status).toBe(403)

      const legacyToken = ServerAuth.issueSession({ password: Option.some(PASSWORD), username: "opencode" })!
      const legacyRes = yield* srv.req("/api/experimental/device/self/worker", {
        method: "POST",
        headers: { authorization: basicAuth(legacyToken), "content-type": "application/json" },
        body: JSON.stringify({ key: Devices.encodePublicKey(workerKey1) }),
      })
      expect(legacyRes.status).toBe(403)

      const desktop = yield* attachDesktopP2p(srv)

      // Bad key -> 400; claiming own client key -> 409.
      expect((yield* desktop.send("POST", "/api/experimental/device/self/worker", { key: "bad" })).status).toBe(400)
      expect(
        (
          yield* desktop.send("POST", "/api/experimental/device/self/worker", {
            key: Devices.encodePublicKey(desktop.clientKey),
          })
        ).status,
      ).toBe(409)

      // Hex key registers cleanly; base64url retry is idempotent; new key rotates in place.
      const reg = yield* desktop.send("POST", "/api/experimental/device/self/worker", {
        key: Buffer.from(workerKey1).toString("hex"),
        name: "Dax MacBook",
        platform: "darwin/arm64",
      })
      expect(reg.status).toBe(200)
      const regData = (JSON.parse(reg.body) as { data: { id: string; workerId: string; assignedName: string; serverPub: string } }).data
      expect(regData.id).toBe(desktop.id)
      expect(regData.workerId).toBe("dax-macbook")
      expect(regData.assignedName).toBe("dax-macbook")
      expect(Devices.decodePublicKey(regData.serverPub)).toBeDefined()

      const retry = yield* desktop.send("POST", "/api/experimental/device/self/worker", {
        key: Devices.encodePublicKey(workerKey1),
      })
      expect(retry.status).toBe(200)
      expect((JSON.parse(retry.body) as { data: { workerId: string } }).data.workerId).toBe("dax-macbook")

      const rotated = yield* desktop.send("POST", "/api/experimental/device/self/worker", {
        key: Devices.encodePublicKey(workerKey2),
      })
      expect(rotated.status).toBe(200)
      expect((JSON.parse(rotated.body) as { data: { workerId: string } }).data.workerId).toBe("dax-macbook")

      // Unified device list folds dax-macbook into the desktop row.
      const list = JSON.parse((yield* desktop.send("GET", "/api/experimental/device")).body) as {
        data: Array<{ id: string; role: string; capabilities: string[]; workerId?: string; current: boolean }>
      }
      expect(list.data.some((d) => d.id === "dax-macbook")).toBe(false)
      expect(list.data.find((d) => d.id === desktop.id)).toMatchObject({
        id: desktop.id,
        role: "desktop",
        capabilities: ["client", "worker"],
        workerId: "dax-macbook",
        current: true,
      })
    }),
  )

  it.live("7. DELETE /api/experimental/device/self/worker unlinks worker capability without disconnecting the client", () =>
    Effect.gen(function* () {
      const srv = yield* bootRealEffectServer({ devicesFlag: true })
      const desktop = yield* attachDesktopP2p(srv)
      const workerKey = new Uint8Array(randomBytes(32))

      expect(
        (
          yield* desktop.send("POST", "/api/experimental/device/self/worker", {
            key: Devices.encodePublicKey(workerKey),
          })
        ).status,
      ).toBe(200)

      expect((yield* desktop.send("DELETE", "/api/experimental/device/self/worker")).status).toBe(204)
      expect(desktop.duplex.destroyed).toBe(false)

      const list = JSON.parse((yield* desktop.send("GET", "/api/experimental/device")).body) as {
        data: Array<{ id: string; capabilities: string[]; workerId?: string }>
      }
      const row = list.data.find((d) => d.id === desktop.id)
      expect(row?.capabilities).toEqual(["client"])
      expect(row?.workerId).toBeUndefined()

      // Also works via an ocdev_ device token.
      const tokenClient = yield* srv.devices.createTokenClient({ name: "Web Desktop", platform: "darwin" })
      const tokenReg = yield* srv.req("/api/experimental/device/self/worker", {
        method: "POST",
        headers: { authorization: basicAuth(tokenClient.token), "content-type": "application/json" },
        body: JSON.stringify({ key: Devices.encodePublicKey(new Uint8Array(randomBytes(32))) }),
      })
      expect(tokenReg.status).toBe(200)
      const tokenDel = yield* srv.req("/api/experimental/device/self/worker", {
        method: "DELETE",
        headers: { authorization: basicAuth(tokenClient.token) },
      })
      expect(tokenDel.status).toBe(204)
    }),
  )

  it.live("8. linked worker update returns unified dev_* ID and DELETE /api/experimental/device/:id revokes both", () =>
    Effect.gen(function* () {
      const srv = yield* bootRealEffectServer({ devicesFlag: true })
      const desktop = yield* attachDesktopP2p(srv)
      const workerSeed = new Uint8Array(randomBytes(32))
      const workerIdentity = Identity.fromSeed(workerSeed)

      const reg = yield* desktop.send("POST", "/api/experimental/device/self/worker", {
        key: Devices.encodePublicKey(workerIdentity.publicKey),
        name: "Dax MacBook",
      })
      expect(reg.status).toBe(200)
      const { workerId, serverPub } = (JSON.parse(reg.body) as { data: { workerId: string; serverPub: string } }).data

      // Connect the linked worker over /api/experimental/device/link and respond to update requests.
      const wsUrl = new URL("/api/experimental/device/link", srv.base)
      wsUrl.protocol = "ws:"
      const messages = yield* Queue.unbounded<Uint8Array, Cause.Done>()
      const opened = Promise.withResolvers<boolean>()
      const ws = yield* Effect.acquireRelease(
        Effect.sync(() => {
          const socket = Object.assign(new WebSocket(wsUrl), { binaryType: "arraybuffer" })
          socket.addEventListener("open", () => opened.resolve(true))
          socket.addEventListener("message", (event) => {
            if (event.data instanceof ArrayBuffer) Queue.offerUnsafe(messages, new Uint8Array(event.data))
          })
          socket.addEventListener("close", () => {
            Queue.endUnsafe(messages)
            opened.resolve(false)
          })
          return socket
        }),
        (socket) => Effect.sync(() => socket.close()),
      )
      expect(yield* Effect.promise(() => opened.promise)).toBe(true)

      const linked = yield* Link.connect(
        {
          receive: Queue.take(messages).pipe(Effect.mapError(() => new Link.Closed())),
          send: (message: Uint8Array) => Effect.sync(() => ws.send(new Uint8Array(message))),
        },
        {
          home: Devices.decodePublicKey(serverPub)!,
          identity: workerIdentity,
        },
      )
      linked.send({
        type: "hello",
        protocol: 3,
        os: "darwin",
        arch: "arm64",
        home: "/Users/dax",
        instance: Machine.Instance.make(crypto.randomUUID()),
        processes: [],
        version: "0.3.0",
      })
      yield* linked.messages.pipe(
        Stream.runForEach((msg) =>
          Effect.sync(() => {
            if (msg.type === "update") {
              linked.send({ type: "update", req: msg.req, ok: true, state: "up-to-date" })
            }
          }),
        ),
        Effect.forkScoped,
      )

      // Wait until the unified row shows worker online.
      yield* Effect.gen(function* () {
        for (let i = 0; i < 40; i++) {
          const list = JSON.parse((yield* desktop.send("GET", "/api/experimental/device")).body) as {
            data: Array<{ id: string; status: { type: string; version?: string } }>
          }
          if (list.data.find((d) => d.id === desktop.id)?.status.version === "0.3.0") return
          yield* Effect.sleep("25 millis")
        }
        throw new Error("Linked worker did not come online")
      })

      // POST /api/experimental/device/:id/update returns unified dev_* ID whether addressed by dev_* or workerId.
      for (const target of [desktop.id, workerId]) {
        const res = yield* srv.req(`/api/experimental/device/${target}/update`, {
          method: "POST",
          headers: { authorization: PASSWORD_AUTH, "content-type": "application/json" },
          body: JSON.stringify({ version: "0.3.0" }),
        })
        expect(res.status).toBe(200)
        const body = (yield* Effect.promise(() => res.json())) as { data: { device: string; state: string } }
        expect(body.data.device).toBe(desktop.id)
        expect(body.data.state).toBe("up-to-date")
      }

      // Atomic DELETE removes both client and linked worker and destroys the live duplex.
      const del = yield* srv.req(`/api/experimental/device/${desktop.id}`, {
        method: "DELETE",
        headers: { authorization: PASSWORD_AUTH },
      })
      expect(del.status).toBe(204)
      expect(desktop.duplex.destroyed).toBe(true)

      const finalList = (yield* Effect.promise(() =>
        srv.req("/api/experimental/device", { headers: { authorization: PASSWORD_AUTH } }).pipe(
          Effect.flatMap((r) => Effect.promise(() => r.json())),
          Effect.runPromise,
        ),
      )) as { data: unknown[] }
      expect(finalList.data).toEqual([])
    }),
  )

  it.live("9. P2P enrollment rolls back on send failure or mid-flight cancel, blocks HTTP race, and devices:false tears down & rebinds cleanly", () =>
    Effect.gen(function* () {
      let flagEnabled = true
      const flagOverride = DevicesFlag.node.replace(
        makeGlobalNode({
          service: DevicesFlag.Service,
          layer: Layer.succeed(
            DevicesFlag.Service,
            DevicesFlag.Service.of({
              enabled: Effect.sync(() => flagEnabled),
              relays: Effect.succeed(false as const),
            }),
          ),
          deps: [],
        }),
      )
      const srv = yield* bootRealEffectServer({ devicesFlag: true, overrides: [flagOverride] })
      const bus = Context.get(srv.context, Bus.Service)
      const deviceP2p = Context.get(srv.context, DeviceP2p.Service)
      const browserTunnel = Context.get(srv.context, BrowserTunnelGateway.Service)

      const makeLookupKey = (): TokenLookupKey => ({
        lookupSeed: new Uint8Array(32).fill(5),
        lookupIdentity: {
          publicKey: new Uint8Array(32).fill(6),
          id: "06".repeat(32),
          sign: async () => new Uint8Array(64),
        },
        lookupPub: new Uint8Array(32).fill(6),
        lookupPubHex: "06".repeat(32),
        lookupHash: new Uint8Array(32).fill(8),
        psk: new Uint8Array(32).fill(9),
        wipe: () => {},
      })

      let nextGen = 1
      let lastInsertedId: TokenPairId = { slot: 0, gen: 1 }
      let nextClaimReq: EnrollReq | undefined
      let bindOptions: BindOptions | undefined
      let bindCount = 0
      const closedReasons: Array<CloseReasonCode | undefined> = []
      let onCloseSignal = Promise.withResolvers<void>()
      let onBindSignal = Promise.withResolvers<void>()

      const binding: Binding = {
        bun: {
          CloseReason,
          MAX_FRAME_BYTES,
          DEFAULT_RELAY_URL: "wss://p2p.anoma.ly/ws",
          DEFAULT_STUN_ADDR: "p2p.anoma.ly:3478",
          async bind(opts) {
            bindOptions = opts
            bindCount += 1
            const endpoint: PeerEndpoint = {
              id: `server-${bindCount}`,
              publicKey: new Uint8Array(32).fill(7),
              udpPort: 40000,
              udpPortV6: 40001,
              signal: {
                authed: false,
                id: `server-${bindCount}`,
                urls: [],
                async pairPublish(p) {
                  return { lookupPubHex: "00".repeat(32), seq: p.seq, status: p.status, ttlSecs: p.ttlSecs ?? 300 }
                },
              },
              async connect() {
                throw new Error("not implemented")
              },
              async accept() {
                return null
              },
              async updateRelays() {},
              async close(c) {
                closedReasons.push(c?.reason)
                onCloseSignal.resolve()
              },
            }
            onBindSignal.resolve()
            return endpoint
          },
          toCarrier(stream) {
            return {
              send: (msg) => stream.write(msg),
              receive: async () => {
                const msg = await stream.read()
                if (msg === null) throw new Error("closed")
                return msg
              },
              close: () => stream.close(),
            }
          },
        },
        pair: {
          TOKEN_PAIR_PROTOCOL: "opencode-pair-token/1",
          PAIR_TOKEN_BYTES: 16,
          PAIR_TOKEN_LENGTH: 22,
          TOKEN_PAIR_DEFAULT_TTL_MS: 300_000,
          TOKEN_PAIR_DEFAULT_MAX_ACTIVE: 8,
          encodePairToken: () => "ABEiM0RVZneImaq7zN3u_w",
          generatePairToken: () => "ABEiM0RVZneImaq7zN3u_w",
          parsePairToken: () => new Uint8Array(16),
          deriveTokenLookupKey: async () => makeLookupKey(),
          TokenPairTable: class implements TokenPairTable {
            activeCount() {
              return 1
            }
            prune() {
              return 0
            }
            state() {
              return "pending" as const
            }
            async insert() {
              lastInsertedId = { slot: 0, gen: nextGen++ }
              return { id: lastInsertedId, keys: makeLookupKey() }
            }
            async claim() {
              return { id: lastInsertedId, req: nextClaimReq! }
            }
            async respond() {
              return new Uint8Array([0x33])
            }
            cancel() {
              return true
            }
            wipe() {}
          },
        },
      }

      const makePairConn = (remoteKey: Uint8Array, serverStream: PeerStream) => {
        let closed = false
        let closeReason: CloseReasonCode | null = null
        let delivered = false
        const listeners = new Set<(reason: CloseReasonCode, retryable: boolean) => void>()
        const done = Promise.withResolvers<CloseReasonCode | null>()
        const finish = (reason: CloseReasonCode) => {
          if (closed) return
          closed = true
          closeReason = reason
          for (const fn of listeners) fn(reason, false)
          done.resolve(reason)
        }
        const conn: PeerConn = {
          remoteId: Buffer.from(remoteKey).toString("hex"),
          remoteKey,
          remotePeerKey: remoteKey,
          protocol: P2p.PROTOCOL_PAIR,
          isInitiator: false,
          mode: "direct-lan",
          rttMs: 1,
          get closed() {
            return closed
          },
          get closeReason() {
            return closeReason
          },
          get phase() {
            return closed ? "closed" : "connected"
          },
          openStream: () => serverStream,
          acceptStream: async () => {
            if (delivered) return null
            delivered = true
            return serverStream
          },
          onClose: (fn) => {
            listeners.add(fn)
            return () => listeners.delete(fn)
          },
          describe: () => ({ type: "blood-p2p", route: { path: "direct", rtt: 1 } }),
          close: () => finish(CloseReason.LocalClose),
          abort: async (reason = CloseReason.Aborted) => finish(reason),
        }
        return { conn, done: done.promise }
      }

      yield* deviceP2p
        .attach({
          emitConnection: (socket) => srv.rawServer.emit("connection", socket),
          isServerReady: () => true,
        })
        .pipe(
          Effect.provideService(P2p.Testing, {
            offline: true,
            load: async () => binding,
            watch: () => {},
          }),
        )

      const issueViaHttp = () =>
        Effect.gen(function* () {
          const res = yield* srv.req("/api/pair", { method: "POST", headers: { authorization: PASSWORD_AUTH } })
          expect(res.status).toBe(200)
          return (yield* Effect.promise(() => res.json())) as { id: string; code: string }
        })

      // H6a: TokenResp send failure rolls back the newly enrolled device and cancels the invitation.
      const inv1 = yield* issueViaHttp()
      expect(bindCount).toBe(1)
      const key1 = new Uint8Array(randomBytes(32))
      nextClaimReq = { ed25519Pub: key1, role: "client", name: "FailSend", platform: "ios" }
      const [s1Server, s1Client] = MemoryPeerStream.pair(1)
      s1Server.write = async () => {
        throw new Error("write failed")
      }
      const p1 = makePairConn(key1, s1Server)
      bindOptions!.onConnection!(p1.conn)
      yield* Effect.promise(() => s1Client.write(new Uint8Array([0x01])))
      expect(yield* Effect.promise(() => p1.done)).toBe(CloseReason.Aborted)
      expect(yield* srv.devices.lookupByKey(key1)).toBeUndefined()
      expect(yield* srv.pairing.status(inv1.id)).toEqual({ state: "cancelled" })

      // H6b: Cancellation while TokenResp is in flight causes commit to fail and rolls back the device.
      const inv2 = yield* issueViaHttp()
      const key2 = new Uint8Array(randomBytes(32))
      nextClaimReq = { ed25519Pub: key2, role: "client", name: "CancelMid", platform: "ios" }
      const [s2Server, s2Client] = MemoryPeerStream.pair(2)
      const origWrite2 = s2Server.write.bind(s2Server)
      s2Server.write = async (bytes) => {
        await Effect.runPromise(srv.pairing.cancel(inv2.id, "cancelled"))
        return origWrite2(bytes)
      }
      const p2 = makePairConn(key2, s2Server)
      bindOptions!.onConnection!(p2.conn)
      yield* Effect.promise(() => s2Client.write(new Uint8Array([0x01])))
      expect(yield* Effect.promise(() => p2.done)).toBe(CloseReason.Aborted)
      expect(yield* srv.devices.lookupByKey(key2)).toBeUndefined()
      expect(yield* srv.pairing.status(inv2.id)).toEqual({ state: "cancelled" })

      // H6c: Concurrent HTTP redemption while P2P holds the reservation is rejected (401); P2P commits once.
      const inv3 = yield* issueViaHttp()
      const key3 = new Uint8Array(randomBytes(32))
      nextClaimReq = { ed25519Pub: key3, role: "client", name: "Winner", platform: "ios" }
      const [s3Server, s3Client] = MemoryPeerStream.pair(3)
      const origWrite3 = s3Server.write.bind(s3Server)
      let httpRaceStatus = 0
      s3Server.write = async (bytes) => {
        const res = await fetch(new URL(`/auth/connect/${encodeURIComponent(inv3.code)}`, srv.base), {
          headers: { accept: "application/json" },
        })
        httpRaceStatus = res.status
        return origWrite3(bytes)
      }
      const p3 = makePairConn(key3, s3Server)
      bindOptions!.onConnection!(p3.conn)
      yield* Effect.promise(() => s3Client.write(new Uint8Array([0x01])))
      expect(yield* Effect.promise(() => s3Client.read())).toEqual(new Uint8Array([0x33]))
      expect(yield* Effect.promise(() => s3Client.read())).toBeNull()
      p3.conn.close()
      expect(httpRaceStatus).toBe(401)
      const winner = yield* srv.devices.lookupByKey(key3)
      expect(winner).toBeDefined()
      expect((yield* srv.devices.list()).length).toBe(1)

      // H8: Connect a real worker WS link, track device/legacy/password streams, hold a pending invite & tunnel ticket,
      // then flip devices: false and verify teardown, followed by devices: true re-binding cleanly.
      const desktop = yield* attachDesktopP2p(srv)
      const workerIdentity = Identity.fromSeed(new Uint8Array(randomBytes(32)))
      const reg = yield* desktop.send("POST", "/api/experimental/device/self/worker", {
        key: Devices.encodePublicKey(workerIdentity.publicKey),
        name: "h8-worker",
      })
      expect(reg.status).toBe(200)
      const { serverPub } = (JSON.parse(reg.body) as { data: { workerId: string; serverPub: string } }).data

      const wsUrl = new URL("/api/experimental/device/link", srv.base)
      wsUrl.protocol = "ws:"
      const messages = yield* Queue.unbounded<Uint8Array, Cause.Done>()
      const wsOpened = Promise.withResolvers<boolean>()
      const wsClosed = Promise.withResolvers<void>()
      const ws = yield* Effect.acquireRelease(
        Effect.sync(() => {
          const socket = Object.assign(new WebSocket(wsUrl), { binaryType: "arraybuffer" })
          socket.addEventListener("open", () => wsOpened.resolve(true))
          socket.addEventListener("message", (event) => {
            if (event.data instanceof ArrayBuffer) Queue.offerUnsafe(messages, new Uint8Array(event.data))
          })
          socket.addEventListener("close", () => {
            Queue.endUnsafe(messages)
            wsOpened.resolve(false)
            wsClosed.resolve()
          })
          return socket
        }),
        (socket) => Effect.sync(() => socket.close()),
      )
      expect(yield* Effect.promise(() => wsOpened.promise)).toBe(true)
      yield* Link.connect(
        {
          receive: Queue.take(messages).pipe(Effect.mapError(() => new Link.Closed())),
          send: (message: Uint8Array) => Effect.sync(() => ws.send(new Uint8Array(message))),
        },
        { home: Devices.decodePublicKey(serverPub)!, identity: workerIdentity },
      )

      const pendingInv = yield* issueViaHttp()
      const pendingTunnel = yield* browserTunnel.issueTicket({
        connectionID: "h8-conn",
        protocol: 1,
        principalId: winner!.id,
      })
      const legacyHash = "b".repeat(64)
      let devClosed = false
      let legacyClosed = false
      let pwClosed = false
      srv.streamTracker.register(winner!.id, { close: () => (devClosed = true) })
      srv.streamTracker.register(legacyHash, { close: () => (legacyClosed = true) })
      srv.streamTracker.register(ServerAuth.PASSWORD_PRINCIPAL_ID, { close: () => (pwClosed = true) })

      onCloseSignal = Promise.withResolvers<void>()
      flagEnabled = false
      yield* bus.publish(ConfigEvent.Updated, {})
      yield* Effect.promise(() => Promise.all([onCloseSignal.promise, wsClosed.promise]))

      expect(closedReasons).toEqual([CloseReason.Shutdown])
      expect(yield* srv.pairing.status(pendingInv.id)).toEqual({ state: "cancelled" })
      expect(devClosed).toBe(true)
      expect(legacyClosed).toBe(false)
      expect(pwClosed).toBe(false)
      expect(
        yield* browserTunnel.consumeTicket({ ticket: pendingTunnel.ticket, connectionID: "h8-conn", protocol: 1 }),
      ).toBeUndefined()

      // Flipping devices back to true re-binds the P2P endpoint cleanly (since paired devices exist).
      onBindSignal = Promise.withResolvers<void>()
      flagEnabled = true
      yield* bus.publish(ConfigEvent.Updated, {})
      yield* Effect.promise(() => onBindSignal.promise)
      expect(bindCount).toBe(2)
    }),
  )
})