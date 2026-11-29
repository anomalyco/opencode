import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Duration, Effect, Layer, Stream } from "effect"
import { App } from "@opencode/core/app"
import { ConfigPluginSource } from "@opencode/core/config/plugin/source"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Instance } from "@opencode/core/instance"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-services"
import { Plugin } from "@opencode/core/plugin"
import { SdkPlugins } from "@opencode/core/plugin/sdk"
import { Reference } from "@opencode/core/reference"
import { AbsolutePath } from "@opencode/core/schema"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Npm } from "@opencode/util/npm"
import { Bus } from "../../src/bus"
import { Database } from "../../src/database/database"
import { tempGlobalLayer } from "../fixture/global"
import { offlineModels } from "../fixture/models"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"

const unexpected = (pkg: string) =>
  Effect.fail(new Npm.InstallFailedError({ add: [pkg], dir: "", cause: new Error(`Unexpected Npm call: ${pkg}`) }))

const instances = makeGlobalNode({
  service: LocationServiceMap.Service,
  layer: Layer.effect(
    LocationServiceMap.Service,
    Effect.gen(function* () {
      const global = yield* Global.Service
      const map = yield* LocationServiceMap.make(
        (ref: Location.Ref) => Instance.layer(ref, { discovery: false, replacements: bindings }),
        { idleTimeToLive: Duration.infinity },
      )
      const bindings: LayerNode.Replacements = [
        App.node.replace(App.configured({ channel: "dev" })),
        Global.node.replace(Layer.succeed(Global.Service, global)),
        offlineModels,
        ConfigPluginSource.node.replace(
          Layer.succeed(
            ConfigPluginSource.Service,
            ConfigPluginSource.Service.of({ operations: () => Effect.succeed([]), changes: () => Stream.never }),
          ),
        ),
        Npm.node.replace(
          Layer.succeed(
            Npm.Service,
            Npm.Service.of({
              add: unexpected,
              resolve: (name) => Effect.succeed({ directory: "", name }),
              check: () => Effect.succeed(false),
              update: unexpected,
              follows: () => Effect.succeed(false),
              reject: () => Effect.succeed(false),
              which: () => Effect.undefined,
            }),
          ),
        ),
        LocationServiceMap.node.replace(Layer.succeed(LocationServiceMap.Service, map)),
        Instance.node.replace(
          Layer.succeed(Instance.Service, { provide: (session) => Effect.provide(map.get(session.location)) }),
        ),
      ]
      return map
    }),
  ),
  deps: [Global.node],
})

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([Global.node, Database.node, Bus.node, SdkPlugins.node, LocationServiceMap.node]),
    [Global.node.replace(tempGlobalLayer), offlineModels, LocationServiceMap.node.replace(instances)],
  ),
)

const references = (directory: string) =>
  Effect.gen(function* () {
    const locations = yield* LocationServiceMap.Service
    return yield* Effect.gen(function* () {
      const plugins = yield* Plugin.Service
      yield* plugins.awaitActivation
      const service = yield* Reference.Service
      const location = yield* Location.Service
      return { list: yield* service.list(), project: location.project.id }
    }).pipe(
      Effect.scoped,
      Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory) }))),
    )
  })

describe("HomeMemoryPlugin", () => {
  it.live("gives sessions across projects the same global memory workspace", () =>
    Effect.gen(function* () {
      const project = yield* tmpdirScoped()
      const homeResult = yield* references(Global.Path.home)
      const projectResult = yield* references(project.path)
      const homeMemory = homeResult.list.find((reference) => reference.name === "memory")
      const projectMemory = projectResult.list.find((reference) => reference.name === "memory")
      const directory = homeMemory?.path ?? ""

      expect(directory.endsWith(path.join("data", "memory"))).toBe(true)
      expect(projectMemory?.path).toBe(homeMemory?.path)
      expect(homeMemory?.description).toContain(path.join(directory, "memory", "projects"))
      expect(homeMemory?.description).toContain(path.join(directory, "scripts"))
      expect(homeMemory?.description).toContain(path.join("config", "skills", "<name>", "SKILL.md"))

      const folders = yield* Effect.promise(() => fs.readdir(directory))
      expect(folders.toSorted()).toEqual(["docs", "memory", "scripts"])
      const memoryFolders = yield* Effect.promise(() => fs.readdir(path.join(directory, "memory")))
      expect(memoryFolders).toContain("projects")
    }).pipe(Effect.provideService(Flag.Overrides, undefined)),
  )

  it.live("migrates an existing per-project memory folder into memory/ and removes the legacy folder", () =>
    Effect.gen(function* () {
      const global = yield* Global.Service
      const root = path.join(global.data, "memory")
      const legacy = path.join(root, "f808224f276e4226298120c7aa1c62b1991fc779")
      yield* Effect.promise(async () => {
        await fs.mkdir(path.join(legacy, "memory", "people"), { recursive: true })
        await fs.mkdir(path.join(legacy, "docs"), { recursive: true })
        await fs.mkdir(path.join(legacy, "scripts"), { recursive: true })
        await fs.writeFile(path.join(legacy, "memory", "index.md"), "index")
        await fs.writeFile(path.join(legacy, "memory", "people", "liz.md"), "liz")
        await fs.writeFile(path.join(legacy, "docs", "notes.md"), "doc")
        await fs.writeFile(path.join(legacy, "scripts", "run.sh"), "#!/bin/sh\n")
      })

      const project = yield* tmpdirScoped()
      const result = yield* references(project.path)
      const directory = result.list.find((reference) => reference.name === "memory")?.path ?? ""

      expect(directory).toBe(root)
      const read = (relative: string) => Effect.promise(() => fs.readFile(path.join(directory, relative), "utf8"))
      expect(yield* read(path.join("memory", "index.md"))).toBe("index")
      expect(yield* read(path.join("memory", "people", "liz.md"))).toBe("liz")
      expect(yield* read(path.join("docs", "notes.md"))).toBe("doc")
      expect(yield* read(path.join("scripts", "run.sh"))).toBe("#!/bin/sh\n")

      const topLevel = yield* Effect.promise(() => fs.readdir(directory))
      expect(topLevel.toSorted()).toEqual(["docs", "memory", "scripts"])
    }).pipe(Effect.provideService(Flag.Overrides, undefined)),
  )

  it.live("leaves non-legacy folders alone and preserves clashing files during migration", () =>
    Effect.gen(function* () {
      const global = yield* Global.Service
      const root = path.join(global.data, "memory")
      const legacy = path.join(root, "f808224f276e4226298120c7aa1c62b1991fc779")
      yield* Effect.promise(async () => {
        await fs.mkdir(path.join(root, "archive", "docs"), { recursive: true })
        await fs.writeFile(path.join(root, "archive", "docs", "plan.md"), "keep")
        await fs.mkdir(path.join(root, "memory"), { recursive: true })
        await fs.writeFile(path.join(root, "memory", "index.md"), "shared")
        await fs.mkdir(path.join(legacy, "memory"), { recursive: true })
        await fs.writeFile(path.join(legacy, "memory", "index.md"), "legacy")
        await fs.writeFile(path.join(legacy, "memory", "extra.md"), "extra")
      })

      const project = yield* tmpdirScoped()
      yield* references(project.path)

      const read = (file: string) => Effect.promise(() => fs.readFile(file, "utf8"))
      expect(yield* read(path.join(root, "archive", "docs", "plan.md"))).toBe("keep")
      expect(yield* read(path.join(root, "memory", "index.md"))).toBe("shared")
      expect(yield* read(path.join(root, "memory", "extra.md"))).toBe("extra")
      expect(yield* read(path.join(legacy, "memory", "index.md"))).toBe("legacy")
    }).pipe(Effect.provideService(Flag.Overrides, undefined)),
  )

  it.live("stays off when the flag is off", () =>
    Effect.gen(function* () {
      const project = yield* tmpdirScoped()
      const homeResult = yield* references(Global.Path.home)
      const projectResult = yield* references(project.path)
      expect(homeResult.list.map((reference) => reference.name)).not.toContain("memory")
      expect(projectResult.list.map((reference) => reference.name)).not.toContain("memory")
    }).pipe(Effect.provideService(Flag.Overrides, "-home_memory")),
  )
})
