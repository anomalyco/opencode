import { expect } from "bun:test"
import { NodeHttpServer } from "@effect/platform-node"
import { isInvalidRequestError, OpenCode } from "@opencode/client"
import { Database } from "@opencode/core/database/database"
import { Environment } from "@opencode/core/environment/index"
import { KV } from "@opencode/core/kv"
import { Frames } from "@opencode/core/machine/frames"
import { MachineTable } from "@opencode/core/machine/sql"
import { Identity } from "@opencode/core/machine/identity"
import { Iroh } from "@opencode/core/machine/iroh"
import loadBinding, { type Binding } from "@opencode/core/machine/iroh-binding"
import { Join } from "@opencode/core/machine/join"
import { Link } from "@opencode/core/machine/link"
import { Machines } from "@opencode/core/machine/machines"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { Machine } from "@opencode/schema/machine"
import { Global } from "@opencode/util/global"
import { Cause, Context, Deferred, Effect, Exit, Layer, Option, Schema, Scope, Stream } from "effect"
import { HttpRouter, HttpServer, type HttpServerRequest, type HttpServerResponse } from "effect/http"
import { randomBytes } from "node:crypto"
import { createServer } from "node:http"
import { withEnv } from "../../core/test/fixture/env"
import { makeWorker } from "../../core/test/fixture/machine-worker"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { createRoutes } from "../src/routes"

// The link over Iroh, offline: the home binds on loopback with no relays or address lookup, and a second endpoint of
// the same binding, standing in for the worker, dials the home key at the home's bound address.

const ALPN = Array.from(new TextEncoder().encode("opencode-link/1"))

/** Deterministic read boundaries, without a native stream coalescing or splitting the fixture. */
const reading = (chunks: number[][]) => {
  const unused = () => {
    throw new Error("unexpected stream operation")
  }
  return Iroh.carrier(
    {
      recv: {
        read: async () => chunks.shift() ?? [],
        readExact: unused,
        readToEnd: unused,
        id: unused,
        bytesRead: unused,
        stop: unused,
        receivedReset: unused,
      },
      send: {
        write: unused,
        writeAll: unused,
        finish: unused,
        reset: unused,
        setPriority: unused,
        priority: unused,
        stopped: unused,
        id: unused,
      },
    },
    unused,
  )
}

it.effect("reads many Iroh messages intact and in order from one read", () =>
  Effect.gen(function* () {
    const messages = Array.from({ length: 900 }, (_, index) => {
      const message = new Uint8Array(70).fill(index % 256)
      new DataView(message.buffer).setUint16(0, index)
      return message
    })
    const carrier = reading([messages.flatMap((message) => [0, message.length, ...message])])
    const received = yield* Effect.forEach(messages, () => carrier.receive)
    expect(received).toEqual(messages)
    received[0][0] ^= 1
    expect(received[1]).toEqual(messages[1])
    expect(yield* carrier.receive.pipe(Effect.flip)).toEqual(new Link.Closed())
  }),
)

it.effect("reassembles an Iroh message split across two reads after an earlier message", () =>
  Effect.gen(function* () {
    const carrier = reading([
      [0, 3, 1, 2, 3, 0, 4, 4],
      [5, 6, 7],
    ])
    const first = yield* carrier.receive
    expect(yield* carrier.receive).toEqual(Uint8Array.of(4, 5, 6, 7))
    expect(first).toEqual(Uint8Array.of(1, 2, 3))
    expect(yield* carrier.receive.pipe(Effect.flip)).toEqual(new Link.Closed())
  }),
)

type Endpoint = Effect.Success<ReturnType<typeof Iroh.listen>>

/** The server's routes on a port of their own, counting every import of the Iroh binding. */
const home = Effect.fnUntraced(function* (
  machines: boolean,
  extra?: {
    readonly relays?: ReadonlyArray<string> | false
    readonly testing?: {
      readonly offline?: boolean
      readonly load?: typeof loadBinding
    }
  },
) {
  const directory = (yield* tmpdirScoped("opencode-machine-iroh-")).path
  const server = createServer()
  const http = yield* NodeHttpServer.make(() => server, { port: 0, host: "127.0.0.1" })
  yield* Effect.addFinalizer(() => Effect.sync(() => server.closeAllConnections()))
  const routes =
    yield* Deferred.make<
      Effect.Effect<HttpServerResponse.HttpServerResponse, unknown, HttpServerRequest.HttpServerRequest | Scope.Scope>
    >()
  yield* http.serve(Effect.flatten(Deferred.await(routes))).pipe(Effect.provide(NodeHttpServer.layerHttpServices))
  const overrides = [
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
  ]
  const state = { loads: 0, endpoint: undefined as Endpoint | undefined }
  const experimental = {
    machines,
    ...(extra?.relays !== undefined ? { machine_relays: extra.relays } : {}),
  }
  const options = {
    password: "secret",
    app: { version: "test-version" },
    database: { path: ":memory:" },
    models: { fetch: false },
    config: { directory, project: false, content: JSON.stringify({ experimental }) },
    fs: { filewatcher: false },
  }
  const loader = extra?.testing?.load ?? loadBinding
  const context = yield* Layer.build(
    createRoutes(options, () => [], overrides).pipe(Layer.provideMerge(NodeHttpServer.layerHttpServices)),
  ).pipe(
    Effect.provideService(Iroh.Testing, {
      offline: extra?.testing?.offline ?? true,
      load: () => {
        state.loads++
        return loader()
      },
      watch: (endpoint) => {
        state.endpoint = endpoint
      },
    }),
  )
  yield* Deferred.succeed(routes, Context.get(context, HttpRouter.HttpRouter).asHttpEffect())
  return {
    state,
    context,
    machines: Context.get(context, Machines.Service),
    api: OpenCode.make({
      baseUrl: HttpServer.formatAddress(http.address),
      headers: { authorization: `Basic ${btoa("opencode:secret")}` },
    }),
  }
})

/**
 * A worker's endpoint on loopback, its Iroh key from `seed` when given, and a dial of the home key over it whose stream
 * is the link's carrier.
 */
const workerEndpoint = Effect.fnUntraced(function* (home: Endpoint, seed?: Uint8Array) {
  const binding = yield* Effect.promise(() => loadBinding())
  if (!binding) return yield* Effect.die(new Error("no Iroh build for this platform"))
  const builder = binding.Endpoint.builder()
  builder.applyMinimal()
  builder.bindAddr("127.0.0.1:0")
  if (seed) builder.secretKey(Array.from(seed))
  const endpoint = yield* Effect.acquireRelease(
    Effect.promise(() => builder.bind()),
    (endpoint) => Effect.promise(() => endpoint.close()),
  )
  return (key: Uint8Array) =>
    Effect.gen(function* () {
      const address = new binding.EndpointAddr(binding.EndpointId.fromBytes(Array.from(key)), null, home.boundSockets())
      const connection = yield* Effect.acquireRelease(
        Effect.promise(() => endpoint.connect(address, ALPN)),
        (connection) => Effect.sync(() => connection.close(0n, [])),
      )
      const stream = yield* Effect.promise(() => connection.openBi())
      return { connection, carrier: Iroh.carrier(stream, () => connection.close(0n, [])) }
    })
})

// Checks again after each turn of the event loop; a condition that never holds hangs until the test timeout.
const until = Effect.fnUntraced(function* (condition: Effect.Effect<boolean>) {
  while (!(yield* condition)) yield* Effect.promise(() => new Promise((resolve) => setImmediate(resolve)))
})

// Online once the link's hello arrives, but the home's Iroh connection reports its paths a moment later, and the route
// is read from them on each status read: wait for the route, not just for online.
const routed = (machines: Machines.Interface) =>
  Effect.map(machines.list(), (list) =>
    list.some(
      (machine) =>
        machine.status.type === "online" &&
        machine.status.connection?.type === "iroh" &&
        machine.status.connection.route !== undefined,
    ),
  )

it.live("pairs a worker over Iroh, carries its frames, and refuses a bad join with 1008", () =>
  Effect.gen(function* () {
    const server = yield* home(true)
    yield* Effect.promise(() => server.api.experimental.machine.list())
    expect(server.state.loads).toBe(0)

    const added = yield* Effect.promise(() => server.api.experimental.machine.add({ name: "gpu", reach: [] }))
    expect(server.state.loads).toBe(1)
    const join = Option.getOrThrow(Join.decode(added.join))
    expect(join.reach).toEqual([{ type: "iroh" }])
    expect(added.reach).toEqual([{ type: "iroh" }])
    const dial = yield* workerEndpoint(server.state.endpoint!)

    // A stranger with a wrong secret: refused, and the home closes the connection with 1008.
    const stranger = yield* dial(join.home)
    const refused = yield* Link.connect(stranger.carrier, {
      home: join.home,
      identity: Identity.fromSeed(randomBytes(32)),
      secret: randomBytes(32),
    }).pipe(Effect.flip)
    expect(refused._tag).toBe("Link.Refused")
    expect(yield* Effect.promise(() => stranger.connection.closed())).toContain("1008")

    // The worker pairs with the join secret, dialing the home key, and files go both ways over the link.
    const identity = Identity.fromSeed(randomBytes(32))
    const fake = yield* makeWorker({
      connect: (connection) =>
        Effect.scoped(
          Effect.gen(function* () {
            const dialed = yield* dial(join.home)
            const linked = yield* Link.connect(dialed.carrier, { home: join.home, identity, secret: join.secret })
            linked.send(connection.hello)
            yield* Effect.raceFirst(
              Stream.runForEach(linked.messages, (message) => Effect.sync(() => connection.send(message))),
              Stream.runForEach(connection.messages, (message) => Effect.sync(() => linked.send(message))),
            )
          }),
        ),
    })
    yield* fake.restore
    yield* until(routed(server.machines))
    const listed = yield* Effect.promise(() => server.api.experimental.machine.list())
    const status = listed[0].status
    expect(status).toMatchObject({ type: "online", connection: { type: "iroh", route: { path: "direct" } } })
    expect(
      status.type === "online" && status.connection?.type === "iroh" && status.connection.route?.rtt,
    ).toBeGreaterThanOrEqual(0)
    const files = (yield* server.machines.get(Environment.ID.make("gpu"))).files
    const bytes = randomBytes(200_000)
    yield* files.write("/note.bin", bytes)
    expect(Buffer.compare((yield* files.read("/note.bin")).bytes, bytes)).toBe(0)
    expect(server.state.loads).toBe(1)
  }),
)

it.live("reports the path of a worker that dials again while its old Iroh connection is still open", () =>
  Effect.gen(function* () {
    const server = yield* home(true)
    const added = yield* Effect.promise(() => server.api.experimental.machine.add({ name: "gpu", reach: [] }))
    const join = Option.getOrThrow(Join.decode(added.join))
    // As when a worker restarts or redials before the home's idle timeout: Iroh keeps the first connection's path
    // selected for the key, so no path of the second connection is marked selected on the home.
    const seed = randomBytes(32)
    const first = yield* workerEndpoint(server.state.endpoint!, seed)
    yield* first(join.home)
    const dial = yield* workerEndpoint(server.state.endpoint!, seed)
    const identity = Identity.fromSeed(randomBytes(32))
    const fake = yield* makeWorker({
      connect: (connection) =>
        Effect.scoped(
          Effect.gen(function* () {
            const dialed = yield* dial(join.home)
            const linked = yield* Link.connect(dialed.carrier, { home: join.home, identity, secret: join.secret })
            linked.send(connection.hello)
            yield* Effect.raceFirst(
              Stream.runForEach(linked.messages, (message) => Effect.sync(() => connection.send(message))),
              Stream.runForEach(connection.messages, (message) => Effect.sync(() => linked.send(message))),
            )
          }),
        ),
    })
    yield* fake.restore
    yield* until(routed(server.machines))
    const listed = yield* Effect.promise(() => server.api.experimental.machine.list())
    const status = listed[0].status
    expect(status).toMatchObject({ type: "online", connection: { type: "iroh", route: { path: "direct" } } })
    expect(
      status.type === "online" && status.connection?.type === "iroh" && status.connection.route?.rtt,
    ).toBeGreaterThanOrEqual(0)
  }),
)

it.live("refuses an Iroh connection while machines are off", () =>
  Effect.gen(function* () {
    const server = yield* home(true)
    const endpoint = yield* Iroh.listen(Effect.succeed(false)).pipe(
      Effect.provide(server.context),
      Effect.provideService(Iroh.Testing, { offline: true, load: loadBinding, watch: () => {} }),
    )
    const identity = Context.get(server.context, Identity.Service)
    const dial = yield* workerEndpoint(endpoint)
    const dialed = yield* Effect.exit(Effect.scoped(dial(yield* identity.publicKey())))
    expect(Exit.isFailure(dialed)).toBe(true)
  }),
)

it.live("never imports Iroh while machines are off, or on with no machines", () =>
  Effect.gen(function* () {
    const off = yield* home(false)
    const results = yield* Effect.promise(() =>
      Promise.allSettled([
        off.api.experimental.machine.list(),
        off.api.experimental.machine.add({ name: "gpu", reach: [] }),
      ]),
    )
    expect(results.map((result) => result.status)).toEqual(["rejected", "rejected"])
    const on = yield* home(true)
    yield* Effect.promise(() => on.api.experimental.machine.list())
    expect([off.state.loads, on.state.loads]).toEqual([0, 0])
  }),
)

it.live("rejects oversized reach URLs with 400 before mutating MachineTable or KV", () =>
  Effect.gen(function* () {
    const server = yield* home(true)
    const db = Context.get(server.context, Database.Service).db
    const kv = Context.get(server.context, KV.Service)

    // Both a huge URL and a borderline URL pushed past Join.MAX_LENGTH by the appended { type: 'iroh' } entry fail cleanly.
    for (const [repeat, expectedLoads] of [
      [4_000, 0],
      [2_875, 1],
    ] as const) {
      const reach = [{ type: "url" as const, url: "wss://example.com/" + "a".repeat(repeat) }]
      const error = yield* Effect.promise(() =>
        server.api.experimental.machine.add({ name: "gpu", reach }).catch((err) => err),
      )
      expect(isInvalidRequestError(error)).toBe(true)
      expect(error).toMatchObject({ kind: "join_too_long", field: "reach" })
      expect(server.state.loads).toBe(expectedLoads)
      expect(yield* db.select().from(MachineTable).all().pipe(Effect.orDie)).toEqual([])
      expect((yield* kv.scan({ prefix: "machine.invite:" })).entries).toEqual([])
    }
  }),
)

it.live(
  "finishes the Iroh stream before closing with 1008 when hello is refused, so the worker reads hello-refused",
  () =>
    Effect.gen(function* () {
      const server = yield* home(true)
      const added = yield* Effect.promise(() => server.api.experimental.machine.add({ name: "gpu", reach: [] }))
      const join = Option.getOrThrow(Join.decode(added.join))
      const dial = yield* workerEndpoint(server.state.endpoint!)
      const worker = yield* dial(join.home)
      const dialed = yield* Link.dial(worker.carrier, {
        home: join.home,
        identity: Identity.fromSeed(randomBytes(32)),
        secret: join.secret,
      })
      yield* Frames.write(
        worker.carrier,
        dialed.send,
        new TextEncoder().encode(JSON.stringify({ type: "hello", protocol: 2 })),
      )
      // Wait until the home's APPLICATION_CLOSE(1008) arrives first: without finishing the stream, Quinn drops any
      // unread open stream as ConnectionLost(ApplicationClosed(1008)) before the worker reads the hint.
      expect(yield* Effect.promise(() => worker.connection.closed())).toContain("1008")
      const hint = JSON.parse(new TextDecoder().decode(yield* Frames.read(worker.carrier, dialed.receive)))
      expect(hint).toEqual({
        type: "hello-refused",
        reason: "protocol-mismatch",
        minProtocol: 3,
        maxProtocol: 4,
        recommendedVersion: "0.2.0",
      })
      expect(yield* worker.carrier.receive.pipe(Effect.flip)).toEqual(new Link.Closed())
    }),
)

const recordingBinding = (calls: string[]): Binding => {
  const endpoint = {
    acceptNext: () => new Promise<null>(() => {}),
    close: async () => {},
  }
  const builder = {
    applyMinimal: () => void calls.push("applyMinimal"),
    applyN0: () => void calls.push("applyN0"),
    applyN0DisableRelay: () => void calls.push("applyN0DisableRelay"),
    bindAddr: (addr: string) => void calls.push(`bindAddr:${addr}`),
    relayMode: (mode: unknown) => void calls.push(`relayMode:${String(mode)}`),
    secretKey: () => void calls.push("secretKey"),
    alpns: () => void calls.push("alpns"),
    bind: async () => {
      calls.push("bind")
      return endpoint
    },
  }
  return {
    Endpoint: { builder: () => builder } as unknown as Binding["Endpoint"],
    EndpointAddr: {} as unknown as Binding["EndpointAddr"],
    EndpointId: {} as unknown as Binding["EndpointId"],
    RelayMode: {
      defaultMode: () => {
        calls.push("defaultMode")
        return "default"
      },
      customFromUrls: (urls: string[]) => {
        calls.push(`customFromUrls:${urls.join(",")}`)
        return `custom(${urls.join(",")})`
      },
    } as unknown as Binding["RelayMode"],
  }
}

it.live("configures Iroh.listen relay modes in the required preset order", () =>
  Effect.gen(function* () {
    const server = yield* home(true)
    const run = (relays?: ReadonlyArray<string> | false) =>
      Effect.gen(function* () {
        const calls: string[] = []
        yield* Effect.scoped(
          Iroh.listen(Effect.succeed(true), relays === undefined ? undefined : { relays }).pipe(
            Effect.provide(server.context),
            Effect.provideService(Iroh.Testing, {
              offline: false,
              load: async () => recordingBinding(calls),
              watch: () => {},
            }),
          ),
        )
        return calls
      })

    expect(yield* run(undefined)).toEqual(["applyN0", "secretKey", "alpns", "bind"])
    expect(yield* run(false)).toEqual(["applyN0DisableRelay", "secretKey", "alpns", "bind"])
    expect(yield* run([])).toEqual(["applyN0DisableRelay", "secretKey", "alpns", "bind"])
    expect(yield* run(["https://relay-a.example", "http://127.0.0.1:3340"])).toEqual([
      "applyN0",
      "customFromUrls:https://relay-a.example,http://127.0.0.1:3340",
      "relayMode:custom(https://relay-a.example,http://127.0.0.1:3340)",
      "secretKey",
      "alpns",
      "bind",
    ])
  }),
)

const relayedChunkBytes = (machines: Machines.Interface, id: Environment.ID) =>
  Effect.gen(function* () {
    const fake = yield* makeWorker({
      connect: (connection) =>
        machines.connect(id, {
          ...connection,
          describe: () => ({ type: "iroh", route: { path: "relayed", rtt: 40 } }),
        }),
    })
    yield* fake.restore
    yield* until(Effect.match(machines.ready(id), { onFailure: () => false, onSuccess: () => true }))
    return machines.transferPolicy({ target: id }).chunkBytes()
  })

it.live("wires experimental.machine_relays into Iroh.listen and appends iroh after URLs in invites", () =>
  Effect.gen(function* () {
    const calls: string[] = []
    const relays = ["https://relay.example.com"]
    const server = yield* home(true, {
      relays,
      testing: { offline: false, load: async () => recordingBinding(calls) },
    })
    const urlReach = [{ type: "url" as const, url: "wss://home.example/api/experimental/machine/link" }]
    const added = yield* Effect.promise(() => server.api.experimental.machine.add({ name: "gpu", reach: urlReach }))
    const decoded = Option.getOrThrow(Join.decode(added.join))
    expect(added.reach).toEqual([...urlReach, { type: "iroh", relays }])
    expect(decoded.reach).toEqual([...urlReach, { type: "iroh", relays }])
    expect(yield* relayedChunkBytes(server.machines, Environment.ID.make("gpu"))).toBe(
      Machines.relayPolicy(true, "custom").chunkBytes,
    )
    expect(calls).toEqual([
      "applyN0",
      "customFromUrls:https://relay.example.com",
      "relayMode:custom(https://relay.example.com)",
      "secretKey",
      "alpns",
      "bind",
    ])

    // Disabling relays calls applyN0DisableRelay and omits `relays` from the invite reach entry.
    const disabledCalls: string[] = []
    const disabled = yield* home(true, {
      relays: false,
      testing: { offline: false, load: async () => recordingBinding(disabledCalls) },
    })
    const addedDisabled = yield* Effect.promise(() =>
      disabled.api.experimental.machine.add({ name: "gpu", reach: urlReach }),
    )
    expect(addedDisabled.reach).toEqual([...urlReach, { type: "iroh" }])
    expect(yield* relayedChunkBytes(disabled.machines, Environment.ID.make("gpu"))).toBe(
      Machines.relayPolicy(true, "public").chunkBytes,
    )
    expect(disabledCalls).toEqual(["applyN0DisableRelay", "secretKey", "alpns", "bind"])
  }),
)

it.live("catches synchronous RelayMode.customFromUrls throws in Iroh.listen and falls back to WebSockets", () =>
  Effect.gen(function* () {
    const throwingBinding = (): Binding => ({
      ...recordingBinding([]),
      RelayMode: {
        customFromUrls: () => {
          throw new Error("invalid relay URL")
        },
      } as unknown as Binding["RelayMode"],
    })

    const server = yield* home(true)
    const exit = yield* Effect.exit(
      Effect.scoped(
        Iroh.listen(Effect.succeed(true), { relays: ["https://relay.example"] }).pipe(
          Effect.provide(server.context),
          Effect.provideService(Iroh.Testing, {
            offline: false,
            load: async () => throwingBinding(),
            watch: () => {},
          }),
        ),
      ),
    )
    expect(Exit.isFailure(exit)).toBe(true)
    if (Exit.isFailure(exit)) {
      expect(Cause.hasDies(exit.cause)).toBe(false)
      expect(Option.isSome(Cause.findErrorOption(exit.cause))).toBe(true)
    }

    // End-to-end: machine.add catches the typed failure and returns a WebSocket-only invite instead of 500.
    const fallback = yield* home(true, {
      relays: ["https://relay.example"],
      testing: { offline: false, load: async () => throwingBinding() },
    })
    const urlReach = [{ type: "url" as const, url: "wss://home.example/api/experimental/machine/link" }]
    const added = yield* Effect.promise(() => fallback.api.experimental.machine.add({ name: "gpu", reach: urlReach }))
    expect(added.reach).toEqual(urlReach)
    expect(yield* relayedChunkBytes(fallback.machines, Environment.ID.make("gpu"))).toBe(
      Machines.relayPolicy(true, "public").chunkBytes,
    )
  }),
)

it.effect("validates experimental.machine_relays and Machine.InviteReach relay URLs", () =>
  Effect.sync(() => {
    const decodeConfig = Schema.decodeUnknownOption(ConfigExperimental.Info)
    const decodeReach = Schema.decodeUnknownOption(Machine.InviteReach)
    expect(Option.isSome(decodeConfig({}))).toBe(true)
    expect(Option.isSome(decodeConfig({ machine_relays: false }))).toBe(true)
    expect(Option.isSome(decodeConfig({ machine_relays: [] }))).toBe(true)
    const valid = [
      "https://relay.example",
      "https://relay.example.",
      "https://a.0xzz",
      `https://${"a".repeat(63)}.com`,
      `https://${`${"a".repeat(63)}.`.repeat(3)}${"a".repeat(57)}.com`,
      "http://127.0.0.1:3340/",
      "http://[::1]:3340",
    ]
    expect(Option.isSome(decodeConfig({ machine_relays: valid }))).toBe(true)
    expect(Option.isSome(decodeReach({ type: "iroh", relays: valid }))).toBe(true)
    expect(Option.isNone(decodeConfig({ machine_relays: true }))).toBe(true)
    for (const url of [
      "wss://relay.example",
      "ftp://relay.example",
      "relay.example",
      "https://",
      "https://relay.example:abc",
      "https://%zz",
      "https://?x",
      " https://relay.example",
      "https://relay.example ",
      "https://relay.example/a b",
      "HTTPS://relay.example",
      "https:relay.example",
      "https:\\\\relay.example",
      "https://relay.example:0",
      "https://u@relay.example",
      "https://relay.example/\u0001",
      "https://@relay.example",
      "https://:@relay.example",
      "https://relay.example:",
      "https://relay.example:65536",
      "https://a..b",
      "https://.example",
      "https://.",
      "https://-bad.example",
      "https://bad-.example",
      "https://a_b.example",
      "https://münchen.de",
      "https://a%41.com",
      "https://1.2.3",
      "http://0x7f.1",
      "https://a.0x7f",
      "https://a.0x",
      `https://${"a".repeat(64)}.com`,
      `https://${`${"a".repeat(63)}.`.repeat(3)}${"a".repeat(58)}.com`,
      "http://[::g]",
      "http://[::1]x",
      "http://[::1]:",
    ]) {
      expect(Option.isNone(decodeConfig({ machine_relays: [url] }))).toBe(true)
      expect(Option.isNone(decodeReach({ type: "iroh", relays: [url] }))).toBe(true)
    }
  }),
)

it.live("skips n0 pkarr discovery preset when OPENCODE_DISABLE_IROH_DISCOVERY is set", () =>
  Effect.gen(function* () {
    const server = yield* home(true)
    const run = (relays?: ReadonlyArray<string> | false) =>
      Effect.gen(function* () {
        const calls: string[] = []
        yield* Effect.scoped(
          Iroh.listen(Effect.succeed(true), relays === undefined ? undefined : { relays }).pipe(
            Effect.provide(server.context),
            Effect.provideService(Iroh.Testing, {
              offline: false,
              load: async () => recordingBinding(calls),
              watch: () => {},
            }),
          ),
        )
        return calls
      })

    for (const flag of ["1", "true", "TRUE"]) {
      yield* withEnv({ OPENCODE_DISABLE_IROH_DISCOVERY: flag }, () =>
        Effect.gen(function* () {
          expect(yield* run(["https://relay-a.example", "http://127.0.0.1:3340"])).toEqual([
            "applyMinimal",
            "customFromUrls:https://relay-a.example,http://127.0.0.1:3340",
            "relayMode:custom(https://relay-a.example,http://127.0.0.1:3340)",
            "secretKey",
            "alpns",
            "bind",
          ])
          expect(yield* run(false)).toEqual(["applyMinimal", "secretKey", "alpns", "bind"])
          expect(yield* run([])).toEqual(["applyMinimal", "secretKey", "alpns", "bind"])
          expect(yield* run(undefined)).toEqual([
            "applyMinimal",
            "defaultMode",
            "relayMode:default",
            "secretKey",
            "alpns",
            "bind",
          ])
        }),
      )
    }

    yield* withEnv({ OPENCODE_DISABLE_IROH_DISCOVERY: "0" }, () =>
      Effect.gen(function* () {
        expect(yield* run(["https://relay-a.example"])).toEqual([
          "applyN0",
          "customFromUrls:https://relay-a.example",
          "relayMode:custom(https://relay-a.example)",
          "secretKey",
          "alpns",
          "bind",
        ])
      }),
    )
  }),
)
