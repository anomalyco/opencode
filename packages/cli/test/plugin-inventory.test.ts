import { NodeFileSystem } from "@effect/platform-node"
import { Global } from "@opencode/util/global"
import { Npm } from "@opencode/util/npm"
import { expect, test } from "bun:test"
import { Effect, Option } from "effect"
import { mkdir } from "node:fs/promises"
import path from "node:path"
import { Server } from "../src/commands/commands"
import { inspect } from "../src/commands/handlers/plugin/inventory"
import { Config } from "../src/config"
import { OPENCODE_VERSION } from "../src/version"
import { tmpdir } from "./fixture/tmpdir"

test("marks a configured TUI plugin without an install directory as outdated and checks installed ones", async () => {
  await using root = await tmpdir()
  const missingDir = path.join(root.path, "missing", "node_modules", "@fixture", "missing")
  const pinnedDir = path.join(root.path, "pinned", "node_modules", "@fixture", "pinned")
  const currentDir = path.join(root.path, "current", "node_modules", "@fixture", "current")
  const staleDir = path.join(root.path, "stale", "node_modules", "@fixture", "stale")
  const brokenDir = path.join(root.path, "broken", "node_modules", "@fixture", "broken")
  // Simulate an interrupted install leaving only a staging directory beside the missing target.
  await mkdir(path.join(root.path, "missing", ".staging-123"), { recursive: true })
  await mkdir(currentDir, { recursive: true })
  await mkdir(staleDir, { recursive: true })
  await mkdir(brokenDir, { recursive: true })

  const packages: Record<string, Npm.Package> = {
    "@fixture/missing": { directory: missingDir, name: "@fixture/missing" },
    "@fixture/pinned@1.0.0": { directory: pinnedDir, name: "@fixture/pinned" },
    "@fixture/current": { directory: currentDir, name: "@fixture/current", version: "1.0.0" },
    "@fixture/stale": { directory: staleDir, name: "@fixture/stale", version: "1.0.0" },
    "@fixture/broken": { directory: brokenDir, name: "@fixture/broken", version: "1.0.0" },
  }
  const checked: string[] = []
  const unused = () => Effect.die(new Error("unexpected Npm call"))
  const npm: Npm.Interface = {
    add: unused,
    update: unused,
    follows: unused,
    reject: unused,
    which: unused,
    resolve: (pkg) => Effect.succeed(packages[pkg]!),
    check: (pkg) => {
      checked.push(pkg)
      if (pkg === "@fixture/broken") return Effect.fail(new Npm.InstallFailedError({ dir: brokenDir, cause: new Error("offline") }))
      return Effect.succeed(pkg === "@fixture/stale")
    },
  }
  const config: Config.Interface = {
    path: path.join(root.path, "tui.json"),
    get: () => Effect.succeed({ plugins: Object.keys(packages) }),
    update: () => Effect.die(new Error("unexpected Config.update")),
  }
  const server = Bun.serve({
    port: 0,
    fetch(request) {
      if (new URL(request.url).pathname === "/api/info") {
        return Response.json({ version: OPENCODE_VERSION, pid: process.pid, urls: [] })
      }
      return Response.json({ location: { directory: process.cwd() }, data: [] })
    },
  })

  try {
    const result = await Effect.runPromise(
      inspect().pipe(
        Effect.provideService(Server, Option.some(server.url.origin)),
        Effect.provideService(Config.Service, config),
        Effect.provideService(Npm.Service, npm),
        Effect.provide(Global.layerWith({ config: path.join(root.path, "config"), state: path.join(root.path, "state") })),
        Effect.provide(NodeFileSystem.layer),
        Effect.scoped,
      ),
    )

    expect(checked.toSorted()).toEqual(["@fixture/broken", "@fixture/current", "@fixture/stale"])
    const byTarget = new Map(result.items.map((item) => [item.target, item]))
    expect(byTarget.get("@fixture/missing")).toEqual({
      runtime: "TUI",
      target: "@fixture/missing",
      name: "@fixture/missing",
      outdated: true,
    })
    expect(byTarget.get("@fixture/pinned@1.0.0")).toEqual({
      runtime: "TUI",
      target: "@fixture/pinned@1.0.0",
      name: "@fixture/pinned@1.0.0",
      outdated: true,
    })
    expect(byTarget.get("@fixture/current")?.outdated).toBe(false)
    expect(byTarget.get("@fixture/current")?.error).toBeUndefined()
    expect(byTarget.get("@fixture/stale")?.outdated).toBe(true)
    expect(byTarget.get("@fixture/broken")?.outdated).toBe(false)
    expect(byTarget.get("@fixture/broken")?.error).toContain("offline")
  } finally {
    await server.stop(true)
  }
})
