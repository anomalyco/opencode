import { describe, expect, test } from "bun:test"
import http from "node:http"
import { randomBytes } from "node:crypto"
import { Effect } from "effect"
import { Identity } from "@opencode/core/machine/identity"
import { P2p } from "@opencode/core/machine/p2p"
import loadBinding, {
  CloseReason,
  MAX_FRAME_BYTES,
  SigAlg,
  isPermanentMissingBindingError,
  type Binding,
  type BindOptions,
  type CloseReasonCode,
  type EnrollResp,
  type PeerConn,
  type PeerEndpoint,
  type PeerStream,
  type TokenClaimResult,
  type TokenLookupKey,
  type TokenPairTable,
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
  readonly remotePeerId: Uint8Array
  readonly protocol: string | undefined
  readonly isInitiator = false
  readonly mode = "direct-lan" as const
  maxFrameBytes?: number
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
    this.remotePeerId = remoteKey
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

function makeMockLookupKey(): TokenLookupKey {
  return {
    lookupSeed: new Uint8Array(32),
    lookupIdentity: {
      sigAlg: SigAlg.Ed25519,
      publicKey: new Uint8Array(32),
      peerId: new Uint8Array(32),
      id: "00".repeat(32),
      sign: async () => new Uint8Array(64),
    },
    lookupPub: new Uint8Array(32),
    lookupPubHex: "00".repeat(32),
    lookupId: new Uint8Array(32),
    lookupIdHex: "00".repeat(32),
    psk: new Uint8Array(32),
    wipe() {},
  }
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
    sigAlg: SigAlg.Ed25519,
    publicKey: new Uint8Array(32).fill(7),
    peerId: Identity.peerId(new Uint8Array(32).fill(7)),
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
          lookupIdHex: "00".repeat(32),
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
      TOKEN_PAIR_PROTOCOL: "opencode-pair-token/2",
      PAIR_TOKEN_BYTES: 16,
      PAIR_TOKEN_LENGTH: 22,
      TOKEN_PAIR_DEFAULT_TTL_MS: 300_000,
      TOKEN_PAIR_DEFAULT_MAX_ACTIVE: 8,
      encodePairToken: () => "ABEiM0RVZneImaq7zN3u_w",
      generatePairToken: () => "ABEiM0RVZneImaq7zN3u_w",
      parsePairToken: () => new Uint8Array(16),
      deriveTokenLookupKey: async () => makeMockLookupKey(),
      TokenPairTable: class implements TokenPairTable {
        activeCount() {
          return 0
        }
        prune() {
          return 0
        }
        state() {
          return "completed" as const
        }
        async insert() {
          return { id: { slot: 0, gen: 1 }, keys: makeMockLookupKey() }
        }
        async claim(): Promise<TokenClaimResult> {
          const devicePub = new Uint8Array(32)
          const devicePeerId = Identity.peerId(devicePub)
          return {
            id: { slot: 0, gen: 1 },
            req: { deviceSigAlg: SigAlg.Ed25519, devicePub, role: "client", name: "test", platform: "darwin" },
            devicePeerId,
            devicePeerIdHex: Buffer.from(devicePeerId).toString("hex"),
          }
        }
        async respond() {
          return new Uint8Array([3])
        }
        cancel() {
          return true
        }
        wipe() {}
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
      expect(typeof loaded.pair.TokenPairTable).toBe("function")
      expect(loaded.pair.TOKEN_PAIR_PROTOCOL).toBe("opencode-pair-token/2")
      expect(loaded.pair.generatePairToken()).toMatch(/^[A-Za-z0-9_-]{21}[AQgw]$/)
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

describe("P2p.carrier MAX_FRAME_BYTES chunking", () => {
  it.effect("sends frames <= MAX_FRAME_BYTES directly and slices larger writes into <= MAX_FRAME_BYTES chunks", () =>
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

      const large = new Uint8Array(MAX_FRAME_BYTES + 10).fill(0xcd)
      large[MAX_FRAME_BYTES + 9] = 0xef
      yield* c.send(large)
      expect(dropped).toBe(false)
      const part1 = yield* Effect.promise(() => clientStream.read())
      const part2 = yield* Effect.promise(() => clientStream.read())
      expect(part1?.byteLength).toBe(MAX_FRAME_BYTES)
      expect(part2?.byteLength).toBe(10)
      expect(part2?.[9]).toBe(0xef)
    }),
  )
})

describe("P2p.listen dispatch, authorization, pairing, revocation, and policy", () => {
  it.effect("dispatches opencode-pair-token/1, opencode-link/1, opencode-http/1, enforces roles & boot readiness, and aborts on revoke/policy/shutdown", () =>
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
        let nextGen = 1
        let pendingCount = 1
        let seenServerKeyLen = 0
        const mockPairTable: TokenPairTable = {
          activeCount: () => pendingCount,
          prune: () => 0,
          state: () => "completed",
          insert: async () => ({ id: { slot: 0, gen: nextGen }, keys: makeMockLookupKey() }),
          claim: async (reqBytes) => {
            if (reqBytes[0] === 0xde) {
              pairSteps.push("claim:junk")
              throw new Error("bad_mac")
            }
            const id = { slot: 0, gen: nextGen++ }
            pairSteps.push(`claim:${id.slot}:${id.gen}`)
            const devicePub = spoofEnrollPub ? new Uint8Array(32).fill(0xff) : joinerKey
            const devicePeerId = spoofEnrollPub ? new Uint8Array(32).fill(0xee) : joinerKey
            return {
              id,
              req: {
                deviceSigAlg: SigAlg.Ed25519,
                devicePub,
                role: "client",
                name: "iPhone",
                platform: "ios",
              },
              devicePeerId,
              devicePeerIdHex: Buffer.from(devicePeerId).toString("hex"),
            }
          },
          respond: async (id, serverKey, _resp) => {
            seenServerKeyLen = serverKey instanceof Uint8Array ? serverKey.byteLength : serverKey.publicKey.byteLength
            pendingCount = Math.max(0, pendingCount - 1)
            pairSteps.push(`respond:${id.slot}:${id.gen}`)
            return new Uint8Array([0x33])
          },
          cancel: (id) => {
            pairSteps.push(`cancel:${id.slot}:${id.gen}`)
            return true
          },
          wipe: () => {},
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
          serverSigAlg: SigAlg.Ed25519,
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

        // Once server is ready, opencode-http/1 admits client and rejects non-client roles with WrongRole.
        serverReady = true
        expect(yield* auth(clientKey, P2p.PROTOCOL_HTTP)).toBeNull()
        expect(yield* auth(desktopKey, P2p.PROTOCOL_HTTP)).toBe(CloseReason.WrongRole)
        expect(yield* auth(desktopKey, P2p.PROTOCOL_LINK)).toBe(CloseReason.WrongRole)
        expect(yield* auth(workerKey, P2p.PROTOCOL_HTTP)).toBe(CloseReason.WrongRole)
        expect(yield* auth(unknownKey, P2p.PROTOCOL_HTTP)).toBe(CloseReason.Revoked)

        // 2a. Junk TokenReq aborts without burning/cancelling the pending token.
        const junkConn = new MockPeerConn(unknownKey, P2p.PROTOCOL_PAIR)
        yield* Effect.promise(async () => {
          const [pairServerStream, pairJoinerStream] = MemoryPeerStream.pair(9)
          junkConn.pushInboundStream(pairServerStream)
          onConnection(junkConn)
          await pairJoinerStream.write(new Uint8Array([0xde, 0xad]))
          await new Promise((r) => setTimeout(r, 10))
        })
        expect(junkConn.abortedWith).toEqual([{ reason: CloseReason.Aborted, lingerMs: undefined }])
        expect(mockPairTable.activeCount()).toBe(1)

        // 2b. 1-RTT opencode-pair-token/1 handshake completes and publishes `used`.
        yield* Effect.promise(async () => {
          const pairConn = new MockPeerConn(joinerKey, P2p.PROTOCOL_PAIR)
          const [pairServerStream, pairJoinerStream] = MemoryPeerStream.pair(10)
          pairConn.pushInboundStream(pairServerStream)
          onConnection(pairConn)

          await pairJoinerStream.write(new Uint8Array([0x01]))
          expect(await pairJoinerStream.read()).toEqual(new Uint8Array([0x33]))
          expect(await pairJoinerStream.read()).toBeNull()
          await new Promise((r) => setTimeout(r, 10))
        })
        expect(seenServerKeyLen).toBe(32)
        expect(pairSteps).toEqual(["claim:junk", "claim:0:1", "respond:0:1"])
        expect(mockState.published).toEqual([{ seq: 2, status: "used", ttlSecs: 300 }])

        // 2c. opencode-pair-token/1 cancels the claimed slot and aborts with IdentityMismatch if EnrollReq.ed25519Pub != conn.remotePeerKey.
        spoofEnrollPub = true
        const spoofConn = new MockPeerConn(joinerKey, P2p.PROTOCOL_PAIR)
        yield* Effect.promise(async () => {
          const [pairServerStream, pairJoinerStream] = MemoryPeerStream.pair(11)
          spoofConn.pushInboundStream(pairServerStream)
          onConnection(spoofConn)
          await pairJoinerStream.write(new Uint8Array([0x01]))
          await new Promise((r) => setTimeout(r, 10))
        })
        expect(spoofConn.abortedWith).toEqual([{ reason: CloseReason.IdentityMismatch, lingerMs: undefined }])
        expect(pairSteps).toEqual(["claim:junk", "claim:0:1", "respond:0:1", "claim:0:2", "cancel:0:2"])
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

  it.effect("rolls back pairing on TokenResp write failure, aborts when commit returns false, and enforces isEnabled on subsequent HTTP streams", () =>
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
        const clientKeyB64 = Buffer.from(clientKey).toString("base64url")
        const joinerKey = new Uint8Array(randomBytes(32))

        let enabled = true
        let nextGen = 1
        let commitResult = true
        let rollbacks = 0
        let commits = 0
        const pairTable: TokenPairTable = {
          activeCount: () => 1,
          prune: () => 0,
          state: () => "completed",
          insert: async () => ({ id: { slot: 0, gen: nextGen }, keys: makeMockLookupKey() }),
          claim: async () => ({
            id: { slot: 0, gen: nextGen++ },
            req: { deviceSigAlg: SigAlg.Ed25519, devicePub: joinerKey, role: "client", name: "Phone", platform: "ios" },
            devicePeerId: joinerKey,
            devicePeerIdHex: Buffer.from(joinerKey).toString("hex"),
          }),
          respond: async () => new Uint8Array([0x33]),
          cancel: () => true,
          wipe: () => {},
        }

        const firstSocket = Promise.withResolvers<P2p.PeerHttpSocket>()
        const emitted: P2p.PeerHttpSocket[] = []

        const handle = yield* P2p.listen({
          relays: ["wss://p2p.anoma.ly/ws"],
          isEnabled: () => enabled,
          lookupDevice: (key) =>
            Buffer.from(key).toString("base64url") === clientKeyB64
              ? { id: "dev_1", role: "client", key: clientKeyB64, name: null, platform: null }
              : undefined,
          pairTable,
          onEnroll: async () => ({
            ok: true,
            resp: {
              serverSigAlg: SigAlg.Ed25519,
              serverPub: new Uint8Array(32).fill(7),
              deviceId: "dev_new",
              assignedName: "Phone",
              relayUrls: [],
            },
            publishUsed: { lookupSeed: new Uint8Array(32).fill(1), seq: 2, ttlSecs: 300 },
            commit: async () => {
              commits += 1
              return commitResult
            },
            rollback: async () => {
              rollbacks += 1
            },
          }),
          emitConnection: (socket) => {
            socket.on("error", () => {})
            emitted.push(socket)
            firstSocket.resolve(socket)
          },
        }).pipe(
          Effect.provideService(P2p.Testing, {
            offline: false,
            load: async () => binding,
            watch: () => {},
          }),
        )
        expect(handle).toBeDefined()
        const onConnection = mockState.bindOptions!.onConnection!

        const waitClose = (conn: MockPeerConn) =>
          conn.closed
            ? Promise.resolve(conn.closeReason)
            : new Promise<CloseReasonCode | null>((resolve) => {
                conn.onClose((reason) => resolve(reason))
              })

        // 1. commit() runs before TokenResp is written; write failure triggers rollback without publishing `used`.
        const failConn = new MockPeerConn(joinerKey, P2p.PROTOCOL_PAIR)
        const [failServerStream, failJoinerStream] = MemoryPeerStream.pair(1)
        failServerStream.write = async () => {
          throw new Error("broken stream")
        }
        failConn.pushInboundStream(failServerStream)
        const failClosed = waitClose(failConn)
        onConnection(failConn)
        yield* Effect.promise(() => failJoinerStream.write(new Uint8Array([0x01])))
        expect(yield* Effect.promise(() => failClosed)).toBe(CloseReason.Aborted)
        expect(commits).toBe(1)
        expect(rollbacks).toBe(1)
        expect(mockState.published).toEqual([])

        // 2. commit() returning false aborts without writing TokenResp or publishing `used`.
        commitResult = false
        const rejectConn = new MockPeerConn(joinerKey, P2p.PROTOCOL_PAIR)
        const [rejectServerStream, rejectJoinerStream] = MemoryPeerStream.pair(2)
        let rejectWrites = 0
        const origRejectWrite = rejectServerStream.write.bind(rejectServerStream)
        rejectServerStream.write = async (bytes) => {
          rejectWrites += 1
          return origRejectWrite(bytes)
        }
        rejectConn.pushInboundStream(rejectServerStream)
        const rejectClosed = waitClose(rejectConn)
        onConnection(rejectConn)
        yield* Effect.promise(() => rejectJoinerStream.write(new Uint8Array([0x01])))
        expect(yield* Effect.promise(() => rejectClosed)).toBe(CloseReason.Aborted)
        expect(commits).toBe(2)
        expect(rejectWrites).toBe(0)
        expect(mockState.published).toEqual([])

        // 3. Disabling isEnabled() rejects subsequent streams on an already-established opencode-http/1 connection.
        const httpConn = new MockPeerConn(clientKey, P2p.PROTOCOL_HTTP)
        const [s1] = MemoryPeerStream.pair(3)
        httpConn.pushInboundStream(s1)
        onConnection(httpConn)
        yield* Effect.promise(() => firstSocket.promise)
        expect(emitted.length).toBe(1)

        enabled = false
        const httpClosed = waitClose(httpConn)
        const [s2] = MemoryPeerStream.pair(4)
        httpConn.pushInboundStream(s2)
        expect(yield* Effect.promise(() => httpClosed)).toBe(CloseReason.Transient)
        expect(emitted.length).toBe(1)
      }).pipe(Effect.provide(tempIdentityLayers(dir.path)))
    }),
  )

  it.effect("updates offline dynamically in updateRelays, honors conn.maxFrameBytes on HTTP, and closes PeerConn on errors", () =>
    Effect.gen(function* () {
      const dir = yield* tmpdirScoped()
      yield* Effect.gen(function* () {
        const mockState: {
          bindOptions?: BindOptions
          signalAuthed: boolean
          published: Array<{ seq: number; status: string; ttlSecs?: number }>
          updatedRelays: Array<readonly string[]>
          closedWith: Array<{ reason?: CloseReasonCode; lingerMs?: number }>
        } = { signalAuthed: true, published: [], updatedRelays: [], closedWith: [] }
        const binding = makeMockBinding(mockState)
        const clientKey = new Uint8Array(32).fill(0x21)
        const workerKey = new Uint8Array(32).fill(0x22)
        let throwPolicy = false
        const emittedSocket = Promise.withResolvers<P2p.PeerHttpSocket>()

        const handle = yield* P2p.listen({
          relays: [],
          isPolicyAllowed: () => {
            if (throwPolicy) throw new Error("policy boom")
            return true
          },
          lookupDevice: (key) => {
            if (Buffer.compare(key, clientKey) === 0) {
              return { id: "dev_c", role: "client", key: "kc", name: "C", platform: null }
            }
            if (Buffer.compare(key, workerKey) === 0) {
              return { id: "w1", role: "worker", key: "kw", name: "w1", platform: null }
            }
            return undefined
          },
          emitConnection: (sock) => {
            sock.on("error", () => {})
            emittedSocket.resolve(sock)
          },
        }).pipe(
          Effect.provideService(P2p.Testing, {
            offline: false,
            load: async () => binding,
            watch: () => {},
          }),
        )
        expect(handle).toBeDefined()

        // Started with relays: [] -> offline; updateRelays toggles offline dynamically.
        mockState.signalAuthed = true
        expect(yield* handle!.pairPublish(new Uint8Array(32), 1, "open", 300)).toBeUndefined()
        yield* handle!.updateRelays(["wss://relay.example/ws"])
        expect(yield* handle!.pairPublish(new Uint8Array(32), 2, "open", 300)).toBeDefined()
        yield* handle!.updateRelays([])
        expect(yield* handle!.pairPublish(new Uint8Array(32), 3, "open", 300)).toBeUndefined()

        const onConnection = mockState.bindOptions!.onConnection!
        const waitClose = (conn: MockPeerConn) =>
          conn.closed
            ? Promise.resolve(conn.closeReason)
            : new Promise<CloseReasonCode | null>((resolve) => {
                conn.onClose((reason) => resolve(reason))
              })

        // opencode-http/1 honors conn.maxFrameBytes.
        const httpConn = new MockPeerConn(clientKey, P2p.PROTOCOL_HTTP)
        httpConn.maxFrameBytes = 100
        const [srvStream] = MemoryPeerStream.pair(10)
        const writtenSizes: number[] = []
        srvStream.write = async (bytes) => {
          writtenSizes.push(bytes.byteLength)
        }
        httpConn.pushInboundStream(srvStream)
        onConnection(httpConn)
        const sock = yield* Effect.promise(() => emittedSocket.promise)
        yield* Effect.promise(
          () =>
            new Promise<void>((resolve, reject) => {
              sock.write(Buffer.alloc(250, 0x41), (err) => (err ? reject(err) : resolve()))
            }),
        )
        expect(writtenSizes).toEqual([100, 100, 50])

        // handleLinkConnection closes PeerConn when acceptStream rejects.
        const linkConn = new MockPeerConn(workerKey, P2p.PROTOCOL_LINK)
        linkConn.acceptStream = async () => {
          throw new Error("accept failed")
        }
        const linkClosed = waitClose(linkConn)
        onConnection(linkConn)
        expect(yield* Effect.promise(() => linkClosed)).toBe(CloseReason.Aborted)

        // onConnection closes PeerConn when policy check throws.
        throwPolicy = true
        const errConn = new MockPeerConn(clientKey, P2p.PROTOCOL_HTTP)
        const errClosed = waitClose(errConn)
        onConnection(errConn)
        expect(yield* Effect.promise(() => errClosed)).toBe(CloseReason.Aborted)
      }).pipe(Effect.provide(tempIdentityLayers(dir.path)))
    }),
  )
})