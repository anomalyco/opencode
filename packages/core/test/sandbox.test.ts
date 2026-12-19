import { existsSync } from "node:fs"
import fs from "node:fs/promises"
import path from "node:path"
import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { ChildProcess } from "effect/process"
import { Document, Info } from "@opencode/schema/config"
import { Global } from "@opencode/util/global"
import { AppNodeBuilder } from "../src/effect/app-node-builder"
import { Config } from "../src/config"
import { Environment, Failed } from "../src/environment/index"
import { Location } from "../src/location"
import { AbsolutePath } from "../src/schema"
import { which } from "../src/util/which"
import { location } from "./fixture/location"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"

// Commands only run where the OS sandbox exists; elsewhere the sandbox refuses them.
const wrapped =
  process.platform === "darwin" ? existsSync("/usr/bin/sandbox-exec") : process.platform === "linux" && !!which("bwrap")
const live = wrapped ? it.live : it.live.skip
const networked = wrapped && which("curl") ? it.live : it.live.skip

const sandboxed = (directory: string) =>
  Environment.Service.pipe(
    Effect.provide(
      AppNodeBuilder.build(Environment.node, [
        Location.node.replace(
          Layer.succeed(
            Location.Service,
            Location.Service.of(location(Location.Ref.make({ directory: AbsolutePath.make(directory) }))),
          ),
        ),
        Config.node.replace(Config.testLayer([new Document({ type: "document", info: new Info({ sandbox: true }) })])),
      ]),
    ),
  )

const sh = (environment: Environment.Interface, cwd: string, script: string) =>
  environment.spawner.exitCode(ChildProcess.make("/bin/sh", ["-c", script], { cwd })).pipe(Effect.map(Number))

describe("sandbox", () => {
  live("confines commands to the workspace with no network", () =>
    Effect.gen(function* () {
      const workspace = yield* tmpdirScoped()
      const outside = yield* tmpdirScoped()
      const environment = yield* sandboxed(workspace.path)

      expect(yield* sh(environment, workspace.path, "echo hi > inside.txt")).toBe(0)
      expect(yield* Effect.promise(() => fs.readFile(path.join(workspace.path, "inside.txt"), "utf8"))).toBe("hi\n")
      expect(yield* sh(environment, workspace.path, 'echo hi > "$TMPDIR/scratch"')).toBe(0)

      expect(
        yield* sh(environment, workspace.path, `echo hi > ${JSON.stringify(path.join(outside.path, "x"))}`),
      ).not.toBe(0)
      expect(existsSync(path.join(outside.path, "x"))).toBe(false)

      const secret = path.join(Global.Path.home, ".ssh")
      yield* Effect.promise(() => fs.mkdir(secret, { recursive: true }))
      yield* Effect.promise(() => fs.writeFile(path.join(secret, "id"), "key"))
      expect(yield* sh(environment, workspace.path, `cat ${JSON.stringify(path.join(secret, "id"))}`)).not.toBe(0)
    }),
  )

  networked("blocks network calls", () =>
    Effect.gen(function* () {
      const workspace = yield* tmpdirScoped()
      const server = yield* Effect.acquireRelease(
        Effect.sync(() => Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response("ok") })),
        (server) => Effect.promise(() => server.stop(true)),
      )
      const curl = `curl -sf --max-time 5 http://127.0.0.1:${server.port}`
      const environment = yield* sandboxed(workspace.path)
      expect(yield* sh(environment, workspace.path, curl)).not.toBe(0)
    }),
  )

  it.live("file tools write only inside the workspace", () =>
    Effect.gen(function* () {
      const workspace = yield* tmpdirScoped()
      const outside = yield* tmpdirScoped()
      const environment = yield* sandboxed(workspace.path)
      const bytes = new TextEncoder().encode("hi")

      yield* environment.files.write(path.join(workspace.path, "new", "file.txt"), bytes)
      expect(existsSync(path.join(workspace.path, "new", "file.txt"))).toBe(true)

      const refused = yield* environment.files.write(path.join(outside.path, "file.txt"), bytes).pipe(Effect.flip)
      expect(refused).toBeInstanceOf(Failed)
      expect(existsSync(path.join(outside.path, "file.txt"))).toBe(false)

      // A link inside the workspace can't carry a write out of it.
      yield* Effect.promise(() => fs.symlink(outside.path, path.join(workspace.path, "link")))
      yield* environment.files.write(path.join(workspace.path, "link", "file.txt"), bytes).pipe(Effect.flip)
      expect(existsSync(path.join(outside.path, "file.txt"))).toBe(false)
    }),
  )
})
