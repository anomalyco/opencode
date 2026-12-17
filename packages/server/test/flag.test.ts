import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { OpenCode } from "@opencode/client"
import { Flag } from "@opencode/core/flag"
import { Effect } from "effect"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

/** Requests the flags of a fresh location, written with `project` as its opencode.json, on a server of `channel`. */
const request = (input: { channel: "dev" | "latest"; overrides?: string; project?: object }) =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-flag-endpoint-")))
    const global = path.join(tmp.path, "global")
    const project = path.join(tmp.path, "project")
    yield* Effect.promise(() => fs.mkdir(global))
    yield* Effect.promise(() => fs.mkdir(project))
    if (input.project)
      yield* Effect.promise(() => Bun.write(path.join(project, "opencode.json"), JSON.stringify(input.project)))
    const handler = yield* ServerFetch.make({
      app: { channel: input.channel, version: "test" },
      database: { path: ":memory:" },
      config: { directory: global, claude: false },
      fs: { filewatcher: false },
      models: { fetch: false },
    }).pipe(Effect.provideService(Flag.Overrides, input.overrides))
    const url = new URL("/api/experimental/flag", "http://opencode.local")
    url.searchParams.set("location[directory]", project)
    const response = yield* Effect.promise(() => handler(new Request(url)))
    return { status: response.status, body: yield* Effect.promise(() => response.json()), project, handler }
  })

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
        no_project: true,
        compact_on_send: true,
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
      no_project: false,
      compact_on_send: false,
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
      no_project: false,
      compact_on_send: false,
    })
    expect(off.body.data).toEqual({
      full_codemode: false,
      mcp_apps: true,
      env_secrets: false,
      sidebar_multi_select: true,
      no_project: true,
      compact_on_send: true,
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
      no_project: false,
      compact_on_send: false,
    })
    expect(off.body.data).toEqual({
      full_codemode: false,
      mcp_apps: true,
      env_secrets: false,
      sidebar_multi_select: true,
      no_project: true,
      compact_on_send: true,
    })
  }),
)

for (const channel of ["dev", "latest"] as const) {
  it.live(`compact on send respects the ${channel} flag before admitting a prompt`, () =>
    Effect.gen(function* () {
      const fixture = yield* request({ channel })
      const api = OpenCode.make({
        baseUrl: "http://opencode.local",
        fetch: Object.assign(
          (input: string | URL | Request, init?: RequestInit) => fixture.handler(new Request(input, init)),
          {
            preconnect: fetch.preconnect,
          },
        ),
      })
      yield* Effect.promise(async () => {
        const session = await api.session.create({ location: { directory: fixture.project } })
        const input = { sessionID: session.id, text: "Follow up", resume: false, experimental: { compact: true } }
        if (channel === "latest") {
          await expect(api.session.prompt(input)).rejects.toThrow("Compact & Send is disabled")
          expect(await api.session.inbox.list(input)).toEqual([])
          return
        }
        const admitted = await api.session.prompt(input)
        expect(admitted.payload.experimental).toEqual({ compact: true })
        expect(await api.session.inbox.list(input)).toEqual([admitted])
      })
    }),
  )
}

it.live("only reports allowlisted flags", () =>
  Effect.gen(function* () {
    const result = yield* request({ channel: "dev", overrides: "all" })
    expect(Object.keys(result.body.data)).toEqual([
      "full_codemode",
      "mcp_apps",
      "env_secrets",
      "sidebar_multi_select",
      "no_project",
      "compact_on_send",
    ])
  }),
)
