import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { Flag } from "@opencode/core/flag"
import { ModelsDev } from "@opencode/core/models-dev"
import { Context, Effect, Layer } from "effect"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

/** Requests the flags of a fresh location, written with `project` as its opencode.json, on a server of `channel`. */
const request = (input: {
  channel: "dev" | "latest"
  overrides?: string
  project?: object
  models?: ModelsDev.Options
}) =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-flag-endpoint-")))
    const global = path.join(tmp.path, "global")
    const project = path.join(tmp.path, "project")
    yield* Effect.promise(() => fs.mkdir(global))
    yield* Effect.promise(() => fs.mkdir(project))
    if (input.project)
      yield* Effect.promise(() => Bun.write(path.join(project, "opencode.json"), JSON.stringify(input.project)))
    const server = yield* ServerFetch.makeWithContext({
      app: { channel: input.channel, version: "test" },
      database: { path: ":memory:" },
      config: { directory: global, claude: false },
      fs: { filewatcher: false },
      models: input.models ?? { fetch: false },
    }).pipe(Effect.provideService(Flag.Overrides, input.overrides))
    // Build the catalog against this server's services and fetch once, as its first refresh would.
    if (input.models)
      yield* Effect.scoped(
        Effect.gen(function* () {
          const context = yield* Layer.build(ModelsDev.layer(input.models))
          yield* Context.get(context, ModelsDev.Service).refresh()
        }).pipe(Effect.provideContext(server.context)),
      )
    const url = new URL("/api/experimental/flag", "http://opencode.local")
    url.searchParams.set("location[directory]", project)
    const response = yield* Effect.promise(() => server.handler(new Request(url)))
    return { status: response.status, body: yield* Effect.promise(() => response.json()), project }
  })

/** Serves a minimal catalog with the kill header the models.dev API would send. */
const catalogServer = (killed: string | undefined) =>
  Effect.acquireRelease(
    Effect.sync(() =>
      Bun.serve({
        port: 0,
        fetch: () =>
          new Response("{}", {
            headers: killed === undefined ? {} : { "x-opencode-killed": killed },
          }),
      }),
    ),
    (server) => Effect.sync(() => void server.stop(true)),
  )

it.live("reports full_codemode on by default in dev builds", () =>
  Effect.gen(function* () {
    const result = yield* request({ channel: "dev" })
    expect(result.status).toBe(200)
    expect(result.body).toEqual({
      location: expect.objectContaining({ directory: result.project }),
      data: {
        full_codemode: true,
        mcp_apps: true,
        env_secrets: false,
        sidebar_multi_select: true,
        go_onboarding: true,
        desktop_go_onboarding_kill: false,
      },
    })
  }),
)

it.live("reports full_codemode off by default in releases", () =>
  Effect.gen(function* () {
    const result = yield* request({ channel: "latest" })
    expect(result.body.data).toEqual({
      full_codemode: false,
      mcp_apps: false,
      env_secrets: false,
      sidebar_multi_select: false,
      go_onboarding: false,
      desktop_go_onboarding_kill: false,
    })
  }),
)

it.live("follows the project's opencode.json", () =>
  Effect.gen(function* () {
    const on = yield* request({ channel: "latest", project: { experimental: { full_codemode: true } } })
    const off = yield* request({ channel: "dev", project: { experimental: { full_codemode: false } } })
    expect(on.body.data).toEqual({
      full_codemode: true,
      mcp_apps: false,
      env_secrets: false,
      sidebar_multi_select: false,
      go_onboarding: false,
      desktop_go_onboarding_kill: false,
    })
    expect(off.body.data).toEqual({
      full_codemode: false,
      mcp_apps: true,
      env_secrets: false,
      sidebar_multi_select: true,
      go_onboarding: true,
      desktop_go_onboarding_kill: false,
    })
  }),
)

it.live("lets OPENCODE_FLAGS override config", () =>
  Effect.gen(function* () {
    const on = yield* request({
      channel: "latest",
      overrides: "full_codemode",
      project: { experimental: { full_codemode: false } },
    })
    const off = yield* request({ channel: "dev", overrides: "-full_codemode" })
    expect(on.body.data).toEqual({
      full_codemode: true,
      mcp_apps: false,
      env_secrets: false,
      sidebar_multi_select: false,
      go_onboarding: false,
      desktop_go_onboarding_kill: false,
    })
    expect(off.body.data).toEqual({
      full_codemode: false,
      mcp_apps: true,
      env_secrets: false,
      sidebar_multi_select: true,
      go_onboarding: true,
      desktop_go_onboarding_kill: false,
    })
  }),
)

it.live("only reports allowlisted flags", () =>
  Effect.gen(function* () {
    const result = yield* request({ channel: "dev", overrides: "all" })
    expect(Object.keys(result.body.data)).toEqual([
      "full_codemode",
      "mcp_apps",
      "env_secrets",
      "sidebar_multi_select",
      "go_onboarding",
      "desktop_go_onboarding_kill",
    ])
  }),
)

it.live("reports the desktop Go onboarding kill from models.dev", () =>
  Effect.gen(function* () {
    const catalog = yield* catalogServer("desktop-go-onboarding")
    const result = yield* request({
      channel: "dev",
      models: { url: `http://127.0.0.1:${catalog.port}`, fetch: true },
    })
    expect(result.body.data.desktop_go_onboarding_kill).toBe(true)
    expect(result.body.data.go_onboarding).toBe(true)
  }),
)

it.live("reports no kill while models.dev omits the header", () =>
  Effect.gen(function* () {
    const catalog = yield* catalogServer(undefined)
    const result = yield* request({
      channel: "dev",
      models: { url: `http://127.0.0.1:${catalog.port}`, fetch: true },
    })
    expect(result.body.data.desktop_go_onboarding_kill).toBe(false)
  }),
)

it.live("still lets an explicit setting report the kill switch on", () =>
  Effect.gen(function* () {
    const result = yield* request({
      channel: "dev",
      project: { experimental: { desktop_go_onboarding_kill: true } },
    })
    expect(result.body.data.desktop_go_onboarding_kill).toBe(true)
  }),
)
