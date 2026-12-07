import { expect } from "bun:test"
import { Effect } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { startServer } from "./fixture/server"

it.live("routes MCP server names longer than 100 characters to their handler (#53401)", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped("opencode-mcp-route-")
    const server = yield* startServer(tmp.path)
    const name = `t3-code-${"a".repeat(150)}`
    const url = new URL(`/api/experimental/mcp/${name}`, server.base)
    url.searchParams.set("location[directory]", tmp.path)

    const response = yield* Effect.promise(() => fetch(url, { method: "DELETE", headers: server.headers }))

    expect(response.status).toBe(404)
    expect(yield* Effect.promise(() => response.text())).toContain(name)
  }),
)

it.live("refuses an MCP App's call of a tool its server does not offer it", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped("opencode-mcp-app-route-")
    const server = yield* startServer(tmp.path)
    const url = new URL("/api/experimental/mcp/charts/app/call", server.base)
    url.searchParams.set("location[directory]", tmp.path)

    const response = yield* Effect.promise(() =>
      fetch(url, {
        method: "POST",
        headers: { ...server.headers, "content-type": "application/json" },
        body: JSON.stringify({ sessionID: "ses_app", name: "refresh" }),
      }),
    )

    expect(response.status).toBe(403)
    expect(yield* Effect.promise(() => response.json())).toMatchObject({ _tag: "ForbiddenError" })
  }),
)

it.live("takes a client's report of the Sessions it shows with MCP Apps", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped("opencode-mcp-app-viewing-")
    const server = yield* startServer(tmp.path)
    const url = new URL("/api/experimental/mcp/app/viewing", server.base)
    url.searchParams.set("location[directory]", tmp.path)

    const response = yield* Effect.promise(() =>
      fetch(url, {
        method: "POST",
        headers: { ...server.headers, "content-type": "application/json" },
        body: JSON.stringify({ sessionIDs: ["ses_app"] }),
      }),
    )

    expect(response.status).toBe(204)
  }),
)
