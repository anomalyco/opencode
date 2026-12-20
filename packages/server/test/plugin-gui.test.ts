import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { Flag } from "@opencode/core/flag"
import { Effect, Schedule } from "effect"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const setup = (input: { channel: "dev" | "latest"; overrides?: string; experimental?: Record<string, unknown> }) =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-plugin-gui-flag-")))
    const global = path.join(tmp.path, "global")
    const project = path.join(tmp.path, "project")
    const plugin = path.join(tmp.path, "plugin")
    yield* Effect.promise(async () => {
      await fs.mkdir(global)
      await fs.mkdir(project)
      await fs.mkdir(plugin)
      await Bun.write(path.join(plugin, "index.ts"), 'export default { id: "fixture.gui", setup() {} }\n')
      await Bun.write(
        path.join(plugin, "plugin.toml"),
        'id = "fixture.gui"\nname = "Fixture GUI"\nversion = "0.1.0"\ncontract = "1.0"\nentry = "init.js"\n',
      )
      await Bun.write(path.join(plugin, "init.js"), "module.exports = {}\n")
      await Bun.write(
        path.join(project, "opencode.json"),
        JSON.stringify({
          plugin: [plugin],
          ...(input.experimental ? { experimental: input.experimental } : {}),
        }),
      )
    })
    const handler = yield* ServerFetch.make({
      app: { channel: input.channel, version: "test" },
      database: { path: ":memory:" },
      config: { directory: global, claude: false },
      fs: { filewatcher: false },
      models: { fetch: false },
    }).pipe(Effect.provideService(Flag.Overrides, input.overrides))

    type JsonBody = {
      data?: {
        directory?: string
        files?: Array<{ path: string }>
      } & Array<{ id?: string; features?: { gui?: boolean } }>
      error?: { _tag?: string }
      _tag?: string
    }
    const get = (pathname: string, params: Record<string, string> = {}) =>
      Effect.promise(async () => {
        const url = new URL(pathname, "http://opencode.local")
        url.searchParams.set("location[directory]", project)
        for (const [key, value] of Object.entries(params)) url.searchParams.set(key, value)
        const response = await handler(new Request(url))
        const body = (await response.json()) as JsonBody
        return { status: response.status, body }
      })

    yield* get("/api/plugin").pipe(
      Effect.repeat({
        schedule: Schedule.spaced("20 millis"),
        until: (result) =>
          Array.isArray(result.body.data) &&
          result.body.data.some((item) => item.id === "fixture.gui" && item.features?.gui),
      }),
      Effect.timeout("5 seconds"),
    )

    return { get }
  })

it.live("serves path-only plugin.gui while gating include=files off by default even under OPENCODE_FLAGS=all", () =>
  Effect.gen(function* () {
    const api = yield* setup({ channel: "dev", overrides: "all" })
    const pathOnly = yield* api.get("/api/plugin/gui", { id: "fixture.gui" })
    expect(pathOnly.status).toBe(200)
    expect(pathOnly.body.data?.directory).toBeTruthy()
    expect(pathOnly.body.data?.files).toBeUndefined()

    const withFiles = yield* api.get("/api/plugin/gui", { id: "fixture.gui", include: "files" })
    expect(withFiles.status).toBe(404)
    expect(withFiles.body.error?._tag ?? withFiles.body._tag).toBe("PluginNotFoundError")
  }),
)

it.live("serves include=files when remote_gui_plugins is opted in via OPENCODE_FLAGS or config", () =>
  Effect.gen(function* () {
    const byEnv = yield* setup({ channel: "latest", overrides: "remote_gui_plugins" })
    const envRes = yield* byEnv.get("/api/plugin/gui", { id: "fixture.gui", include: "files" })
    expect(envRes.status).toBe(200)
    expect(envRes.body.data?.files?.map((f) => f.path)).toContain("plugin.toml")

    const byConfig = yield* setup({ channel: "latest", experimental: { remote_gui_plugins: true } })
    const configRes = yield* byConfig.get("/api/plugin/gui", { id: "fixture.gui", include: "files" })
    expect(configRes.status).toBe(200)
    expect(configRes.body.data?.files?.map((f) => f.path)).toContain("plugin.toml")
  }),
)