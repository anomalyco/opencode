import { expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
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

it.live("shares runtime MCP server state across symlink and realpath directory spellings (#70885)", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped("opencode-mcp-symlink-")
    const real = path.join(tmp.path, "real")
    const link = path.join(tmp.path, "link")
    yield* Effect.promise(() => fs.mkdir(real))
    yield* Effect.promise(() => fs.symlink(real, link, process.platform === "win32" ? "junction" : "dir"))

    const server = yield* startServer(tmp.path)
    const putUrl = new URL("/api/experimental/mcp/demo", server.base)
    putUrl.searchParams.set("location[directory]", link)
    const added = yield* Effect.promise(() =>
      fetch(putUrl, {
        method: "PUT",
        headers: { ...server.headers, "content-type": "application/json" },
        body: JSON.stringify({
          config: { type: "remote", url: "http://127.0.0.1:1/mcp", disabled: true },
        }),
      }),
    )
    expect(added.status).toBe(204)

    const listRealUrl = new URL("/api/mcp", server.base)
    listRealUrl.searchParams.set("location[directory]", real)
    const listedAtReal = yield* Effect.promise(() => fetch(listRealUrl, { headers: server.headers }))
    expect(listedAtReal.status).toBe(200)
    const realBody = yield* Effect.promise(() => listedAtReal.json())
    expect(JSON.stringify(realBody)).toContain('"demo"')

    const deleteUrl = new URL("/api/experimental/mcp/demo", server.base)
    deleteUrl.searchParams.set("location[directory]", real)
    const removed = yield* Effect.promise(() => fetch(deleteUrl, { method: "DELETE", headers: server.headers }))
    expect(removed.status).toBe(204)

    const listLinkUrl = new URL("/api/mcp", server.base)
    listLinkUrl.searchParams.set("location[directory]", link)
    const listedAtLink = yield* Effect.promise(() => fetch(listLinkUrl, { headers: server.headers }))
    expect(listedAtLink.status).toBe(200)
    const linkBody = yield* Effect.promise(() => listedAtLink.json())
    expect(JSON.stringify(linkBody)).not.toContain('"demo"')
  }),
)
