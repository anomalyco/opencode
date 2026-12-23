import { expect } from "bun:test"
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "path"
import { Clock, Deferred, Effect, Exit, Fiber, Logger, Stream } from "effect"
import { TestClock } from "effect/testing"
import { Command } from "@opencode/core/command"
import { Bus } from "@opencode/core/bus"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { Rpc } from "@opencode/core/rpc"
import { Event } from "@opencode/schema/config"
import { PluginModule } from "@opencode/core/plugin/module"
import { Session } from "@opencode/core/session"
import { SessionSchema } from "@opencode/core/session/schema"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { fromPromise } from "@opencode/plugin/promise/adapter"
import { testEffect } from "./lib/effect"
import { PluginTestLayer } from "./plugin/fixture"

const it = testEffect(PluginTestLayer)

for (const scenario of [
  {
    name: "starts only the appended plugin",
    before: ["a", "b"],
    after: ["a", "b", "c"],
    expected: ["start:c:1"],
  },
  {
    name: "restarts the suffix after an insertion",
    before: ["a", "b", "c"],
    after: ["a", "x", "b", "c"],
    expected: ["stop:c:1", "stop:b:1", "start:x:1", "start:b:1", "start:c:1"],
  },
  {
    name: "restarts the suffix after a revision changes",
    before: ["a", "b", "c"],
    after: ["a", "b", "c"],
    updated: "b",
    expected: ["stop:c:1", "stop:b:1", "start:b:2", "start:c:1"],
  },
  {
    name: "stops only the removed trailing plugin",
    before: ["a", "b", "c"],
    after: ["a", "b"],
    expected: ["stop:c:1"],
  },
]) {
  it.effect(scenario.name, () =>
    Effect.gen(function* () {
      const plugins = yield* Plugin.Service
      const events: string[] = []
      const plugin = (id: string, revision = "1"): Plugin.Generation => ({
        id,
        revision,
        effect: () =>
          Effect.gen(function* () {
            events.push(`start:${id}:${revision}`)
            yield* Effect.addFinalizer(() => Effect.sync(() => events.push(`stop:${id}:${revision}`)))
          }),
      })

      yield* plugins.activate(scenario.before.map((id) => plugin(id)))
      events.length = 0
      yield* plugins.activate(scenario.after.map((id) => plugin(id, id === scenario.updated ? "2" : "1")))

      expect(events).toEqual(scenario.expected)
      expect((yield* plugins.list()).map((plugin) => plugin.id)).toEqual(scenario.after.map((id) => Plugin.ID.make(id)))
    }),
  )
}

it.effect("updates inventory metadata without restarting an unchanged generation", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    let loads = 0
    const plugin = {
      id: "metadata",
      revision: "1",
      source: { type: "package" as const, target: "fixture" },
      effect: () => Effect.sync(() => loads++),
    }

    yield* plugins.activate([plugin])
    yield* plugins.activate([{ ...plugin, source: { ...plugin.source, outdated: true } }])

    expect(loads).toBe(1)
    expect((yield* plugins.list())[0]?.source).toEqual({ type: "package", target: "fixture", outdated: true })
  }),
)

it.live("loads a local plugin with its configured options", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    yield* plugins.awaitActivation
    const modules = yield* PluginModule.make().pipe(Effect.provide(Watcher.testLayer))
    const definition = yield* modules.load({
      type: "add",
      target: path.join(import.meta.dir, "plugin/fixtures/greeting.ts"),
      options: { description: "Configured greeting" },
    })
    if ("pending" in definition || "blocked" in definition) return yield* Effect.die("Local plugin was not loaded")
    yield* plugins.activate([definition])

    expect(yield* commands.get("greet")).toMatchObject({ description: "Configured greeting" })
  }),
)

it.live("serves a local plugin's Psychoscript GUI manifest, and reloads it alone when only plugin.toml changes", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const bus = yield* Bus.Service
    yield* plugins.awaitActivation
    const directory = yield* Effect.acquireRelease(
      Effect.promise(() => mkdtemp(path.join(tmpdir(), "opencode-plugin-gui-"))),
      (directory) => Effect.promise(() => rm(directory, { recursive: true, force: true })),
    )
    const starts = path.join(directory, "starts")
    const manifest = 'id = "fixture-gui"\nname = "Fixture GUI"\nversion = "0.1.0"\ncontract = "1.19"\n'
    yield* Effect.promise(async () => {
      await writeFile(
        path.join(directory, "index.ts"),
        `import { appendFileSync } from "node:fs"\nexport default { id: "fixture.gui", setup() { appendFileSync(${JSON.stringify(starts)}, "x") } }`,
      )
      await writeFile(path.join(directory, "plugin.toml"), manifest)
    })
    const realDir = yield* Effect.promise(() => realpath(directory))
    const updates: string[] = []
    yield* Effect.acquireRelease(
      bus.listen((event) =>
        Effect.sync(() => void (event.type === Plugin.Event.Updated.type && updates.push(event.type))),
      ),
      (unsubscribe) => unsubscribe,
    )
    const modules = yield* PluginModule.make().pipe(Effect.provide(Watcher.testLayer))
    const load = Effect.gen(function* () {
      const definition = yield* modules.load({ type: "add", target: directory, options: { token: "secret" } })
      if ("pending" in definition || "blocked" in definition) return yield* Effect.die("Local plugin was not loaded")
      return definition
    })
    const first = yield* load
    yield* plugins.activate([first])
    const id = Plugin.ID.make("fixture.gui")

    expect((yield* plugins.list()).find((plugin) => plugin.id === id)?.features).toEqual({ server: true, gui: true })
    const served = yield* plugins.gui(id)
    expect(served).toMatchObject({
      directory: realDir,
      manifest: path.join(realDir, "plugin.toml"),
      // The GUI gets the options its server entry gets.
      options: { token: "secret" },
    })
    // Windows receive the revision, so it is opaque: the plugin's options never reach them.
    expect(served?.revision).toMatch(/^[0-9a-f]{64}$/)
    expect(served?.files).toBeUndefined()
    const withFiles = yield* plugins.gui(id, { includeFiles: true })
    expect(withFiles?.files?.map((f) => f.path)).toContain("plugin.toml")
    expect(withFiles?.revision).not.toBe(served?.revision)
    const unchanged = yield* plugins.gui(id, { includeFiles: true, revision: withFiles?.revision })
    expect(unchanged?.files).toBeUndefined()
    expect(unchanged?.revision).toBe(withFiles?.revision)
    const oversized = path.join(directory, "huge.js")
    yield* Effect.promise(() => writeFile(oversized, "x".repeat(2 * 1024 * 1024 + 1)))
    const overflow = yield* plugins.gui(id, { includeFiles: true }).pipe(
      Effect.ensuring(Effect.promise(() => rm(oversized, { force: true }))),
    )
    expect(overflow?.files).toBeUndefined()
    expect(overflow?.filesError).toBe("plugin file exceeds 2 MiB limit")
    expect(yield* plugins.gui(Plugin.ID.make("missing"))).toBeUndefined()

    // Editing only plugin.toml reloads the GUI without restarting the server entry.
    yield* Effect.promise(() => writeFile(path.join(directory, "plugin.toml"), `${manifest}# edited\n`))
    const edited = yield* load
    const published = updates.length
    yield* plugins.activate([edited])

    expect(edited.revision).toBe(first.revision)
    const afterManifest = (yield* plugins.gui(id))?.revision
    expect(afterManifest).not.toBe(served?.revision)
    expect(updates.length).toBe(published + 1)

    // Editing a GUI script inside the folder also bumps revision and publishes plugin.updated without restarting server.
    yield* Effect.promise(() => writeFile(path.join(directory, "init.js"), "// edited\n"))
    const scriptEdited = yield* load
    yield* plugins.activate([scriptEdited])
    expect(scriptEdited.revision).toBe(first.revision)
    expect((yield* plugins.gui(id))?.revision).not.toBe(afterManifest)
    expect(updates.length).toBe(published + 2)
    expect(yield* Effect.promise(() => Bun.file(starts).text())).toBe("x")
  }).pipe(Effect.scoped),
)

it.live("does not advertise, watch, or serve a local contract 2.x native TUI plugin as a GUI plugin", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    yield* plugins.awaitActivation
    const root = yield* Effect.acquireRelease(
      Effect.promise(() => mkdtemp(path.join(tmpdir(), "opencode-plugin-native-tui-"))),
      (directory) => Effect.promise(() => rm(directory, { recursive: true, force: true })),
    )
    const mixed = path.join(root, "mixed")
    const standalone = path.join(root, "standalone")
    yield* Effect.promise(async () => {
      await mkdir(mixed)
      await mkdir(standalone)
      await writeFile(path.join(mixed, "index.ts"), 'export default { id: "fixture.native", setup() {} }')
      await writeFile(path.join(mixed, "plugin.toml"), 'id = "fixture.native"\ncontract = "2.0"\n')
      await writeFile(path.join(mixed, "init.js"), "export default {}\n")
      await writeFile(path.join(standalone, "plugin.toml"), 'id = "fixture.standalone"\ncontract = "2.0"\n')
      await writeFile(path.join(standalone, "init.ts"), "export default {}\n")
    })
    const realMixed = yield* Effect.promise(() => realpath(mixed))
    const watcher = yield* Watcher.Test
    const modules = yield* PluginModule.make()
    const loaded = yield* modules.load({ type: "add", target: mixed, options: {} })
    if ("pending" in loaded || "blocked" in loaded) return yield* Effect.die("Local plugin was not loaded")
    yield* plugins.activate([loaded])
    const id = Plugin.ID.make("fixture.native")

    expect((yield* plugins.list()).find((plugin) => plugin.id === id)?.features).toEqual({ server: true })
    expect(yield* plugins.gui(id)).toBeUndefined()
    expect(yield* plugins.gui(id, { includeFiles: true })).toBeUndefined()
    expect(
      (yield* watcher.subscriptions()).some(
        (sub) => sub.type === "directory" && (sub.path === mixed || sub.path === realMixed),
      ),
    ).toBe(false)

    const missing = yield* modules.load({ type: "add", target: standalone, options: {} }).pipe(Effect.flip)
    expect(missing.message).toBe(`Plugin entrypoint not found: ${standalone}`)
    expect((yield* watcher.subscriptions()).some((sub) => sub.type === "directory")).toBe(false)
  }).pipe(Effect.provide(Watcher.testLayer), Effect.scoped),
)

it.live("warns and drops GUI on a legacy .cjs bundle without failing server plugin load", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    yield* plugins.awaitActivation
    const directory = yield* Effect.acquireRelease(
      Effect.promise(() => mkdtemp(path.join(tmpdir(), "opencode-plugin-legacy-gui-"))),
      (directory) => Effect.promise(() => rm(directory, { recursive: true, force: true })),
    )
    yield* Effect.promise(async () => {
      await writeFile(path.join(directory, "index.ts"), 'export default { id: "fixture.legacy", setup() {} }')
      await writeFile(path.join(directory, "gui-experimental.cjs"), "module.exports = {}")
    })
    const warnings: unknown[] = []
    const modules = yield* PluginModule.make().pipe(Effect.provide(Watcher.testLayer))
    const loaded = yield* modules.load({ type: "add", target: directory, options: { token: "secret" } }).pipe(
      Effect.provide(
        Logger.layer([
          Logger.make((entry) => {
            if (entry.logLevel === "Warn") warnings.push(entry.message)
          }),
        ]),
      ),
    )
    if ("pending" in loaded || "blocked" in loaded) return yield* Effect.die("Local plugin was not loaded")
    yield* plugins.activate([loaded])
    const id = Plugin.ID.make("fixture.legacy")

    expect((yield* plugins.list()).find((plugin) => plugin.id === id)).toMatchObject({
      state: { status: "active" },
      features: { server: true },
    })
    expect(yield* plugins.gui(id)).toBeUndefined()
    expect(warnings.some((msg) => JSON.stringify(msg).includes("legacy Electron .cjs GUI bundle"))).toBe(true)
  }).pipe(Effect.scoped),
)
it.effect("unloading a plugin removes its commands and runs cleanup", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    let cleaned = false
    yield* plugins.activate([
      {
        id: "greeting",
        revision: "1",
        effect: (ctx) =>
          Effect.gen(function* () {
            yield* Effect.addFinalizer(() =>
              Effect.sync(() => {
                cleaned = true
              }),
            )
            yield* ctx.command.transform((editor) => editor.add({ name: "greet", execute: () => Effect.void }))
          }),
      },
    ])
    expect(yield* commands.get("greet")).toBeDefined()
    expect(cleaned).toBe(false)

    yield* plugins.activate([])

    expect(yield* commands.get("greet")).toBeUndefined()
    expect(cleaned).toBe(true)
  }),
)

it.effect("reports a failed plugin without blocking a healthy plugin", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    yield* plugins.activate([
      { id: "broken", revision: "1", effect: () => Effect.die(new Error("Setup failed")) },
      {
        id: "greeting",
        revision: "1",
        effect: (ctx) =>
          ctx.command
            .transform((editor) => editor.add({ name: "greet", execute: () => Effect.void }))
            .pipe(Effect.asVoid),
      },
    ])

    expect((yield* plugins.list()).find((plugin) => plugin.id === "broken")?.state).toMatchObject({
      status: "failed",
      error: expect.stringContaining("Setup failed"),
    })
    expect(yield* commands.get("greet")).toBeDefined()
  }),
)

it.effect("disables a plugin whose transform fails after setup without publishing its partial edits", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    const integrations = yield* Integration.Service
    let cleaned = false
    yield* plugins.activate([
      {
        id: "before",
        revision: "1",
        effect: (ctx) =>
          ctx.command
            .transform((editor) => editor.add({ name: "shared", description: "original", execute: () => Effect.void }))
            .pipe(Effect.asVoid),
      },
      {
        id: "broken",
        revision: "1",
        effect: (ctx) =>
          Effect.gen(function* () {
            yield* Effect.addFinalizer(() => Effect.sync(() => void (cleaned = true)))
            yield* ctx.integration.transform((editor) => editor.update("broken", (entry) => (entry.name = "Broken")))
            yield* ctx.command.transform((editor) => {
              editor.add({ name: "shared", description: "partial", execute: () => Effect.void })
              throw new Error("replay failed")
            })
          }),
      },
      {
        id: "after",
        revision: "1",
        effect: (ctx) =>
          ctx.command
            .transform((editor) => editor.add({ name: "healthy", execute: () => Effect.void }))
            .pipe(Effect.asVoid),
      },
    ])

    yield* plugins.awaitActivation
    expect(cleaned).toBe(true)
    expect((yield* plugins.list()).find((plugin) => plugin.id === "broken")?.state).toMatchObject({
      status: "failed",
      error: expect.stringContaining("command.transform failed"),
      ref: expect.stringMatching(/^err_/),
    })
    expect(yield* commands.get("shared")).toMatchObject({ description: "original" })
    expect(yield* commands.get("healthy")).toBeDefined()
    expect(yield* integrations.get(Integration.ID.make("broken"))).toBeUndefined()
  }),
)

it.effect("keeps the suffix after a failed plugin alive across identical activations", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const setups = { good1: 0, broken: 0, good2: 0 }
    const good = (id: "good1" | "good2"): Plugin.Generation => ({
      id,
      revision: "1",
      effect: () => Effect.sync(() => void setups[id]++),
    })
    const broken = (revision: string): Plugin.Generation => ({
      id: "broken",
      revision,
      effect: () =>
        Effect.suspend(() => {
          setups.broken++
          return Effect.die(new Error("Setup failed"))
        }),
    })
    const failed = () =>
      plugins.list().pipe(Effect.map((inventory) => inventory.find((plugin) => plugin.id === "broken")?.state))

    yield* plugins.activate([good("good1"), broken("1"), good("good2")])
    expect(setups).toEqual({ good1: 1, broken: 1, good2: 1 })
    expect(yield* failed()).toMatchObject({ status: "failed", error: expect.stringContaining("Setup failed") })

    // Identical definitions: nothing restarts and the failed revision is not retried.
    yield* plugins.activate([good("good1"), broken("1"), good("good2")])
    expect(setups).toEqual({ good1: 1, broken: 1, good2: 1 })
    expect(yield* failed()).toMatchObject({ status: "failed", error: expect.stringContaining("Setup failed") })
    expect((yield* plugins.list()).map((plugin) => `${plugin.id}:${plugin.state.status}`)).toEqual([
      "good1:active",
      "broken:failed",
      "good2:active",
    ])

    // A new revision of the failed plugin is retried once, restarting only the suffix behind it.
    yield* plugins.activate([good("good1"), broken("2"), good("good2")])
    expect(setups).toEqual({ good1: 1, broken: 2, good2: 2 })
    expect(yield* failed()).toMatchObject({ status: "failed" })
  }),
)

it.effect("attributes replay failure to the broken plugin rather than a later plugin reading the registry", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    yield* plugins.activate([
      {
        id: "broken-plugin",
        revision: "1",
        effect: (ctx) =>
          ctx.command
            .transform(() => {
              throw new Error("plugin failed")
            })
            .pipe(Effect.asVoid),
      },
      {
        id: "reader",
        revision: "1",
        effect: (ctx) =>
          Effect.gen(function* () {
            yield* ctx.command.list().pipe(Effect.orDie)
            yield* ctx.command.transform((editor) => editor.add({ name: "reader", execute: () => Effect.void }))
          }),
      },
    ])
    yield* plugins.awaitActivation
    expect((yield* plugins.list()).map((entry) => `${entry.id}:${entry.state.status}`)).toEqual([
      "broken-plugin:failed",
      "reader:active",
    ])
    expect(yield* commands.get("reader")).toBeDefined()
  }),
)

it.effect("disables plugins after runtime reload failures without retrying an unchanged generation", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    const bus = yield* Bus.Service
    const reported: string[] = []
    yield* Effect.acquireRelease(
      bus.listen((event) =>
        event.type === Plugin.Event.Updated.type
          ? plugins.list().pipe(
              Effect.tap((items) => Effect.sync(() => void reported.push(items[0]?.state.status ?? "empty"))),
              Effect.asVoid,
            )
          : Effect.void,
      ),
      (unsubscribe) => unsubscribe,
    )
    let fail = false
    let loads = 0
    let reload = () => Effect.void
    const generation = (revision: string): Plugin.Generation => ({
      id: "runtime",
      revision,
      effect: (ctx) =>
        Effect.gen(function* () {
          loads++
          reload = ctx.command.reload
          yield* ctx.command.transform((editor) => {
            editor.add({ name: "runtime", execute: () => Effect.void })
            if (fail) throw new Error("private failure detail")
          })
        }),
    })
    const discovery = {
      source: { type: "local" as const, path: "/missing" },
      state: { status: "failed" as const, error: "Import failed" },
      features: { server: true },
    } satisfies Plugin.Info
    yield* plugins.activate([generation("1")], [discovery])
    expect(yield* commands.get("runtime")).toBeDefined()
    fail = true
    yield* reload()
    yield* plugins.awaitActivation
    const inventory = yield* plugins.list()
    expect(inventory[0]?.state).toMatchObject({ status: "failed", ref: expect.stringMatching(/^err_/) })
    expect(JSON.stringify(inventory[0]?.state)).not.toContain("private failure detail")
    expect(reported.at(-1)).toBe("failed")
    expect(inventory[1]).toEqual(discovery)
    expect(yield* commands.get("runtime")).toBeUndefined()

    fail = false
    yield* plugins.activate([generation("1")], [discovery])
    expect(loads).toBe(1)
    expect(yield* commands.get("runtime")).toBeUndefined()
    yield* plugins.activate([generation("2")], [discovery])
    expect(loads).toBe(2)
    expect((yield* plugins.list())[0]?.state).toEqual({ status: "active" })
    expect(yield* commands.get("runtime")).toBeDefined()
  }),
)

it.effect("disables plugins after replay failures discovered during setup without restoring the old generation", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    const cleaned = yield* Deferred.make<void>()
    const loads: string[] = []
    const generation = (revision: string): Plugin.Generation => ({
      id: "replacement",
      revision,
      effect: (ctx) =>
        Effect.gen(function* () {
          loads.push(revision)
          if (revision === "2")
            yield* Effect.addFinalizer(() =>
              plugins.awaitActivation.pipe(Effect.andThen(Deferred.succeed(cleaned, undefined))),
            )
          yield* ctx.command.transform((editor) => {
            editor.add({ name: "replacement", execute: () => Effect.void })
            if (revision === "2") throw new Error("replay failure")
          })
          if (revision === "2") {
            yield* ctx.command.list().pipe(Effect.orDie)
            yield* Effect.die("subsequent setup failure")
          }
        }),
    })
    yield* plugins.activate([generation("1")])
    yield* plugins.activate([generation("2")])
    yield* plugins.awaitActivation
    yield* Deferred.await(cleaned)
    expect(loads).toEqual(["1", "2"])
    expect((yield* plugins.list())[0]?.state).toMatchObject({
      status: "failed",
      error: expect.stringContaining("command.transform"),
    })
    expect(yield* commands.get("replacement")).toBeUndefined()
  }),
)

it.effect("does not let asynchronous plugin cleanup block recovered registry readiness", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    const cleaned = yield* Deferred.make<void>()
    yield* plugins.activate([
      {
        id: "async-cleanup",
        revision: "1",
        effect: (ctx) =>
          Effect.gen(function* () {
            yield* ctx.command.transform(() => {
              throw new Error("failed")
            })
            yield* Effect.addFinalizer(() =>
              plugins.awaitActivation.pipe(Effect.andThen(Deferred.succeed(cleaned, undefined))),
            )
          }),
      },
      {
        id: "healthy",
        revision: "1",
        effect: (ctx) =>
          ctx.command
            .transform((editor) => editor.add({ name: "healthy", execute: () => Effect.void }))
            .pipe(Effect.asVoid),
      },
    ])
    yield* plugins.awaitActivation
    yield* Deferred.await(cleaned)
    expect(yield* commands.get("healthy")).toBeDefined()
    expect((yield* plugins.list())[0]?.state.status).toBe("failed")
  }),
)

it.live("retains Promise plugin groups for later registrations and ignores a disabled group's attempts", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    let register = async () => {}
    const definition = fromPromise({
      id: "promise-plugin",
      setup(ctx) {
        register = async () => {
          await ctx.command.transform((editor) => {
            editor.add({ name: "late", execute: async () => {} })
            throw new Error("late Promise failure")
          })
        }
      },
    })
    yield* plugins.activate([{ ...definition, revision: "1" }])
    yield* Effect.promise(register)
    yield* plugins.awaitActivation
    expect((yield* plugins.list())[0]?.state).toMatchObject({
      status: "failed",
      error: expect.stringContaining("command.transform"),
    })
    expect(yield* commands.get("late")).toBeUndefined()
    yield* Effect.promise(register)
    expect(yield* commands.get("late")).toBeUndefined()
  }),
)

it.effect("normalizes Promise plugin API inputs through JSON", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const created: boolean[] = []
    yield* plugins.activate([
      {
        ...fromPromise({
          id: "promise-input",
          async setup(ctx) {
            await ctx.session.create({ title: "Promise session", agent: undefined })
            created.push(true)
          },
        }),
        revision: "1",
      },
    ])
    yield* plugins.awaitActivation

    expect(created).toEqual([true])
  }),
)

it.effect("creates child sessions from a plugin at the parent's location", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const sessions = yield* Session.Service
    const created = yield* Deferred.make<{ parentID: SessionSchema.ID; childID: SessionSchema.ID }>()
    yield* plugins.activate([
      {
        id: "child-session",
        revision: "1",
        effect: (ctx) =>
          Effect.gen(function* () {
            const parent = yield* ctx.session
              .create({ title: "Parent", metadata: { source: "parent" } })
              .pipe(Effect.orDie)
            const child = yield* ctx.session.create({ parentID: parent.id, title: "Child" }).pipe(Effect.orDie)
            yield* Deferred.succeed(created, { parentID: parent.id, childID: child.id })
          }),
      },
    ])
    yield* plugins.awaitActivation
    const ids = yield* Deferred.await(created)
    const parent = yield* sessions.get(ids.parentID)
    const child = yield* sessions.get(ids.childID)

    expect(child).toMatchObject({ parentID: parent.id, location: parent.location, metadata: parent.metadata })
  }),
)

it.effect("reloading a plugin replaces its command implementation", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    const output: string[] = []
    const load = (revision: string, text: string) =>
      plugins.activate([
        {
          id: "greeting",
          revision,
          effect: (ctx) =>
            ctx.command
              .transform((editor) =>
                editor.add({
                  name: "greet",
                  execute: () =>
                    Effect.sync(() => {
                      output.push(text)
                    }),
                }),
              )
              .pipe(Effect.asVoid),
        },
      ])
    const request = {
      name: "greet",
      invocation: { sessionID: SessionSchema.ID.make("ses_plugin"), prompt: { text: "" }, delivery: "steer" as const },
    }

    yield* load("1", "before")
    yield* commands.execute(request)
    expect(output).toEqual(["before"])

    yield* load("2", "after")
    yield* commands.execute(request)
    expect(output).toEqual(["before", "after"])
  }),
)

it.effect("refreshes expired OAuth credentials through the context during activation", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const credentials = yield* Credential.Service
    const integrations = yield* Integration.Service
    const clock = yield* Clock.Clock
    const integrationID = Integration.ID.make("refresh-fixture")
    const methodID = Integration.MethodID.make("oauth")
    const expired = Credential.OAuth.make({
      type: "oauth",
      methodID,
      access: "expired-access",
      refresh: "fixture-refresh",
      expires: (yield* Clock.currentTimeMillis) + 60_000,
    })
    const stored = yield* credentials.create({ integrationID, label: "Fixture", value: expired })
    yield* TestClock.adjust("2 minutes")
    const refreshed = Credential.OAuth.make({
      ...expired,
      access: "fresh-access",
      refresh: "rotated-refresh",
      expires: (yield* Clock.currentTimeMillis) + 3_600_000,
    })
    const refreshes: Credential.OAuth[] = []
    const resolved: Array<Credential.Value | undefined> = []

    yield* plugins.activate([
      {
        id: "oauth-refresh",
        revision: "1",
        effect: (ctx) =>
          Effect.gen(function* () {
            yield* ctx.integration.transform((editor) =>
              editor.method.update({
                integrationID,
                method: { id: methodID, type: "oauth", label: "Fixture" },
                authorize: () => Effect.die("unexpected authorization"),
                refresh: (value) =>
                  Effect.sync(() => {
                    refreshes.push(value)
                    return refreshed
                  }),
              }),
            )
            // The method registered above must be readable before the activation batch ends.
            const connection = yield* ctx.integration.connection.active(integrationID)
            if (!connection) return yield* Effect.die("fixture connection not found")
            resolved.push(yield* ctx.integration.connection.resolve(connection).pipe(Effect.orDie))
          }).pipe(
            // Plugin activation isolates ambient services, including the test clock.
            Effect.provideService(Clock.Clock, clock),
          ),
      },
    ])

    expect(yield* plugins.list()).toMatchObject([{ id: "oauth-refresh", state: { status: "active" } }])
    expect(resolved).toEqual([refreshed])
    expect((yield* credentials.get(stored.id))?.value).toEqual(refreshed)
    expect(
      yield* integrations.connection.resolve({
        type: "credential",
        method: "oauth",
        id: stored.id,
        label: stored.label,
      }),
    ).toEqual(refreshed)
    expect(refreshes).toEqual([expired])
  }),
)

it.effect("activates a saved credential through the context", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const credentials = yield* Credential.Service
    const integrations = yield* Integration.Service
    const integrationID = Integration.ID.make("activate-fixture")
    const first = yield* credentials.create({
      integrationID,
      label: "First",
      value: Credential.Key.make({ type: "key", key: "first" }),
    })
    yield* credentials.create({
      integrationID,
      label: "Second",
      value: Credential.Key.make({ type: "key", key: "second" }),
    })
    expect(yield* integrations.connection.active(integrationID)).toMatchObject({ label: "Second" })

    yield* plugins.activate([
      {
        ...fromPromise({
          id: "activate-credential",
          async setup(ctx) {
            await ctx.credential.activate({ credentialID: first.id })
          },
        }),
        revision: "1",
      },
    ])
    yield* plugins.awaitActivation

    expect(yield* plugins.list()).toMatchObject([{ id: "activate-credential", state: { status: "active" } }])
    expect(yield* integrations.connection.active(integrationID)).toMatchObject({ id: first.id, label: "First" })
  }),
)

it.effect("a rejected Promise plugin OAuth authorize or refresh fails with its authorization error", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const credentials = yield* Credential.Service
    const integrations = yield* Integration.Service
    const integrationID = Integration.ID.make("promise-oauth-reject")
    const methodID = Integration.MethodID.make("oauth")
    const expired = Credential.OAuth.make({
      type: "oauth",
      methodID,
      access: "expired-access",
      refresh: "fixture-refresh",
      expires: (yield* Clock.currentTimeMillis) + 60_000,
    })
    const stored = yield* credentials.create({ integrationID, label: "Fixture", value: expired })
    yield* TestClock.adjust("2 minutes")

    yield* plugins.activate([
      {
        ...fromPromise({
          id: "promise-oauth-reject",
          async setup(ctx) {
            await ctx.integration.transform((editor) => {
              editor.method.update({
                integrationID,
                method: { id: methodID, type: "oauth", label: "Fixture" },
                authorize: () => Promise.reject(new Error("Invalid login")),
                refresh: () => Promise.reject(new Error("Refresh rejected")),
              })
            })
          },
        }),
        revision: "1",
      },
    ])
    yield* plugins.awaitActivation

    const connect = yield* integrations.oauth.connect({ integrationID, methodID }).pipe(Effect.flip)
    expect(connect).toBeInstanceOf(Integration.AuthorizationError)
    expect(connect.cause).toMatchObject({ message: "Invalid login" })

    const resolve = yield* integrations.connection
      .resolve({ type: "credential", method: "oauth", id: stored.id, label: stored.label })
      .pipe(Effect.flip)
    expect(resolve).toBeInstanceOf(Integration.AuthorizationError)
    expect(resolve.cause).toMatchObject({ message: "Refresh rejected" })
  }),
)

it.effect("host event subscriptions deliver requested rpc types and ignore unknown types", () =>
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const host = yield* PluginHost.make(yield* Plugin.Service, "test")
    const fiber = yield* host.event
      // @ts-expect-error untyped JavaScript plugins can still pass unknown type names
      .subscribe({ types: ["rpc.test.ping", "test.unknown"] })
      .pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped({ startImmediately: true }))

    yield* bus.publish(Event.Updated, {})
    yield* bus.publish(Rpc.eventDefinition("rpc.test.ping"), { value: 1 })

    expect(Array.from(yield* Fiber.join(fiber)).map((event) => [event.type, event.data])).toEqual([
      ["rpc.test.ping", { value: 1 }],
    ])
  }),
)

it.effect("unknown event type warnings name the subscribing plugin", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const warnings: unknown[] = []
    yield* plugins.activate([
      {
        id: "probe",
        revision: "1",
        effect: (ctx) =>
          ctx.event
            // @ts-expect-error untyped JavaScript plugins can still pass unknown type names
            .subscribe({ types: ["test.unknown"] })
            .pipe(
              Stream.runDrain,
              Effect.forkScoped({ startImmediately: true }),
              Effect.provide(
                Logger.layer([
                  Logger.make((entry) => {
                    if (entry.logLevel === "Warn") warnings.push(entry.message)
                  }),
                ]),
              ),
            ),
      },
    ])

    expect(warnings).toEqual([["ignoring unknown event types", { pluginID: "probe", types: ["test.unknown"] }]])
  }),
)

it.effect("keeps the previous command catalog visible to outside readers during reload and fallback", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    const bus = yield* Bus.Service
    const names = () =>
      commands.list().pipe(Effect.map((items) => items.map((item) => `${item.name}:${item.description ?? ""}`)))
    const updates: string[][] = []
    yield* Effect.acquireRelease(
      bus.listen((event) =>
        event.type === Command.Event.Updated.type
          ? names().pipe(
              Effect.tap((snapshot) => Effect.sync(() => void updates.push(snapshot))),
              Effect.asVoid,
            )
          : Effect.void,
      ),
      (unsubscribe) => unsubscribe,
    )

    const events: string[] = []
    const effectPlugin = (
      id: string,
      revision: string,
      description: string,
      gate?: {
        readonly entered: Deferred.Deferred<void>
        readonly release: Deferred.Deferred<void>
        readonly onPause?: (seen: string[]) => void
        readonly fail?: boolean
      },
    ): Plugin.Generation => ({
      id,
      revision,
      effect: (ctx) =>
        Effect.gen(function* () {
          events.push(`start:${id}:${revision}`)
          yield* Effect.addFinalizer(() => Effect.sync(() => void events.push(`stop:${id}:${revision}`)))
          yield* ctx.command.transform((editor) =>
            editor.add({ name: id, description, execute: () => Effect.void }),
          )
          if (!gate) return
          const seen = (yield* ctx.command.list().pipe(Effect.orDie)).data.map(
            (item) => `${item.name}:${item.description ?? ""}`,
          )
          gate.onPause?.(seen)
          yield* Deferred.succeed(gate.entered, undefined)
          yield* Deferred.await(gate.release)
          if (gate.fail) yield* Effect.die(new Error(`failed:${id}:${revision}`))
        }),
    })

    const promisePlugin = (
      description: string,
      gate?: {
        readonly entered: Deferred.Deferred<void>
        readonly release: PromiseWithResolvers<void>
        readonly onPause: (seen: string[]) => void
      },
    ): Plugin.Generation => ({
      ...fromPromise({
        id: "promise-tail",
        async setup(ctx) {
          events.push("start:promise-tail:1")
          await ctx.command.transform((editor) =>
            editor.add({ name: "promise-tail", description, execute: async () => {} }),
          )
          if (gate) {
            const seen = (await ctx.command.list()).data.map((item) => `${item.name}:${item.description ?? ""}`)
            gate.onPause(seen)
            Deferred.doneUnsafe(gate.entered, Exit.void)
            await gate.release.promise
          }
          return () => {
            events.push("stop:promise-tail:1")
          }
        },
      }),
      revision: "1",
    })

    const v1 = ["prefix:1", "changing:1", "promise-tail:1", "effect-tail:1"]
    yield* plugins.activate([
      effectPlugin("prefix", "1", "1"),
      effectPlugin("changing", "1", "1"),
      promisePlugin("1"),
      effectPlugin("effect-tail", "1", "1"),
    ])
    expect(yield* names()).toEqual(v1)
    updates.length = 0
    events.length = 0

    // Reload updating an earlier plugin pauses in both the Effect plugin and the trailing Promise plugin.
    const changingEntered = yield* Deferred.make<void>()
    const changingRelease = yield* Deferred.make<void>()
    const promiseEntered = yield* Deferred.make<void>()
    const promiseRelease = Promise.withResolvers<void>()
    const inside: { effect?: string[]; promise?: string[] } = {}

    let fallbackGate:
      | { readonly entered: Deferred.Deferred<void>; readonly release: Deferred.Deferred<void> }
      | undefined
    const changingV2: Plugin.Generation = {
      id: "changing",
      revision: "2",
      effect: (ctx) =>
        Effect.gen(function* () {
          events.push("start:changing:2")
          yield* Effect.addFinalizer(() => Effect.sync(() => void events.push("stop:changing:2")))
          yield* ctx.command.transform((editor) =>
            editor.add({ name: "changing", description: "2", execute: () => Effect.void }),
          )
          if (fallbackGate) {
            yield* Deferred.succeed(fallbackGate.entered, undefined)
            yield* Deferred.await(fallbackGate.release)
            return
          }
          inside.effect = (yield* ctx.command.list().pipe(Effect.orDie)).data.map(
            (item) => `${item.name}:${item.description ?? ""}`,
          )
          yield* Deferred.succeed(changingEntered, undefined)
          yield* Deferred.await(changingRelease)
        }),
    }

    const v2 = ["prefix:1", "changing:2", "promise-tail:2", "effect-tail:1"]
    const reload = yield* plugins
      .activate([
        effectPlugin("prefix", "1", "1"),
        changingV2,
        promisePlugin("2", {
          entered: promiseEntered,
          release: promiseRelease,
          onPause: (seen) => void (inside.promise = seen),
        }),
        effectPlugin("effect-tail", "1", "1"),
      ])
      .pipe(Effect.forkScoped({ startImmediately: true }))
    // Register after forkScoped so LIFO cleanup resolves the uninterruptible Promise gate before joining the fiber.
    yield* Effect.addFinalizer(() => Effect.sync(() => promiseRelease.resolve()))

    yield* Deferred.await(changingEntered)
    expect(yield* names()).toEqual(v1)
    expect(yield* commands.get("effect-tail")).toMatchObject({ name: "effect-tail", description: "1" })
    expect(inside.effect).toEqual(["prefix:1", "changing:2"])
    expect(updates).toEqual([])

    yield* Deferred.succeed(changingRelease, undefined)
    yield* Deferred.await(promiseEntered)
    expect(yield* names()).toEqual(v1)
    expect(inside.promise).toEqual(["prefix:1", "changing:2", "promise-tail:2"])
    expect(updates).toEqual([])

    promiseRelease.resolve()
    yield* Fiber.join(reload)
    expect(yield* names()).toEqual(v2)
    expect(updates).toEqual([v2])
    expect(events).toEqual([
      "stop:effect-tail:1",
      "stop:promise-tail:1",
      "stop:changing:1",
      "start:changing:2",
      "start:promise-tail:1",
      "start:effect-tail:1",
    ])

    // A failing revision that reloads its fallback (and leaves the final catalog unchanged) stays complete throughout.
    updates.length = 0
    const brokenEntered = yield* Deferred.make<void>()
    const brokenRelease = yield* Deferred.make<void>()
    fallbackGate = {
      entered: yield* Deferred.make<void>(),
      release: yield* Deferred.make<void>(),
    }
    const fallbackReload = yield* plugins
      .activate([
        effectPlugin("prefix", "1", "1"),
        effectPlugin("changing", "3", "3-broken", {
          entered: brokenEntered,
          release: brokenRelease,
          fail: true,
        }),
        promisePlugin("2"),
        effectPlugin("effect-tail", "1", "1"),
      ])
      .pipe(Effect.forkScoped({ startImmediately: true }))

    yield* Deferred.await(brokenEntered)
    expect(yield* names()).toEqual(v2)
    expect(updates).toEqual([])

    yield* Deferred.succeed(brokenRelease, undefined)
    yield* Deferred.await(fallbackGate.entered)
    expect(yield* names()).toEqual(v2)
    expect(updates).toEqual([])

    yield* Deferred.succeed(fallbackGate.release, undefined)
    yield* Fiber.join(fallbackReload)
    expect(yield* names()).toEqual(v2)
    expect(updates).toEqual([])
    expect((yield* plugins.list()).find((item) => item.id === "changing")?.state.status).toBe("failed")
  }),
)

it.effect("exposes commands as they load during initial cold-start activation", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const commands = yield* Command.Service
    const entered = yield* Deferred.make<void>()
    const release = yield* Deferred.make<void>()

    const initial = yield* plugins
      .activate([
        {
          id: "first",
          revision: "1",
          effect: (ctx) =>
            ctx.command
              .transform((editor) => editor.add({ name: "first", execute: () => Effect.void }))
              .pipe(Effect.asVoid),
        },
        {
          id: "second",
          revision: "1",
          effect: (ctx) =>
            Deferred.succeed(entered, undefined).pipe(
              Effect.andThen(Deferred.await(release)),
              Effect.andThen(
                ctx.command.transform((editor) => editor.add({ name: "second", execute: () => Effect.void })),
              ),
              Effect.asVoid,
            ),
        },
      ])
      .pipe(Effect.forkScoped({ startImmediately: true }))

    yield* Deferred.await(entered)
    expect((yield* commands.list()).map((item) => item.name)).toEqual(["first"])

    yield* Deferred.succeed(release, undefined)
    yield* Fiber.join(initial)
    expect((yield* commands.list()).map((item) => item.name)).toEqual(["first", "second"])
  }),
)
