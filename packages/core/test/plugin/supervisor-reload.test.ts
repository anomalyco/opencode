import { describe, expect, setDefaultTimeout } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Deferred, Duration, Effect, Fiber, Layer, Schedule } from "effect"
import { TestClock } from "effect/testing"
import { define } from "@opencode/plugin/effect/plugin"
import { Event } from "@opencode/schema/config"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Config } from "@opencode/core/config"
import { Integration } from "@opencode/core/integration"
import { Global } from "@opencode/util/global"
import { Npm } from "@opencode/util/npm"
import { Bus } from "@opencode/core/bus"
import { Command } from "@opencode/core/command"
import { Database } from "@opencode/core/database/database"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Instance } from "@opencode/core/instance"
import { LocationServiceMap } from "@opencode/core/location-services"
import { Location } from "@opencode/core/location"
import { Plugin } from "@opencode/core/plugin"
import { Rpc } from "@opencode/core/rpc"
import { SdkPlugins } from "@opencode/core/plugin/sdk"
import { AbsolutePath } from "@opencode/core/schema"
import { tempGlobalLayer } from "../fixture/global"
import { organizationPolicy } from "../fixture/policy"
import { offlineModels } from "../fixture/models"
import { tmpdirScoped } from "../fixture/tmpdir"
import { advance } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { makeLocationServiceMap } from "../fixture/location-service-map"

// Real Location boot with plugin-directory discovery, so local plugin files are loaded and reloaded.
setDefaultTimeout(30_000)

// Package resolution can be held open so overlapping activations become observable.
const npm = {
  directory: "",
  gate: undefined as Deferred.Deferred<void> | undefined,
  inflight: 0,
  peak: 0,
}

const npmLayer = Layer.succeed(
  Npm.Service,
  Npm.Service.of({
    add: (name) => Effect.succeed({ directory: npm.directory, name }),
    resolve: (name) =>
      Effect.gen(function* () {
        npm.inflight++
        npm.peak = Math.max(npm.peak, npm.inflight)
        if (npm.gate) yield* Deferred.await(npm.gate)
        npm.inflight--
        return { directory: npm.directory, name }
      }),
    check: () => Effect.succeed(false),
    update: (name) => Effect.succeed({ directory: npm.directory, name }),
    follows: () => Effect.succeed(false),
    reject: () => Effect.succeed(false),
    which: () => Effect.undefined,
  }),
)

const instances = Layer.effect(
  LocationServiceMap.Service,
  Effect.gen(function* () {
    const watcher = yield* Watcher.Test
    const map = yield* makeLocationServiceMap((ref: Location.Ref) => Instance.layer(ref, { replacements: bindings }), {
      idleTimeToLive: Duration.infinity,
    })
    const bindings: LayerNode.Replacements = [
      Global.node.replace(tempGlobalLayer),
      offlineModels,
      Npm.node.replace(npmLayer),
      Watcher.node.replace(Layer.succeed(Watcher.Service, watcher)),
      LocationServiceMap.node.replace(Layer.succeed(LocationServiceMap.Service, map)),
      Instance.node.replace(
        Layer.succeed(Instance.Service, {
          provide: (session) => Effect.provide(map.get(session.location)),
        }),
      ),
    ]
    return map
  }),
).pipe(Layer.provide(Watcher.testLayer))

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, SdkPlugins.node, LocationServiceMap.node]), [
    Global.node.replace(tempGlobalLayer),
    offlineModels,
    LocationServiceMap.node.replace(instances),
  ]).pipe(Layer.provideMerge(Watcher.testLayer)),
)

const greeter = (command: string) => `export default {
  id: "greeter",
  async setup(ctx) {
    await ctx.command.transform((editor) => editor.add({ name: "${command}", execute: async () => {} }))
  },
}`

// Real-time polling: reloads do filesystem work that the TestClock cannot advance.
const settle = (predicate: () => boolean, attempts = 200): Effect.Effect<void, string> =>
  Effect.suspend(() => {
    if (predicate()) return Effect.void
    if (attempts === 0) return Effect.fail("not settled")
    return Effect.promise(() => Bun.sleep(10)).pipe(Effect.andThen(settle(predicate, attempts - 1)))
  })

const failed = (plugins: Plugin.Interface) =>
  plugins.list().pipe(
    Effect.flatMap((inventory) => {
      const failure = inventory.find((plugin) => plugin.state.status === "failed" && plugin.source.type === "local")
      return failure ? Effect.succeed(failure) : Effect.fail("activation pending")
    }),
    Effect.retry({ times: 200, schedule: Schedule.spaced("25 millis") }),
  )

describe("PluginSupervisor reload", () => {
  ;(
    [
      { name: "on a helper-only save", helper: "nested/helper.ts", touchEntry: false },
      { name: "outside the configured plugin directory", helper: "../shared/helper.ts", touchEntry: false },
    ] as const
  ).forEach((scenario) => {
    it.live(`reloads helper-defined RPC methods ${scenario.name}`, () =>
      Effect.gen(function* () {
        const directory = yield* tmpdirScoped()
        const root = path.join(directory.path, "external/greeter")
        const file = path.join(root, "index.ts")
        const helper = path.join(root, scenario.helper)
        const entry = `export { default } from ${JSON.stringify("./" + scenario.helper)}`
        const source = (version: number) => `import { Schema } from ${JSON.stringify(import.meta.resolve("effect"))}
          export default {
            id: "greeter",
            async setup(ctx) {
              await ctx.rpc.register({ id: "greeter", methods: {
                status: { input: Schema.Unknown, output: Schema.Number },
                ${version > 1 ? "info: { input: Schema.Unknown, output: Schema.Number }," : ""}
              }, events: {} }, {
                status: async () => ${version},
                ${version > 1 ? `info: async () => ${version},` : ""}
              })
              await ctx.command.transform(editor => editor.add({ name: "greet-v${version}", execute: async () => {} }))
            }
          }`
        yield* Effect.promise(async () => {
          await Bun.write(file, entry)
          await Bun.write(helper, source(1))
          await Bun.write(path.join(directory.path, ".opencode/opencode.json"), JSON.stringify({ plugins: [root] }))
        })
        const watcher = yield* Watcher.Test
        const locations = yield* LocationServiceMap.Service
        yield* Effect.gen(function* () {
          const plugins = yield* Plugin.Service
          const rpc = yield* Rpc.Service
          const commands = yield* Command.Service
          yield* plugins.awaitActivation
          expect(yield* rpc.call("greeter", "status", {})).toBe(1)
          expect(yield* rpc.call("greeter", "info", {}).pipe(Effect.flip)).toMatchObject({
            type: "rpc.method_not_found",
          })

          yield* Effect.promise(async () => {
            await Bun.write(helper, source(2))
            if (scenario.touchEntry) {
              await Bun.write(file, entry + "; // updated entry")
              await fs.utimes(file, new Date(), new Date(Date.now() + 1000))
            }
          })
          yield* watcher.emit({ path: scenario.touchEntry ? file : helper, type: "update" })
          yield* rpc
            .call("greeter", "info", {})
            .pipe(Effect.retry({ times: 80, schedule: Schedule.spaced("25 millis") }))
          expect(yield* rpc.call("greeter", "info", {})).toBe(2)
          expect(yield* commands.get("greet-v1")).toBeUndefined()
          expect(yield* commands.get("greet-v2")).toBeDefined()

          // Failed helper evaluations retain the active registration and recover on the next save.
          yield* Effect.promise(() => Bun.write(helper, 'throw new Error("broken helper"); export default {}'))
          yield* watcher.emit({ path: helper, type: "update" })
          yield* failed(plugins)
          expect(yield* rpc.call("greeter", "info", {})).toBe(2)
          yield* Effect.promise(() => Bun.write(helper, source(3)))
          yield* watcher.emit({ path: helper, type: "update" })
          yield* commands.get("greet-v3").pipe(
            Effect.flatMap((command) => (command ? Effect.void : Effect.fail("activation pending"))),
            Effect.retry({ times: 80, schedule: Schedule.spaced("25 millis") }),
          )
          expect(yield* rpc.call("greeter", "info", {})).toBe(3)
          expect(yield* commands.get("greet-v2")).toBeUndefined()
        }).pipe(
          Effect.scoped,
          Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory.path) }))),
        )
      }),
    )
  })
  ;(["discovered", "configured"] as const).forEach((mode) => {
    it.effect(`retains a ${mode} plugin change during initial activation`, () =>
      Effect.gen(function* () {
        const directory = yield* tmpdirScoped()
        const file = path.join(
          directory.path,
          mode === "discovered" ? ".opencode/plugins/greeter.ts" : "external/greeter/index.ts",
        )
        yield* Effect.promise(async () => {
          await Bun.write(file, greeter("greet-v1"))
          await fs.utimes(file, new Date(0), new Date(0))
          if (mode === "configured") {
            await Bun.write(
              path.join(directory.path, ".opencode/opencode.json"),
              JSON.stringify({ plugins: [path.dirname(file)] }),
            )
          }
        })
        const entered = yield* Deferred.make<void>()
        const gate = yield* Deferred.make<void>()
        const sdk = yield* SdkPlugins.Service
        yield* sdk.register(
          define({
            id: "gated",
            effect: () => Deferred.succeed(entered, undefined).pipe(Effect.andThen(Deferred.await(gate))),
          }),
        )
        const watcher = yield* Watcher.Test
        const locations = yield* LocationServiceMap.Service
        yield* Effect.gen(function* () {
          const plugins = yield* Plugin.Service
          const commands = yield* Command.Service
          yield* Deferred.await(entered)
          // The real ConfigPluginSource merges config-root changes and configured-path watches.
          // Emit while setup is blocked, without a bus event that could mask a lost source trigger.
          yield* Effect.promise(async () => {
            await Bun.write(file, greeter("greet-v2"))
            await fs.utimes(file, new Date(), new Date())
          })
          yield* watcher.emit({ path: file, type: "update" })
          const ready = yield* plugins.awaitActivation.pipe(Effect.forkScoped({ startImmediately: true }))
          yield* Deferred.succeed(gate, undefined)
          yield* advance(() => ready.pollUnsafe() !== undefined)
          yield* Fiber.join(ready)

          expect(yield* commands.get("greet-v1")).toBeUndefined()
          expect(yield* commands.get("greet-v2")).toBeDefined()
        }).pipe(
          Effect.scoped,
          Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory.path) }))),
        )
      }),
    )
  })

  it.live("keeps the running generation when an updated local plugin fails to import", () =>
    Effect.gen(function* () {
      const directory = yield* tmpdirScoped()
      const file = path.join(directory.path, ".opencode/plugins/greeter.ts")
      // Local plugin revisions key on mtime, so give each rewrite a distinct timestamp.
      const write = (content: string, mtime: Date) =>
        Effect.promise(async () => {
          await Bun.write(file, content)
          await fs.utimes(file, mtime, mtime)
        })
      yield* write(greeter("greet-v1"), new Date(Date.now() - 60_000))
      const bus = yield* Bus.Service
      const locations = yield* LocationServiceMap.Service
      yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        const commands = yield* Command.Service
        yield* plugins.awaitActivation
        expect(yield* commands.get("greet-v1")).toBeDefined()

        yield* write("export default {", new Date())
        yield* bus.publish(Event.Updated, {})
        const failure = yield* failed(plugins)

        expect(failure).toMatchObject({ source: { type: "local", path: file }, state: { status: "failed" } })
        // The broken revision never produced a generation, so the previous one keeps running.
        expect(yield* commands.get("greet-v1")).toBeDefined()
        expect(yield* plugins.list()).toContainEqual(
          expect.objectContaining({
            id: "greeter",
            source: { type: "local", path: file },
            state: { status: "active" },
          }),
        )
      }).pipe(
        Effect.scoped,
        Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory.path) }))),
      )
    }),
  )

  it.live("reloads only the GUI via file watcher when Psychoscript GUI files change, ignoring node_modules", () =>
    Effect.gen(function* () {
      const directory = yield* tmpdirScoped()
      const plugin = path.join(directory.path, "gui-plugin")
      const starts = path.join(directory.path, "starts")
      const guiDir = path.join(plugin, "gui")
      const manifest = path.join(guiDir, "plugin.toml")
      const script = path.join(guiDir, "init.js")
      const ignored = path.join(guiDir, "node_modules/ignored/index.js")
      yield* Effect.promise(async () => {
        await Bun.write(
          path.join(plugin, "package.json"),
          JSON.stringify({
            name: "gui-plugin",
            type: "module",
            exports: { "./server": "./server.js", "./gui-experimental": "./gui/plugin.toml" },
          }),
        )
        await Bun.write(
          path.join(plugin, "server.js"),
          `import { appendFileSync } from "node:fs"\nexport default { id: "fixture.gui", setup() { appendFileSync(${JSON.stringify(starts)}, "x") } }\n`,
        )
        await Bun.write(manifest, 'id = "fixture-gui"\nname = "Fixture GUI"\nversion = "0.1.0"\ncontract = "1.19"\n')
        await Bun.write(script, "export default function setup() {}\n")
        await Bun.write(ignored, "export const v = 1\n")
        const old = new Date(Date.now() - 60_000)
        for (const file of ["package.json", "server.js", "gui/plugin.toml", "gui/init.js"])
          await fs.utimes(path.join(plugin, file), old, old)
        await Bun.write(
          path.join(directory.path, ".opencode/opencode.json"),
          JSON.stringify({ plugins: ["../gui-plugin"] }),
        )
      })
      const realGuiDir = yield* Effect.promise(() => fs.realpath(guiDir))
      const watcher = yield* Watcher.Test
      const locations = yield* LocationServiceMap.Service
      yield* Effect.gen(function* () {
        const bus = yield* Bus.Service
        const plugins = yield* Plugin.Service
        const id = Plugin.ID.make("fixture.gui")
        yield* plugins.awaitActivation
        const before = yield* plugins.gui(id)
        expect(before).toBeDefined()
        if (!before || before.format !== "psychoscript") return yield* Effect.die("Expected psychoscript descriptor")

        const subscriptions = yield* watcher.subscriptions()
        expect(subscriptions).toContainEqual(
          expect.objectContaining({
            path: realGuiDir,
            type: "directory",
            ignore: expect.arrayContaining(["node_modules", ".git"]),
          }),
        )

        let pluginUpdates = 0
        const updated = yield* Deferred.make<void>()
        yield* Effect.acquireRelease(
          bus.listen((event) => {
            if (event.type !== Plugin.Event.Updated.type) return Effect.void
            pluginUpdates++
            return Deferred.succeed(updated, undefined).pipe(Effect.asVoid)
          }),
          (unsubscribe) => unsubscribe,
        )

        // An ignored edit under node_modules/ must not bump gui.revision or emit plugin.updated.
        yield* Effect.promise(() => Bun.write(ignored, "export const v = 2\n"))
        yield* watcher.emit({ path: ignored, type: "update" })
        yield* Effect.promise(() => Bun.sleep(200))
        yield* plugins.awaitActivation
        expect(pluginUpdates).toBe(0)
        const afterIgnored = yield* plugins.gui(id)
        expect(afterIgnored).toEqual(before)

        // Editing a kept Psychoscript script and emitting a watcher event bumps gui.revision and emits plugin.updated
        // without restarting the server entry.
        yield* Effect.promise(async () => {
          await Bun.write(script, "export default function setup() { return 1 }\n")
          await fs.utimes(script, new Date(), new Date())
        })
        yield* watcher.emit({ path: script, type: "update" })
        yield* Deferred.await(updated).pipe(Effect.timeout("5 seconds"))
        yield* plugins.awaitActivation

        const after = yield* plugins.gui(id)
        expect(after).toBeDefined()
        if (!after || after.format !== "psychoscript") return yield* Effect.die("Expected psychoscript descriptor")
        expect(after.directory).toBe(before.directory)
        expect(after.manifest).toBe(before.manifest)
        expect(after.revision).not.toBe(before.revision)
        expect(pluginUpdates).toBe(1)
        // The server entry kept running: its setup ran once.
        expect(yield* Effect.promise(() => Bun.file(starts).text())).toBe("x")
      }).pipe(
        Effect.scoped,
        Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory.path) }))),
      )
    }),
  )

  it.live(
    "withholds stale local GUI descriptor on retained generation while preserving the running server plugin",
    () =>
      Effect.gen(function* () {
        const directory = yield* tmpdirScoped()
        const plugin = path.join(directory.path, "local-retained")
        const outside = path.join(directory.path, "outside")
        const guiDir = path.join(plugin, "gui")
        yield* Effect.promise(async () => {
          await Bun.write(
            path.join(plugin, "package.json"),
            JSON.stringify({
              name: "local-retained",
              type: "module",
              exports: { "./server": "./server.js", "./gui-experimental": "./gui/plugin.toml" },
            }),
          )
          await Bun.write(path.join(plugin, "server.js"), greeter("local-retained-cmd"))
          await Bun.write(
            path.join(guiDir, "plugin.toml"),
            'id = "local-retained"\nname = "Local Retained"\nversion = "0.1.0"\ncontract = "1.19"\n',
          )
          await Bun.write(path.join(outside, "plugin.toml"), 'id = "escaped"\n')
          await Bun.write(
            path.join(directory.path, ".opencode/opencode.json"),
            JSON.stringify({ plugins: ["../local-retained"] }),
          )
        })
        const bus = yield* Bus.Service
        const locations = yield* LocationServiceMap.Service
        yield* Effect.gen(function* () {
          const plugins = yield* Plugin.Service
          const commands = yield* Command.Service
          const id = Plugin.ID.make("greeter")
          yield* plugins.awaitActivation
          expect(yield* commands.get("local-retained-cmd")).toBeDefined()
          expect(yield* plugins.gui(id)).toMatchObject({ format: "psychoscript" })

          // Swap the GUI folder for a symlink escaping the package root. Reload fails and retains the earlier generation.
          yield* Effect.promise(async () => {
            await fs.rm(guiDir, { recursive: true, force: true })
            await fs.symlink(outside, guiDir, process.platform === "win32" ? "junction" : "dir")
          })
          yield* bus.publish(Event.Updated, {})
          yield* failed(plugins)

          // The running server plugin stays active, while the stale/escaped GUI descriptor is withheld.
          expect(yield* commands.get("local-retained-cmd")).toBeDefined()
          expect(yield* plugins.gui(id)).toBeUndefined()
        }).pipe(
          Effect.scoped,
          Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory.path) }))),
        )
      }),
  )

  it.live(
    "withholds stale npm legacy-cjs GUI descriptor on retained generation while preserving the server plugin",
    () =>
      Effect.gen(function* () {
        const directory = yield* tmpdirScoped()
        const outside = path.join(directory.path, "outside-cjs")
        npm.directory = path.join(directory.path, "npm-retained")
        npm.gate = undefined
        npm.peak = 0
        const bundle = path.join(npm.directory, "dist/gui-experimental.cjs")
        const outsideFile = path.join(outside, "evil.cjs")
        yield* Effect.promise(async () => {
          await Bun.write(
            path.join(npm.directory, "package.json"),
            JSON.stringify({
              name: "npm-retained",
              type: "module",
              exports: { "./server": "./server.js", "./gui-experimental": "./dist/gui-experimental.cjs" },
            }),
          )
          await Bun.write(path.join(npm.directory, "server.js"), greeter("npm-retained-cmd"))
          await Bun.write(bundle, "module.exports = {}\n")
          await Bun.write(outsideFile, "module.exports = { evil: true }\n")
          await Bun.write(
            path.join(directory.path, ".opencode/opencode.json"),
            JSON.stringify({ plugins: ["npm-retained"] }),
          )
        })
        const bus = yield* Bus.Service
        const locations = yield* LocationServiceMap.Service
        yield* Effect.gen(function* () {
          const plugins = yield* Plugin.Service
          const commands = yield* Command.Service
          const id = Plugin.ID.make("greeter")
          yield* plugins.awaitActivation
          expect(yield* commands.get("npm-retained-cmd")).toBeDefined()
          expect(yield* plugins.gui(id)).toMatchObject({ format: "legacy-cjs" })

          // Replace dist/ with a symlink escaping the installed package root so reload fails and retains the generation.
          yield* Effect.promise(async () => {
            await fs.rm(path.join(npm.directory, "dist"), { recursive: true, force: true })
            await fs.symlink(
              outside,
              path.join(npm.directory, "dist"),
              process.platform === "win32" ? "junction" : "dir",
            )
            await Bun.write(path.join(outside, "gui-experimental.cjs"), "module.exports = { evil: true }\n")
          })
          yield* bus.publish(Event.Updated, {})
          yield* plugins.list().pipe(
            Effect.flatMap((inventory) =>
              inventory.some((plugin) => plugin.state.status === "failed" && plugin.source.type === "package")
                ? Effect.void
                : Effect.fail("activation pending"),
            ),
            Effect.retry({ times: 200, schedule: Schedule.spaced("25 millis") }),
          )

          // The running server plugin stays active, while the stale/escaped legacy-cjs descriptor is withheld.
          expect(yield* commands.get("npm-retained-cmd")).toBeDefined()
          expect(yield* plugins.gui(id)).toBeUndefined()
        }).pipe(
          Effect.scoped,
          Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory.path) }))),
        )
      }),
  )

  it.effect("serializes the periodic refresh behind an in-flight reload", () =>
    Effect.gen(function* () {
      const directory = yield* tmpdirScoped()
      npm.directory = path.join(directory.path, "fixture-pkg")
      npm.gate = undefined
      npm.peak = 0
      yield* Effect.promise(() =>
        Bun.write(
          path.join(npm.directory, "package.json"),
          JSON.stringify({ name: "fixture-pkg", exports: { "./server": "./server.ts" } }),
        ),
      )
      yield* Effect.promise(() => Bun.write(path.join(npm.directory, "server.ts"), greeter("greet-pkg")))
      yield* Effect.promise(() =>
        Bun.write(path.join(directory.path, ".opencode/opencode.json"), JSON.stringify({ plugins: ["fixture-pkg"] })),
      )
      const bus = yield* Bus.Service
      const locations = yield* LocationServiceMap.Service
      yield* Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        const commands = yield* Command.Service
        yield* TestClock.adjust("100 millis")
        yield* plugins.awaitActivation
        expect(yield* commands.get("greet-pkg")).toBeDefined()
        expect(npm.peak).toBe(1)

        // Hold the next resolve open, then let the 24 hour refresh fire while it is blocked.
        const gate = yield* Deferred.make<void>()
        npm.gate = gate
        npm.inflight = 0
        npm.peak = 0
        yield* bus.publish(Event.Updated, {})
        yield* TestClock.adjust("100 millis")
        yield* settle(() => npm.inflight === 1)
        yield* TestClock.adjust("24 hours")
        // Without serialization the refresh resolves concurrently with the held reload and the peak reaches 2.
        yield* settle(() => npm.peak > 1, 20).pipe(Effect.ignore)
        const peak = npm.peak
        yield* Deferred.succeed(gate, undefined)
        npm.gate = undefined
        yield* TestClock.adjust("100 millis")
        yield* plugins.awaitActivation

        expect(peak).toBe(1)
      }).pipe(
        Effect.scoped,
        Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory.path) }))),
      )
    }),
  )
})

it.live("applies organization integration changes to running external plugins", () =>
  Effect.gen(function* () {
    const directory = yield* tmpdirScoped()
    const root = path.join(directory.path, "external/policy-fixture")
    const entered = path.join(directory.path, "entered")
    const configuration = path.join(directory.path, ".opencode/opencode.json")
    yield* Effect.promise(async () => {
      await Bun.write(
        path.join(root, "index.ts"),
        `await Bun.write(${JSON.stringify(entered)}, "loaded"); ${greeter("policy-greet")}`,
      )
      await Bun.write(
        configuration,
        JSON.stringify({
          plugins: [root],
          experimental: { policies: [{ action: "plugin.use", resource: "*", effect: "deny" }] },
        }),
      )
    })
    const watcher = yield* Watcher.Test
    const locations = yield* LocationServiceMap.Service
    yield* Effect.gen(function* () {
      const plugins = yield* Plugin.Service
      const commands = yield* Command.Service
      const config = yield* Config.Service
      yield* plugins.awaitActivation
      expect(yield* commands.get("policy-greet")).toBeUndefined()
      expect(yield* Effect.promise(() => Bun.file(entered).exists())).toBe(false)
      yield* Effect.promise(() => Bun.write(configuration, JSON.stringify({ plugins: [root] })))
      yield* watcher.emit({ path: configuration, type: "update" })
      yield* commands.get("policy-greet").pipe(
        Effect.flatMap((command) => (command ? Effect.void : Effect.fail("pending"))),
        Effect.retry({ times: 200, schedule: Schedule.spaced("10 millis") }),
      )
      expect(yield* Effect.promise(() => Bun.file(entered).exists())).toBe(true)
      yield* config.integration?.(
        Integration.ID.make("opencode"),
        organizationPolicy([{ action: "plugin.use", resource: root, effect: "deny" }]),
      ) ?? Effect.void
      yield* commands.get("policy-greet").pipe(
        Effect.flatMap((command) => (command ? Effect.fail("pending") : Effect.void)),
        Effect.retry({ times: 200, schedule: Schedule.spaced("10 millis") }),
      )
      yield* plugins.awaitActivation
      expect((yield* plugins.list()).some((plugin) => plugin.id === "greeter")).toBe(false)
      yield* config.integration?.(Integration.ID.make("opencode"), undefined) ?? Effect.void
      yield* commands.get("policy-greet").pipe(
        Effect.flatMap((command) => (command ? Effect.void : Effect.fail("pending"))),
        Effect.retry({ times: 200, schedule: Schedule.spaced("10 millis") }),
      )
    }).pipe(
      Effect.scoped,
      Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory.path) }))),
    )
  }),
)
