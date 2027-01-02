import { NodeFileSystem } from "@effect/platform-node"
import { Global } from "@opencode/util/global"
import { Npm } from "@opencode/util/npm"
import { expect, test } from "bun:test"
import { Effect, Option } from "effect"
import path from "node:path"
import { Server } from "../src/commands/commands"
import { inspect } from "../src/commands/handlers/plugin/inventory"
import { Config } from "../src/config"
import { OPENCODE_VERSION } from "../src/version"
import { tmpdir } from "./fixture/tmpdir"

const builtin = { id: "opencode.fixture", source: { type: "builtin" }, features: {}, state: { status: "active" } }

test("reports a TUI plugin without an install directory as outdated without checking it", async () => {
  await using root = await tmpdir()
  const target = "@fixture/missing"
  const unused = () => Effect.die(new Error("unexpected call"))
  await using server = Bun.serve({
    port: 0,
    fetch: (request) =>
      new URL(request.url).pathname === "/api/info"
        ? Response.json({ version: OPENCODE_VERSION, pid: process.pid, urls: [] })
        : Response.json({ location: { directory: root.path }, data: [builtin] }),
  })

  const result = await Effect.runPromise(
    inspect().pipe(
      Effect.provideService(Server, Option.some(server.url.origin)),
      Effect.provideService(Config.Service, {
        path: path.join(root.path, "tui.json"),
        get: () => Effect.succeed({ plugins: [target] }),
        update: unused,
      }),
      Effect.provideService(Npm.Service, {
        add: unused,
        update: unused,
        follows: unused,
        reject: unused,
        which: unused,
        check: unused,
        resolve: () => Effect.succeed({ directory: path.join(root.path, "missing"), name: target }),
      }),
      Effect.provide(
        Global.layerWith({ config: path.join(root.path, "config"), state: path.join(root.path, "state") }),
      ),
      Effect.provide(NodeFileSystem.layer),
      Effect.scoped,
    ),
  )

  expect(result.items).toEqual([{ runtime: "TUI", target, name: target, outdated: true }])
})

test("waits for a cold Location to list its plugins before matching a target", async () => {
  await using root = await tmpdir()
  const target = "@fixture/server@1.0.0"
  const unused = () => Effect.die(new Error("unexpected call"))
  let lists = 0
  const plugin = {
    id: "fixture.server",
    source: { type: "package", target, version: "1.0.0" },
    features: { server: true },
    state: { status: "active" },
  }
  await using server = Bun.serve({
    port: 0,
    fetch: (request) => {
      const pathname = new URL(request.url).pathname
      if (pathname === "/api/info") return Response.json({ version: OPENCODE_VERSION, pid: process.pid, urls: [] })
      // The first reads come from a Location whose plugins have not activated yet.
      const data = request.method === "GET" && pathname === "/api/plugin" && ++lists < 3 ? [] : [builtin, plugin]
      return Response.json({ location: { directory: root.path }, data })
    },
  })

  const result = await Effect.runPromise(
    inspect(target).pipe(
      Effect.provideService(Server, Option.some(server.url.origin)),
      Effect.provideService(Config.Service, {
        path: path.join(root.path, "tui.json"),
        get: () => Effect.succeed({}),
        update: unused,
      }),
      Effect.provideService(Npm.Service, {
        add: unused,
        update: unused,
        follows: unused,
        reject: unused,
        which: unused,
        check: unused,
        resolve: unused,
      }),
      Effect.provide(
        Global.layerWith({ config: path.join(root.path, "config"), state: path.join(root.path, "state") }),
      ),
      Effect.provide(NodeFileSystem.layer),
      Effect.scoped,
    ),
  )

  expect(lists).toBe(4)
  expect(result.items).toEqual([
    { runtime: "Server", target, name: "fixture.server", version: "1.0.0", outdated: false },
  ])
})
