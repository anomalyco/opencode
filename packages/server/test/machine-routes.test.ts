import { expect } from "bun:test"
import { NodeHttpServer } from "@effect/platform-node"
import { isForbiddenError, isInvalidRequestError, OpenCode } from "@opencode/client"
import { Identity } from "@opencode/core/machine/identity"
import { Machine } from "@opencode/core/machine/index"
import { Devices } from "@opencode/core/device"
import { Link } from "@opencode/core/machine/link"
import { Machines } from "@opencode/core/machine/machines"
import { Global } from "@opencode/util/global"
import { Cause, Context, Effect, Exit, Layer, Option, Queue, Scope, Stream } from "effect"
import { HttpRouter, HttpServer } from "effect/http"
import { randomBytes } from "node:crypto"
import { createServer } from "node:http"
import { tempGlobalLayer } from "../../core/test/fixture/global"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerAuth } from "../src/auth"
import { createRoutes } from "../src/routes"
import { serveRoutes } from "./fixture/routes"

const turn = Effect.promise(() => new Promise((resolve) => setImmediate(resolve)))
const authorization = `Basic ${btoa("opencode:secret")}`

const start = Effect.fnUntraced(function* (devicesFlag: boolean) {
  const directory = (yield* tmpdirScoped("opencode-device-routes-")).path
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
        password: "secret",
        app: { version: "test-version" },
        database: { path: ":memory:" },
        models: { fetch: false },
        config: { directory, project: false, content: JSON.stringify({ experimental: { devices: devicesFlag } }) },
        fs: { filewatcher: false },
      },
      () => [base],
    ).pipe(Layer.provideMerge(NodeHttpServer.layerHttpServices)),
    serverScope,
  )
  const router = Context.get(context, HttpRouter.HttpRouter)
  yield* httpServer
    .serve(router.asHttpEffect())
    .pipe(Effect.provide(NodeHttpServer.layerHttpServices), Effect.provideService(Scope.Scope, serverScope))

  const machines = Context.get(context, Machines.Service)
  const devices = Context.get(context, Devices.Service)
  const identity = Context.get(context, Identity.Service)
  return {
    base,
    machines,
    invite: (name: string) =>
      Effect.gen(function* () {
        const id = yield* machines.add(name)
        const worker = Identity.fromSeed(randomBytes(32))
        yield* devices.enrollP2pDevice({ role: "worker", key: worker.publicKey, fixedWorkerName: id })
        return { home: yield* identity.publicKey(), identity: worker }
      }),
    api: OpenCode.make({ baseUrl: base, headers: { authorization } }),
  }
})

const connectWorker = Effect.fnUntraced(function* (machines: Machines.Interface, identity: Identity.Key) {
  const toHome = yield* Queue.unbounded<Uint8Array, Cause.Done>()
  const toWorker = yield* Queue.unbounded<Uint8Array, Cause.Done>()
  const close = () => {
    Queue.endUnsafe(toHome)
    Queue.endUnsafe(toWorker)
  }
  yield* Effect.addFinalizer(() => Effect.sync(close))
  const homeCarrier: Link.Carrier = {
    send: (bytes) => Queue.offer(toWorker, new Uint8Array(bytes)).pipe(Effect.asVoid),
    receive: Queue.take(toHome).pipe(Effect.mapError(() => new Link.Closed())),
  }
  const workerCarrier: Link.Carrier = {
    send: (bytes) => Queue.offer(toHome, new Uint8Array(bytes)).pipe(Effect.asVoid),
    receive: Queue.take(toWorker).pipe(Effect.mapError(() => new Link.Closed())),
  }
  yield* Effect.forkScoped(
    Effect.gen(function* () {
      const served = yield* Link.serve(homeCarrier, { peerKey: identity.publicKey })
      yield* machines.connect(served.machine, served.connection)
    }).pipe(Effect.provideService(Machines.Service, machines), Effect.ignore),
    { startImmediately: true },
  )
  const linked = yield* Link.connect(workerCarrier)
  return { linked, close }
})

it.live("rejects every device management route with 403 ForbiddenError while devices are off", () =>
  Effect.gen(function* () {
    const server = yield* start(false)
    const results = yield* Effect.promise(() =>
      Promise.all(
        [
          server.api.experimental.device.list(),
          server.api.experimental.pair.create({ name: "gpu", workerOnly: true }),
          server.api.experimental.device.remove({ id: "gpu" }),
        ].map((call) =>
          call.then(
            () => undefined,
            (error) => error,
          ),
        ),
      ),
    )
    expect(results.map(isForbiddenError)).toEqual([true, true, true])
  }),
)

it.live("refuses Windows network shares and device paths with 400 before asking the device", () =>
  Effect.gen(function* () {
    const server = yield* start(true)
    const invite = yield* server.invite("win")
    const { linked } = yield* connectWorker(server.machines, invite.identity)
    linked.send({
      type: "hello",
      protocol: 4,
      os: "win32",
      arch: "x64",
      home: "C:\\Users\\worker",
      instance: Machine.Instance.make(crypto.randomUUID()),
      processes: [],
      version: "0.2.0",
    })
    let asked = 0
    yield* linked.messages.pipe(
      Stream.runForEach((message) =>
        Effect.sync(() => {
          if (message.type === "fs") asked++
        }),
      ),
      Effect.forkScoped,
    )
    yield* Effect.gen(function* () {
      while (true) {
        const list = yield* Effect.promise(() => server.api.experimental.device.list())
        if (list.some((d) => d.id === "win" && d.status.type === "online")) return
        yield* turn
      }
    })
    for (const action of ["read", "list"] as const) {
      for (const path of ["win://server/share/a.txt", "win:\\\\server\\share\\a.txt", "win://?/C:/a.txt"]) {
        const response = yield* Effect.promise(() =>
          fetch(`${server.base}/api/experimental/device/file/${action}?${new URLSearchParams({ path })}`, {
            headers: { authorization },
          }),
        )
        expect(response.status).toBe(400)
      }
    }
    expect(asked).toBe(0)
  }),
)

it.live("a file ticket reads its one path without credentials and authenticates nothing else", () =>
  Effect.gen(function* () {
    const server = yield* start(true)
    const invite = yield* server.invite("gpu")
    yield* server.machines.add("laptop")
    const { linked } = yield* connectWorker(server.machines, invite.identity)
    linked.send({
      type: "hello",
      protocol: 4,
      os: "linux",
      arch: "x64",
      home: "/home/worker",
      instance: Machine.Instance.make(crypto.randomUUID()),
      processes: [],
      version: "0.2.0",
    })
    const content = new TextEncoder().encode("0123456789")
    yield* linked.messages.pipe(
      Stream.runForEach((message) =>
        Effect.sync(() => {
          if (message.type !== "fs") return
          if (message.call === "list")
            return linked.send({ type: "fs", req: message.req, ok: true, result: [{ name: "clip.mp4", type: "file" }] })
          if (message.call !== "read") return
          const offset = message.range?.offset ?? 0
          const bytes = content.subarray(offset, offset + (message.range?.length ?? content.length))
          linked.send({
            type: "fs",
            req: message.req,
            ok: true,
            result: { info: { type: "file", size: content.length, mtimeMs: 1 }, bytes },
          } as Machine.FromWorker)
        }),
      ),
      Effect.forkScoped,
    )
    yield* Effect.gen(function* () {
      while (true) {
        const list = yield* Effect.promise(() => server.api.experimental.device.list())
        if (list.some((d) => d.id === "gpu" && d.status.type === "online")) return
        yield* turn
      }
    })

    const path = "gpu:~/clip.mp4"
    const before = Date.now()
    const issued = yield* Effect.promise(() => server.api.experimental.device.file.ticket({ path }))
    const url = new URL(issued.url, server.base)
    const ticket = url.searchParams.get("ticket") ?? ""
    expect(url.pathname).toBe("/api/experimental/device/file/read")
    expect(url.searchParams.get("path")).toBe(path)
    expect(issued.expires).toBeGreaterThan(before + (ServerAuth.FILE_TICKET_TTL_SECONDS - 5) * 1000)
    expect(issued.expires).toBeLessThanOrEqual(Date.now() + ServerAuth.FILE_TICKET_TTL_SECONDS * 1000)
    const offline = yield* Effect.promise(() => server.api.experimental.device.file.ticket({ path: "laptop:~/a.png" }))
    expect(offline.url).toContain("ticket=")
    const invalid = yield* Effect.promise(() =>
      server.api.experimental.device.file.ticket({ path: "/tmp/a.png" }).catch((error) => error),
    )
    expect(isInvalidRequestError(invalid)).toBe(true)
    expect(
      (yield* Effect.promise(() =>
        fetch(`${server.base}/api/experimental/device/file/ticket?${new URLSearchParams({ path })}`, {
          method: "POST",
        }),
      )).status,
    ).toBe(401)

    const get = (target: string, headers: Record<string, string> = {}) =>
      Effect.promise(() =>
        fetch(new URL(target, server.base), { headers }).then(async (response) => ({
          status: response.status,
          body: await response.text(),
        })),
      )
    const read = (query: Record<string, string>) => `/api/experimental/device/file/read?${new URLSearchParams(query)}`

    const full = yield* Effect.promise(() => fetch(new URL(issued.url, server.base)))
    expect(full.status).toBe(200)
    expect(full.headers.get("cache-control")).toBe("private, no-cache, no-transform")
    expect(full.headers.get("referrer-policy")).toBe("no-referrer")
    expect(yield* Effect.promise(() => full.text())).toBe("0123456789")
    expect(yield* get(issued.url, { range: "bytes=2-5" })).toEqual({ status: 206, body: "2345" })

    const config = { password: Option.some("secret"), username: "opencode" }
    const expired = ServerAuth.issuePrincipalFileTicket(
      config,
      path,
      ServerAuth.PASSWORD_PRINCIPAL_ID,
      Date.now() - 2 * ServerAuth.FILE_TICKET_TTL_SECONDS * 1000,
    )
    const rotated = ServerAuth.issuePrincipalFileTicket(
      { ...config, password: Option.some("rotated") },
      path,
      ServerAuth.PASSWORD_PRINCIPAL_ID,
    )
    const rejected = [
      read({ path: "gpu:~/other.mp4", ticket }),
      read({ path: "gpu:/home/worker/clip.mp4", ticket }),
      read({ path, ticket: `${ticket}x` }),
      read({ path, ticket: expired?.ticket ?? "" }),
      read({ path, ticket: rotated?.ticket ?? "" }),
      read({ path, ticket: ServerAuth.issueSession(config) ?? "" }),
    ]
    for (const target of rejected) {
      const response = yield* get(target)
      expect(response.status).toBe(401)
      expect(JSON.parse(response.body)).toMatchObject({ _tag: "UnauthorizedError" })
    }

    const elsewhere = [
      yield* get(`/api/experimental/device/file/list?${new URLSearchParams({ path, ticket })}`),
      yield* get(`/api/experimental/device?${new URLSearchParams({ ticket })}`),
      yield* get(read({ path }), { authorization: `Basic ${btoa(`opencode:${ticket}`)}` }),
      yield* get(`/api/experimental/device/file/list?${new URLSearchParams({ path })}`, {
        authorization: `Basic ${btoa(`opencode:${ticket}`)}`,
      }),
    ]
    expect(elsewhere.map((response) => response.status)).toEqual([401, 401, 401, 401])
    expect(yield* get(read({ path }), { authorization })).toEqual({ status: 200, body: "0123456789" })
    expect(yield* get(read({ path, ticket: "" }), { authorization })).toEqual({ status: 200, body: "0123456789" })
  }),
)

it.live("without a password a file ticket is the plain read URL", () =>
  Effect.gen(function* () {
    const directory = (yield* tmpdirScoped("opencode-device-routes-")).path
    const server = yield* serveRoutes(
      {
        app: { version: "test-version" },
        database: { path: ":memory:" },
        models: { fetch: false },
        config: { directory, project: false, content: JSON.stringify({ experimental: { devices: true } }) },
        fs: { filewatcher: false },
      },
      [Global.node.replace(tempGlobalLayer)],
    )
    const response = yield* Effect.promise(() =>
      server
        .fetch(
          `http://opencode.local/api/experimental/device/file/ticket?${new URLSearchParams({ path: "gpu:~/a b.png" })}`,
          {
            method: "POST",
          },
        )
        .then((response) => response.json()),
    )
    expect(response).toEqual({ data: { url: "/api/experimental/device/file/read?path=gpu%3A%7E%2Fa+b.png" } })
  }),
)