import { describe, expect } from "bun:test"
import { Deferred, Effect, Fiber, Layer, PlatformError, PubSub, Stream } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import fs from "fs/promises"
import path from "path"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigInstructionPlugin } from "@opencode/core/config/plugin/instruction"
import { Environment } from "@opencode/core/environment/index"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { SessionInstructions } from "@opencode/core/session/instructions"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Workspace } from "@opencode/core/workspace"
import { Document, Info } from "@opencode/schema/config"
import { Event } from "@opencode/schema/event"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { tempGlobalLayer } from "./fixture/global"
import { location } from "./fixture/location"
import { tmpdirScoped } from "./fixture/tmpdir"
import { readInitial, readUpdate, state } from "./lib/instructions"
import { testEffect } from "./lib/effect"
import { host } from "./plugin/host"

const it = testEffect(Layer.empty)

const instructionLayer = (input: {
  config?: string
  configDirs?: readonly string[]
  home?: string
  locationServiceLayer: Layer.Layer<Location.Service>
  environmentLayer?: Layer.Layer<Environment.Service>
  fsLayer?: Layer.Layer<FSUtil.Service>
  watcherLayer?: (inner: Layer.Layer<Watcher.Service | Watcher.Test>) => Layer.Layer<Watcher.Service>
  instructions?: string[]
  http?: HttpClient.HttpClient
  project?: boolean
  global?: boolean
  claude?: boolean
}) => {
  const watcher = Watcher.testLayer
  const config = Config.testLayer(input.instructions ? [configured(input.instructions)] : [])
  return Layer.mergeAll(
    watcher,
    config,
    Layer.succeed(HttpClient.HttpClient, input.http ?? respond(() => new Response(null, { status: 404 }))),
    AppNodeBuilder.build(
      LayerNode.group([
        InstructionDiscovery.node,
        Bus.node,
        Config.node,
        Environment.node,
        FSUtil.node,
        Global.node,
        Location.node,
        Watcher.node,
      ]),
      [
        Config.node.replace(config),
        InstructionDiscovery.node.replace(
          InstructionDiscovery.configured({
            project: input.project,
            global: input.global,
            claude: input.claude,
          }),
        ),
        Global.node.replace(
          input.config || input.configDirs || input.home
            ? Global.layerWith({
                ...(input.config ? { config: input.config } : {}),
                ...(input.configDirs ? { configDirs: input.configDirs } : {}),
                ...(input.home ? { home: input.home } : {}),
              })
            : tempGlobalLayer,
        ),
        Location.node.replace(input.locationServiceLayer),
        Watcher.node.replace(input.watcherLayer ? input.watcherLayer(watcher) : watcher),
        ...(input.environmentLayer ? [Environment.node.replace(input.environmentLayer)] : []),
        ...(input.fsLayer ? [FSUtil.node.replace(input.fsLayer)] : []),
      ],
    ),
  )
}

const start = Effect.fnUntraced(function* (ctx = host()) {
  yield* ConfigInstructionPlugin.Plugin.effect(ctx)
  return yield* InstructionDiscovery.Service
})

const configured = (instructions: string[]) => new Document({ type: "document", info: new Info({ instructions }) })

const bytes = (value: string) => new TextEncoder().encode(value)

const memoryLocalEnvironment = (readOverride?: Environment.Files["read"]) => {
  const memory = Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true, path })
  return Layer.succeed(
    Environment.Service,
    Environment.Service.of(readOverride ? { ...memory, files: { ...memory.files, read: readOverride } } : memory),
  )
}

const configUpdated = () => ({ id: Event.ID.create(), created: Date.now(), type: "config.updated" as const, data: {} })

const respond = (handler: (url: string) => Response) =>
  HttpClient.make((request) => Effect.succeed(HttpClientResponse.fromWeb(request, handler(request.url))))

const file = (path: string, content: string) => new InstructionDiscovery.File({ path, content })

function emitAndWait(update: Watcher.Update) {
  return Effect.gen(function* () {
    const watcher = yield* Watcher.Test
    yield* triggerAndWait(watcher.emit(update))
  })
}

function triggerAndWait<E, R>(trigger: Effect.Effect<void, E, R>) {
  return Effect.gen(function* () {
    const bus = yield* Bus.Service
    const updated = yield* Deferred.make<void>()
    const fiber = yield* bus.subscribe(InstructionDiscovery.Event.Updated).pipe(
      Stream.runForEach(() => Deferred.succeed(updated, undefined).pipe(Effect.asVoid)),
      Effect.forkScoped,
    )
    yield* Effect.yieldNow
    yield* trigger
    yield* Deferred.await(updated).pipe(Effect.timeout("2 seconds"))
    yield* Fiber.interrupt(fiber)
  })
}

describe("InstructionDiscovery", () => {
  it.effect("stores ordered values with last-write-wins precedence", () =>
    Effect.gen(function* () {
      const discovery = yield* InstructionDiscovery.Service
      yield* discovery.transform((editor) => {
        editor.add(file("/repo/AGENTS.md", "first"))
        editor.add(file("/repo/packages/AGENTS.md", "package"))
        editor.add(file("/repo/AGENTS.md", "last"))
        editor.update("/repo/packages/AGENTS.md", (current) => {
          current.content = "updated"
          current.path = AbsolutePath.make("/ignored")
        })
        editor.remove("/missing")
      })

      expect(yield* discovery.list()).toEqual([
        file("/repo/AGENTS.md", "last"),
        file("/repo/packages/AGENTS.md", "updated"),
      ])
    }).pipe(Effect.provide(AppNodeBuilder.build(LayerNode.group([InstructionDiscovery.node, Bus.node])))),
  )

  it.effect("preserves admitted values while the source is unavailable", () =>
    Effect.gen(function* () {
      const discovery = yield* InstructionDiscovery.Service
      yield* discovery.transform((editor) => editor.unavailable())
      expect(
        (yield* readUpdate(
          yield* discovery.load(),
          state({ "core/instructions": [{ path: "/repo/AGENTS.md", content: "old" }] }),
        )).changed,
      ).toBe(false)
    }).pipe(Effect.provide(AppNodeBuilder.build(LayerNode.group([InstructionDiscovery.node, Bus.node])))),
  )

  it.effect("renders granular instruction updates", () =>
    Effect.gen(function* () {
      const discovery = yield* InstructionDiscovery.Service
      yield* discovery.transform((editor) => {
        editor.add(file("/global/AGENTS.md", "global"))
        editor.add(
          file("/repo/AGENTS.md", ["old", ...Array.from({ length: 20 }, (_, index) => `keep ${index}`)].join("\n")),
        )
      })
      const initial = yield* readInitial(yield* discovery.load())

      yield* discovery.transform((editor) => {
        editor.update("/repo/AGENTS.md", (current) => {
          current.content = ["new", ...Array.from({ length: 20 }, (_, index) => `keep ${index}`)].join("\n")
        })
      })
      const modified = (yield* readUpdate(yield* discovery.load(), initial)).text
      expect(modified).toContain("The instructions from /repo/AGENTS.md changed. Here's the diff:")
      expect(modified).toContain("-old\n+new")
      expect(modified).not.toContain("global")

      const rewritten = state({
        "core/instructions": [{ path: "/repo/AGENTS.md", content: "old one\nold two\nold three\nold four" }],
      })
      yield* discovery.transform((editor) => {
        editor.remove("/global/AGENTS.md")
        editor.update("/repo/AGENTS.md", (current) => {
          current.content = "new"
        })
      })
      expect((yield* readUpdate(yield* discovery.load(), rewritten)).text).toBe(
        "The instructions changed:\nInstructions from: /repo/AGENTS.md\nnew",
      )

      yield* discovery.transform((editor) => {
        editor.add(file("/repo/packages/AGENTS.md", "package"))
      })
      const structural = (yield* readUpdate(yield* discovery.load(), initial)).text
      expect(structural).toContain("The instructions from /global/AGENTS.md no longer apply.")
      expect(structural).toContain("New instructions apply from:\nInstructions from: /repo/packages/AGENTS.md\npackage")
      expect(structural).not.toContain("Instructions from: /global/AGENTS.md\nglobal")
    }).pipe(Effect.provide(AppNodeBuilder.build(LayerNode.group([InstructionDiscovery.node, Bus.node])))),
  )
})

describe("ConfigInstructionPlugin.Plugin", () => {
  it.live("loads global and upward project files and rescans them on change", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) => {
        const global = path.join(tmp.path, "global")
        const home = path.join(tmp.path, "home")
        const shared = path.join(home, "code")
        const project = path.join(shared, "repo")
        const directory = path.join(project, "packages", "core")
        const outside = path.join(tmp.path, "AGENTS.md")
        const globalFile = path.join(global, "AGENTS.md")
        const sharedFile = path.join(shared, "AGENTS.md")
        const projectFile = path.join(project, "AGENTS.md")
        const packageFile = path.join(directory, "AGENTS.md")
        return Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(global, { recursive: true })
            await fs.mkdir(directory, { recursive: true })
            await fs.writeFile(outside, "outside")
            await fs.writeFile(globalFile, "global")
            await fs.writeFile(sharedFile, "shared")
            await fs.writeFile(projectFile, "project")
            await fs.writeFile(packageFile, "package")
          })

          const discovery = yield* start()
          const watcher = yield* Watcher.Test
          expect(yield* watcher.subscriptions()).toEqual([
            { path: global, type: "entries", names: ["AGENTS.md"] },
            { path: path.join(home, ".claude"), type: "entries", names: ["CLAUDE.md"] },
            { path: directory, type: "entries", names: ["AGENTS.md", "CLAUDE.md"] },
            { path: path.join(project, "packages"), type: "entries", names: ["AGENTS.md", "CLAUDE.md"] },
            { path: project, type: "entries", names: ["AGENTS.md", "CLAUDE.md"] },
            { path: shared, type: "entries", names: ["AGENTS.md", "CLAUDE.md"] },
            { path: home, type: "entries", names: ["AGENTS.md", "CLAUDE.md"] },
          ])
          expect((yield* watcher.subscriptions()).map((subscription) => subscription.path)).not.toContain(tmp.path)
          const initialized = yield* readInitial(yield* discovery.load())
          expect(initialized.text).toBe(
            [
              `Instructions from: ${globalFile}\nglobal`,
              `Instructions from: ${packageFile}\npackage`,
              `Instructions from: ${projectFile}\nproject`,
              `Instructions from: ${sharedFile}\nshared`,
            ].join("\n\n"),
          )
          expect(initialized.text).not.toContain("outside")

          yield* Effect.promise(() => fs.writeFile(packageFile, "changed"))
          yield* emitAndWait({ type: "update", path: packageFile })
          const changed = (yield* readUpdate(yield* discovery.load(), initialized)).text
          expect(changed).toContain(`The instructions changed:\nInstructions from: ${packageFile}\nchanged`)
          expect(changed).not.toContain(`Instructions from: ${globalFile}\nglobal`)

          yield* Effect.promise(() => fs.rm(packageFile))
          yield* emitAndWait({ type: "delete", path: packageFile })
          const removed = (yield* readUpdate(yield* discovery.load(), initialized)).text
          expect(removed).toContain(`The instructions from ${packageFile} no longer apply.`)
          expect(removed).not.toContain(`Instructions from: ${globalFile}\nglobal`)

          yield* Effect.promise(() => fs.rm(globalFile))
          yield* emitAndWait({ type: "delete", path: globalFile })
          yield* Effect.promise(() => fs.rm(projectFile))
          yield* emitAndWait({ type: "delete", path: projectFile })
          yield* Effect.promise(() => fs.rm(sharedFile))
          yield* emitAndWait({ type: "delete", path: sharedFile })
          expect((yield* readUpdate(yield* discovery.load(), initialized)).text).toBe(
            "Previously loaded instructions no longer apply.",
          )
        }).pipe(
          Effect.provide(
            instructionLayer({
              config: global,
              home,
              locationServiceLayer: Layer.succeed(
                Location.Service,
                Location.Service.of(
                  location(
                    { directory: AbsolutePath.make(directory) },
                    { projectDirectory: AbsolutePath.make(project) },
                  ),
                ),
              ),
            }),
          ),
        )
      }),
    ),
  )

  it.live("loads configured files, globs, home paths, and URLs alongside AGENTS.md", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) => {
        const project = path.join(tmp.path, "repo")
        const directory = path.join(project, "packages", "core")
        const agents = path.join(project, "AGENTS.md")
        const first = path.join(project, "rules", "a.md")
        const second = path.join(project, "rules", "b.md")
        const absolute = path.join(tmp.path, "absolute.md")
        const homeFile = path.join(tmp.path, "home.md")
        const noteTop = path.join(tmp.path, "notes", "guide.md")
        const noteNested = path.join(tmp.path, "notes", "projects", "memory.md")
        // `~\` is a home path only on Windows.
        const backslash = process.platform === "win32" ? [path.join(tmp.path, "backslash.md")] : []
        const remote = "https://example.test/instructions.md"
        const requests: string[] = []
        return Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(path.dirname(first), { recursive: true })
            await fs.mkdir(directory, { recursive: true })
            await fs.mkdir(path.dirname(noteNested), { recursive: true })
            await Promise.all([
              fs.writeFile(agents, "agents"),
              fs.writeFile(first, "first"),
              fs.writeFile(second, "second"),
              fs.writeFile(absolute, "absolute"),
              fs.writeFile(homeFile, "home"),
              fs.writeFile(noteTop, "note top"),
              fs.writeFile(noteNested, "note nested"),
              fs.writeFile(path.join(tmp.path, "backslash.md"), "backslash"),
            ])
          })

          const discovery = yield* start()
          const initialized = yield* readInitial(yield* discovery.load())
          // The unreachable URL and missing file are skipped without making AGENTS.md unavailable.
          expect(initialized.text).toBe(
            [
              `Instructions from: ${agents}\nagents`,
              `Instructions from: ${first}\nfirst`,
              `Instructions from: ${second}\nsecond`,
              `Instructions from: ${absolute}\nabsolute`,
              `Instructions from: ${homeFile}\nhome`,
              `Instructions from: ${noteTop}\nnote top`,
              `Instructions from: ${noteNested}\nnote nested`,
              ...backslash.map((file) => `Instructions from: ${file}\nbackslash`),
              `Instructions from: ${remote}\nremote`,
            ].join("\n\n"),
          )

          yield* Effect.promise(() => fs.writeFile(first, "changed"))
          yield* emitAndWait({ type: "update", path: first })
          expect((yield* readUpdate(yield* discovery.load(), initialized)).text).toBe(
            `The instructions changed:\nInstructions from: ${first}\nchanged`,
          )
          // File rescans reuse fetched URLs instead of requesting them again.
          expect(requests).toHaveLength(2)
        }).pipe(
          Effect.provide(
            instructionLayer({
              config: path.join(tmp.path, "global"),
              home: tmp.path,
              instructions: [
                "rules/*.md",
                absolute,
                "~/home.md",
                "~/notes/**/*.md",
                "~\\backslash.md",
                remote,
                "missing.md",
                "https://example.test/missing.md",
              ],
              http: respond((url) => {
                requests.push(url)
                return url === remote ? new Response("remote") : new Response(null, { status: 404 })
              }),
              locationServiceLayer: Layer.succeed(
                Location.Service,
                Location.Service.of(
                  location(
                    { directory: AbsolutePath.make(directory) },
                    { projectDirectory: AbsolutePath.make(project) },
                  ),
                ),
              ),
            }),
          ),
        )
      }),
    ),
  )

  it.live("reloads configured sources on config updates and keeps the last fetched URL", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) => {
        const first = path.join(tmp.path, "first.md")
        const second = path.join(tmp.path, "second.md")
        const remote = "https://example.test/instructions.md"
        const responses = [new Response("remote"), new Response(null, { status: 500 })]
        return Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.writeFile(first, "first")
            await fs.writeFile(second, "second")
          })
          const events = yield* PubSub.unbounded<ReturnType<typeof configUpdated>>()
          const config = yield* Config.Test
          const discovery = yield* start(host({ event: { subscribe: () => Stream.fromPubSub(events) } }))
          const initialized = yield* readInitial(yield* discovery.load())
          expect(initialized.text).toBe(
            [`Instructions from: ${first}\nfirst`, `Instructions from: ${remote}\nremote`].join("\n\n"),
          )

          yield* config.setEntries([configured([second, remote])])
          yield* triggerAndWait(PubSub.publish(events, configUpdated()).pipe(Effect.asVoid))
          expect((yield* readInitial(yield* discovery.load())).text).toBe(
            [`Instructions from: ${second}\nsecond`, `Instructions from: ${remote}\nremote`].join("\n\n"),
          )
        }).pipe(
          Effect.provide(
            instructionLayer({
              config: path.join(tmp.path, "global"),
              instructions: [first, remote],
              http: respond(() => responses.shift() ?? new Response(null, { status: 500 })),
              locationServiceLayer: Layer.succeed(
                Location.Service,
                Location.Service.of(location({ directory: AbsolutePath.make(tmp.path) })),
              ),
            }),
          ),
        )
      }),
    ),
  )

  it.live("falls back to CLAUDE.md where no AGENTS.md exists", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) => {
        const global = path.join(tmp.path, "global")
        const home = path.join(tmp.path, "home")
        const project = path.join(home, "repo")
        const directory = path.join(project, "packages", "core")
        const claudeGlobal = path.join(home, ".claude", "CLAUDE.md")
        const projectAgents = path.join(project, "AGENTS.md")
        const packageClaude = path.join(directory, "CLAUDE.md")
        const load = (claude?: boolean) =>
          Effect.gen(function* () {
            const discovery = yield* start()
            return (yield* readInitial(yield* discovery.load())).text
          }).pipe(Effect.provide(layer(claude)), Effect.scoped)
        const layer = (claude?: boolean) =>
          instructionLayer({
            config: global,
            home,
            claude,
            locationServiceLayer: Layer.succeed(
              Location.Service,
              Location.Service.of(
                location({ directory: AbsolutePath.make(directory) }, { projectDirectory: AbsolutePath.make(project) }),
              ),
            ),
          })
        return Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(path.dirname(claudeGlobal), { recursive: true })
            await fs.mkdir(directory, { recursive: true })
            await fs.writeFile(claudeGlobal, "claude global")
            await fs.writeFile(projectAgents, "project agents")
            await fs.writeFile(path.join(project, "CLAUDE.md"), "project claude")
            await fs.writeFile(packageClaude, "package claude")
          })

          expect(yield* load()).toBe(
            [
              `Instructions from: ${claudeGlobal}\nclaude global`,
              `Instructions from: ${packageClaude}\npackage claude`,
              `Instructions from: ${projectAgents}\nproject agents`,
            ].join("\n\n"),
          )

          yield* Effect.promise(async () => {
            await fs.mkdir(global, { recursive: true })
            await fs.writeFile(path.join(global, "AGENTS.md"), "global agents")
          })
          const preferred = yield* load()
          expect(preferred).toContain(`Instructions from: ${path.join(global, "AGENTS.md")}\nglobal agents`)
          expect(preferred).not.toContain("claude global")

          const disabled = yield* load(false)
          expect(disabled).not.toContain("CLAUDE.md")
          expect(disabled).toContain(`Instructions from: ${projectAgents}\nproject agents`)
        })
      }),
    ),
  )

  it.live("keeps an empty AGENTS.md as available context", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const file = path.join(tmp.path, "AGENTS.md")
          yield* Effect.promise(() => fs.writeFile(file, ""))
          const discovery = yield* start()
          expect((yield* readInitial(yield* discovery.load())).text).toBe(`Instructions from: ${file}\n`)
        }).pipe(
          Effect.provide(
            instructionLayer({
              config: path.join(tmp.path, "global"),
              locationServiceLayer: Layer.succeed(
                Location.Service,
                Location.Service.of(location({ directory: AbsolutePath.make(tmp.path) })),
              ),
            }),
          ),
        ),
      ),
    ),
  )

  it.live("discovers a newly created instruction file above the project root", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) => {
        const home = path.join(tmp.path, "home")
        const shared = path.join(home, "code")
        const project = path.join(shared, "repo")
        const intermediate = path.join(shared, "AGENTS.md")
        const directory = path.join(project, "core")
        const projectFile = path.join(project, "AGENTS.md")
        return Effect.gen(function* () {
          yield* Effect.promise(() => fs.mkdir(directory, { recursive: true }))
          yield* Effect.promise(() => fs.writeFile(projectFile, "project"))
          const discovery = yield* start()
          expect((yield* readInitial(yield* discovery.load())).text).toBe(`Instructions from: ${projectFile}\nproject`)

          yield* Effect.promise(() => fs.writeFile(intermediate, "intermediate"))
          yield* emitAndWait({ type: "create", path: intermediate })

          expect((yield* readInitial(yield* discovery.load())).text).toBe(
            [`Instructions from: ${projectFile}\nproject`, `Instructions from: ${intermediate}\nintermediate`].join(
              "\n\n",
            ),
          )
        }).pipe(
          Effect.provide(
            instructionLayer({
              config: path.join(tmp.path, "global"),
              home,
              locationServiceLayer: Layer.succeed(
                Location.Service,
                Location.Service.of(
                  location(
                    { directory: AbsolutePath.make(directory) },
                    { projectDirectory: AbsolutePath.make(project) },
                  ),
                ),
              ),
            }),
          ),
        )
      }),
    ),
  )

  it.live("stops instruction candidates at the project root outside home", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) => {
        const global = path.join(tmp.path, "global")
        const home = path.join(tmp.path, "home")
        const project = path.join(tmp.path, "scratch", "repo")
        const directory = path.join(project, "packages", "core")
        return Effect.gen(function* () {
          yield* Effect.promise(() => fs.mkdir(directory, { recursive: true }))
          yield* start()
          const watcher = yield* Watcher.Test
          expect(yield* watcher.subscriptions()).toEqual([
            { path: global, type: "entries", names: ["AGENTS.md"] },
            { path: path.join(home, ".claude"), type: "entries", names: ["CLAUDE.md"] },
            { path: directory, type: "entries", names: ["AGENTS.md", "CLAUDE.md"] },
            { path: path.join(project, "packages"), type: "entries", names: ["AGENTS.md", "CLAUDE.md"] },
            { path: project, type: "entries", names: ["AGENTS.md", "CLAUDE.md"] },
          ])
        }).pipe(
          Effect.provide(
            instructionLayer({
              config: global,
              home,
              locationServiceLayer: Layer.succeed(
                Location.Service,
                Location.Service.of(
                  location(
                    { directory: AbsolutePath.make(directory) },
                    { projectDirectory: AbsolutePath.make(project) },
                  ),
                ),
              ),
            }),
          ),
        )
      }),
    ),
  )

  // A client CWD can spell the drive `c:` while git reports the project root as `C:`.
  ;(process.platform === "win32" ? it.live : it.live.skip)(
    "stops at the project root when the location drive letter differs in case",
    () =>
      tmpdirScoped().pipe(
        Effect.flatMap((tmp) => {
          const global = path.join(tmp.path, "global")
          const home = path.join(tmp.path, "home")
          const project = path.join(tmp.path, "repo")
          const directory = project[0].toLowerCase() + project.slice(1)
          return Effect.gen(function* () {
            yield* Effect.promise(() => fs.mkdir(project, { recursive: true }))
            yield* Effect.promise(() => fs.writeFile(path.join(project, "AGENTS.md"), "project"))
            yield* Effect.promise(() => fs.writeFile(path.join(tmp.path, "AGENTS.md"), "outside"))
            const discovery = yield* start()
            const watcher = yield* Watcher.Test
            expect(yield* watcher.subscriptions()).toEqual([
              { path: global, type: "entries", names: ["AGENTS.md"] },
              { path: path.join(home, ".claude"), type: "entries", names: ["CLAUDE.md"] },
              { path: directory, type: "entries", names: ["AGENTS.md", "CLAUDE.md"] },
            ])
            expect((yield* readInitial(yield* discovery.load())).text).toBe(
              `Instructions from: ${path.join(directory, "AGENTS.md")}\nproject`,
            )
          }).pipe(
            Effect.provide(
              instructionLayer({
                config: global,
                home,
                locationServiceLayer: Layer.succeed(
                  Location.Service,
                  Location.Service.of(
                    location(
                      { directory: AbsolutePath.make(directory) },
                      { projectDirectory: AbsolutePath.make(project) },
                    ),
                  ),
                ),
              }),
            ),
          )
        }),
      ),
  )

  it.effect("isolates transient environment failure without failing activation", () =>
    Effect.gen(function* () {
      const discovery = yield* start()
      expect(
        (yield* readUpdate(
          yield* discovery.load(),
          state({ "core/instructions": [{ path: "/repo/AGENTS.md", content: "old" }] }),
        )).changed,
      ).toBe(false)
    }).pipe(
      Effect.provide(
        instructionLayer({
          environmentLayer: memoryLocalEnvironment((filepath) =>
            Effect.fail(new Environment.Failed({ path: filepath, cause: new Error("EIO") })),
          ),
          locationServiceLayer: Layer.succeed(
            Location.Service,
            Location.Service.of(location({ directory: AbsolutePath.make("/repo") })),
          ),
        }),
      ),
    ),
  )

  it.effect("skips discovered files a sandbox denies and keeps the rest available", () => {
    const denied = path.resolve("/repo/AGENTS.md")
    const readable = path.resolve("/repo/packages/AGENTS.md")
    return Effect.gen(function* () {
      const discovery = yield* start()
      expect((yield* readInitial(yield* discovery.load())).text).toBe(`Instructions from: ${readable}\npackage`)
    }).pipe(
      Effect.provide(
        instructionLayer({
          global: false,
          environmentLayer: memoryLocalEnvironment((filepath) => {
            if (filepath === denied)
              return Effect.fail(
                new Environment.Failed({ path: filepath, cause: Object.assign(new Error("EPERM"), { code: "EPERM" }) }),
              )
            if (filepath === readable)
              return Effect.succeed({
                info: { type: "file" as const, size: 7, mtimeMs: 0 },
                bytes: bytes("package"),
              })
            return Effect.fail(new Environment.NotFound({ path: filepath }))
          }),
          locationServiceLayer: Layer.succeed(
            Location.Service,
            Location.Service.of(
              location(
                { directory: AbsolutePath.make("/repo/packages") },
                { projectDirectory: AbsolutePath.make("/repo") },
              ),
            ),
          ),
        }),
      ),
    )
  })

  it.effect("canonicalizes boundaries and honors project opt-out", () =>
    Effect.gen(function* () {
      const observed: string[] = []
      const observingEnv = memoryLocalEnvironment((filepath) =>
        Effect.sync(() => void observed.push(filepath)).pipe(
          Effect.andThen(Effect.fail(new Environment.NotFound({ path: filepath }))),
        ),
      )

      yield* start().pipe(
        Effect.provide(
          instructionLayer({
            global: false,
            environmentLayer: observingEnv,
            locationServiceLayer: Layer.succeed(
              Location.Service,
              Location.Service.of(
                location({ directory: AbsolutePath.make("/repo/") }, { projectDirectory: AbsolutePath.make("/repo") }),
              ),
            ),
          }),
        ),
      )
      yield* start().pipe(
        Effect.provide(
          instructionLayer({
            global: false,
            environmentLayer: observingEnv,
            project: false,
            locationServiceLayer: Layer.succeed(
              Location.Service,
              Location.Service.of(location({ directory: AbsolutePath.make("/repo") })),
            ),
          }),
        ),
      )
      yield* start().pipe(
        Effect.provide(
          instructionLayer({
            global: false,
            environmentLayer: observingEnv,
            locationServiceLayer: Layer.succeed(
              Location.Service,
              Location.Service.of(
                location(
                  { directory: AbsolutePath.make("/outside") },
                  { projectDirectory: AbsolutePath.make("/repo") },
                ),
              ),
            ),
          }),
        ),
      )

      const repo = path.resolve("/repo")
      expect(observed).toEqual([path.join(repo, "AGENTS.md"), path.join(repo, "CLAUDE.md")])
    }),
  )

  it.live("loads global and configured instructions on a wrk_ workspace while skipping eager project walk", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) => {
        const global = path.join(tmp.path, "global")
        const home = path.join(tmp.path, "home")
        const globalFile = path.join(global, "AGENTS.md")
        const configuredFile = path.join(tmp.path, "custom.md")
        const remote = "https://example.test/wrk-instructions.md"
        const workspaceID = Workspace.ID.make("wrk_remote_global_configured")
        const reads: string[] = []
        const base = Environment.workspace(workspaceID, Environment.makeMemoryDriver())
        const workspaceEnv: Environment.Interface = {
          ...base,
          files: {
            ...base.files,
            read: (filepath, range) =>
              Effect.sync(() => void reads.push(filepath)).pipe(Effect.andThen(base.files.read(filepath, range))),
          },
        }
        return Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(global, { recursive: true })
            await fs.writeFile(globalFile, "global-rules")
            await fs.writeFile(configuredFile, "configured-rules")
          })
          const discovery = yield* start()
          const watcher = yield* Watcher.Test
          expect(yield* watcher.subscriptions()).toEqual([])
          expect(reads).toEqual([])
          expect((yield* readInitial(yield* discovery.load())).text).toBe(
            [
              `Instructions from: ${globalFile}\nglobal-rules`,
              `Instructions from: ${configuredFile}\nconfigured-rules`,
              `Instructions from: ${remote}\nremote-rules`,
            ].join("\n\n"),
          )
        }).pipe(
          Effect.provide(
            instructionLayer({
              config: global,
              home,
              instructions: [configuredFile, remote],
              http: respond((url) =>
                url === remote ? new Response("remote-rules") : new Response(null, { status: 404 }),
              ),
              environmentLayer: Layer.succeed(Environment.Service, workspaceEnv),
              locationServiceLayer: Layer.succeed(
                Location.Service,
                Location.Service.of(location({ directory: AbsolutePath.make("/workspace"), workspaceID })),
              ),
            }),
          ),
        )
      }),
    ),
  )

  it.live("preserves state on transient host stat/read failure and enforces MAX_BYTES on wrk_ workspaces", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) => {
        const global = path.join(tmp.path, "global")
        const home = path.join(tmp.path, "home")
        const globalFile = path.join(global, "AGENTS.md")
        const oversizedFile = path.join(tmp.path, "huge.md")
        const configuredFile = path.join(tmp.path, "custom.md")
        const workspaceID = Workspace.ID.make("wrk_host_errors")
        const workspaceEnv = Environment.workspace(workspaceID, Environment.makeMemoryDriver())
        const transient = (target: string) =>
          PlatformError.systemError({
            _tag: "Unknown",
            module: "FileSystem",
            method: "stat",
            pathOrDescriptor: target,
            cause: Object.assign(new Error("EIO"), { code: "EIO" }),
          })
        const failingFS = (failTarget: string) =>
          Layer.effect(
            FSUtil.Service,
            Effect.gen(function* () {
              const base = yield* FSUtil.Service
              return FSUtil.Service.of({
                ...base,
                stat: (target) => (target === failTarget ? Effect.fail(transient(target)) : base.stat(target)),
              })
            }),
          ).pipe(Layer.provide(AppNodeBuilder.build(FSUtil.node)))
        const runWith = (options: { instructions?: string[]; failTarget?: string; global?: boolean }) =>
          Effect.gen(function* () {
            const discovery = yield* start()
            return yield* discovery.load()
          }).pipe(
            Effect.provide(
              instructionLayer({
                config: global,
                home,
                global: options.global,
                instructions: options.instructions,
                environmentLayer: Layer.succeed(Environment.Service, workspaceEnv),
                fsLayer: options.failTarget ? failingFS(options.failTarget) : undefined,
                locationServiceLayer: Layer.succeed(
                  Location.Service,
                  Location.Service.of(location({ directory: AbsolutePath.make("/workspace"), workspaceID })),
                ),
              }),
            ),
            Effect.scoped,
          )
        return Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(global, { recursive: true })
            await fs.writeFile(globalFile, "global-rules")
            await fs.writeFile(configuredFile, "configured-rules")
            await fs.writeFile(oversizedFile, "x".repeat(SessionInstructions.MAX_BYTES + 1))
          })

          // Oversized host configured file is skipped on a wrk_ workspace instead of read unboundedly.
          expect((yield* readInitial(yield* runWith({ global: false, instructions: [oversizedFile] }))).text).toBe("")

          // Transient host stat error on global AGENTS.md marks discovery unavailable, preserving prior state.
          const globalUpdate = yield* readUpdate(
            yield* runWith({ failTarget: globalFile }),
            state({ "core/instructions": [{ path: globalFile, content: "old" }] }),
          )
          expect(globalUpdate.changed).toBe(false)

          // Transient host stat error on a configured instruction marks discovery unavailable too.
          const configuredUpdate = yield* readUpdate(
            yield* runWith({ global: false, instructions: [configuredFile], failTarget: configuredFile }),
            state({ "core/instructions": [{ path: configuredFile, content: "old" }] }),
          )
          expect(configuredUpdate.changed).toBe(false)
        })
      }),
    ),
  )

  it.live("preserves state when a configured instruction hits a transient read failure on local locations", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) => {
        const configuredFile = path.join(tmp.path, "custom.md")
        return Effect.gen(function* () {
          yield* Effect.promise(() => fs.writeFile(configuredFile, "configured-rules"))
          const discovery = yield* start()
          const update = yield* readUpdate(
            yield* discovery.load(),
            state({ "core/instructions": [{ path: configuredFile, content: "old" }] }),
          )
          expect(update.changed).toBe(false)
        }).pipe(
          Effect.provide(
            instructionLayer({
              global: false,
              project: false,
              instructions: [configuredFile],
              environmentLayer: memoryLocalEnvironment((filepath) =>
                Effect.fail(new Environment.Failed({ path: filepath, cause: new Error("EIO") })),
              ),
              locationServiceLayer: Layer.succeed(
                Location.Service,
                Location.Service.of(location({ directory: AbsolutePath.make(tmp.path) })),
              ),
            }),
          ),
        )
      }),
    ),
  )

  it.effect("degrades cleanly to [] on a bare workerd location", () =>
    Effect.gen(function* () {
      const discovery = yield* start()
      const watcher = yield* Watcher.Test
      expect(yield* watcher.subscriptions()).toEqual([])
      expect(yield* discovery.list()).toEqual([])
      // Available empty source must not block step initialization (InitializationBlocked).
      expect((yield* readInitial(yield* discovery.load())).text).toBe("")
    }).pipe(
      Effect.provide(
        instructionLayer({
          environmentLayer: Layer.succeed(Environment.Service, Environment.bare()),
          locationServiceLayer: Layer.succeed(
            Location.Service,
            Location.Service.of(location({ directory: AbsolutePath.make("/") })),
          ),
        }),
      ),
    ),
  )

  it.live("falls back across global configDirs for AGENTS.md and scans relative instructions in all of them", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) => {
        const base = path.join(tmp.path, "z-base")
        const override = path.join(tmp.path, "a-override")
        const alias = path.join(tmp.path, "alias")
        const shared = path.join(tmp.path, "shared")
        const linkedDir = path.join(tmp.path, "linked")
        const home = path.join(tmp.path, "home")
        const baseAgents = path.join(base, "AGENTS.md")
        const overrideAgents = path.join(override, "AGENTS.md")
        const sharedRules = path.join(shared, "rules.md")
        const baseRule = path.join(base, "rules.md")
        const overrideRule = path.join(override, "rules.md")
        const remote = "https://example.test/rules"
        const remoteSlash = "https://example.test/rules/"
        const run = (options?: {
          directory?: string
          project?: boolean
          global?: boolean
          config?: string
          configDirs?: readonly string[]
          instructions?: string[]
        }) =>
          Effect.gen(function* () {
            const discovery = yield* start()
            const watcher = yield* Watcher.Test
            return {
              text: (yield* readInitial(yield* discovery.load())).text,
              subscriptions: yield* watcher.subscriptions(),
            }
          }).pipe(
            Effect.provide(
              instructionLayer({
                config: options?.config ?? override,
                configDirs: options?.configDirs ?? [base, override],
                home,
                project: options?.project ?? false,
                global: options?.global,
                instructions: options?.instructions ?? ["rules.md"],
                http: respond((url) =>
                  url === remote
                    ? new Response("remote-bare")
                    : url === remoteSlash
                      ? new Response("remote-slash")
                      : new Response(null, { status: 404 }),
                ),
                locationServiceLayer: Layer.succeed(
                  Location.Service,
                  Location.Service.of(location({ directory: AbsolutePath.make(options?.directory ?? tmp.path) })),
                ),
              }),
            ),
            Effect.scoped,
          )
        return Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(base, { recursive: true })
            await fs.mkdir(override, { recursive: true })
            await fs.mkdir(shared, { recursive: true })
            await fs.mkdir(linkedDir, { recursive: true })
            await fs.mkdir(home, { recursive: true })
            await fs.symlink(override, alias, process.platform === "win32" ? "junction" : undefined)
            await fs.writeFile(baseAgents, "base-agents")
            await fs.writeFile(sharedRules, "shared-agents")
            await fs.symlink(sharedRules, path.join(linkedDir, "AGENTS.md"))
            await fs.writeFile(baseRule, "base-rule")
            await fs.writeFile(overrideRule, "override-rule")
          })
          const fallback = yield* run({ instructions: ["rules.md", remote, remoteSlash] })
          expect(fallback.subscriptions).toContainEqual({ path: override, type: "entries", names: ["AGENTS.md"] })
          expect(fallback.subscriptions).toContainEqual({ path: base, type: "entries", names: ["AGENTS.md"] })
          expect(fallback.text).toContain(`Instructions from: ${baseAgents}\nbase-agents`)
          expect(fallback.text.indexOf(`Instructions from: ${baseRule}\nbase-rule`)).toBeGreaterThan(-1)
          expect(fallback.text.indexOf(`Instructions from: ${baseRule}\nbase-rule`)).toBeLessThan(
            fallback.text.indexOf(`Instructions from: ${overrideRule}\noverride-rule`),
          )
          expect(fallback.text).toContain(`Instructions from: ${remote}\nremote-bare`)
          expect(fallback.text).toContain(`Instructions from: ${remoteSlash}\nremote-slash`)
          const aliased = yield* run({ configDirs: [base, alias, override] })
          expect(aliased.subscriptions.filter((item) => item.path === override || item.path === alias)).toEqual([
            { path: override, type: "entries", names: ["AGENTS.md"] },
          ])
          const overlapped = yield* run({ directory: base, project: true })
          expect(overlapped.subscriptions.filter((item) => item.path === base)).toEqual([
            { path: base, type: "entries", names: ["AGENTS.md", "CLAUDE.md"] },
          ])
          const symlinkExcluded = yield* run({
            config: linkedDir,
            configDirs: [linkedDir],
            directory: linkedDir,
            project: true,
            global: false,
            instructions: [],
          })
          expect(symlinkExcluded.text).not.toContain("shared-agents")
          const symlinkDeduped = yield* run({
            config: linkedDir,
            configDirs: [linkedDir],
            directory: linkedDir,
            project: true,
            global: true,
            instructions: [],
          })
          expect(symlinkDeduped.text.split("shared-agents")).toHaveLength(2)
          if (process.platform === "win32") {
            const lowerBase = base[0].toLowerCase() + base.slice(1)
            const excluded = yield* run({ directory: lowerBase, project: true, global: false })
            expect(excluded.text).not.toContain("base-agents")
            const deduped = yield* run({ directory: lowerBase, project: true, global: true })
            expect(deduped.text.split("base-agents")).toHaveLength(2)
          }
          yield* Effect.promise(() => fs.writeFile(overrideAgents, "override-agents"))
          const overridden = yield* run()
          expect(overridden.text).toContain(`Instructions from: ${overrideAgents}\noverride-agents`)
          expect(overridden.text).not.toContain(`Instructions from: ${baseAgents}`)
        })
      }),
    ),
  )

  it.live("re-subscribes missing global AGENTS.md watch after config.updated once the directory appears", () =>
    tmpdirScoped().pipe(
      Effect.flatMap((tmp) => {
        const base = path.join(tmp.path, "base")
        const override = path.join(tmp.path, "override")
        const home = path.join(tmp.path, "home")
        const baseAgents = path.join(base, "AGENTS.md")
        const isBaseWatch = (item: Watcher.WatchInput) =>
          item.type === "entries" && item.path === base && item.names.includes("AGENTS.md")
        const isOverrideWatch = (item: Watcher.WatchInput) =>
          item.type === "entries" && item.path === override && item.names.includes("AGENTS.md")
        const subscriptions: Watcher.WatchInput[] = []
        let baseExists = false
        const layer = instructionLayer({
          config: override,
          configDirs: [base, override],
          home,
          project: false,
          locationServiceLayer: Layer.succeed(
            Location.Service,
            Location.Service.of(location({ directory: AbsolutePath.make(tmp.path) })),
          ),
          watcherLayer: (baseWatcher) =>
            Layer.effect(
              Watcher.Service,
              Effect.gen(function* () {
                const inner = yield* Watcher.Service
                return Watcher.Service.of({
                  subscribe: (input, onReady) => {
                    subscriptions.push(input)
                    if (isBaseWatch(input) && !baseExists) return Effect.succeed(Stream.empty)
                    return inner.subscribe(input, onReady)
                  },
                })
              }),
            ).pipe(Layer.provide(baseWatcher)),
        })
        return Effect.gen(function* () {
          yield* Effect.promise(() => fs.mkdir(override, { recursive: true }))
          yield* Effect.promise(() => fs.mkdir(home, { recursive: true }))
          const events = yield* PubSub.unbounded<ReturnType<typeof configUpdated>>()
          const discovery = yield* start(host({ event: { subscribe: () => Stream.fromPubSub(events) } }))
          expect(subscriptions.filter(isBaseWatch)).toHaveLength(1)
          expect(subscriptions.filter(isOverrideWatch)).toHaveLength(1)
          baseExists = true
          yield* Effect.promise(async () => {
            await fs.mkdir(base, { recursive: true })
            await fs.writeFile(baseAgents, "first")
          })
          yield* triggerAndWait(PubSub.publish(events, configUpdated()).pipe(Effect.asVoid))
          expect(subscriptions.filter(isBaseWatch)).toHaveLength(2)
          expect(subscriptions.filter(isOverrideWatch)).toHaveLength(1)
          expect((yield* readInitial(yield* discovery.load())).text).toContain("first")
          yield* Effect.promise(() => fs.writeFile(baseAgents, "second"))
          yield* emitAndWait({ path: baseAgents, type: "update" })
          expect((yield* readInitial(yield* discovery.load())).text).toContain("second")
        }).pipe(Effect.provide(layer))
      }),
    ),
  )
})
