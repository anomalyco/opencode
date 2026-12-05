import { expect } from "bun:test"
import { Clock, Context, Deferred, Effect, Layer, Option, Result, Schema, Sink, Stream } from "effect"
import { ChildProcessSpawner } from "effect/process"
import { TestClock } from "effect/testing"
import { Automation } from "@opencode/core/automation"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment, makeFiles, makeMemoryDriver } from "@opencode/core/environment/index"
import { FileSystem } from "@opencode/core/filesystem"
import { Database } from "@opencode/core/database/database"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Image } from "@opencode/core/image"
import { Identity } from "@opencode/core/machine/identity"
import { Machine } from "@opencode/core/machine/index"
import { Iroh } from "@opencode/core/machine/iroh"
import { Join } from "@opencode/core/machine/join"
import { Link } from "@opencode/core/machine/link"
import { Machines } from "@opencode/core/machine/machines"
import { Noise } from "@opencode/core/machine/noise"
import { Project } from "@opencode/core/project"
import { Pty } from "@opencode/core/pty"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath, RelativePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Snapshot } from "@opencode/core/snapshot"
import { Vcs } from "@opencode/core/vcs"
import { Workspace } from "@opencode/core/workspace"
import { Worktree } from "@opencode/core/worktree"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { WorkspaceDriver } from "@opencode/core/workspace/driver"
import { bytesToBase64 } from "@opencode/util/base64"
import { PluginUpdate } from "@opencode/core/plugin/update"
import { Npm } from "@opencode/util/npm"
import { makeDurableObjectStorage } from "../../core/test/fixture/durable-object-storage"
import { location } from "../../core/test/fixture/location"
import { trackSleeps } from "../../core/test/lib/clock"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"
import { ServerWorkerd } from "../src/workerd"
import type { WorkerdMachineLink } from "../src/workerd-machine-link"

// Covers the profile's replacement graph composing and the database booting
// through the injected Durable Object storage.
it.live("boots the workerd profile over durable object storage", () =>
  Effect.gen(function* () {
    const handler = yield* ServerWorkerd.create({
      storage: makeDurableObjectStorage(),
      password: "secret",
      app: { version: "workerd-test" },
      config: { content: "{}" },
    })

    const unauthorized = yield* Effect.promise(() => handler(new Request("http://opencode.local/api/info")))
    expect(unauthorized.status).toBe(401)

    const status = yield* Effect.promise(() =>
      handler(
        new Request("http://opencode.local/api/info", {
          headers: { authorization: `Basic ${btoa("opencode:secret")}` },
        }),
      ),
    )
    expect(status.status).toBe(200)

    const body: unknown = yield* Effect.promise(() => status.json())
    expect(body).toMatchObject({ version: "workerd-test" })

    // alarm() runs cleanly as a no-op when no workspaces are pending suspension.
    yield* Effect.promise(() => handler.alarm())
  }),
)

it.live("answers 503 for filesystem and pty routes on a bare workerd location", () =>
  Effect.gen(function* () {
    const handler = yield* ServerWorkerd.create({
      storage: makeDurableObjectStorage(),
      password: "secret",
      app: { version: "workerd-test" },
      config: { content: "{}" },
    })
    const authorization = `Basic ${btoa("opencode:secret")}`
    const request = (method: string, path: string, body?: string, contentType = "application/json") =>
      Effect.promise(() =>
        handler(
          new Request(`http://opencode.local${path}`, {
            method,
            headers: { authorization, ...(body === undefined ? {} : { "content-type": contentType }) },
            body,
          }),
        ),
      )
    const expectUnavailable = (service: string, method: string, path: string, body?: string, contentType?: string) =>
      Effect.gen(function* () {
        const response = yield* request(method, path, body, contentType)
        expect(response.status).toBe(503)
        expect(yield* Effect.promise(() => response.json())).toMatchObject({
          _tag: "ServiceUnavailableError",
          service,
        })
      })

    yield* expectUnavailable("filesystem", "GET", "/api/fs/list?location[directory]=/")
    yield* expectUnavailable("filesystem", "GET", "/api/fs/read/a.txt?location[directory]=/")
    yield* expectUnavailable("filesystem", "GET", "/api/fs/find?location[directory]=/&query=a")
    yield* expectUnavailable(
      "filesystem",
      "POST",
      "/api/experimental/fs/write?location[directory]=/&path=/out.txt",
      "unavailable",
      "application/octet-stream",
    )
    yield* expectUnavailable("pty", "POST", "/api/pty?location[directory]=/", "{}")
  }),
)

it.effect("serves the bundled models.dev snapshot unless fetching is turned back on", () =>
  Effect.sync(() => {
    const storage = makeDurableObjectStorage()
    expect(ServerWorkerd.serverOptions({ storage }).models).toEqual({ fetch: false })
    expect(ServerWorkerd.serverOptions({ storage, models: { fetch: true } }).models).toEqual({ fetch: true })
  }),
)

it.effect("fails Npm.add with a clear workerd error instead of running the installer", () =>
  Effect.gen(function* () {
    const npm = yield* Npm.Service
    const error = yield* npm.add("some-package").pipe(Effect.flip)
    expect(error).toBeInstanceOf(Npm.InstallFailedError)
    expect(String(error.cause)).toContain("Npm.add is not supported in this runtime")
  }).pipe(
    Effect.provide(AppNodeBuilder.build(Npm.node, ServerWorkerd.replacements({ storage: makeDurableObjectStorage() }))),
  ),
)

it.effect("marks the workerd environment non-local and omits rg", () =>
  Effect.gen(function* () {
    const environment = yield* Environment.Service
    expect(environment.id).toBe(Environment.localID)
    expect(environment.local).toBe(false)
    expect(environment.rg).toBeUndefined()
  }).pipe(
    Effect.provide(
      AppNodeBuilder.build(Environment.node, [
        ...ServerWorkerd.replacements({ storage: makeDurableObjectStorage() }),
        Location.node.replace(
          Layer.succeed(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make("/") }))),
        ),
      ]),
    ),
  ),
)

it.effect("persists machine Identity in Durable Object KV storage without filesystem access", () =>
  Effect.gen(function* () {
    const storage = makeDurableObjectStorage()
    const layer = AppNodeBuilder.build(Identity.node, ServerWorkerd.replacements({ storage }))
    const first = yield* Effect.flatMap(Identity.Service, (id) => id.publicKey()).pipe(Effect.provide(layer))
    expect(first.length).toBe(32)

    const restarted = AppNodeBuilder.build(Identity.node, ServerWorkerd.replacements({ storage }))
    const second = yield* Effect.flatMap(Identity.Service, (id) => id.publicKey()).pipe(Effect.provide(restarted))
    expect(second).toEqual(first)
  }),
)

it.effect("closes workerd workspace connections immediately and suspends idle workspaces via DO storage alarm", () =>
  Effect.gen(function* () {
    const storage = makeDurableObjectStorage()
    const suspended: Workspace.ID[] = []
    const memory = makeMemoryDriver()
    const fakeDriver = WorkspaceDriver.make({
      create: (input) => Effect.succeed({ binding: { workspaceID: input.workspaceID } }),
      connect: () => Effect.succeed(memory),
      suspendForIdle: (input) => Effect.sync(() => void suspended.push(input.workspaceID)),
      destroy: () => Effect.void,
    })
    const layer = AppNodeBuilder.build(Workspace.node, [
      ...ServerWorkerd.replacements({ storage }),
      WorkspaceDriver.node.replace(WorkspaceDriver.registryNode({ fake: fakeDriver })),
    ])

    const workspaceID = yield* Workspace.Service.use((workspace) =>
      Effect.gen(function* () {
        const id = yield* workspace.attach({ provider: "fake", binding: { host: "sandbox" } })
        yield* makeFiles(yield* workspace.connect(id)).mkdir("/workerd-workspace")
        expect(yield* workspace.connected(id)).toBe(false)
        return id
      }),
    ).pipe(Effect.provide(layer))

    expect(yield* Effect.promise(() => storage.getAlarm())).toBe(20 * 60 * 1000)

    // After eviction, a fresh instance's suspendIdle (driven by DO alarm()) suspends the workspace.
    yield* TestClock.adjust("20 minutes")
    const result = yield* Workspace.Service.use((workspace) => workspace.suspendIdle()).pipe(Effect.provide(layer))
    expect(result).toEqual([workspaceID])
    expect(suspended).toEqual([workspaceID])
    // Once no pending idle deadlines remain, the DO alarm is cleared via deleteAlarm().
    expect(yield* Effect.promise(() => storage.getAlarm())).toBeNull()
  }),
)

it.effect("shares the workerd alarm between automation runs and workspace suspension", () =>
  Effect.gen(function* () {
    const storage = makeDurableObjectStorage()
    const suspended: Workspace.ID[] = []
    const memory = makeMemoryDriver()
    const driver = WorkspaceDriver.make({
      create: () => Effect.succeed({ binding: {} }),
      connect: () => Effect.succeed(memory),
      suspendForIdle: ({ workspaceID }) => Effect.sync(() => void suspended.push(workspaceID)),
      destroy: () => Effect.void,
    })
    const config = { content: JSON.stringify({ permissions: [{ action: "*", resource: "*", effect: "allow" }] }) }
    const context = yield* ServerFetch.build(
      ServerWorkerd.routes({ storage, config }, [
        WorkspaceDriver.node.replace(WorkspaceDriver.registryNode({ fake: driver })),
      ]),
    )
    const handler = yield* ServerWorkerd.serve(context, {})
    const workspace = Context.get(context, Workspace.Service)
    const automations = Context.get(context, Automation.Service)
    const sessions = Context.get(context, Session.Service)

    const workspaceID = yield* workspace.attach({ provider: "fake", binding: {} })
    yield* makeFiles(yield* workspace.connect(workspaceID)).mkdir("/workerd-workspace")
    const session = yield* sessions.create({ location: { directory: AbsolutePath.make("/workspace") } })
    const create = (at: string) =>
      automations.create({
        sessionID: session.id,
        name: at,
        trigger: { type: "at", at },
        action: { type: "code", code: "return {}" },
      })
    const first = yield* create("in 5 minutes")
    yield* create("in 25 minutes")
    expect(yield* Effect.promise(() => storage.getAlarm())).toBe(5 * 60_000)

    yield* automations.pause(first.id)
    expect(yield* Effect.promise(() => storage.getAlarm())).toBe(20 * 60_000)

    const sleeps = yield* trackSleeps
    yield* automations.run.pipe(
      Effect.provideService(Clock.Clock, sleeps.clock),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* TestClock.adjust("1 millis")
    expect(sleeps.pending()).toBe(0)

    yield* TestClock.adjust("20 minutes")
    yield* Effect.promise(() => handler.alarm())
    expect(suspended).toEqual([workspaceID])
    expect(yield* Effect.promise(() => storage.getAlarm())).toBe(25 * 60_000)
  }),
)

it.effect(
  "routes workerd FileSystem and search through an attached remote workspace and fails cleanly on bare locations",
  () =>
    Effect.gen(function* () {
      const storage = makeDurableObjectStorage()
      const memory = makeMemoryDriver()
      const workspaceID = Workspace.ID.make("wrk_workerd_fs")
      const fakeRgSpawner = ChildProcessSpawner.make(() =>
        Effect.succeed(
          ChildProcessSpawner.makeHandle({
            pid: ChildProcessSpawner.ProcessId(1),
            exitCode: Effect.succeed(ChildProcessSpawner.ExitCode(0)),
            isRunning: Effect.succeed(false),
            kill: () => Effect.void,
            stdin: Sink.drain,
            stdout: Stream.make(new TextEncoder().encode("src/app.ts\n")),
            stderr: Stream.empty,
            all: Stream.make(new TextEncoder().encode("src/app.ts\n")),
            getInputFd: () => Sink.drain,
            getOutputFd: () => Stream.empty,
            unref: Effect.succeed(Effect.void),
          }),
        ),
      )
      const fakeDriver = WorkspaceDriver.make({
        create: (input) => Effect.succeed({ binding: { workspaceID: input.workspaceID } }),
        connect: () => Effect.succeed({ spawner: fakeRgSpawner, overrides: memory.overrides }),
        suspendForIdle: () => Effect.void,
        destroy: () => Effect.void,
      })

      const workspaceLayer = AppNodeBuilder.build(FileSystem.node, [
        ...ServerWorkerd.replacements({ storage }),
        WorkspaceDriver.node.replace(WorkspaceDriver.registryNode({ fake: fakeDriver })),
        Location.node.replace(
          Layer.succeed(
            Location.Service,
            Location.Service.of(location({ directory: AbsolutePath.make("/workspace"), workspaceID })),
          ),
        ),
      ])

      const setupLayer = AppNodeBuilder.build(Workspace.node, [
        ...ServerWorkerd.replacements({ storage }),
        WorkspaceDriver.node.replace(WorkspaceDriver.registryNode({ fake: fakeDriver })),
      ])
      yield* Workspace.Service.use((ws) =>
        ws.attach({ id: workspaceID, provider: "fake", binding: { host: "sandbox" } }),
      ).pipe(Effect.provide(setupLayer))

      yield* FileSystem.Service.use((fs) =>
        Effect.gen(function* () {
          yield* fs.write({ path: "src/app.ts", data: new TextEncoder().encode("export const ok = true") })
          const read = yield* fs.read({ path: RelativePath.make("src/app.ts") })
          expect(new TextDecoder().decode(yield* Stream.mkUint8Array(read.stream()))).toBe("export const ok = true")
          const entries = yield* fs.list()
          expect(entries.map((entry) => ({ path: entry.path, type: entry.type }))).toEqual([
            { path: RelativePath.make("src/"), type: "directory" },
          ])
          const found = yield* fs.find({ query: "app" })
          expect(found.map((entry) => ({ path: entry.path, type: entry.type }))).toEqual([
            { path: RelativePath.make("src/app.ts"), type: "file" },
          ])
        }),
      ).pipe(Effect.provide(workspaceLayer))

      // Bare workerd location (no workspace) reports a typed unavailable error without touching node:fs
      // across read, list, write, and find.
      const bareLayer = AppNodeBuilder.build(FileSystem.node, [
        ...ServerWorkerd.replacements({ storage }),
        Location.node.replace(
          Layer.succeed(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make("/") }))),
        ),
      ])
      const expectUnavailable = (effect: Effect.Effect<unknown, unknown, FileSystem.Service>) =>
        effect.pipe(
          Effect.provide(bareLayer),
          Effect.flip,
          Effect.map((error) => {
            expect(error).toMatchObject({
              _tag: "FileSystem.UnavailableError",
              message: expect.stringContaining("no execution plane"),
            })
          }),
        )

      yield* expectUnavailable(FileSystem.Service.use((fs) => fs.list()))
      yield* expectUnavailable(FileSystem.Service.use((fs) => fs.read({ path: RelativePath.make("a.txt") })))
      yield* expectUnavailable(FileSystem.Service.use((fs) => fs.write({ path: "a.txt", data: new Uint8Array([1]) })))
      yield* expectUnavailable(FileSystem.Service.use((fs) => fs.find({ query: "a" })))
    }),
)

it.effect("degrades Snapshot, Vcs, and Worktree cleanly on workerd through Environment gating", () =>
  Effect.gen(function* () {
    const storage = makeDurableObjectStorage()
    const layer = AppNodeBuilder.build(LayerNode.group([Database.node, Snapshot.node, Vcs.node, Worktree.node]), [
      ...ServerWorkerd.replacements({ storage }),
      Location.node.replace(
        Layer.succeed(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make("/") }))),
      ),
    ])

    yield* Effect.gen(function* () {
      const snapshot = yield* Snapshot.Service
      const tree = Snapshot.ID.make("0".repeat(40))
      expect(yield* snapshot.capture()).toBeUndefined()
      expect(yield* snapshot.files({ from: tree, to: tree })).toEqual([])
      expect(yield* snapshot.diff({ from: tree, to: tree })).toEqual([])
      yield* snapshot.restore({ files: new Map([[RelativePath.make("a.txt"), tree]]) })

      const vcs = yield* Vcs.Service
      expect(yield* vcs.info()).toEqual({ branch: {} })
      expect(yield* vcs.base()).toBeNull()
      expect(yield* vcs.branches()).toEqual([])
      expect(yield* vcs.status()).toEqual([])
      expect(yield* vcs.diff("working")).toEqual([])
      expect(yield* vcs.initialize("git").pipe(Effect.flip)).toMatchObject({ kind: "unsupported" })

      const db = (yield* Database.Service).db
      const projectID = Project.ID.make("workerd-project")
      yield* db
        .insert(ProjectTable)
        .values({ id: projectID, worktree: AbsolutePath.make("/"), sandboxes: [], time_created: 1, time_updated: 1 })
        .run()
        .pipe(Effect.orDie)

      const worktrees = yield* Worktree.Service
      expect(yield* worktrees.list({ projectID })).toEqual([])
      expect(yield* worktrees.create({ projectID }).pipe(Effect.flip)).toBeInstanceOf(Worktree.OperationError)
    }).pipe(Effect.provide(layer))
  }),
)

it.effect("gates Pty on EnvironmentHost in ServerWorkerd.replacements", () =>
  Effect.gen(function* () {
    const pty = yield* Pty.Service
    const id = Pty.ID.make("pty_workerd")
    expect(yield* pty.list()).toEqual([])
    expect(yield* pty.get(id).pipe(Effect.flip)).toEqual(new Pty.NotFoundError({ ptyID: id }))
    expect(yield* pty.create({}).pipe(Effect.flip)).toMatchObject({
      _tag: "Pty.UnavailableError",
      message: "PTY sessions are not available in this runtime",
    })
  }).pipe(
    Effect.provide(
      AppNodeBuilder.build(Pty.node, [
        ...ServerWorkerd.replacements({ storage: makeDurableObjectStorage() }),
        Location.node.replace(
          Layer.succeed(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make("/") }))),
        ),
      ]),
    ),
  ),
)

it.effect("replaces Image.Service when ServerWorkerd options.image is supplied", () =>
  Effect.gen(function* () {
    const input = new Uint8Array([1, 2, 3, 4])
    const resized = new Uint8Array([9, 8])
    const seen: ServerWorkerd.ImageResizerInput[] = []
    const storage = makeDurableObjectStorage()
    const layer = AppNodeBuilder.build(
      Image.node,
      ServerWorkerd.replacements({
        storage,
        image: async (request) => {
          seen.push(request)
          return { bytes: resized, mime: "image/jpeg" }
        },
      }),
    )

    const result = yield* Image.Service.use((image) =>
      Effect.gen(function* () {
        yield* image.transform((editor) => editor.configure({ maxWidth: 1_024 }))
        return yield* image.normalize("photo.png", {
          uri: "file:///photo.png",
          content: bytesToBase64(input),
          encoding: "base64",
          mime: "image/png",
        })
      }),
    ).pipe(Effect.provide(layer))

    expect(seen).toHaveLength(1)
    expect(seen[0]?.bytes).toEqual(input)
    expect(seen[0]?.mime).toBe("image/png")
    expect(seen[0]?.limits.maxWidth).toBe(1_024)
    expect(result.mime).toBe("image/jpeg")
    expect(result.content).toBe(bytesToBase64(resized))

    // Omitting options.image leaves Image.node untouched.
    const withoutImage = ServerWorkerd.replacements({ storage })
    expect(withoutImage.length).toBe(
      ServerWorkerd.replacements({ storage, image: ({ bytes, mime }) => ({ bytes, mime }) }).length - 1,
    )
  }),
)

it.effect("leaves zero pending idle timers after booting ServerWorkerd", () =>
  Effect.gen(function* () {
    const sleeps = yield* trackSleeps
    yield* Effect.gen(function* () {
      const handler = yield* ServerWorkerd.create({
        storage: makeDurableObjectStorage(),
        password: "secret",
        app: { version: "workerd-test" },
        config: { content: "{}" },
      })
      const response = yield* Effect.promise(() =>
        handler(
          new Request("http://opencode.local/api/info", {
            headers: { authorization: `Basic ${btoa("opencode:secret")}` },
          }),
        ),
      )
      expect(response.status).toBe(200)
      yield* Effect.yieldNow
      expect(sleeps.pending()).toBe(0)
      expect(sleeps.total()).toBe(0)

      yield* TestClock.adjust("24 hours")
      expect(sleeps.pending()).toBe(0)
      expect(sleeps.total()).toBe(0)
    }).pipe(Effect.provideService(Clock.Clock, sleeps.clock))
  }),
)

it.effect("skips the 24-hour PluginUpdate interval loop when Npm is unsupported", () =>
  Effect.gen(function* () {
    const sleeps = yield* trackSleeps
    const layer = AppNodeBuilder.build(
      PluginUpdate.node,
      ServerWorkerd.replacements({ storage: makeDurableObjectStorage() }),
    )
    yield* Effect.gen(function* () {
      const updates = yield* PluginUpdate.Service
      expect(yield* updates.check("some-plugin")).toBe(false)
      yield* Effect.yieldNow
      expect(sleeps.pending()).toBe(0)
      yield* TestClock.adjust(PluginUpdate.interval)
      expect(sleeps.pending()).toBe(0)
      expect(sleeps.total()).toBe(0)
    }).pipe(Effect.provide(layer), Effect.provideService(Clock.Clock, sleeps.clock))
  }),
)

it.effect(
  "waking ServerWorkerd with a hibernated machine socket skips configLocation and leaves zero pending timers",
  () =>
    Effect.gen(function* () {
      const storage = makeDurableObjectStorage()
      const seedLayer = AppNodeBuilder.build(
        LayerNode.group([Database.node, Machines.node, Identity.node]),
        ServerWorkerd.replacements({ storage }),
      )
      const id = yield* Machines.Service.use((machines) =>
        Effect.gen(function* () {
          const id = yield* machines.add("gpu")
          const invite = yield* machines.invite(id, { reach: [] })
          const decoded = Option.getOrThrow(Join.decode(invite))
          yield* machines.join({ secret: decoded.secret, key: new Uint8Array(32).fill(7) })
          return id
        }),
      ).pipe(Effect.provide(seedLayer))

      const transport = Result.getOrThrow(
        Result.flatMap(
          Noise.restoreTransport({
            send: { key: new Uint8Array(32).fill(1), nonce: 4n },
            receive: { key: new Uint8Array(32).fill(2), nonce: 4n },
          }),
          (restored) => restored.snapshot(),
        ),
      )
      const attachment = {
        v: 1,
        ...Schema.encodeSync(Link.Resumable)({
          machine: id,
          hello: {
            type: "hello",
            protocol: 3,
            os: "linux",
            arch: "x64",
            home: "/home/worker",
            instance: Machine.Instance.make("wake-1"),
            processes: [],
          },
          transport,
        }),
      }
      const makeSocket = () => {
        const closed = Deferred.makeUnsafe<number>()
        const held = { attachment: structuredClone(attachment) as unknown }
        const socket: WorkerdMachineLink.HibernatableSocket = {
          readyState: 1,
          send: () => {},
          close: (code) => {
            Deferred.doneUnsafe(closed, Effect.succeed(code))
          },
          serializeAttachment: (value) => {
            held.attachment = structuredClone(value)
          },
          deserializeAttachment: () => structuredClone(held.attachment),
        }
        return { socket, closed: Deferred.await(closed) }
      }

      const noIroh = { offline: false, load: async () => undefined, watch: () => {} }
      const sleeps = yield* trackSleeps
      const onSocket = makeSocket()
      const onState: WorkerdMachineLink.State = {
        acceptWebSocket: () => {},
        getWebSockets: () => [onSocket.socket],
      }

      // Wake with machines enabled: machine resumes online without booting configLocation or arming any timers.
      yield* Effect.gen(function* () {
        const options: ServerWorkerd.Options = {
          storage,
          state: onState,
          app: { version: "workerd-test" },
          config: { content: JSON.stringify({ experimental: { machines: true } }) },
        }
        const context = yield* ServerFetch.build(ServerWorkerd.routes(options))
        yield* ServerWorkerd.serve(context, options)
        yield* Effect.yieldNow

        const machines = Context.get(context, Machines.Service)
        const locations = Context.get(context, LocationServiceMap.Service)
        expect(yield* machines.list()).toEqual([
          { id, status: expect.objectContaining({ type: "online", os: "linux" }) },
        ])
        expect(yield* locations.keys).toEqual([])
        expect(sleeps.pending()).toBe(0)
        expect(sleeps.total()).toBe(0)

        yield* TestClock.adjust("24 hours")
        expect(sleeps.pending()).toBe(0)
        expect(sleeps.total()).toBe(0)
      }).pipe(Effect.provideService(Clock.Clock, sleeps.clock), Effect.provideService(Iroh.Testing, noIroh))

      // Wake with machines disabled: closes the hibernated socket with 1008 while still booting zero Locations/timers.
      const offSleeps = yield* trackSleeps
      const offSocket = makeSocket()
      const offState: WorkerdMachineLink.State = {
        acceptWebSocket: () => {},
        getWebSockets: () => [offSocket.socket],
      }
      yield* Effect.gen(function* () {
        const options: ServerWorkerd.Options = {
          storage,
          state: offState,
          app: { version: "workerd-test" },
          config: { content: JSON.stringify({ experimental: { machines: false } }) },
        }
        const context = yield* ServerFetch.build(ServerWorkerd.routes(options))
        yield* ServerWorkerd.serve(context, options)
        expect(yield* offSocket.closed).toBe(1008)

        const machines = Context.get(context, Machines.Service)
        const locations = Context.get(context, LocationServiceMap.Service)
        expect(yield* machines.list()).toEqual([{ id, status: { type: "offline" } }])
        expect(yield* locations.keys).toEqual([])
        expect(offSleeps.pending()).toBe(0)
        expect(offSleeps.total()).toBe(0)
      }).pipe(Effect.provideService(Clock.Clock, offSleeps.clock), Effect.provideService(Iroh.Testing, noIroh))

      // Wake with {env:...} substitution in inline config: evaluated at layer build time, not route construction time.
      const envKey = "OPENCODE_WORKERD_MACHINES_TEST"
      const withEnv = (value: string) =>
        Effect.acquireRelease(
          Effect.sync(() => {
            const previous = process.env[envKey]
            process.env[envKey] = value
            return previous
          }),
          (previous) =>
            Effect.sync(() => {
              if (previous === undefined) delete process.env[envKey]
              else process.env[envKey] = previous
            }),
        )

      const envOnSleeps = yield* trackSleeps
      const envOnSocket = makeSocket()
      const envOnOptions: ServerWorkerd.Options = {
        storage,
        state: {
          acceptWebSocket: () => {},
          getWebSockets: () => [envOnSocket.socket],
        },
        app: { version: "workerd-test" },
        config: { content: `{ "experimental": { "machines": {env:${envKey}} } }` },
      }
      // Build routes before setting process.env to prove MachinesFlag.inline evaluates inside Layer.effect.
      const envOnRoutes = ServerWorkerd.routes(envOnOptions)
      yield* Effect.gen(function* () {
        yield* withEnv("true")
        const context = yield* ServerFetch.build(envOnRoutes)
        yield* ServerWorkerd.serve(context, envOnOptions)
        yield* Effect.yieldNow

        const machines = Context.get(context, Machines.Service)
        const locations = Context.get(context, LocationServiceMap.Service)
        expect(yield* machines.list()).toEqual([
          { id, status: expect.objectContaining({ type: "online", os: "linux" }) },
        ])
        expect(yield* locations.keys).toEqual([])
        expect(envOnSleeps.pending()).toBe(0)
        expect(envOnSleeps.total()).toBe(0)
      }).pipe(
        Effect.scoped,
        Effect.provideService(Clock.Clock, envOnSleeps.clock),
        Effect.provideService(Iroh.Testing, noIroh),
      )

      const envOffSleeps = yield* trackSleeps
      const envOffSocket = makeSocket()
      const envOffOptions: ServerWorkerd.Options = {
        storage,
        state: {
          acceptWebSocket: () => {},
          getWebSockets: () => [envOffSocket.socket],
        },
        app: { version: "workerd-test" },
        config: { content: `{ "experimental": { "machines": {env:${envKey}} } }` },
      }
      const envOffRoutes = ServerWorkerd.routes(envOffOptions)
      yield* Effect.gen(function* () {
        yield* withEnv("false")
        const context = yield* ServerFetch.build(envOffRoutes)
        yield* ServerWorkerd.serve(context, envOffOptions)
        expect(yield* envOffSocket.closed).toBe(1008)

        const machines = Context.get(context, Machines.Service)
        const locations = Context.get(context, LocationServiceMap.Service)
        expect(yield* machines.list()).toEqual([{ id, status: { type: "offline" } }])
        expect(yield* locations.keys).toEqual([])
        expect(envOffSleeps.pending()).toBe(0)
        expect(envOffSleeps.total()).toBe(0)
      }).pipe(
        Effect.scoped,
        Effect.provideService(Clock.Clock, envOffSleeps.clock),
        Effect.provideService(Iroh.Testing, noIroh),
      )
    }),
)
