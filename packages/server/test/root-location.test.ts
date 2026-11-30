import { expect } from "bun:test"
import path from "node:path"
import { Global } from "@opencode/util/global"
import { Effect } from "effect"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

it.live("does not implicitly open the filesystem root when the server starts there", () =>
  Effect.gen(function* () {
    const config = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-root-location-")))
    const previous = process.cwd()
    const root = path.parse(previous).root
    const home = Global.Path.home
    expect(home).not.toBe(root)
    yield* Effect.acquireRelease(
      Effect.sync(() => process.chdir(root)),
      () => Effect.sync(() => process.chdir(previous)),
    )
    const handler = yield* ServerFetch.make({
      app: { version: "test-version" },
      database: { path: ":memory:" },
      config: { project: false, directory: config.path },
      models: { fetch: false },
      fs: { filewatcher: false, fff: false },
    })
    const request = (endpoint: string, init?: RequestInit) =>
      Effect.promise(() => handler(new Request("http://opencode.local" + endpoint, init)))
    const projects = () =>
      Effect.gen(function* () {
        const response = yield* request("/api/project")
        expect(response.status).toBe(200)
        return (yield* Effect.promise(() => response.json())) as { canonical: string }[]
      })
    const directoryFor = (endpoint: string, init?: RequestInit) =>
      Effect.gen(function* () {
        const response = yield* request(endpoint, init)
        expect(response.status).toBe(200)
        return ((yield* Effect.promise(() => response.json())) as { location: { directory: string } }).location.directory
      })

    expect((yield* projects()).some((project) => project.canonical === root)).toBe(false)
    const missing = yield* request("/api/session/ses_missing/inbox")
    expect(missing.status).toBe(404)
    expect(yield* directoryFor("/api/agent")).toBe(home)
    expect((yield* projects()).some((project) => project.canonical === root)).toBe(false)

    const created = yield* request("/api/session", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: "{}",
    })
    expect(created.status).toBe(200)
    const session = (yield* Effect.promise(() => created.json())) as { data: { location: { directory: string } } }
    expect(session.data.location.directory).toBe(home)
    expect((yield* projects()).some((project) => project.canonical === root)).toBe(false)

    const query = (directory: string) => "/api/agent?location[directory]=" + encodeURIComponent(directory)
    const header = { headers: { "x-opencode-directory": encodeURIComponent(home) } }
    expect(yield* directoryFor(query(config.path), header)).toBe(config.path)
    expect(yield* directoryFor("/api/agent", { headers: { "x-opencode-directory": encodeURIComponent(config.path) } })).toBe(config.path)
    yield* Effect.sync(() => process.chdir(config.path))
    expect(yield* directoryFor("/api/agent")).toBe(config.path)
    // An explicitly selected filesystem root remains supported.
    expect(yield* directoryFor(query(root))).toBe(root)
  }),
)
