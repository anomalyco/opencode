import { describe, expect } from "bun:test"
import { createECDH, randomBytes } from "node:crypto"
import { createServer } from "node:http"
import { NodeHttpServer } from "@effect/platform-node"
import { Devices } from "@opencode/core/device"
import { P2p } from "@opencode/core/machine/p2p"
import { MAX_FRAME_BYTES, type PeerStream } from "@opencode/core/machine/p2p-binding"
import { ServerAuth } from "@opencode/server/auth"
import { ServerPairing } from "@opencode/server/pairing"
import { createRoutes } from "@opencode/server/routes"
import { DeviceStreamTracker } from "@opencode/server/stream-tracker"
import { Context, Effect, Exit, Layer, Option, Scope, Tracer } from "effect"
import { HttpRouter, HttpServer } from "effect/http"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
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
    "1. POST /api/pair (4 words) -> GET /auth/connect/<words> -> ocdev_ token -> device list -> DELETE revokes (401) & kills tracked streams",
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

        // Issue four-word pairing code.
        const pairRes = yield* srv.req("/api/pair", {
          method: "POST",
          headers: { authorization: PASSWORD_AUTH },
        })
        expect(pairRes.status).toBe(200)
        const pair = (yield* Effect.promise(() => pairRes.json())) as {
          id: string
          code: string
          expires_in: number
          words: boolean
        }
        expect(pair.id).toMatch(/^pair_/)
        expect(pair.words).toBe(true)
        expect(pair.expires_in).toBe(300)
        expect(pair.code.split("-")).toHaveLength(4)

        // HTML navigation canonicalizes mixed-case/space-separated words without consuming or counting misses.
        const messy = pair.code.split("-").map((w) => w.toUpperCase()).join(" ")
        const redirectRes = yield* srv.req(`/auth/connect/${encodeURIComponent(messy)}`, {
          headers: { accept: "text/html" },
        })
        expect(redirectRes.status).toBe(302)
        expect(redirectRes.headers.get("location")).toBe(`/#pair=${encodeURIComponent(pair.code)}`)
        expect(yield* srv.pairing.missCount()).toBe(0)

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
    "3. POST /api/experimental/device/add issues worker-only code refused at GET /auth/connect/:code (401) without burning or counting misses",
    () =>
      Effect.gen(function* () {
        const srv = yield* bootRealEffectServer({ devicesFlag: true })

        // Issue a normal client-redeemable code alongside the worker-only code.
        const normalRes = yield* srv.req("/api/pair", {
          method: "POST",
          headers: { authorization: PASSWORD_AUTH },
        })
        const normal = (yield* Effect.promise(() => normalRes.json())) as { id: string; code: string }

        // Issue a pre-named worker-only code.
        const addRes = yield* srv.req("/api/experimental/device/add", {
          method: "POST",
          headers: { authorization: PASSWORD_AUTH, "content-type": "application/json" },
          body: JSON.stringify({ name: "gpu-box" }),
        })
        expect(addRes.status).toBe(200)
        const added = (yield* Effect.promise(() => addRes.json())) as {
          data: { id: string; code: string; expires_in: number }
        }
        expect(added.data.id).toMatch(/^pair_/)
        expect(added.data.code.split("-")).toHaveLength(4)
        expect(added.data.expires_in).toBe(300)

        // Hit /auth/connect with the worker-only code > MAX_MISSES (10) times: every attempt is 401,
        // miss counter stays 0, and neither the worker invitation nor the normal invitation is burned.
        for (let i = 0; i < 12; i++) {
          const attempt = yield* srv.req(`/auth/connect/${added.data.code}`, {
            headers: { accept: "application/json" },
          })
          expect(attempt.status).toBe(401)
        }
        expect(yield* srv.pairing.missCount()).toBe(0)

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
        code: string
        expires_in: number
        words?: boolean
      }
      expect(pair.words).toBeUndefined()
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
      const secretCode = "violin-garden-tiger-lamp"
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

  it.live(
    "6. POST/DELETE /api/experimental/device/self/worker registers, rotates, unlinks, and atomically revokes a dual-key desktop device",
    () =>
      Effect.gen(function* () {
        const srv = yield* bootRealEffectServer({ devicesFlag: true })

        // Password-only call is rejected with 403.
        const workerKey1 = new Uint8Array(randomBytes(32))
        const workerKey2 = new Uint8Array(randomBytes(32))
        const pwAttempt = yield* srv.req("/api/experimental/device/self/worker", {
          method: "POST",
          headers: { authorization: PASSWORD_AUTH, "content-type": "application/json" },
          body: JSON.stringify({ key: Devices.encodePublicKey(workerKey1), name: "Desk" }),
        })
        expect(pwAttempt.status).toBe(403)

        // Legacy session token is also rejected with 403.
        const legacyToken = ServerAuth.issueSession({ password: Option.some(PASSWORD), username: "opencode" })!
        const legacyAttempt = yield* srv.req("/api/experimental/device/self/worker", {
          method: "POST",
          headers: { authorization: basicAuth(legacyToken), "content-type": "application/json" },
          body: JSON.stringify({ key: Devices.encodePublicKey(workerKey1) }),
        })
        expect(legacyAttempt.status).toBe(403)

        // Enroll a P2P desktop device (`role: "desktop"`) and open an opencode-http/1 Duplex stream.
        const desktopClientKey = new Uint8Array(randomBytes(32))
        const desktopEnrolled = yield* srv.devices.enrollP2pDevice({
          key: desktopClientKey,
          role: "desktop",
          name: "Dax MacBook",
          platform: "darwin/arm64",
        })
        expect(desktopEnrolled.role).toBe("desktop")

        const [clientStream, serverStream] = MemoryPeerStream.pair(30)
        const duplex = P2p.peerStreamToDuplex(serverStream)
        P2p.httpPrincipals.set(duplex, {
          id: desktopEnrolled.id,
          role: "desktop",
          key: Devices.encodePublicKey(desktopClientKey),
          name: "Dax MacBook",
          platform: "darwin/arm64",
        })
        srv.streamTracker.register(desktopEnrolled.id, DeviceStreamTracker.fromStream(duplex))
        srv.rawServer.emit("connection", duplex)

        const sendP2pJson = (method: string, path: string, body?: unknown) =>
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

        // Invalid key returns 400.
        const badKeyResp = yield* sendP2pJson("POST", "/api/experimental/device/self/worker", { key: "too-short" })
        expect(badKeyResp.status).toBe(400)

        // Claiming own client_key returns 409 Conflict.
        const ownKeyResp = yield* sendP2pJson("POST", "/api/experimental/device/self/worker", {
          key: Devices.encodePublicKey(desktopClientKey),
        })
        expect(ownKeyResp.status).toBe(409)

        // Register workerKey1 (hex format accepted too!).
        const regResp = yield* sendP2pJson("POST", "/api/experimental/device/self/worker", {
          key: Buffer.from(workerKey1).toString("hex"),
          name: "Dax MacBook",
          platform: "darwin/arm64",
        })
        expect(regResp.status).toBe(200)
        const regBody = JSON.parse(regResp.body) as {
          data: { id: string; assignedName: string; workerId: string; serverPub: string; relayUrls: string[] }
        }
        expect(regBody.data.id).toBe(desktopEnrolled.id)
        expect(regBody.data.workerId).toBe("dax-macbook")
        expect(regBody.data.assignedName).toBe("dax-macbook")
        expect(Devices.decodePublicKey(regBody.data.serverPub)).toBeDefined()
        expect(Array.isArray(regBody.data.relayUrls)).toBe(true)

        // Idempotent retry with base64url encoding of the same key returns identical workerId.
        const retryResp = yield* sendP2pJson("POST", "/api/experimental/device/self/worker", {
          key: Devices.encodePublicKey(workerKey1),
        })
        expect(retryResp.status).toBe(200)
        const retryBody = JSON.parse(retryResp.body) as { data: { workerId: string } }
        expect(retryBody.data.workerId).toBe("dax-macbook")

        // GET /api/experimental/device returns ONE unified entry with capabilities ["client", "worker"].
        const listResp = yield* sendP2pJson("GET", "/api/experimental/device")
        expect(listResp.status).toBe(200)
        const listBody = JSON.parse(listResp.body) as {
          data: Array<{
            id: string
            role: string
            kind: string
            capabilities: string[]
            workerId?: string | null
            current: boolean
            status: { type: string }
          }>
        }
        expect(listBody.data.filter((d) => d.id === "dax-macbook")).toHaveLength(0)
        const entry = listBody.data.find((d) => d.id === desktopEnrolled.id)
        expect(entry).toBeDefined()
        expect(entry!.role).toBe("desktop")
        expect(entry!.capabilities).toEqual(["client", "worker"])
        expect(entry!.workerId).toBe("dax-macbook")
        expect(entry!.current).toBe(true)
        expect(entry!.status.type).toBe("online")

        // Rotate to workerKey2: keeps assignedName and updates worker key.
        const rotateResp = yield* sendP2pJson("POST", "/api/experimental/device/self/worker", {
          key: Devices.encodePublicKey(workerKey2),
        })
        expect(rotateResp.status).toBe(200)
        const rotateBody = JSON.parse(rotateResp.body) as { data: { workerId: string } }
        expect(rotateBody.data.workerId).toBe("dax-macbook")

        // Toggle worker mode OFF via DELETE /api/experimental/device/self/worker:
        // keeps Desktop client connected and removes worker capability.
        const unlinkResp = yield* sendP2pJson("DELETE", "/api/experimental/device/self/worker")
        expect(unlinkResp.status).toBe(204)
        expect(duplex.destroyed).toBe(false)

        const listAfterUnlinkResp = yield* sendP2pJson("GET", "/api/experimental/device")
        expect(listAfterUnlinkResp.status).toBe(200)
        const listAfterUnlink = JSON.parse(listAfterUnlinkResp.body) as {
          data: Array<{ id: string; capabilities: string[]; workerId?: string | null }>
        }
        const entryAfterUnlink = listAfterUnlink.data.find((d) => d.id === desktopEnrolled.id)
        expect(entryAfterUnlink?.capabilities).toEqual(["client"])
        expect(entryAfterUnlink?.workerId).toBeUndefined()

        // Re-register workerKey2, then atomically DELETE /api/experimental/device/:id.
        const relinkResp = yield* sendP2pJson("POST", "/api/experimental/device/self/worker", {
          key: Devices.encodePublicKey(workerKey2),
          name: "Dax MacBook",
        })
        expect(relinkResp.status).toBe(200)

        const delResp = yield* srv.req(`/api/experimental/device/${desktopEnrolled.id}`, {
          method: "DELETE",
          headers: { authorization: PASSWORD_AUTH },
        })
        expect(delResp.status).toBe(204)
        expect(duplex.destroyed).toBe(true)

        // Neither desktop client nor linked worker remains in the device list.
        const finalListRes = yield* srv.req("/api/experimental/device", {
          headers: { authorization: PASSWORD_AUTH },
        })
        const finalList = (yield* Effect.promise(() => finalListRes.json())) as {
          data: Array<{ id: string; kind: string }>
        }
        expect(finalList.data.filter((d) => d.kind !== "legacy")).toEqual([])

        // Also verify self-registration works via an `ocdev_` device token and can be unlinked cleanly.
        const tokenClient = yield* srv.devices.createTokenClient({ name: "Web Desktop", platform: "darwin" })
        const tokenWorkerKey = new Uint8Array(randomBytes(32))
        const tokenRegRes = yield* srv.req("/api/experimental/device/self/worker", {
          method: "POST",
          headers: { authorization: basicAuth(tokenClient.token), "content-type": "application/json" },
          body: JSON.stringify({ key: Devices.encodePublicKey(tokenWorkerKey) }),
        })
        expect(tokenRegRes.status).toBe(200)
        const tokenRegBody = (yield* Effect.promise(() => tokenRegRes.json())) as {
          data: { id: string; workerId: string }
        }
        expect(tokenRegBody.data.id).toBe(tokenClient.device.id)
        expect(tokenRegBody.data.workerId).toBe("web-desktop")

        const tokenDelRes = yield* srv.req("/api/experimental/device/self/worker", {
          method: "DELETE",
          headers: { authorization: basicAuth(tokenClient.token) },
        })
        expect(tokenDelRes.status).toBe(204)
      }),
  )
})