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

const target = "@fixture/missing"

async function inventory(checked: readonly unknown[] = []) {
  await using root = await tmpdir()
  const unused = () => Effect.die(new Error("unexpected call"))
  await using server = Bun.serve({
    port: 0,
    fetch: (request) =>
      new URL(request.url).pathname === "/api/info"
        ? Response.json({ version: OPENCODE_VERSION, pid: process.pid, urls: [] })
        : Response.json({ location: { directory: root.path }, data: request.method === "POST" ? checked : [] }),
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

  return result.items
}

test("reports a TUI plugin without an install directory as outdated without checking it", async () => {
  expect(await inventory()).toEqual([{ runtime: "TUI", target, name: target, outdated: true }])
})

test("reports failed server checks without selecting a cached update", async () => {
  const items = await inventory([
    {
      source: { type: "package", target: "example", outdated: true, checkError: "offline" },
      state: { status: "active" },
      features: { server: true },
    },
  ])
  expect(items).toContainEqual({
    runtime: "Server",
    target: "example",
    name: "example",
    outdated: false,
    error: "offline",
  })
})
