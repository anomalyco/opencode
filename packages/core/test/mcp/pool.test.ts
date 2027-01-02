import { describe, expect, test } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import FastCheck from "fast-check"
import { ConfigMCP } from "@opencode/schema/config/mcp"
import { McpEvent } from "@opencode/schema/mcp-event"
import { Integration } from "@opencode/core/integration"
import { McpPool } from "@opencode/core/mcp/pool"
import { isRecord } from "@opencode/util/record"
import { Deferred, Duration, Effect, Exit, Fiber, Layer, Schema } from "effect"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { serve } from "./fixture/http"
import { DIRECTORIES, remote, stdio, until, world } from "./harness"

const it = testEffect(Layer.empty)

describe("MCP pool keys", () => {
  // Writing the same server another way: defaults spelled out or left out, keys in another order, and the fields that
  // decide only whether a connection opens. Config files fill `timeout`; `mcp.add` does not.
  const remotes = FastCheck.record(
    {
      url: FastCheck.constantFrom("https://mcp.example.com/mcp", "http://127.0.0.1:1/mcp?x=1"),
      headers: FastCheck.dictionary(FastCheck.constantFrom("a", "b"), FastCheck.string()),
      oauth: FastCheck.oneof(
        FastCheck.constant(false as const),
        FastCheck.record({ client_id: FastCheck.string(), scope: FastCheck.string() }, { requiredKeys: [] }),
      ),
      timeout: FastCheck.record(
        { startup: FastCheck.integer({ min: 1 }), catalog: FastCheck.integer({ min: 1 }) },
        { requiredKeys: [] },
      ),
      protocol: FastCheck.constantFrom("auto" as const, "legacy" as const, "2026-07-28" as const),
      codemode: FastCheck.boolean(),
    },
    { requiredKeys: ["url"] },
  )
  const parse = Schema.decodeUnknownSync(ConfigMCP.Remote)
  const spelled = (config: Record<string, unknown>, extra: { disabled: boolean; pool: boolean; order: boolean }) =>
    parse(
      Object.fromEntries(
        Object.entries({
          type: "remote",
          ...config,
          timeout: config.timeout ?? {},
          protocol: config.protocol ?? "auto",
          codemode: config.codemode ?? true,
          headers: config.headers ?? {},
          oauth: config.oauth ?? {},
          disabled: extra.disabled,
          pool: extra.pool,
        }).map(([key, value]): [string, unknown] => [
          key,
          isRecord(value) && extra.order ? Object.fromEntries(Object.entries(value).toReversed()) : value,
        ]),
      ),
    )
  const key = (config: ConfigMCP.Remote, input: { credential?: string; skills?: boolean } = {}) =>
    McpPool.key({ config, credential: input.credential, skills: input.skills })

  test("are equal for equivalent remote configs and differ when a connection would behave differently", () =>
    FastCheck.assert(
      FastCheck.property(
        remotes,
        FastCheck.record({ disabled: FastCheck.boolean(), pool: FastCheck.boolean(), order: FastCheck.boolean() }),
        (config, extra) => {
          const plain = parse({ type: "remote", ...config })
          expect(key(spelled(config, extra))).toBe(key(plain))
          expect(key(plain)).not.toContain("hunter2")
          for (const changed of [
            { url: plain.url + "/other" },
            { headers: { ...plain.headers, a: "hunter2" + String(plain.headers?.a) } },
            { codemode: plain.codemode === false },
            { oauth: plain.oauth === false ? {} : false },
            { protocol: plain.protocol === "legacy" ? "auto" : "legacy" },
          ])
            expect(key(parse({ ...plain, ...changed }))).not.toBe(key(plain))
          expect(key(plain, { credential: "cred_a" })).not.toBe(key(plain))
          expect(key(plain, { skills: true })).not.toBe(key(plain))
        },
      ),
    ))

  test("are equal for equivalent local configs and differ by command, directory and environment", () => {
    const local = (fields: Partial<ConfigMCP.Local>, cwd = "/a") =>
      McpPool.key({ config: { type: "local", command: ["server"], ...fields }, cwd })
    expect(local({ environment: {}, timeout: {}, protocol: "auto", codemode: false, disabled: true })).toBe(local({}))
    expect(local({ environment: { TOKEN: "hunter2" } })).not.toContain("hunter2")
    for (const changed of [
      local({ command: ["server", "--other"] }),
      local({}, "/b"),
      local({ environment: { TOKEN: "x" } }),
    ])
      expect(changed).not.toBe(local({}))
  })

  test("treat a local cwd as fixed only when it resolves the same from every directory", () => {
    for (const cwd of ["~", "~/mcp", path.resolve("/srv/mcp")]) expect(McpPool.fixedCwd(cwd)).toBe(true)
    for (const cwd of [undefined, "", ".", "mcp", "../mcp", "~mcp"]) expect(McpPool.fixedCwd(cwd)).toBe(false)
  })
})

describe("MCP pool", () => {
  it.live("shares one connection among Locations that configure a server alike, however they configure it", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      const places = yield* world
      const config = remote(server.url, { pool: true })
      // One from a config file, which fills in the timeout defaults, one added at runtime.
      const a = yield* places.open({ directory: DIRECTORIES[0], servers: { fixture: config } })
      const b = yield* places.open({ directory: DIRECTORIES[1] })
      yield* b.mcp.add("fixture", { type: "remote", url: server.url, oauth: false, pool: true })
      for (const place of [a, b]) expect(yield* place.settled("fixture")).toEqual({ status: "connected" })
      expect(server.seen.lists).toBe(1)

      // A Location that reconnects joins the open connection, refreshes its catalogs, and gets them announced again.
      yield* b.mcp.disconnect("fixture")
      yield* until("the prompt command to go", b.commands.get("fixture:greet"), (command) => command === undefined)
      expect(yield* a.mcp.callTool({ server: "fixture", name: "echo" })).toMatchObject({ isError: false })
      yield* b.mcp.connect("fixture")
      yield* until("the prompt command", b.commands.get("fixture:greet"), Boolean)
      expect(server.seen.discovers).toBe(1)
      expect(server.seen.lists).toBe(2)

      // The last Location to let go closes it; the next one opens a new one.
      yield* a.close
      yield* b.mcp.callTool({ server: "fixture", name: "echo" })
      yield* b.close
      const c = yield* places.open({ directory: DIRECTORIES[0], servers: { fixture: config } })
      expect(yield* c.settled("fixture")).toEqual({ status: "connected" })
      expect(server.seen.discovers).toBe(2)
      expect(server.seen.lists).toBe(3)
    }),
  )

  it.live("refreshes a shared connection's tools for every holder when one Location reconnects", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      const places = yield* world
      const config = remote(server.url, { pool: true })
      const a = yield* places.open({ directory: DIRECTORIES[0], servers: { fixture: config } })
      const b = yield* places.open({ directory: DIRECTORIES[1], servers: { fixture: config } })
      for (const place of [a, b]) expect(yield* place.settled("fixture")).toEqual({ status: "connected" })
      expect(server.seen.discovers).toBe(1)
      expect(server.seen.lists).toBe(1)

      // Hold an in-flight call from `a` while `b` disconnects and reconnects.
      const entered = Deferred.makeUnsafe<void>()
      const gate = Promise.withResolvers<void>()
      yield* Effect.addFinalizer(() => Effect.sync(() => gate.resolve()))
      const stop = server.intercept(async (_, body) => {
        if (body?.method !== "tools/call") return undefined
        Deferred.doneUnsafe(entered, Exit.void)
        await gate.promise
        return undefined
      })
      const calling = yield* a.mcp
        .callTool({ server: "fixture", name: "echo", args: { text: "still here" } })
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(entered)

      // Server adds a tool without sending notifications/tools/list_changed.
      const before = a.published(McpEvent.ToolsChanged).length
      server.state.added.push("extra")
      yield* b.run(b.mcp.disconnect("fixture"))
      yield* b.run(b.mcp.connect("fixture"))

      expect(server.seen.discovers).toBe(1)
      expect(server.seen.lists).toBe(2)
      expect((yield* b.mcp.tools()).map((tool) => tool.name)).toContain("extra")
      expect((yield* a.mcp.tools()).map((tool) => tool.name)).toContain("extra")
      yield* until(
        "other holder tools changed event",
        Effect.sync(() => a.published(McpEvent.ToolsChanged).length),
        (count) => count > before,
      )
      yield* until(
        "other holder tool registry update",
        a.tools.list().pipe(Effect.map((list) => list.map((tool) => tool.id))),
        (ids) => ids.includes("fixture_extra"),
      )

      gate.resolve()
      stop()
      expect(yield* Fiber.join(calling)).toMatchObject({ isError: false })

      // Calling connect directly while already connected also refreshes without dropping the shared slot.
      server.state.added.push("another")
      yield* b.run(b.mcp.connect("fixture"))
      expect(server.seen.discovers).toBe(1)
      expect(server.seen.lists).toBe(3)
      expect((yield* b.mcp.tools()).map((tool) => tool.name)).toContain("another")
      expect((yield* a.mcp.tools()).map((tool) => tool.name)).toContain("another")
    }),
  )

  it.live("reports a shared auth refusal while another Location is relisting tools on reconnect", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      const places = yield* world
      const config = remote(server.url, { oauth: undefined })
      const a = yield* places.open({ directory: DIRECTORIES[0], servers: { fixture: config } })
      const b = yield* places.open({ directory: DIRECTORIES[1], servers: { fixture: config } })
      for (const place of [a, b]) expect(yield* place.settled("fixture")).toEqual({ status: "connected" })

      const entered = Deferred.makeUnsafe<void>()
      const gate = Promise.withResolvers<void>()
      yield* Effect.addFinalizer(() => Effect.sync(() => gate.resolve()))
      server.intercept(async (_, body) => {
        if (body?.method === "tools/call") return new Response(null, { status: 401 })
        if (body?.method !== "tools/list") return undefined
        Deferred.doneUnsafe(entered, Exit.void)
        await gate.promise
        return undefined
      })

      const reconnecting = yield* b.run(b.mcp.connect("fixture")).pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(entered)
      const calling = yield* a.mcp
        .callTool({ server: "fixture", name: "echo" })
        .pipe(Effect.flip, Effect.forkChild({ startImmediately: true }))

      // The refusal must settle without the server ever answering the outstanding tools/list.
      yield* until("needs_auth", a.status("fixture"), (status) => status?.status === "needs_auth")
      yield* Fiber.join(calling)
      gate.resolve()
      yield* Fiber.join(reconnecting)
      expect((yield* b.status("fixture"))?.status).toBe("needs_auth")
      expect(server.seen.discovers).toBe(1)
    }),
  )

  it.live("connects each Location on its own when the server refuses the shared connection", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      // Like a server that needs a root: it refuses a client that declares none, as a shared connection does.
      server.intercept((_, body) => {
        const meta = isRecord(body?.params) && isRecord(body.params._meta) ? body.params._meta : undefined
        const capabilities = meta?.["io.modelcontextprotocol/clientCapabilities"]
        if (body?.method !== "server/discover" || (isRecord(capabilities) && capabilities.roots)) return undefined
        return Response.json({ jsonrpc: "2.0", id: body.id, error: { code: -32602, message: "a root is required" } })
      })
      const places = yield* world
      const config = remote(server.url, { pool: true })
      for (const directory of DIRECTORIES) {
        const place = yield* places.open({ directory, servers: { fixture: config } })
        expect(yield* place.settled("fixture")).toEqual({ status: "connected" })
      }
      expect(server.seen.lists).toBe(2)
      // Only the first start tried to share; the refusal is remembered for the key.
      expect(server.seen.discovers).toBe(3)
    }),
  )

  it.live("signs every Location sharing a connection in and out together", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      const token = { accepted: "good" }
      const sent: Array<string | null> = []
      server.intercept((request, body) => {
        if (body?.method === "tools/call") sent.push(request.headers.get("authorization"))
        return request.headers.get("authorization") === `Bearer ${token.accepted}`
          ? undefined
          : new Response(null, { status: 401 })
      })
      const places = yield* world
      const config = remote(server.url, { pool: true, oauth: undefined })
      const a = yield* places.open({ directory: DIRECTORIES[0], servers: { fixture: config } })
      const b = yield* places.open({ directory: DIRECTORIES[1], servers: { fixture: config } })
      for (const place of [a, b]) expect((yield* place.settled("fixture")).status).toBe("needs_auth")

      // Signing in reconnects every Location, and they share the connection the credential opened.
      const integrationID = (yield* a.mcp.servers())[0]?.integrationID ?? ""
      const signIn = (access: string) =>
        places.credentials.create({
          integrationID: Integration.ID.make(integrationID),
          value: {
            type: "oauth",
            methodID: Integration.MethodID.make("oauth"),
            access,
            refresh: "",
            expires: Date.now() + 3_600_000,
          },
        })
      yield* signIn("good")
      for (const place of [a, b])
        yield* until("sign-in", place.status("fixture"), (status) => status?.status === "connected")
      yield* b.mcp.callTool({ server: "fixture", name: "echo" })
      expect(sent).toEqual(["Bearer good"])
      expect(server.seen.lists).toBe(1)

      // A credential the server stops taking signs both out; a new sign-in brings both back.
      token.accepted = "better"
      yield* a.mcp.callTool({ server: "fixture", name: "echo" }).pipe(Effect.flip)
      for (const place of [a, b])
        yield* until("needs_auth", place.status("fixture"), (status) => status?.status === "needs_auth")
      yield* signIn("better")
      for (const place of [a, b])
        yield* until("sign-in", place.status("fixture"), (status) => status?.status === "connected")
      expect(yield* b.mcp.callTool({ server: "fixture", name: "echo" })).toMatchObject({ isError: false })

      // A revoked credential discovered during an explicit reconnect also signs every holder out.
      token.accepted = "best"
      yield* b.run(b.mcp.connect("fixture"))
      expect((yield* b.status("fixture"))?.status).toBe("needs_auth")
      yield* until("needs_auth", a.status("fixture"), (status) => status?.status === "needs_auth")
    }),
  )

  it.live(
    "shares a local process only with a fixed cwd, fails every holder when it dies, and stops it after the last",
    () =>
      Effect.gen(function* () {
        const tmp = (yield* tmpdirScoped()).path
        const pids = (file: string) =>
          Effect.promise(() => fs.readFile(path.join(tmp, file), "utf8").catch(() => "")).pipe(
            Effect.map((text) => text.trim().split("\n").filter(Boolean).map(Number)),
          )
        // Whether any of the processes still runs.
        const alive = (list: ReadonlyArray<number>) =>
          Effect.sync(() =>
            list.some((pid) => {
              try {
                return process.kill(pid, 0)
              } catch {
                return false
              }
            }),
          )
        const places = yield* world
        const open = (config: ConfigMCP.Local, directory: string) =>
          places.open({ directory, servers: { fixture: config } }).pipe(Effect.tap((place) => place.settled("fixture")))

        // Without a cwd each directory runs its own.
        const loose = stdio({ era: "modern" }, { pool: true, pids: path.join(tmp, "loose") })
        for (const directory of DIRECTORIES) yield* (yield* open(loose, directory)).close
        expect(yield* pids("loose")).toHaveLength(2)

        // Nor by default with a relative cwd, which resolves inside each directory.
        const relative = stdio({ era: "modern" }, { pids: path.join(tmp, "relative"), cwd: "." })
        for (const directory of DIRECTORIES) yield* (yield* open(relative, directory)).close
        expect(yield* pids("relative")).toHaveLength(2)

        // A fixed cwd shares by default, unless the server opts out.
        const direct = stdio({ era: "modern" }, { pool: false, pids: path.join(tmp, "direct"), cwd: DIRECTORIES[0] })
        for (const directory of DIRECTORIES) yield* (yield* open(direct, directory)).close
        expect(yield* pids("direct")).toHaveLength(2)

        const fixed = stdio({ era: "modern" }, { pids: path.join(tmp, "fixed"), cwd: DIRECTORIES[0] })
        const a = yield* open(fixed, DIRECTORIES[0])
        const b = yield* open(fixed, DIRECTORIES[1])
        const started = yield* pids("fixed")
        expect(started).toHaveLength(1)

        for (const pid of started) process.kill(pid, "SIGKILL")
        for (const place of [a, b])
          yield* until("failed", place.status("fixture"), (status) => status?.status === "failed")
        yield* a.mcp.connect("fixture")
        yield* b.mcp.connect("fixture")
        for (const place of [a, b]) expect(yield* place.status("fixture")).toEqual({ status: "connected" })
        const restarted = (yield* pids("fixed")).slice(1)
        expect(restarted).toHaveLength(1)

        yield* a.close
        expect(yield* alive(restarted)).toBe(true)
        yield* b.mcp.callTool({ server: "fixture", name: "echo" })
        yield* b.close
        yield* until("the process to stop", alive(restarted), (running) => !running)
      }),
  )

  const sharedEvents = Effect.fnUntraced(function* () {
    const first = yield* serve({ era: "modern", events: true })
    const places = yield* world
    const a = yield* places.open({ directory: DIRECTORIES[0], servers: { fixture: remote(first.url, { pool: true }) }, reopen: Duration.millis(10) })
    const b = yield* places.open({ directory: DIRECTORIES[1], servers: { fixture: remote(first.url, { pool: true }) }, reopen: Duration.millis(10) })
    yield* a.settled("fixture")
    yield* b.settled("fixture")
    expect(first.seen.lists).toBe(1)
    const sub = yield* a.mcp.subscribe("fixture", { name: "job.finished" })
    yield* until("subscription active", a.mcp.subscriptions(), (list) =>
      list.some((item) => item.id === sub.id && item.status.status === "active"),
    )
    expect(first.streams()).toHaveLength(1)
    return { first, a, b, sub }
  })

  it.live("ends a Location's event subscription on disconnect while another Location holds the shared connection", () =>
    Effect.gen(function* () {
      const { first, a, b, sub } = yield* sharedEvents()
      yield* a.mcp.disconnect("fixture")
      yield* until("stream closes", Effect.sync(() => first.streams().length), (n) => n === 0)
      yield* until("subscription ended", a.mcp.subscriptions(), (list) =>
        list.some((item) => item.id === sub.id && item.status.status === "ended"),
      )
      expect(yield* b.mcp.callTool({ server: "fixture", name: "echo" })).toMatchObject({ isError: false })
    }),
  )

  it.live("moves a Location's event subscription on URL replacement while another Location holds the shared connection", () =>
    Effect.gen(function* () {
      const { first, a, b } = yield* sharedEvents()
      const second = yield* serve({ era: "modern", events: true })
      yield* a.mcp.add("fixture", remote(second.url, { pool: true }))
      yield* a.settled("fixture")
      yield* until("first stream closes", Effect.sync(() => first.streams().length), (n) => n === 0)
      yield* until("second stream opens", Effect.sync(() => second.streams().length), (n) => n === 1)
      expect(yield* b.mcp.callTool({ server: "fixture", name: "echo" })).toMatchObject({ isError: false })
    }),
  )

  it.live("ends a Location's event subscription on remove while another Location holds the shared connection", () =>
    Effect.gen(function* () {
      const { first, a, b, sub } = yield* sharedEvents()
      yield* a.mcp.remove("fixture")
      yield* until("stream closes", Effect.sync(() => first.streams().length), (n) => n === 0)
      yield* until("subscription ended", a.mcp.subscriptions(), (list) =>
        list.some((item) => item.id === sub.id && item.status.status === "ended"),
      )
      expect(yield* b.mcp.callTool({ server: "fixture", name: "echo" })).toMatchObject({ isError: false })
    }),
  )
})
