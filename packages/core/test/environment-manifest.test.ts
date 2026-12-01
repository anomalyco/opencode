import { describe, expect } from "bun:test"
import { Context, Effect, Layer, Sink, Stream } from "effect"
import { ChildProcessSpawner } from "effect/process"
import { ExitCode, makeHandle, ProcessId } from "effect/process/ChildProcessSpawner"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Config } from "@opencode/core/config"
import { Environment, makeLocalDriver } from "@opencode/core/environment/index"
import { ProjectEnvironment } from "@opencode/core/environment/manifest"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import fs from "node:fs/promises"
import path from "node:path"
import { location } from "./fixture/location"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"

const spawner = (versions: Record<string, string>) =>
  ChildProcessSpawner.make((command) =>
    Effect.sync(() => {
      const name = command._tag === "StandardCommand" ? command.command : ""
      return makeHandle({
        pid: ProcessId(1),
        exitCode: Effect.succeed(ExitCode(0)),
        isRunning: Effect.succeed(false),
        kill: () => Effect.void,
        stdin: Sink.drain,
        stdout: Stream.make(new TextEncoder().encode(versions[name] ?? "")),
        stderr: Stream.empty,
        all: Stream.empty,
        getInputFd: () => Sink.drain,
        getOutputFd: () => Stream.empty,
        unref: Effect.succeed(Effect.void),
      })
    }),
  )

const layer = (input: {
  readonly directory: string
  readonly projectDirectory: string
  readonly calls: string[]
  readonly versions?: Record<string, string>
  readonly config?: Layer.Layer<Config.Service>
}) =>
  AppNodeBuilder.build(ProjectEnvironment.node, [
    Config.node.replace(input.config ?? Config.testLayer()),
    Environment.node.replace(
      Layer.succeed(
        Environment.Service,
        Environment.Service.of(
          Environment.make(Environment.localID, makeLocalDriver(spawner(input.versions ?? {})), { local: true }),
        ),
      ),
    ),
    Location.node.replace(
      Layer.succeed(
        Location.Service,
        Location.Service.of(
          location(Location.Ref.make({ directory: AbsolutePath.make(input.directory) }), {
            projectDirectory: AbsolutePath.make(input.projectDirectory),
          }),
        ),
      ),
    ),
    Project.node.replace(
      Layer.succeed(
        Project.Service,
        Project.Service.of({
          list: () => Effect.succeed([]),
          update: () => Effect.die("unused Project.update"),
          activate: () => Effect.void,
          markInitialized: (projectID) => Effect.sync(() => void input.calls.push(projectID)),
          resolve: () => Effect.die("unused Project.resolve"),
          sweep: () => Effect.void,
        }),
      ),
    ),
  ])

const writeManifest = async (root: string, manifest: unknown) => {
  const directory = path.join(root, ".opencode")
  await fs.mkdir(directory, { recursive: true })
  await fs.writeFile(path.join(directory, "environment.json"), JSON.stringify(manifest))
  return path.join(directory, "environment.json")
}

const manifest = {
  schemaVersion: 1,
  isolation: { provider: "local", network: "open", filesystem: "location" },
  toolchain: { runtime: "node", packageManager: "pnpm", versions: { bun: "1.0.0" } },
  commands: { test: "npm test" },
}

describe("ProjectEnvironment", () => {
  it.effect("reports an empty environment when no manifest exists", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.gen(function* () {
        const service = yield* ProjectEnvironment.Service
        const report = yield* service.read()
        expect(report.manifest).toBeUndefined()
        expect(report.manifestError).toBeUndefined()
        expect(report.drift).toEqual([])
      }).pipe(
        Effect.provide(layer({ directory: tmp.path, projectDirectory: tmp.path, calls: [] })),
      )
    }),
  )

  it.effect("finds the manifest upward from the working directory and reports drift", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const workdir = path.join(tmp.path, "packages", "app")
      yield* Effect.promise(() => fs.mkdir(workdir, { recursive: true }))
      yield* Effect.promise(() => fs.writeFile(path.join(tmp.path, "bun.lock"), ""))
      const filepath = yield* Effect.promise(() => writeManifest(tmp.path, manifest))
      yield* Effect.gen(function* () {
        const service = yield* ProjectEnvironment.Service
        const report = yield* service.read()
        expect(report.manifestPath).toBe(filepath)
        expect(report.manifest?.commands?.test).toBe("npm test")
        expect(report.observed.packageManager).toBe("bun")
        expect(report.observed.lockfile).toBe(path.join(tmp.path, "bun.lock"))
        expect(report.observed.tools.bun).toBe("1.4.4")
        expect(report.drift).toEqual([
          { field: "toolchain.packageManager", expected: "pnpm", actual: "bun" },
          { field: "toolchain.runtime", expected: "node", actual: "bun" },
          { field: "toolchain.versions.bun", expected: "1.0.0", actual: "1.4.4" },
          { field: "commands.test", expected: "pnpm", actual: "npm" },
        ])
      }).pipe(
        Effect.provide(
          layer({ directory: workdir, projectDirectory: tmp.path, calls: [], versions: { bun: "1.4.4" } }),
        ),
      )
    }),
  )

  it.effect("reports an invalid manifest without failing the session", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.promise(() => writeManifest(tmp.path, { schemaVersion: 2 }))
      yield* Effect.gen(function* () {
        const service = yield* ProjectEnvironment.Service
        const report = yield* service.read()
        expect(report.manifest).toBeUndefined()
        expect(report.manifestError).toContain("Invalid environment manifest")
        expect(report.drift).toEqual([])
      }).pipe(
        Effect.provide(layer({ directory: tmp.path, projectDirectory: tmp.path, calls: [] })),
      )
    }),
  )

  it.effect("invalidates the cached report when the manifest changes", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const filepath = yield* Effect.promise(() => writeManifest(tmp.path, manifest))
      const config = yield* Layer.build(Config.testLayer())
      const emitChange = Context.get(config, Config.Test).emitChange
      yield* Effect.gen(function* () {
        const service = yield* ProjectEnvironment.Service
        expect((yield* service.read()).manifest?.commands?.test).toBe("npm test")
        yield* Effect.promise(() =>
          writeManifest(tmp.path, { ...manifest, commands: { test: "pnpm test" }, toolchain: undefined }),
        )
        yield* Effect.yieldNow
        yield* emitChange({ type: "update", path: filepath })
        const report = yield* service.read()
        expect(report.manifest?.commands?.test).toBe("pnpm test")
        expect(report.drift).toEqual([])
      }).pipe(
        Effect.provide(
          layer({ directory: tmp.path, projectDirectory: tmp.path, calls: [], config: Layer.succeedContext(config) }),
        ),
      )
    }),
  )

  it.effect("marks the project initialized through Project.Service", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const calls: string[] = []
      yield* Effect.gen(function* () {
        const service = yield* ProjectEnvironment.Service
        yield* service.markInitialized()
        expect(calls).toEqual([Project.ID.global])
      }).pipe(
        Effect.provide(layer({ directory: tmp.path, projectDirectory: tmp.path, calls })),
      )
    }),
  )
})
