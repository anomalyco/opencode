import fs from "node:fs/promises"
import path from "node:path"
import { $ } from "bun"
import { expect, test } from "bun:test"
import { SdkPlugins } from "@opencode/core/plugin/sdk"
import { Plugin } from "@opencode/plugin/effect"
import { Context, Deferred, Effect, Scope } from "effect"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { serveRoutes } from "./fixture/routes"
import { startServer } from "./fixture/server"
import { OpenCode } from "@opencode/client"
import { initRepo } from "../../core/test/fixture/git"

const live = <A, E>(name: string, body: () => Effect.Effect<A, E, Scope.Scope>, timeout?: number) =>
  test.concurrent(name, () => Effect.runPromise(Effect.scoped(body())), timeout)

const makeClient = (handler: (request: Request) => Promise<Response>, headers?: Record<string, string>) =>
  OpenCode.make({
    baseUrl: "http://opencode.local",
    ...(headers === undefined ? {} : { headers }),
    fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)), {
      preconnect: fetch.preconnect,
    }),
  })

live("list and refresh read saved inventory even when its checkout is missing, without booting a location", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-worktree-list-")))
    const directory = path.join(tmp.path, "repo")
    yield* Effect.promise(async () => {
      await fs.mkdir(directory)
      await initRepo(directory)
    })
    const server = yield* startServer(path.join(tmp.path, "config"))
    const api = OpenCode.make({ baseUrl: server.base, headers: server.headers })
    yield* Effect.promise(async () => {
      const session = await api.session.create({ location: { directory } })
      const loaded = await api.debug.location.list()
      await fs.rm(directory, { recursive: true })
      expect(await api.worktree.list({ projectID: session.projectID })).toEqual([{ directory }])
      await expect(api.worktree.create({ projectID: session.projectID })).rejects.toMatchObject({
        _tag: "WorktreeError",
        name: "WorktreeError",
        data: { message: `Worktree directory unavailable: ${directory}` },
      })
      await api.worktree.refresh({ projectID: session.projectID })
      expect(await api.worktree.list({ projectID: session.projectID })).toEqual([])
      expect(await api.debug.location.list()).toEqual(loaded)
      const missing = await fetch(`${server.base}/api/worktree?projectID=unknown`, { headers: server.headers })
      expect(missing.status).toBe(404)
      const legacy = await fetch(`${server.base}/api/worktree?location[directory]=${directory}`, {
        headers: server.headers,
      })
      expect(legacy.status).toBe(400)
    })
  }),
)

live("refresh discovers both clones while list alone never discovers external worktrees", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-worktree-clones-")))
    const first = path.join(tmp.path, "first")
    const second = path.join(tmp.path, "second")
    const a = path.join(tmp.path, "a")
    const b = path.join(tmp.path, "b")
    yield* Effect.promise(async () => {
      await fs.mkdir(first)
      await initRepo(first)
      await $`git remote add origin https://github.com/example/clones.git`.cwd(first).quiet()
      await $`git clone --no-hardlinks ${first} ${second}`.quiet()
      await $`git remote set-url origin https://github.com/example/clones.git`.cwd(second).quiet()
    })
    const server = yield* startServer(path.join(tmp.path, "config"))
    const api = OpenCode.make({ baseUrl: server.base, headers: server.headers })
    yield* Effect.promise(async () => {
      const session = await api.session.create({ location: { directory: first } })
      const other = await api.session.create({ location: { directory: second } })
      const projectID = session.projectID
      expect(other.projectID).toBe(projectID)
      await $`git worktree add --detach ${a} HEAD`.cwd(first).quiet()
      await $`git worktree add --detach ${b} HEAD`.cwd(second).quiet()
      expect(await api.worktree.list({ projectID })).toHaveLength(2)
      await api.worktree.refresh({ projectID })
      expect(await api.worktree.list({ projectID })).toEqual(
        expect.arrayContaining([
          { directory: first },
          { directory: second },
          { directory: a, strategy: "git" },
          { directory: b, strategy: "git" },
        ]),
      )
      await fs.rm(second, { recursive: true })
      await $`git worktree remove ${a}`.cwd(first).quiet()
      await api.worktree.refresh({ projectID })
      const rows = await api.worktree.list({ projectID })
      expect(rows).not.toContainEqual({ directory: a, strategy: "git" })
      expect(rows).not.toContainEqual({ directory: second })
      expect(rows).toContainEqual({ directory: b, strategy: "git" })
    })
  }),
)

live("remove loads canonical strategies and enforces project ownership", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-worktree-remove-")))
    const directory = path.join(tmp.path, "repo")
    const other = path.join(tmp.path, "other")
    const linked = path.join(tmp.path, "linked")
    yield* Effect.promise(async () => {
      await fs.mkdir(directory)
      await fs.mkdir(other)
      await initRepo(directory)
      await initRepo(other)
      await $`git remote add origin https://github.com/example/remove.git`.cwd(directory).quiet()
      await $`git remote add origin https://github.com/example/other.git`.cwd(other).quiet()
      await $`git worktree add --detach ${linked} HEAD`.cwd(directory).quiet()
    })
    const server = yield* startServer(path.join(tmp.path, "config"))
    const api = OpenCode.make({ baseUrl: server.base, headers: server.headers })
    yield* Effect.promise(async () => {
      const session = await api.session.create({ location: { directory: linked } })
      const foreign = await api.session.create({ location: { directory: other } })
      await expect(
        api.worktree.remove({ projectID: foreign.projectID, directory: linked, force: true }),
      ).rejects.toMatchObject({ _tag: "WorktreeError", name: "WorktreeError" })
      expect(await fs.stat(linked).then((stat) => stat.isDirectory())).toBe(true)
      await api.worktree.remove({ projectID: session.projectID, directory: linked, force: false })
      expect(await api.debug.location.list()).toContainEqual({ directory })
      expect(await api.worktree.list({ projectID: session.projectID })).toEqual([{ directory }])
    })
  }),
)

live(
  "uses project configuration independently of default location headers",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-worktree-default-location-")))
      const project = path.join(tmp.path, "project")
      const config = path.join(tmp.path, "config")
      const destination = path.join(tmp.path, "copies")
      yield* Effect.promise(async () => {
        await fs.mkdir(project)
        await initRepo(project)
        await fs.mkdir(config)
        await Bun.write(path.join(config, "opencode.json"), JSON.stringify({ worktree: { directory: destination } }))
      })
      const server = yield* serveRoutes({
        database: { path: ":memory:" },
        config: { directory: config },
        fs: { filewatcher: false },
        models: { fetch: false },
      })
      yield* server.pluginsLoaded(project)
      const api = makeClient(server.handler, {
        "x-opencode-directory": encodeURIComponent("/unrelated-missing-directory"),
      })
      yield* Effect.promise(async () => {
        const session = await api.session.create({ location: { directory: project } })
        const projectID = session.projectID
        const created = await api.worktree.create({ projectID })
        expect(path.dirname(created.directory)).toBe(destination)
        await api.worktree.refresh({ projectID })
        expect(await api.worktree.list({ projectID })).toContainEqual({
          directory: created.directory,
          strategy: "git",
        })
        await api.worktree.remove({ projectID, directory: created.directory, force: false })
        expect(await api.worktree.list({ projectID })).toEqual([{ directory: project }])
      })
    }),
  30_000,
)

live(
  "uses canonical plugins for shared clones and recorded strategy removal",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-worktree-plugins-")))
      const first = path.join(tmp.path, "first")
      const second = path.join(tmp.path, "second")
      const nested = path.join(first, "nested")
      const config = path.join(tmp.path, "config")
      const destination = path.join(tmp.path, "worktrees")
      yield* Effect.promise(async () => {
        await fs.mkdir(first)
        await initRepo(first)
        await $`git remote add origin git@github.com:example/worktree-fixture.git`.cwd(first).quiet()
        await $`git clone --no-hardlinks ${first} ${second}`.quiet()
        await $`git remote set-url origin https://github.com/example/worktree-fixture.git`.cwd(second).quiet()
        await fs.mkdir(nested)
        await fs.mkdir(config)
        await Bun.write(path.join(config, "opencode.json"), JSON.stringify({ worktree: { directory: destination } }))
        await Bun.write(
          path.join(first, "opencode.json"),
          JSON.stringify({
            plugins: [
              { package: path.join(import.meta.dir, "fixture/worktree-plugin"), options: { strategy: "test-copy" } },
            ],
          }),
        )
      })
      const server = yield* serveRoutes({
        database: { path: ":memory:" },
        config: { directory: config },
        fs: { filewatcher: false },
        models: { fetch: false },
      })
      const api = makeClient(server.handler)
      const session = yield* Effect.promise(async () => {
        const a = await api.session.create({ location: { directory: nested } })
        const b = await api.session.create({ location: { directory: second } })
        expect(a.projectID).toBe(b.projectID)
        return { projectID: a.projectID, otherProjectID: b.projectID }
      })
      yield* server.pluginsLoaded(first)
      const created = yield* Effect.promise(async () => {
        const custom = await api.worktree.create({ projectID: session.projectID, name: "custom" })
        const builtin = await api.worktree.create({ projectID: session.projectID, from: second, name: "other-clone" })
        expect(custom.directory).toBe(path.join(destination, "custom"))
        expect(builtin.directory).toBe(path.join(destination, "other-clone"))
        const otherRows = await api.worktree.list({ projectID: session.otherProjectID })
        expect(otherRows).toContainEqual({ directory: custom.directory, strategy: "test-copy" })
        const rows = await api.worktree.list({ projectID: session.projectID })
        expect(rows).toContainEqual({
          directory: custom.directory,
          strategy: "test-copy",
        })
        expect(rows).toContainEqual({ directory: builtin.directory, strategy: "test-copy" })

        await Bun.write(path.join(custom.directory, "dirty.txt"), "keep me")
        await api.debug.location.evict({ location: { directory: first } })
        return { custom, builtin, rows }
      })
      yield* server.pluginsLoaded(first)
      yield* Effect.promise(async () => {
        const remove = new URL("/api/worktree", "http://opencode.local")
        const failure = await server.fetch(remove, {
          method: "DELETE",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ projectID: session.projectID, directory: created.custom.directory, force: false }),
        })
        expect(failure.status).toBe(400)
        expect(await failure.json()).toMatchObject({
          _tag: "WorktreeError",
          name: "WorktreeError",
          data: { forceRequired: true },
        })
        expect(await Bun.file(path.join(created.custom.directory, "dirty.txt")).text()).toBe("keep me")
        expect(await api.worktree.list({ projectID: session.projectID })).toEqual(created.rows)
        expect(await api.debug.location.list()).toContainEqual({ directory: first })

        await api.worktree.remove({
          projectID: session.projectID,
          directory: created.custom.directory,
          force: true,
        })
        await api.worktree.remove({
          projectID: session.projectID,
          directory: created.builtin.directory,
          force: false,
        })
        expect((await api.worktree.list({ projectID: session.projectID })).filter((row) => row.strategy)).toEqual([])
      })
    }),
  30_000,
)

live(
  "canonical plugin setup can create using registrations made so far",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-worktree-delegate-")))
      const source = path.join(tmp.path, "source")
      const destination = path.join(tmp.path, "copies")
      yield* Effect.promise(async () => {
        for (const directory of [source]) {
          await fs.mkdir(directory)
          await initRepo(directory)
          await $`git remote add origin git@github.com:example/delegate-fixture.git`.cwd(directory).quiet()
        }
        await Bun.write(
          path.join(source, "opencode.json"),
          JSON.stringify({
            worktree: { directory: destination },
            plugins: [
              { package: path.join(import.meta.dir, "fixture/worktree-plugin"), options: { strategy: "target-copy" } },
              { package: path.join(import.meta.dir, "fixture/worktree-delegate") },
            ],
          }),
        )
      })
      const server = yield* serveRoutes({
        database: { path: ":memory:" },
        config: { directory: path.join(tmp.path, "config") },
        fs: { filewatcher: false },
        models: { fetch: false },
      })
      const api = makeClient(server.handler)
      const session = yield* Effect.promise(() => api.session.create({ location: { directory: source } }))
      yield* server.pluginsLoaded(source)
      yield* Effect.promise(async () => {
        await api.worktree.refresh({ projectID: session.projectID })
        expect(await api.worktree.list({ projectID: session.projectID })).toContainEqual({
          directory: path.join(destination, "delegated"),
          strategy: "target-copy",
        })
      })
    }),
  30_000,
)

live(
  "refresh returns immediately without waiting for slow plugin activation on a cold location",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-worktree-async-")))
      const repo = path.join(tmp.path, "repo")
      yield* Effect.promise(async () => {
        await fs.mkdir(repo)
        await initRepo(repo)
      })
      const started = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const server = yield* serveRoutes({
        database: { path: ":memory:" },
        config: { directory: path.join(tmp.path, "config") },
        fs: { filewatcher: false },
        models: { fetch: false },
      })
      yield* Context.get(server.context, SdkPlugins.Service).register(
        Plugin.define({
          id: "slow-worktree-test",
          effect: () =>
            Effect.gen(function* () {
              yield* Deferred.succeed(started, undefined)
              yield* Deferred.await(release)
            }),
        }),
      )
      yield* Effect.addFinalizer(() => Deferred.succeed(release, undefined).pipe(Effect.asVoid))
      const api = makeClient(server.handler)
      const session = yield* Effect.promise(() => api.session.create({ location: { directory: repo } }))
      yield* Effect.promise(() => api.worktree.refresh({ projectID: session.projectID })).pipe(
        Effect.timeout("5 seconds"),
      )
      yield* Deferred.await(started).pipe(Effect.timeout("5 seconds"))
    }),
  15_000,
)
