import { expect } from "bun:test"
import {
  isConflictError,
  isForbiddenError,
  isInvalidRequestError,
  isMachineNotFoundError,
  isServiceUnavailableError,
  OpenCode,
} from "@opencode/client"
import { Identity } from "@opencode/core/machine/identity"
import { Machine } from "@opencode/core/machine/index"
import { Iroh } from "@opencode/core/machine/iroh"
import loadBinding from "@opencode/core/machine/iroh-binding"
import { Join } from "@opencode/core/machine/join"
import { Link } from "@opencode/core/machine/link"
import { MACHINE_LINK_PATH } from "@opencode/protocol/groups/machine"
import { Cause, Effect, Option, Queue, Stream } from "effect"
import { HttpServer } from "effect/http"
import { randomBytes } from "node:crypto"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerProcess } from "../src/process"

const authorization = `Basic ${btoa("opencode:secret")}`

const start = Effect.fnUntraced(function* (machines: boolean) {
  const directory = (yield* tmpdirScoped("opencode-machine-routes-")).path
  const started = yield* ServerProcess.start<never, never>({
    password: "secret",
    app: { version: "test-version" },
    database: { path: ":memory:" },
    models: { fetch: false },
    config: { directory, project: false, content: JSON.stringify({ experimental: { machines } }) },
    fs: { filewatcher: false },
    hostname: "127.0.0.1",
    port: 0,
  }).pipe(Effect.provideService(Iroh.Testing, { offline: true, load: loadBinding, watch: () => {} }))
  const base = HttpServer.formatAddress(started.address)
  const link = new URL(MACHINE_LINK_PATH, base)
  link.protocol = "ws:"
  return {
    base,
    link,
    api: OpenCode.make({ baseUrl: base, headers: { authorization } }),
  }
})

const dial = Effect.fnUntraced(function* (url: URL) {
  const messages = yield* Queue.unbounded<Uint8Array, Cause.Done>()
  const opened = Promise.withResolvers<boolean>()
  const socket = yield* Effect.acquireRelease(
    Effect.sync(() => {
      const socket = Object.assign(new WebSocket(url), { binaryType: "arraybuffer" })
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
  return {
    receive: Queue.take(messages).pipe(Effect.mapError(() => new Link.Closed())),
    send: (message: Uint8Array) => Effect.sync(() => socket.send(new Uint8Array(message))),
    close: () => socket.close(),
  }
})

it.live("adds, invites, lists, protects paired machines, and removes machines", () =>
  Effect.gen(function* () {
    const server = yield* start(true)
    const reach = [
      { type: "url" as const, url: "wss://example.com/api/experimental/machine/link" },
      { type: "url" as const, url: server.link.href },
    ]

    // Every management route requires the server password.
    const responses = yield* Effect.promise(() =>
      Promise.all([
        fetch(`${server.base}/api/experimental/machine`),
        fetch(`${server.base}/api/experimental/machine`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ name: "gpu", reach }),
        }),
        fetch(`${server.base}/api/experimental/machine/gpu`, { method: "DELETE" }),
        fetch(`${server.base}/api/experimental/machine/gpu/update`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({}),
        }),
      ]),
    )
    expect(responses.map((response) => response.status)).toEqual([401, 401, 401, 401])

    expect(yield* Effect.promise(() => server.api.experimental.machine.list())).toEqual([])

    // Invalid names return a 400 InvalidRequestError.
    const invalid = yield* Effect.promise(() =>
      server.api.experimental.machine.add({ name: "local", reach }).then(
        () => undefined,
        (error) => error,
      ),
    )
    expect(isInvalidRequestError(invalid)).toBe(true)
    expect(invalid).toMatchObject({ _tag: "InvalidRequestError", kind: "invalid_name", field: "name" })

    // Oversized reach URLs exceeding Join.MAX_LENGTH (4096) return 400 InvalidRequestError without creating a machine.
    const tooLong = yield* Effect.promise(() =>
      server.api.experimental.machine
        .add({ name: "gpu", reach: [{ type: "url", url: "wss://example.com/" + "a".repeat(4_000) }] })
        .catch((error) => error),
    )
    expect(isInvalidRequestError(tooLong)).toBe(true)
    expect(tooLong).toMatchObject({ kind: "join_too_long", field: "reach" })
    expect(yield* Effect.promise(() => server.api.experimental.machine.list())).toEqual([])

    // Adding creates the machine and returns a join string whose expiry and reach match Join.decode.
    const first = yield* Effect.promise(() => server.api.experimental.machine.add({ name: "gpu", reach }))
    const decoded = Option.getOrThrow(Join.decode(first.join))
    expect(first.name).toBe("gpu")
    expect(first.expires).toBe(decoded.expires)
    // The home's Iroh endpoint is bound by the first join string, which puts it ahead of the URLs.
    expect(decoded.reach).toEqual([{ type: "iroh" }, ...reach])
    expect(first.reach).toEqual(decoded.reach)
    expect(yield* Effect.promise(() => server.api.experimental.machine.list())).toEqual([
      { id: "gpu", status: { type: "unpaired" } },
    ])

    // Adding an unpaired machine again issues a fresh join string.
    const second = yield* Effect.promise(() => server.api.experimental.machine.add({ name: "gpu", reach }))
    expect(second.join).not.toBe(first.join)
    const latest = Option.getOrThrow(Join.decode(second.join))

    // Pair the machine over the real WebSocket link.
    yield* Effect.scoped(
      Effect.gen(function* () {
        const socket = yield* dial(server.link)
        const linked = yield* Link.connect(socket, {
          home: latest.home,
          identity: Identity.fromSeed(randomBytes(32)),
          secret: latest.secret,
        })
        linked.send({
          type: "hello",
          protocol: 3,
          os: "linux",
          arch: "x64",
          home: "/home/worker",
          instance: Machine.Instance.make(crypto.randomUUID()),
          processes: [],
        })
        yield* Effect.gen(function* () {
          while (true) {
            const listed = yield* Effect.promise(() => server.api.experimental.machine.list())
            const status = listed[0].status
            if (status.type === "online") {
              expect(status.connection).toEqual({ type: "websocket" })
              return
            }
            yield* Effect.sleep("10 millis")
          }
        }).pipe(Effect.timeout("3 seconds"))
      }),
    )

    // Once paired, add without replace returns 409 ConflictError; replace: true issues a new invite.
    const conflict = yield* Effect.promise(() =>
      server.api.experimental.machine.add({ name: "gpu", reach }).then(
        () => undefined,
        (error) => error,
      ),
    )
    expect(isConflictError(conflict)).toBe(true)
    expect(conflict).toMatchObject({ _tag: "ConflictError", resource: "gpu" })

    const replaced = yield* Effect.promise(() =>
      server.api.experimental.machine.add({ name: "gpu", reach, replace: true }),
    )
    expect(replaced.join).not.toBe(second.join)
    expect(Option.isSome(Join.decode(replaced.join))).toBe(true)

    // Removing deletes the machine; removing it again, or any unknown name, is 404 MachineNotFoundError.
    yield* Effect.promise(() => server.api.experimental.machine.remove({ name: "gpu" }))
    expect(yield* Effect.promise(() => server.api.experimental.machine.list())).toEqual([])
    for (const name of ["gpu", "unknown"]) {
      const missing = yield* Effect.promise(() =>
        server.api.experimental.machine.remove({ name }).then(
          () => undefined,
          (error) => error,
        ),
      )
      expect(missing).toMatchObject({ _tag: "MachineNotFoundError", machine: name })
    }
  }),
)

it.live("updates a connected machine's worker and maps each failure to a declared error", () =>
  Effect.gen(function* () {
    const server = yield* start(true)
    const reach = [{ type: "url" as const, url: server.link.href }]
    const invite = Option.getOrThrow(
      Join.decode((yield* Effect.promise(() => server.api.experimental.machine.add({ name: "gpu", reach }))).join),
    )
    const legacyInvite = Option.getOrThrow(
      Join.decode((yield* Effect.promise(() => server.api.experimental.machine.add({ name: "legacy", reach }))).join),
    )
    // Added and never joined, so it has no connection to send an update on.
    yield* Effect.promise(() => server.api.experimental.machine.add({ name: "laptop", reach }))
    const failure = (input: { name: string; version?: string }) =>
      Effect.promise(() =>
        server.api.experimental.machine.update(input).then(
          () => undefined,
          (error) => error,
        ),
      )

    yield* Effect.scoped(
      Effect.gen(function* () {
        const socket = yield* dial(server.link)
        const linked = yield* Link.connect(socket, {
          home: invite.home,
          identity: Identity.fromSeed(randomBytes(32)),
          secret: invite.secret,
        })
        linked.send({
          type: "hello",
          protocol: 3,
          os: "linux",
          arch: "x64",
          home: "/home/worker",
          instance: Machine.Instance.make(crypto.randomUUID()),
          processes: [],
          version: "0.2.0",
        })
        const legacySocket = yield* dial(server.link)
        const legacyLinked = yield* Link.connect(legacySocket, {
          home: legacyInvite.home,
          identity: Identity.fromSeed(randomBytes(32)),
          secret: legacyInvite.secret,
        })
        legacyLinked.send({
          type: "hello",
          protocol: 3,
          os: "linux",
          arch: "x64",
          home: "/home/worker",
          instance: Machine.Instance.make(crypto.randomUUID()),
          processes: [],
        })
        // A worker on 0.2.0 that has no 9.9.9 to update to, and whose link drops when asked for 6.6.6.
        yield* linked.messages.pipe(
          Stream.runForEach((message) =>
            Effect.sync(() => {
              if (message.type !== "update") return
              if (message.version === "6.6.6") return socket.close()
              if (message.version === "9.9.9")
                return linked.send({
                  type: "update",
                  ...(message.req === undefined ? {} : { req: message.req }),
                  ok: false,
                  reason: "not-found",
                  message: "no release 9.9.9",
                })
              linked.send({
                type: "update",
                ...(message.req === undefined ? {} : { req: message.req }),
                ok: true,
                state: message.version === "0.2.0" ? "up-to-date" : "downloading",
                runningProcesses: 1,
                activeForwards: 0,
              })
            }),
          ),
          Effect.forkScoped,
        )
        // Polls the list over HTTP until both workers' hellos have been served, yielding between rounds so the
        // in-process link handshakes get the event loop.
        const listed = yield* Effect.gen(function* () {
          while (true) {
            const machines = yield* Effect.promise(() => server.api.experimental.machine.list())
            if (machines.filter((machine) => machine.status.type === "online").length === 2) return machines
            yield* Effect.sleep("10 millis")
          }
        }).pipe(Effect.timeout("3 seconds"))
        expect(listed.find((machine) => machine.id === "gpu")?.status).toEqual({
          type: "online",
          os: "linux",
          arch: "x64",
          version: "0.2.0",
          connection: { type: "websocket" },
        })

        expect(
          yield* Effect.promise(() => server.api.experimental.machine.update({ name: "gpu", version: "0.3.0" })),
        ).toEqual({ machine: "gpu", version: "0.3.0", state: "downloading", runningProcesses: 1, activeForwards: 0 })
        expect(
          yield* Effect.promise(() => server.api.experimental.machine.update({ name: "gpu", mode: "force" })),
        ).toEqual({
          machine: "gpu",
          version: Machine.WORKER_VERSION,
          state: "up-to-date",
        })
        expect(
          yield* Effect.promise(() =>
            server.api.experimental.machine.update({ name: "gpu", version: Machine.WORKER_VERSION, mode: "force" }),
          ),
        ).toEqual({
          machine: "gpu",
          version: Machine.WORKER_VERSION,
          state: "up-to-date",
          runningProcesses: 1,
          activeForwards: 0,
        })

        const refused = yield* failure({ name: "gpu", version: "9.9.9" })
        expect(isConflictError(refused)).toBe(true)
        expect(refused).toMatchObject({ resource: "gpu", message: "gpu's worker did not update: no release 9.9.9" })

        // A pre-0.2.0 worker (no hello.version) fails with 409 ConflictError without dropping its link.
        const unsupported = yield* failure({ name: "legacy" })
        expect(isConflictError(unsupported)).toBe(true)
        expect(unsupported.message).toContain("worker predates remote updates")
        expect(
          (yield* Effect.promise(() => server.api.experimental.machine.list())).find(
            (machine) => machine.id === "legacy",
          )?.status.type,
        ).toBe("online")

        const invalid = yield* failure({ name: "gpu", version: "latest" })
        expect(isInvalidRequestError(invalid)).toBe(true)
        expect(invalid).toMatchObject({ kind: "invalid_version", field: "version" })

        // The link drops after the worker receives the request and before it replies.
        const lost = yield* failure({ name: "gpu", version: "6.6.6" })
        expect(isServiceUnavailableError(lost)).toBe(true)
        expect(lost).toMatchObject({
          service: "gpu",
          message: "Lost connection to gpu; the update may or may not have started.",
        })
      }),
    )

    const offline = yield* failure({ name: "laptop", version: "0.3.0" })
    expect(isServiceUnavailableError(offline)).toBe(true)
    expect(offline).toMatchObject({ service: "laptop" })
    expect(offline.message).toContain("laptop is offline")

    const missing = yield* failure({ name: "unknown" })
    expect(isMachineNotFoundError(missing)).toBe(true)
    expect(missing).toMatchObject({ machine: "unknown" })
  }),
)

it.live("refuses Windows network shares and device paths with 400 before asking the machine", () =>
  Effect.gen(function* () {
    const server = yield* start(true)
    const reach = [{ type: "url" as const, url: server.link.href }]
    const invite = Option.getOrThrow(
      Join.decode((yield* Effect.promise(() => server.api.experimental.machine.add({ name: "win", reach }))).join),
    )
    const socket = yield* dial(server.link)
    const linked = yield* Link.connect(socket, {
      home: invite.home,
      identity: Identity.fromSeed(randomBytes(32)),
      secret: invite.secret,
    })
    linked.send({
      type: "hello",
      protocol: 3,
      os: "win32",
      arch: "x64",
      home: "C:\\Users\\worker",
      instance: Machine.Instance.make(crypto.randomUUID()),
      processes: [],
      version: "0.2.0",
    })
    const asked: string[] = []
    yield* linked.messages.pipe(
      Stream.runForEach((message) => Effect.sync(() => asked.push(message.type))),
      Effect.forkScoped,
    )
    yield* Effect.gen(function* () {
      while (true) {
        const machines = yield* Effect.promise(() => server.api.experimental.machine.list())
        if (machines.some((machine) => machine.id === "win" && machine.status.type === "online")) return
        yield* Effect.sleep("10 millis")
      }
    }).pipe(Effect.timeout("3 seconds"))

    const paths = [
      "win:\\\\attacker\\share\\a.png",
      "win:/\\attacker\\share\\a.png",
      "win:\\/attacker/share/a.png",
      "win://attacker/share/a.png",
      "win:\\\\?\\UNC\\attacker\\share\\a.png",
      "win:\\\\?\\C:\\a.png",
      "win:\\\\.\\C:\\a.png",
      "win://./C:/a.png",
      "win://?/C:/a.png",
    ]
    const responses = yield* Effect.promise(() =>
      Promise.all(
        paths.flatMap((path) =>
          (["read", "list"] as const).map((action) =>
            fetch(`${server.base}/api/experimental/machine/file/${action}?${new URLSearchParams({ path })}`, {
              headers: { authorization },
            }).then(async (response) => ({ status: response.status, body: await response.json() })),
          ),
        ),
      ),
    )
    for (const response of responses) {
      expect(response.status).toBe(400)
      expect(response.body).toMatchObject({ _tag: "InvalidRequestError", field: "path" })
    }
    expect(responses[0].body.message).toContain("Windows network shares and device paths are not read")
    expect(asked.filter((type) => type === "fs")).toEqual([])
  }),
)

it.live("maps a machine's refusals to declared errors and lists symlinks as what they point to", () =>
  Effect.gen(function* () {
    const server = yield* start(true)
    const reach = [{ type: "url" as const, url: server.link.href }]
    const invite = Option.getOrThrow(
      Join.decode((yield* Effect.promise(() => server.api.experimental.machine.add({ name: "gpu", reach }))).join),
    )
    const socket = yield* dial(server.link)
    const linked = yield* Link.connect(socket, {
      home: invite.home,
      identity: Identity.fromSeed(randomBytes(32)),
      secret: invite.secret,
    })
    linked.send({
      type: "hello",
      protocol: 3,
      os: "linux",
      arch: "x64",
      home: "/home/worker",
      instance: Machine.Instance.make(crypto.randomUUID()),
      processes: [],
      version: "0.2.0",
    })
    const failed = (message: string) => ({ ok: false, error: { kind: "failed", message } })
    // Each fs call the worker answers, by call and path.
    const replies: Record<string, Record<string, object>> = {
      list: {
        "/home/worker/dir": {
          ok: true,
          result: [
            { name: "a.txt", type: "file" },
            { name: "sub", type: "directory" },
            { name: "fifo", type: "other" },
            { name: "to-file", type: "symlink" },
            { name: "to-dir", type: "symlink" },
            { name: "dangling", type: "symlink" },
            { name: "to-locked", type: "symlink" },
          ],
        },
        "/home/worker/huge": failed("File list exceeds maximum message size (65535 bytes)"),
      },
      read: {
        "/home/worker/dir/to-file": {
          ok: true,
          result: { info: { type: "file", size: 0, mtimeMs: 1 }, bytes: new Uint8Array() },
        },
        "/home/worker/dir/to-dir": {
          ok: false,
          error: { kind: "wrong_kind", message: "is a directory", actual: "directory" },
        },
        "/home/worker/dir/dangling": { ok: false, error: { kind: "not_found", message: "ENOENT" } },
        "/home/worker/dir/to-locked": failed("EACCES: permission denied, open '/home/worker/dir/to-locked'"),
        "/home/worker/secret.txt": failed("EACCES: permission denied, open '/home/worker/secret.txt'"),
      },
    }
    yield* linked.messages.pipe(
      Stream.runForEach((message) =>
        Effect.sync(() => {
          if (message.type !== "fs" || message.call === "move") return
          const reply = replies[message.call]?.[message.path]
          if (reply) linked.send({ type: "fs", req: message.req, ...reply } as Machine.FromWorker)
        }),
      ),
      Effect.forkScoped,
    )
    yield* Effect.gen(function* () {
      while (true) {
        const machines = yield* Effect.promise(() => server.api.experimental.machine.list())
        if (machines.some((machine) => machine.id === "gpu" && machine.status.type === "online")) return
        yield* Effect.sleep("10 millis")
      }
    }).pipe(Effect.timeout("3 seconds"))
    const request = (action: "read" | "list", path: string) =>
      Effect.promise(() =>
        fetch(`${server.base}/api/experimental/machine/file/${action}?${new URLSearchParams({ path })}`, {
          headers: { authorization },
        }).then(async (response) => ({ status: response.status, body: await response.json() })),
      )

    // A dangling symlink and one whose target the machine refuses are left out; the others list as their targets.
    expect(yield* request("list", "gpu:~/dir")).toEqual({
      status: 200,
      body: {
        data: [
          { path: "gpu:/home/worker/dir/sub", type: "directory" },
          { path: "gpu:/home/worker/dir/to-dir", type: "directory" },
          { path: "gpu:/home/worker/dir/a.txt", type: "file" },
          { path: "gpu:/home/worker/dir/to-file", type: "file" },
        ],
      },
    })

    // A permission error is a 403 and any other refusal a 409, each with the worker's reason.
    const forbidden = yield* request("read", "gpu:~/secret.txt")
    expect(forbidden.status).toBe(403)
    expect(forbidden.body).toMatchObject({ _tag: "ForbiddenError" })
    expect(forbidden.body.message).toContain("EACCES: permission denied")
    const refused = yield* request("list", "gpu:~/huge")
    expect(refused.status).toBe(409)
    expect(refused.body).toMatchObject({ _tag: "ConflictError", resource: "gpu:~/huge" })
    expect(refused.body.message).toContain("File list exceeds maximum message size")
  }),
)

it.live("rejects every machine management route with 403 ForbiddenError while machines are off", () =>
  Effect.gen(function* () {
    const server = yield* start(false)
    const results = yield* Effect.promise(() =>
      Promise.all(
        [
          server.api.experimental.machine.list(),
          server.api.experimental.machine.add({ name: "gpu", reach: [] }),
          server.api.experimental.machine.remove({ name: "gpu" }),
          server.api.experimental.machine.update({ name: "gpu" }),
        ].map((call) =>
          call.then(
            () => undefined,
            (error) => error,
          ),
        ),
      ),
    )
    expect(results.map(isForbiddenError)).toEqual([true, true, true, true])
  }),
)
