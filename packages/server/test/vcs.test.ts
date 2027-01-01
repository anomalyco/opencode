import path from "node:path"
import { $ } from "bun"
import { describe, expect } from "bun:test"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { SdkPlugins } from "@opencode/core/plugin/sdk"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { AppProcess } from "@opencode/util/process"
import { Context, Effect, Layer, Schedule } from "effect"
import { initGit } from "../../core/test/fixture/git"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { startServer } from "./fixture/server"
import { serveRoutes } from "./fixture/routes"
import { ServerFetch } from "../src/fetch"

it.live(
  "initializes Git in a markerless project and refreshes its location",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-vcs-init-")))
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, "hello.txt"), "hello\n"))
      const server = yield* serveRoutes({
        database: { path: ":memory:" },
        config: { directory: path.join(tmp.path, "config") },
        fs: { filewatcher: false },
        models: { fetch: false },
      })
      yield* server.pluginsLoaded(tmp.path)
      const url = new URL("/api/vcs/init", "http://opencode.local")
      url.searchParams.set("location[directory]", tmp.path)
      const before = yield* Effect.promise(() =>
        server.fetch(new URL(`/api/location${url.search}`, "http://opencode.local")),
      )
      expect(before.status).toBe(200)
      const original = yield* Effect.promise(() => before.json())
      const initialized = yield* Effect.promise(() => server.fetch(url, { method: "POST" }))
      expect(initialized.status).toBe(204)
      expect(yield* Effect.promise(() => $`git -C ${tmp.path} rev-parse --is-inside-work-tree`.text())).toBe("true\n")
      url.pathname = "/api/location"
      const location = yield* Effect.promise(() => server.fetch(url))
      expect(location.status).toBe(200)
      const refreshed = yield* Effect.promise(() => location.json())
      expect(refreshed).toMatchObject({ project: { directory: tmp.path } })
      expect(refreshed.project.id).toBe(original.project.id)
      expect(refreshed.project.id).not.toBe("global")
      const projects = yield* Effect.promise(() => server.fetch(new URL("/api/project", "http://opencode.local")))
      expect(yield* Effect.promise(() => projects.json())).toContainEqual(
        expect.objectContaining({ id: refreshed.project.id, vcs: "git" }),
      )
      yield* server.pluginsLoaded(tmp.path)
      url.pathname = "/api/vcs"
      const vcs = yield* Effect.promise(() => server.fetch(url))
      expect(vcs.status).toBe(200)
      expect(yield* Effect.promise(() => vcs.json())).toMatchObject({ data: { provider: "git" } })
      url.pathname = "/api/vcs/diff"
      url.searchParams.set("mode", "working")
      const diff = yield* Effect.promise(() => server.fetch(url))
      expect(diff.status).toBe(200)
      expect(yield* Effect.promise(() => diff.json())).toMatchObject({
        data: expect.arrayContaining([expect.objectContaining({ file: "hello.txt" })]),
      })
      url.searchParams.delete("mode")
      url.pathname = "/api/vcs/init"
      const repeated = yield* Effect.promise(() => server.fetch(url, { method: "POST" }))
      expect(repeated.status).toBe(409)
    }),
  15_000,
)

it.live(
  "does not create a project directory while initializing Git",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-vcs-missing-")))
      const server = yield* startServer(path.join(tmp.path, "config"))
      const directory = path.join(tmp.path, "absent")
      const url = new URL("/api/vcs/init", server.base)
      url.searchParams.set("location[directory]", directory)
      const response = yield* Effect.promise(() => fetch(url, { method: "POST", headers: server.headers }))
      expect(response.status).not.toBe(204)
      expect(yield* Effect.promise(() => Bun.file(path.join(directory, ".git", "HEAD")).exists())).toBe(false)
    }),
  15_000,
)

it.live(
  "accepts an explicit Git provider and rejects unknown providers without initializing",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-vcs-provider-")))
      const server = yield* serveRoutes({
        database: { path: ":memory:" },
        config: { directory: path.join(tmp.path, "config") },
        fs: { filewatcher: false },
        models: { fetch: false },
      })
      yield* server.pluginsLoaded(tmp.path)
      const url = new URL("/api/vcs/init", "http://opencode.local")
      url.searchParams.set("location[directory]", tmp.path)
      url.searchParams.set("provider", "unknown")
      const unsupported = yield* Effect.promise(() => server.fetch(url, { method: "POST" }))
      expect(unsupported.status).toBe(400)
      expect(yield* Effect.promise(() => unsupported.json())).toMatchObject({
        _tag: "InvalidRequestError",
        field: "provider",
      })
      expect(yield* Effect.promise(() => Bun.file(path.join(tmp.path, ".git", "HEAD")).exists())).toBe(false)
      expect(yield* Effect.promise(() => Bun.file(path.join(tmp.path, ".hg", "requires")).exists())).toBe(false)
      url.searchParams.set("provider", "git")
      const initialized = yield* Effect.promise(() => server.fetch(url, { method: "POST" }))
      expect(initialized.status).toBe(204)
      expect(yield* Effect.promise(() => Bun.file(path.join(tmp.path, ".git", "HEAD")).exists())).toBe(true)
    }),
  15_000,
)

it.live("returns 501 when a registered VCS provider has no initializer", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-vcs-no-init-")))
    const server = yield* serveRoutes(
      {
        database: { path: ":memory:" },
        config: { directory: tmp.path },
        fs: { filewatcher: false },
        models: { fetch: false },
      },
      [
        SdkPlugins.node.replace(
          Layer.succeed(
            SdkPlugins.Service,
            SdkPlugins.Service.of({
              register: () => Effect.void,
              all: () => [
                {
                  id: "read-only-vcs",
                  revision: "test",
                  effect: (ctx) =>
                    ctx.vcs
                      .transform((editor) => {
                        editor.add({
                          id: "read-only",
                          name: "Read-only VCS",
                          info: () => Effect.succeed({ branch: {} }),
                          branches: () => Effect.succeed([]),
                          status: () => Effect.succeed([]),
                          diff: () => Effect.succeed([]),
                        })
                      })
                      .pipe(Effect.asVoid),
                },
              ],
            }),
          ),
        ),
      ],
    )
    yield* server.pluginsLoaded(tmp.path)
    const url = new URL("http://opencode.local/api/vcs/init")
    url.searchParams.set("location[directory]", tmp.path)
    url.searchParams.set("provider", "read-only")
    const response = yield* Effect.promise(() => server.handler(new Request(url, { method: "POST" })))
    expect(response.status).toBe(501)
    expect(yield* Effect.promise(() => response.json())).toMatchObject({
      _tag: "VcsInitNotSupportedError",
      providerID: "read-only",
    })
    expect(yield* Effect.promise(() => Bun.file(path.join(tmp.path, ".git", "HEAD")).exists())).toBe(false)
    expect(yield* Effect.promise(() => Bun.file(path.join(tmp.path, ".hg", "requires")).exists())).toBe(false)
  }),
)

const describeHg = Bun.which("hg") ? describe : describe.skip

describeHg("Mercurial initialization", () => {
  it.live("initializes and serves an untracked-file diff through the Hg provider", () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-vcs-hg-init-")))
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, "hello.txt"), "hello\n"))
      const server = yield* serveRoutes({
        database: { path: ":memory:" },
        config: { directory: path.join(tmp.path, "config") },
        fs: { filewatcher: false },
        models: { fetch: false },
      })
      yield* server.pluginsLoaded(tmp.path)
      const url = new URL("/api/vcs/init", "http://opencode.local")
      url.searchParams.set("location[directory]", tmp.path)
      url.searchParams.set("provider", "hg")
      const initialized = yield* Effect.promise(() => server.fetch(url, { method: "POST" }))
      expect(initialized.status).toBe(204)
      expect(yield* Effect.promise(() => Bun.file(path.join(tmp.path, ".hg", "requires")).exists())).toBe(true)
      yield* server.pluginsLoaded(tmp.path)
      url.pathname = "/api/vcs"
      const info = yield* Effect.promise(() => server.fetch(url))
      expect(info.status).toBe(200)
      expect(yield* Effect.promise(() => info.json())).toMatchObject({ data: { provider: "hg" } })
      url.pathname = "/api/vcs/diff"
      url.searchParams.set("mode", "working")
      const diff = yield* Effect.promise(() => server.fetch(url))
      expect(diff.status).toBe(200)
      expect(yield* Effect.promise(() => diff.json())).toMatchObject({
        data: expect.arrayContaining([expect.objectContaining({ file: "hello.txt" })]),
      })
      url.pathname = "/api/vcs/init"
      url.searchParams.delete("mode")
      url.searchParams.set("provider", "git")
      const repeated = yield* Effect.promise(() => server.fetch(url, { method: "POST" }))
      expect(repeated.status).toBe(409)
    }),
  )
})

it.live(
  "serves lazy review bases, committed diffs, and unavailable-base errors",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-vcs-endpoint-")))
      yield* Effect.promise(async () => {
        await initGit(tmp.path, "-b", "main")
        await Bun.write(path.join(tmp.path, "file.txt"), "base\n")
        await $`git add .`.cwd(tmp.path).quiet()
        await $`git commit -m initial`.cwd(tmp.path).quiet()
        await $`git checkout -b feature main`.cwd(tmp.path).quiet()
        await Bun.write(path.join(tmp.path, "file.txt"), "committed\n")
        await $`git commit -am feature`.cwd(tmp.path).quiet()
        await Bun.write(path.join(tmp.path, "file.txt"), "dirty\n")
      })
      const server = yield* startServer(path.join(tmp.path, "config"))
      const url = new URL("/api/vcs/base", server.base)
      url.searchParams.set("location[directory]", tmp.path)
      const base = yield* Effect.tryPromise({
        try: async () => {
          const response = await fetch(url, { headers: server.headers })
          const body: unknown = await response.json()
          if (!isRecord(body) || !isRecord(body.data)) throw new Error("VCS provider not ready")
          return body
        },
        catch: (cause) => cause,
      }).pipe(Effect.retry(Schedule.spaced("10 millis")), Effect.timeout("10 seconds"))
      expect(base).toMatchObject({
        data: { name: "main", ref: "refs/heads/main", source: "reflog" },
      })
      yield* Effect.promise(() => $`git branch -m ambiguous`.cwd(tmp.path).quiet())
      const ambiguous = yield* Effect.promise(() => fetch(url, { headers: server.headers }))
      expect(ambiguous.status).toBe(503)
      expect(yield* Effect.promise(() => ambiguous.json())).toMatchObject({
        _tag: "ServiceUnavailableError",
        message: "Choose a review base",
      })
      url.pathname = "/api/vcs/diff"
      url.searchParams.set("mode", "committed")
      url.searchParams.set("base", "refs/heads/main")
      const diff = yield* Effect.promise(() => fetch(url, { headers: server.headers }))
      expect(diff.status).toBe(200)
      expect(yield* Effect.promise(() => diff.json())).toMatchObject({
        data: [{ file: "file.txt", patch: expect.stringContaining("-base\n+committed"), additions: 1, deletions: 1 }],
      })
      url.searchParams.set("base", "missing")
      const unavailable = yield* Effect.promise(() => fetch(url, { headers: server.headers }))
      expect(unavailable.status).toBe(503)
      expect(yield* Effect.promise(() => unavailable.json())).toMatchObject({
        _tag: "ServiceUnavailableError",
        service: "vcs",
      })
      yield* Effect.promise(() => $`git branch -D main`.cwd(tmp.path).quiet())
      url.searchParams.delete("base")
      url.searchParams.set("mode", "branch")
      const noBase = yield* Effect.promise(() => fetch(url, { headers: server.headers }))
      expect(noBase.status).toBe(503)
      expect(yield* Effect.promise(() => noBase.json())).toMatchObject({
        _tag: "ServiceUnavailableError",
        service: "vcs",
        message: "No review base available",
      })
    }),
  20_000,
)

it.live("maps a failing base provider to HTTP 503 instead of null metadata", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-vcs-failure-")))
    const handler = yield* ServerFetch.make(
      {
        database: { path: ":memory:" },
        config: { directory: tmp.path },
        fs: { filewatcher: false },
        models: { fetch: false },
      },
      {
        overrides: [
          SdkPlugins.node.replace(
            Layer.succeed(
              SdkPlugins.Service,
              SdkPlugins.Service.of({
                register: () => Effect.void,
                all: () => [
                  {
                    id: "failing-vcs",
                    revision: "test",
                    effect: (ctx) =>
                      ctx.vcs
                        .transform((editor) => {
                          editor.add({
                            id: "failing",
                            name: "Failing VCS",
                            info: () => Effect.succeed({ branch: {} }),
                            branches: () => Effect.succeed([]),
                            status: () => Effect.succeed([]),
                            diff: () => Effect.succeed([]),
                            base: () => Effect.fail(new Error("provider failure")),
                          })
                          editor.default.set("failing")
                        })
                        .pipe(Effect.asVoid),
                  },
                ],
              }),
            ),
          ),
        ],
      },
    )
    const url = new URL("http://opencode.local/api/vcs/base")
    url.searchParams.set("location[directory]", tmp.path)
    const response = yield* Effect.promise(() => handler(new Request(url))).pipe(
      Effect.filterOrFail((response) => response.status === 503),
      Effect.retry(Schedule.spaced("10 millis")),
      Effect.timeout("10 seconds"),
    )
    expect(response.status).toBe(503)
    expect(yield* Effect.promise(() => response.json())).toMatchObject({
      _tag: "ServiceUnavailableError",
      service: "vcs",
      message: "VCS provider could not resolve a review base",
    })
  }),
)

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

it.live(
  "reads cold Git and markerless VCS info without booting locations or persisting projects",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-vcs-cold-")))
      const repoMain = path.join(tmp.path, "repo-main")
      const repoFeature = path.join(tmp.path, "repo-feature")
      const nested = path.join(repoFeature, "subdir")
      const plain = path.join(tmp.path, "plain")
      const absent = path.join(tmp.path, "absent")

      yield* Effect.promise(async () => {
        await $`mkdir -p ${repoMain} ${nested} ${plain}`.quiet()
        await initGit(repoMain, "-b", "main")
        await Bun.write(path.join(repoMain, "a.txt"), "a\n")
        await $`git add a.txt && git commit -m initial`.cwd(repoMain).quiet()

        await initGit(repoFeature, "-b", "main")
        await Bun.write(path.join(repoFeature, "b.txt"), "b\n")
        await $`git add b.txt && git commit -m initial`.cwd(repoFeature).quiet()
        await $`git checkout -b feature main`.cwd(repoFeature).quiet()
      })

      const server = yield* serveRoutes({
        database: { path: ":memory:" },
        config: { directory: path.join(tmp.path, "config"), project: false },
        fs: { filewatcher: false },
        models: { fetch: false },
      })
      const locations = Context.get(server.context, LocationServiceMap.Service)

      const fetchVcs = (directory: string) => {
        const url = new URL("/api/vcs", "http://opencode.local")
        url.searchParams.set("location[directory]", directory)
        return Effect.promise(() => server.fetch(url))
      }

      const mainRes = yield* fetchVcs(repoMain)
      expect(mainRes.status).toBe(200)
      expect(yield* Effect.promise(() => mainRes.json())).toMatchObject({
        location: { directory: repoMain },
        data: { provider: "git", branch: { current: "main", default: "main" } },
      })

      const featureRes = yield* fetchVcs(nested)
      expect(featureRes.status).toBe(200)
      const coldFeature = yield* Effect.promise(() => featureRes.json())
      expect(coldFeature).toMatchObject({
        location: { directory: nested },
        data: { provider: "git", branch: { current: "feature", default: "main" } },
      })

      const plainRes = yield* fetchVcs(plain)
      expect(plainRes.status).toBe(200)
      expect(yield* Effect.promise(() => plainRes.json())).toMatchObject({
        location: { directory: plain },
        data: { branch: {} },
      })

      const absentRes = yield* fetchVcs(absent)
      expect(absentRes.status).toBe(404)
      expect(yield* Effect.promise(() => absentRes.json())).toMatchObject({
        _tag: "LocationNotFoundError",
      })

      expect(yield* locations.keys).toEqual([])
      const projects = yield* Effect.promise(() => server.fetch(new URL("/api/project", "http://opencode.local")))
      expect(yield* Effect.promise(() => projects.json())).toEqual([])

      // Boot the nested Location and confirm cold vs warm response and project identity parity.
      yield* server.pluginsLoaded(nested)
      const warmFeatureRes = yield* fetchVcs(nested)
      expect(warmFeatureRes.status).toBe(200)
      const warmFeature = yield* Effect.promise(() => warmFeatureRes.json())
      expect(warmFeature).toEqual(coldFeature)
    }),
  15_000,
)

it.live(
  "reads cold Mercurial VCS info without booting locations",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-vcs-cold-hg-")))
      const repo = path.join(tmp.path, "repo-hg")
      const nested = path.join(repo, "subdir")
      yield* Effect.promise(() => $`mkdir -p ${path.join(repo, ".hg")} ${nested}`.quiet())

      const recorded: Array<{ command: string; args: ReadonlyArray<unknown>; cwd?: string }> = []
      const server = yield* serveRoutes(
        {
          database: { path: ":memory:" },
          config: { directory: path.join(tmp.path, "config"), project: false },
          fs: { filewatcher: false },
          models: { fetch: false },
        },
        [
          AppProcess.node.replace(
            Layer.effect(
              AppProcess.Service,
              Effect.gen(function* () {
                const processes = yield* AppProcess.Service
                return AppProcess.Service.of({
                  ...processes,
                  run: (cmd) => {
                    if (cmd._tag === "StandardCommand") {
                      recorded.push({
                        command: cmd.command,
                        args: cmd.args,
                        cwd: cmd.options.cwd,
                      })
                    }
                    return Effect.succeed({
                      command: "hg branch",
                      exitCode: 0,
                      stdout: Buffer.from("topic\n"),
                      stderr: Buffer.alloc(0),
                      stdoutTruncated: false,
                      stderrTruncated: false,
                    })
                  },
                })
              }),
            ).pipe(Layer.provide(LayerNode.compile(AppProcess.node))),
          ),
        ],
      )
      const locations = Context.get(server.context, LocationServiceMap.Service)
      const url = new URL("/api/vcs", "http://opencode.local")
      url.searchParams.set("location[directory]", nested)
      const response = yield* Effect.promise(() => server.fetch(url))
      expect(response.status).toBe(200)
      expect(yield* Effect.promise(() => response.json())).toMatchObject({
        location: { directory: nested },
        data: { provider: "hg", branch: { current: "topic", default: "default" } },
      })
      expect(recorded).toContainEqual({ command: "hg", args: ["branch"], cwd: repo })
      expect(recorded.every((call) => call.cwd === repo)).toBe(true)
      expect(yield* locations.keys).toEqual([])
    }),
  15_000,
)

it.live(
  "uses a loaded location custom VCS provider instead of the cold path",
  () =>
    Effect.gen(function* () {
      const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-vcs-warm-")))
      const server = yield* serveRoutes(
        {
          database: { path: ":memory:" },
          config: { directory: path.join(tmp.path, "config"), project: false },
          fs: { filewatcher: false },
          models: { fetch: false },
        },
        [
          SdkPlugins.node.replace(
            Layer.succeed(
              SdkPlugins.Service,
              SdkPlugins.Service.of({
                register: () => Effect.void,
                all: () => [
                  {
                    id: "custom-vcs",
                    revision: "test",
                    effect: (ctx) =>
                      ctx.vcs
                        .transform((editor) => {
                          editor.add({
                            id: "custom",
                            name: "Custom VCS",
                            info: () => Effect.succeed({ branch: { current: "custom-branch", default: "custom-main" } }),
                            branches: () => Effect.succeed([]),
                            status: () => Effect.succeed([]),
                            diff: () => Effect.succeed([]),
                          })
                          editor.default.set("custom")
                        })
                        .pipe(Effect.asVoid),
                  },
                ],
              }),
            ),
          ),
        ],
      )
      yield* server.pluginsLoaded(tmp.path)
      const url = new URL("/api/vcs", "http://opencode.local")
      url.searchParams.set("location[directory]", tmp.path)
      const response = yield* Effect.promise(() => server.fetch(url))
      expect(response.status).toBe(200)
      expect(yield* Effect.promise(() => response.json())).toMatchObject({
        location: { directory: tmp.path },
        data: { provider: "custom", branch: { current: "custom-branch", default: "custom-main" } },
      })
    }),
  15_000,
)
