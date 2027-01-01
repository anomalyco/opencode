import { describe, expect, test } from "bun:test"
import http from "node:http"
import { randomBytes } from "node:crypto"
import { Effect } from "effect"
import { Identity } from "@opencode/core/machine/identity"
import { P2p } from "@opencode/core/machine/p2p"
import loadBinding, {
  CloseReason,
  MAX_FRAME_BYTES,
  isPermanentMissingBindingError,
  type Binding,
  type BindOptions,
  type CloseReasonCode,
  type EnrollReq,
  type EnrollResp,
  type PairTable,
  type PeerConn,
  type PeerEndpoint,
  type PeerStream,
} from "@opencode/core/machine/p2p-binding"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { KV } from "@opencode/core/kv"
import { Database } from "@opencode/core/database/database"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { tmpdirScoped } from "../fixture/tmpdir"
import { it } from "../lib/effect"

/** Simple in-memory bidirectional `PeerStream` pair for deterministic offline testing. */
class MemoryPeerStream implements PeerStream {
  readonly id: number
  readonly sentFrames: Uint8Array[] = []
  private readonly rxQueue: Array<Uint8Array | null> = []
  private readonly rxWaiters: Array<(val: Uint8Array | null) => void> = []
  private remoteClosed = false
  localClosed = false
  resetCode: number | undefined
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
      throw new RangeError(`frame length ${bytes.byteLength} exceeds MAX_FRAME_BYTES (${MAX_FRAME_BYTES})`)
    }
    if (this.localClosed) throw new Error("stream closed")
    const copy = new Uint8Array(bytes)
    this.sentFrames.push(copy)
    this.peer?._deliver(copy)
  }

  async writeMany(chunks: readonly Uint8Array[]): Promise<void> {
    for (const c of chunks) await this.write(c)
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

  reset(code = 0): void {
    this.resetCode = code
    this.localClosed = true
    this._deliver(null)
    this.peer?._deliver(null)
  }
}

class MockPeerConn implements PeerConn {
  readonly remoteId: string
  readonly remoteKey: Uint8Array
  readonly remotePeerKey: Uint8Array
  readonly protocol: string | undefined
  readonly isInitiator = false
  readonly mode = "direct-lan" as const
  readonly rttMs = 2
  closed = false
  closeReason: CloseReasonCode | null = null
  phase: "connected" | "closed" = "connected"
  abortedWith: Array<{ reason: CloseReasonCode; lingerMs?: number }> = []

  private readonly inboundStreams: Array<PeerStream | null> = []
  private readonly streamWaiters: Array<(s: PeerStream | null) => void> = []
  private readonly closeListeners = new Set<(reason: CloseReasonCode, retryable: boolean) => void>()

  constructor(remoteKey: Uint8Array, protocol: string | undefined) {
    this.remoteKey = remoteKey
    this.remotePeerKey = remoteKey
    this.remoteId = Buffer.from(remoteKey).toString("hex")
    this.protocol = protocol
  }

  pushInboundStream(stream: PeerStream) {
    const waiter = this.streamWaiters.shift()
    if (waiter) waiter(stream)
    else this.inboundStreams.push(stream)
  }

  openStream(): PeerStream {
    const [a] = MemoryPeerStream.pair()
    return a
  }

  acceptStream(): Promise<PeerStream | null> {
    if (this.inboundStreams.length > 0) return Promise.resolve(this.inboundStreams.shift()!)
    if (this.closed) return Promise.resolve(null)
    return new Promise<PeerStream | null>((resolve) => {
      this.streamWaiters.push(resolve)
    })
  }

  onClose(listener: (reason: CloseReasonCode, retryable: boolean) => void): () => void {
    this.closeListeners.add(listener)
    return () => this.closeListeners.delete(listener)
  }

  describe() {
    return { type: "blood-p2p" as const, route: { path: "direct" as const, rtt: this.rttMs } }
  }

  close(): void {
    this.finish(CloseReason.LocalClose)
  }

  async abort(reason: CloseReasonCode = CloseReason.Aborted, options?: { readonly lingerMs?: number }): Promise<void> {
    this.abortedWith.push({ reason, lingerMs: options?.lingerMs })
    this.finish(reason)
  }

  private finish(reason: CloseReasonCode) {
    if (this.closed) return
    this.closed = true
    this.closeReason = reason
    this.phase = "closed"
    while (this.streamWaiters.length > 0) this.streamWaiters.shift()!(null)
    for (const fn of this.closeListeners) fn(reason, false)
  }
}

async function readAllFromStream(stream: MemoryPeerStream): Promise<Buffer> {
  const chunks: Buffer[] = []
  while (true) {
    const chunk = await stream.read()
    if (chunk === null) break
    chunks.push(Buffer.from(chunk))
  }
  return Buffer.concat(chunks)
}

function makeMockBinding(state: {
  bindOptions?: BindOptions
  signalAuthed: boolean
  published: Array<{ seq: number; status: string; ttlSecs?: number }>
  updatedRelays: Array<readonly string[]>
  closedWith: Array<{ reason?: CloseReasonCode; lingerMs?: number }>
}): Binding {
  const endpoint: PeerEndpoint = {
    id: "server-id",
    publicKey: new Uint8Array(32).fill(7),
    udpPort: 40000,
    udpPortV6: 40001,
    signal: {
      get authed() {
        return state.signalAuthed
      },
      id: "server-id",
      urls: ["wss://p2p.anoma.ly/ws"],
      async pairPublish(opts) {
        state.published.push({ seq: opts.seq, status: opts.status, ttlSecs: opts.ttlSecs })
        return {
          lookupPubHex: "00".repeat(32),
          seq: opts.seq,
          status: opts.status,
          ttlSecs: opts.ttlSecs ?? 300,
        }
      },
    },
    async connect() {
      throw new Error("not implemented")
    },
    async accept() {
      return null
    },
    async updateRelays(urls) {
      state.updatedRelays.push([...urls])
    },
    async close(opts) {
      state.closedWith.push(opts ?? {})
    },
  }

  return {
    bun: {
      CloseReason,
      MAX_FRAME_BYTES,
      DEFAULT_RELAY_URL: "wss://p2p.anoma.ly/ws",
      DEFAULT_STUN_ADDR: "p2p.anoma.ly:3478",
      async bind(opts) {
        state.bindOptions = opts
        return endpoint
      },
      toCarrier(stream, describe) {
        return {
          send: (msg) => stream.write(msg),
          receive: async () => {
            const msg = await stream.read()
            if (msg === null) throw new Error("closed")
            return msg
          },
          close: () => stream.close(),
          ...(describe ? { describe } : {}),
        }
      },
    },
    pair: {
      PAIR_ALPN: "opencode-pair/1",
      encodePairCode: () => "alpha-beta-gamma-delta",
      parsePairCode: (s) => s.trim().toLowerCase(),
      hashPairCode: () => new Uint8Array(32),
      lookupBuckets: () => [1n, 0n, 2n],
      deriveLookupKey: () => ({
        bucket: 1n,
        seed: new Uint8Array(32),
        publicKey: new Uint8Array(32),
        keyHash: new Uint8Array(32),
        wipe() {},
      }),
      PairTable: class implements PairTable {
        insert() {
          return 1n
        }
        claimHello() {
          return { pairId: 1n, hostHello: new Uint8Array([1]) }
        }
        recvConfirm() {
          return new Uint8Array([2])
        }
        recvEnroll(): EnrollReq {
          return { ed25519Pub: new Uint8Array(32), role: "client", name: "test", platform: "darwin" }
        }
        sendEnrollResp() {
          return new Uint8Array([3])
        }
        state() {
          return "completed" as const
        }
        cancel() {
          return true
        }
        prune() {
          return 0
        }
        free() {}
      },
    },
  }
}

const tempIdentityLayers = (directory: string) =>
  AppNodeBuilder.build(LayerNode.group([Database.node, KV.node, Identity.node]), [
    Global.node.replace(
      Global.layerWith({
        data: directory,
        cache: directory,
        config: directory,
        state: directory,
        tmp: directory,
        bin: directory,
        log: directory,
        repos: directory,
      }),
    ),
  ])

describe("p2p-binding", () => {
  test("loads @anomaly/p2p binding when installed (or returns undefined cleanly if absent)", async () => {
    const loaded = await loadBinding()
    if (loaded !== undefined) {
      expect(typeof loaded.bun.bind).toBe("function")
      expect(typeof loaded.pair.PairTable).toBe("function")
      expect(loaded.pair.encodePairCode()).toMatch(/^[a-z]+-[a-z]+-[a-z]+-[a-z]+$/)
    } else {
      expect(loaded).toBeUndefined()
    }
  })

  test("identifies permanent missing-binding errors", () => {
    const modNotFound = Object.assign(new Error("Cannot find module '@anomaly/p2p/bun'"), {
      code: "MODULE_NOT_FOUND",
    })
    const dlopen = Object.assign(new Error("dlopen failed"), { code: "ERR_DLOPEN_FAILED" })
    const bunFfi = new Error("Module bun:ffi is not available")
    const transient = new Error("ECONNREFUSED")

    expect(isPermanentMissingBindingError(modNotFound)).toBe(true)
    expect(isPermanentMissingBindingError(dlopen)).toBe(true)
    expect(isPermanentMissingBindingError(bunFfi)).toBe(true)
    expect(isPermanentMissingBindingError(transient)).toBe(false)
  })
})

describe("peerStreamToDuplex HTTP integration", () => {
  test("serves GET, POST, keep-alive, half-close, and >200KiB chunked responses over server.emit('connection', duplex)", async () => {
    const largePayload = "x".repeat(210_000)
    const observed: Array<{
      path: string
      method: string
      remoteAddress: string | undefined
      principalId: string | undefined
      body: string
    }> = []

    const server = http.createServer((req, res) => {
      const chunks: Buffer[] = []
      req.on("data", (c: Buffer) => chunks.push(c))
      req.on("end", () => {
        const principal = P2p.httpPrincipals.get(req.socket)
        observed.push({
          path: req.url ?? "",
          method: req.method ?? "",
          remoteAddress: req.socket.remoteAddress,
          principalId: principal?.id,
          body: Buffer.concat(chunks).toString("utf8"),
        })
        if (req.url === "/large") {
          res.writeHead(200, { "content-type": "text/plain", "content-length": String(largePayload.length) })
          res.end(largePayload)
          return
        }
        const reply = JSON.stringify({ ok: true, method: req.method, path: req.url, body: Buffer.concat(chunks).toString("utf8") })
        res.writeHead(200, { "content-type": "application/json", "content-length": String(Buffer.byteLength(reply)) })
        res.end(reply)
      })
    })

    // 1. Keep-alive GET + POST on one stream, followed by half-close + large >200KiB response.
    const [serverStream, clientStream] = MemoryPeerStream.pair(1)
    const duplex = P2p.peerStreamToDuplex(serverStream)
    expect(duplex.remoteAddress).toBe("blood-p2p")
    expect(duplex.address()).toEqual({ address: "blood-p2p", family: "IPv4", port: 0 })
    expect(duplex.setNoDelay(true)).toBe(duplex)
    expect(duplex.setKeepAlive(true, 1000)).toBe(duplex)
    expect(duplex.setTimeout(0)).toBe(duplex)

    P2p.httpPrincipals.set(duplex, {
      id: "dev_testclient",
      role: "client",
      key: "base64url-key",
      name: "Test Client",
      platform: "darwin",
    })
    server.emit("connection", duplex)

    const rawRequests = [
      "GET /ping HTTP/1.1\r\nHost: opencode\r\nConnection: keep-alive\r\n\r\n",
      "POST /echo HTTP/1.1\r\nHost: opencode\r\nContent-Length: 11\r\nConnection: keep-alive\r\n\r\nhello world",
      "GET /large HTTP/1.1\r\nHost: opencode\r\nConnection: close\r\n\r\n",
    ].join("")

    await clientStream.write(new TextEncoder().encode(rawRequests))

    // Server closes the stream after the Connection: close /large response finishes.
    const rawResponse = (await readAllFromStream(clientStream)).toString("utf8")
    clientStream.close()

    expect(observed).toEqual([
      { path: "/ping", method: "GET", remoteAddress: "blood-p2p", principalId: "dev_testclient", body: "" },
      { path: "/echo", method: "POST", remoteAddress: "blood-p2p", principalId: "dev_testclient", body: "hello world" },
      { path: "/large", method: "GET", remoteAddress: "blood-p2p", principalId: "dev_testclient", body: "" },
    ])

    // Every single frame emitted on the underlying PeerStream respected MAX_FRAME_BYTES (65,497 B).
    expect(serverStream.sentFrames.length).toBeGreaterThanOrEqual(4)
    for (const frame of serverStream.sentFrames) {
      expect(frame.byteLength).toBeLessThanOrEqual(MAX_FRAME_BYTES)
    }

    // Full large payload arrived intact.
    expect(rawResponse).toContain(`"path":"/ping"`)
    expect(rawResponse).toContain(`"body":"hello world"`)
    expect(rawResponse).toContain(largePayload)

    server.close()
  })

  test("preserves allowHalfOpen: true when remote side half-closes before server writes response", async () => {
    const server = http.createServer((req, res) => {
      req.resume()
      req.on("end", () => {
        const body = "half-open-ok"
        res.writeHead(200, { "content-type": "text/plain", "content-length": String(body.length) })
        res.end(body)
      })
    })
    ;(server as unknown as { httpAllowHalfOpen: boolean }).httpAllowHalfOpen = true

    const [serverStream, clientStream] = MemoryPeerStream.pair(2)
    const duplex = P2p.peerStreamToDuplex(serverStream)
    expect(duplex.allowHalfOpen).toBe(true)
    server.emit("connection", duplex)

    await clientStream.write(
      new TextEncoder().encode("GET /half HTTP/1.1\r\nHost: opencode\r\nConnection: close\r\n\r\n"),
    )
    clientStream.close()

    const resp = (await readAllFromStream(clientStream)).toString("utf8")
    expect(resp).toContain("HTTP/1.1 200 OK")
    expect(resp).toContain("half-open-ok")
    server.close()
  })
})

describe("P2p.carrier MAX_FRAME_BYTES enforcement", () => {
  it.effect("sends frames <= MAX_FRAME_BYTES and drops frames exceeding MAX_FRAME_BYTES", () =>
    Effect.gen(function* () {
      const [serverStream, clientStream] = MemoryPeerStream.pair(5)
      const conn = new MockPeerConn(new Uint8Array(32).fill(1), P2p.PROTOCOL_LINK)
      let dropped = false
      const c = P2p.carrier(serverStream, conn, () => {
        dropped = true
      })

      const okFrame = new Uint8Array(MAX_FRAME_BYTES).fill(0xab)
      yield* c.send(okFrame)
      expect(dropped).toBe(false)
      const received = yield* Effect.promise(() => clientStream.read())
      expect(received?.byteLength).toBe(MAX_FRAME_BYTES)

      // Oversized frame (> 65,497 B) invokes drop cleanly without throwing.
      const tooBig = new Uint8Array(MAX_FRAME_BYTES + 1)
      yield* c.send(tooBig)
      expect(dropped).toBe(true)
    }),
  )
})

describe("P2p.listen dispatch, authorization, pairing, revocation, and policy", () => {
  it.effect("dispatches opencode-pair/1, opencode-link/1, opencode-http/1, enforces roles & boot readiness, and aborts on revoke/policy/shutdown", () =>
    Effect.gen(function* () {
      const dir = yield* tmpdirScoped()
      yield* Effect.gen(function* () {
        const mockState = {
          bindOptions: undefined as BindOptions | undefined,
          signalAuthed: true,
          published: [] as Array<{ seq: number; status: string; ttlSecs?: number }>,
          updatedRelays: [] as Array<readonly string[]>,
          closedWith: [] as Array<{ reason?: CloseReasonCode; lingerMs?: number }>,
        }
        const binding = makeMockBinding(mockState)

        const clientKey = new Uint8Array(randomBytes(32))
        const desktopKey = new Uint8Array(randomBytes(32))
        const workerKey = new Uint8Array(randomBytes(32))
        const unknownKey = new Uint8Array(randomBytes(32))
        const joinerKey = new Uint8Array(randomBytes(32))

        const clientKeyB64 = Buffer.from(clientKey).toString("base64url")
        const desktopKeyB64 = Buffer.from(desktopKey).toString("base64url")
        const workerKeyB64 = Buffer.from(workerKey).toString("base64url")

        let serverReady = false
        let policyAllowed = true
        let spoofEnrollPub = false

        const pairSteps: string[] = []
        const mockPairTable: PairTable = {
          insert: () => 42n,
          claimHello: (_remoteId, _hello) => {
            pairSteps.push("claimHello")
            return { pairId: 42n, hostHello: new Uint8Array([0x11]) }
          },
          recvConfirm: (pairId, _remoteId, _confirm) => {
            pairSteps.push(`recvConfirm:${pairId}`)
            return new Uint8Array([0x22])
          },
          recvEnroll: (pairId, remoteId, _enroll) => {
            pairSteps.push(`recvEnroll:${pairId}`)
            return {
              ed25519Pub: spoofEnrollPub ? new Uint8Array(32).fill(0xff) : remoteId,
              role: "client",
              name: "iPhone",
              platform: "ios",
            }
          },
          sendEnrollResp: (pairId, _resp) => {
            pairSteps.push(`sendEnrollResp:${pairId}`)
            return new Uint8Array([0x33])
          },
          state: () => "completed",
          cancel: () => true,
          prune: () => 0,
          free: () => {},
        }

        const emittedSockets: P2p.PeerHttpSocket[] = []
        const linkedWorkers: string[] = []
        const server = http.createServer((req, res) => {
          const principal = P2p.httpPrincipals.get(req.socket)
          const body = JSON.stringify({ device: principal?.id ?? null })
          res.writeHead(200, { "content-type": "application/json", "content-length": String(body.length) })
          res.end(body)
        })

        const enrolledResp: EnrollResp = {
          serverPub: new Uint8Array(32).fill(7),
          deviceId: "dev_paired1",
          assignedName: "iPhone",
          relayUrls: ["wss://p2p.anoma.ly/ws"],
        }

        const handle = yield* P2p.listen({
          relays: ["wss://p2p.anoma.ly/ws"],
          isPolicyAllowed: () => policyAllowed,
          isServerReady: () => serverReady,
          lookupDevice: (key) => {
            const b64 = Buffer.from(key).toString("base64url")
            if (b64 === clientKeyB64) {
              return { id: "dev_client1", role: "client", key: clientKeyB64, name: "Client 1", platform: "darwin" }
            }
            if (b64 === desktopKeyB64) {
              return { id: "dev_desktop1", role: "desktop", key: desktopKeyB64, name: "Desktop 1", platform: "darwin" }
            }
            if (b64 === workerKeyB64) {
              return { id: "gpu-worker", role: "worker", key: workerKeyB64, name: "gpu-worker", platform: "linux" }
            }
            return undefined
          },
          pairTable: mockPairTable,
          onEnroll: async () => ({
            ok: true,
            resp: enrolledResp,
            publishUsed: { lookupSeed: new Uint8Array(32).fill(9), seq: 2, ttlSecs: 300 },
          }),
          onLink: (device) =>
            Effect.sync(() => {
              linkedWorkers.push(device.id)
            }),
          emitConnection: (socket) => {
            emittedSockets.push(socket)
            server.emit("connection", socket)
          },
        }).pipe(
          Effect.provideService(P2p.Testing, {
            offline: false,
            load: async () => binding,
            watch: () => {},
          }),
        )

        expect(handle).toBeDefined()
        const onAuthorize = mockState.bindOptions!.onAuthorize!
        const onConnection = mockState.bindOptions!.onConnection!
        expect(mockState.bindOptions!.acceptPool).toBe("opencode")

        const auth = (k: Uint8Array, p: string | undefined) =>
          Effect.promise(() => Promise.resolve(onAuthorize(k, p)))

        // 1. Authorization during boot (serverReady === false): opencode-http/1 returns Transient.
        expect(yield* auth(clientKey, P2p.PROTOCOL_HTTP)).toBe(CloseReason.Transient)
        expect(yield* auth(workerKey, P2p.PROTOCOL_LINK)).toBeNull()
        expect(yield* auth(clientKey, P2p.PROTOCOL_LINK)).toBe(CloseReason.WrongRole)
        expect(yield* auth(unknownKey, P2p.PROTOCOL_LINK)).toBe(CloseReason.Revoked)
        expect(yield* auth(unknownKey, P2p.PROTOCOL_PAIR)).toBeNull()

        // Once server is ready, opencode-http/1 admits client + desktop and rejects worker with WrongRole.
        serverReady = true
        expect(yield* auth(clientKey, P2p.PROTOCOL_HTTP)).toBeNull()
        expect(yield* auth(desktopKey, P2p.PROTOCOL_HTTP)).toBeNull()
        expect(yield* auth(desktopKey, P2p.PROTOCOL_LINK)).toBe(CloseReason.WrongRole)
        expect(yield* auth(workerKey, P2p.PROTOCOL_HTTP)).toBe(CloseReason.WrongRole)
        expect(yield* auth(unknownKey, P2p.PROTOCOL_HTTP)).toBe(CloseReason.Revoked)

        // 2. opencode-pair/1 handshake completes and publishes `used`.
        yield* Effect.promise(async () => {
          const pairConn = new MockPeerConn(joinerKey, P2p.PROTOCOL_PAIR)
          const [pairServerStream, pairJoinerStream] = MemoryPeerStream.pair(10)
          pairConn.pushInboundStream(pairServerStream)
          onConnection(pairConn)

          await pairJoinerStream.write(new Uint8Array([0x01]))
          expect(await pairJoinerStream.read()).toEqual(new Uint8Array([0x11]))
          await pairJoinerStream.write(new Uint8Array([0x02]))
          expect(await pairJoinerStream.read()).toEqual(new Uint8Array([0x22]))
          await pairJoinerStream.write(new Uint8Array([0x03]))
          expect(await pairJoinerStream.read()).toEqual(new Uint8Array([0x33]))
          expect(await pairJoinerStream.read()).toBeNull()
          await new Promise((r) => setTimeout(r, 10))
        })
        expect(pairSteps).toEqual(["claimHello", "recvConfirm:42", "recvEnroll:42", "sendEnrollResp:42"])
        expect(mockState.published).toEqual([{ seq: 2, status: "used", ttlSecs: 300 }])

        // 2b. opencode-pair/1 aborts with IdentityMismatch if EnrollReq.ed25519Pub != conn.remotePeerKey.
        spoofEnrollPub = true
        const spoofConn = new MockPeerConn(joinerKey, P2p.PROTOCOL_PAIR)
        yield* Effect.promise(async () => {
          const [pairServerStream, pairJoinerStream] = MemoryPeerStream.pair(11)
          spoofConn.pushInboundStream(pairServerStream)
          onConnection(spoofConn)
          await pairJoinerStream.write(new Uint8Array([0x01]))
          await pairJoinerStream.read()
          await pairJoinerStream.write(new Uint8Array([0x02]))
          await pairJoinerStream.read()
          await pairJoinerStream.write(new Uint8Array([0x03]))
          await new Promise((r) => setTimeout(r, 10))
        })
        expect(spoofConn.abortedWith).toEqual([{ reason: CloseReason.IdentityMismatch, lingerMs: undefined }])
        spoofEnrollPub = false

        // 2c. opencode-link/1 dispatches worker connections and rejects client role.
        const linkConn = new MockPeerConn(workerKey, P2p.PROTOCOL_LINK)
        const [linkServerStream] = MemoryPeerStream.pair(12)
        linkConn.pushInboundStream(linkServerStream)
        onConnection(linkConn)
        yield* Effect.promise(() => new Promise((r) => setTimeout(r, 10)))
        expect(linkedWorkers).toEqual(["gpu-worker"])
        expect(handle!.activeConnections("gpu-worker")).toBe(1)

        // 3. opencode-http/1 serves real HTTP over PeerConn -> Duplex and revokes immediately.
        const httpConn = new MockPeerConn(clientKey, P2p.PROTOCOL_HTTP)
        const httpReply = yield* Effect.promise(async () => {
          const [httpServerStream, httpClientStream] = MemoryPeerStream.pair(20)
          httpConn.pushInboundStream(httpServerStream)
          onConnection(httpConn)
          await httpClientStream.write(
            new TextEncoder().encode("GET /whoami HTTP/1.1\r\nHost: opencode\r\nConnection: keep-alive\r\n\r\n"),
          )
          let text = ""
          while (!text.includes("dev_client1")) {
            const chunk = await httpClientStream.read()
            if (chunk === null) break
            text += new TextDecoder().decode(chunk)
          }
          return text
        })
        expect(httpReply).toContain(`"device":"dev_client1"`)
        expect(handle!.activeConnections("dev_client1")).toBe(1)
        expect(emittedSockets.length).toBe(1)
        expect(emittedSockets[0]!.destroyed).toBe(false)

        // Revoking the device aborts PeerConn with CloseReason.Revoked and destroys the live Duplex immediately.
        yield* handle!.revokeDevice("dev_client1")
        expect(httpConn.abortedWith).toEqual([{ reason: CloseReason.Revoked, lingerMs: undefined }])
        expect(emittedSockets[0]!.destroyed).toBe(true)
        expect(handle!.activeConnections("dev_client1")).toBe(0)

        // 4. updateRelays & pairPublish (offline returns undefined cleanly).
        yield* handle!.updateRelays(["wss://custom.relay/ws"])
        expect(mockState.updatedRelays).toEqual([["wss://custom.relay/ws"]])

        mockState.signalAuthed = false
        const offlinePub = yield* handle!.pairPublish(new Uint8Array(32), 3, "open", 300)
        expect(offlinePub).toBeUndefined()

        // 5. Policy deny aborts live connections with CloseReason.PolicyDenied and closes endpoint.
        const liveConn = new MockPeerConn(clientKey, P2p.PROTOCOL_HTTP)
        onConnection(liveConn)
        yield* Effect.promise(() => new Promise((r) => setTimeout(r, 10)))
        expect(handle!.activeConnections("dev_client1")).toBe(1)

        policyAllowed = false
        expect(yield* auth(clientKey, P2p.PROTOCOL_HTTP)).toBe(CloseReason.PolicyDenied)

        yield* handle!.onPolicyDeny()
        expect(liveConn.abortedWith).toEqual([{ reason: CloseReason.PolicyDenied, lingerMs: undefined }])
        expect(linkConn.abortedWith).toEqual([{ reason: CloseReason.PolicyDenied, lingerMs: undefined }])
        expect(mockState.closedWith).toEqual([{ reason: CloseReason.PolicyDenied }])

        server.close()
      }).pipe(Effect.provide(tempIdentityLayers(dir.path)))
    }),
  )

  it.effect("shutdown aborts active connections with CloseReason.Shutdown and 150ms linger", () =>
    Effect.gen(function* () {
      const dir = yield* tmpdirScoped()
      yield* Effect.gen(function* () {
        const mockState = {
          bindOptions: undefined as BindOptions | undefined,
          signalAuthed: false,
          published: [] as Array<{ seq: number; status: string; ttlSecs?: number }>,
          updatedRelays: [] as Array<readonly string[]>,
          closedWith: [] as Array<{ reason?: CloseReasonCode; lingerMs?: number }>,
        }
        const binding = makeMockBinding(mockState)
        const clientKey = new Uint8Array(randomBytes(32))
        const clientKeyB64 = Buffer.from(clientKey).toString("base64url")

        const handle = yield* P2p.listen({
          relays: false,
          lookupDevice: (key) =>
            Buffer.from(key).toString("base64url") === clientKeyB64
              ? { id: "dev_shutdown", role: "client", key: clientKeyB64, name: null, platform: null }
              : undefined,
          emitConnection: () => {},
        }).pipe(
          Effect.provideService(P2p.Testing, {
            offline: true,
            load: async () => binding,
            watch: () => {},
          }),
        )

        const conn = new MockPeerConn(clientKey, P2p.PROTOCOL_HTTP)
        mockState.bindOptions!.onConnection!(conn)
        yield* Effect.promise(() => new Promise((r) => setTimeout(r, 10)))
        expect(handle!.activeConnections("dev_shutdown")).toBe(1)

        yield* handle!.shutdown()
        expect(conn.abortedWith).toEqual([{ reason: CloseReason.Shutdown, lingerMs: 150 }])
        expect(mockState.closedWith).toEqual([{ reason: CloseReason.Shutdown, lingerMs: 150 }])
      }).pipe(Effect.provide(tempIdentityLayers(dir.path)))
    }),
  )
})