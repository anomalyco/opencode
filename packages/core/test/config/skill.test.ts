import fs from "fs/promises"
import path from "path"
import { describe, expect, test } from "bun:test"
import { Deferred, Effect, Fiber, Layer, Schema, Stream } from "effect"
import { Config } from "@opencode/core/config"
import { Directory, Document, type Entry, Event, Info } from "@opencode/schema/config"
import { ConfigSkillPlugin } from "@opencode/core/config/plugin/skill"
import { ConfigCompatibilityPlugin } from "@opencode/core/config/plugin/compatibility"
import { SkillFile } from "@opencode/core/config/plugin/skill-file"
import { SkillScan } from "@opencode/core/config/plugin/skill-scan"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Bus } from "@opencode/core/bus"
import { Credential } from "@opencode/core/credential"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Skill } from "@opencode/core/skill"
import { SkillDiscovery } from "@opencode/core/skill/discovery"
import { WellKnown } from "@opencode/core/wellknown"
import { emptyCredentialNode, emptyWellknownNode } from "../fixture/config-nodes"
import { advance, drain } from "../lib/clock"
import { tmpdir } from "../fixture/tmpdir"
import { location } from "../fixture/location"
import { testEffect } from "../lib/effect"
import { host } from "../plugin/host"

const emptyDiscovery = SkillDiscovery.Service.of({ pull: () => Effect.succeed([]) })
const watcherLayer = Watcher.testLayer
const it = testEffect(
  Layer.merge(AppNodeBuilder.build(LayerNode.group([Skill.node, Bus.node, FSUtil.node])), watcherLayer),
)
const decode = Schema.decodeUnknownSync(Info)

function write(directory: string, name: string, description: string) {
  return fs.writeFile(
    path.join(directory, name, "SKILL.md"),
    `---
name: ${name}
description: ${description}
---
# ${name}`,
  )
}

const startEntries = Effect.fnUntraced(function* (
  entries: Entry[],
  directory: string,
  home = directory,
  discovery = emptyDiscovery,
  compatibility: { readonly claude: readonly AbsolutePath[]; readonly agents: readonly AbsolutePath[] } = {
    claude: [],
    agents: [],
  },
) {
  const service = yield* Skill.Service
  const pluginHost = host({
    skill: {
      list: () => Effect.die("unused skill.list"),
      transform: service.transform,
      reload: service.reload,
    },
  })
  yield* ConfigCompatibilityPlugin.Plugin.effect(pluginHost).pipe(
    Effect.provide(Config.testLayer(entries, compatibility)),
  )
  yield* ConfigSkillPlugin.Plugin.effect(
    pluginHost,
  ).pipe(
    Effect.provide(Config.testLayer(entries, compatibility)),
    Effect.provideService(SkillDiscovery.Service, discovery),
    Effect.provideService(Global.Service, Global.Service.of({ ...Global.make(), home })),
    Effect.provideService(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make(directory) }))),
  )
  return service
})

const start = (skills: string[], directory: string, discovery = emptyDiscovery) =>
  startEntries(
    [
      new Document({
        type: "document",
        info: decode({ skills }),
      }),
    ],
    directory,
    directory,
    discovery,
  )

const discover = (directory: string, global: string) =>
  Effect.gen(function* () {
    const config = yield* Config.Service
    return { entries: yield* config.entries(), compatibility: yield* config.compatibility!() }
  }).pipe(
    Effect.provide(
      AppNodeBuilder.build(LayerNode.group([Config.node, Bus.node]), [
        Location.node.replace(
          Layer.succeed(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make(directory) }))),
        ),
        Global.node.replace(Global.layerWith({ config: global, home: path.join(global, "home") })),
        Credential.node.replace(emptyCredentialNode),
        WellKnown.node.replace(emptyWellknownNode),
        Watcher.node.replace(Watcher.testLayer),
      ]),
    ),
  )

function emitAndWait(update: Watcher.Update) {
  return Effect.gen(function* () {
    const watcher = yield* Watcher.Test
    const bus = yield* Bus.Service
    const deferred = yield* Deferred.make<void>()
    const fiber = yield* bus.subscribe(Skill.Event.Updated).pipe(
      Stream.runForEach(() => Deferred.succeed(deferred, undefined).pipe(Effect.asVoid)),
      Effect.forkScoped,
    )
    yield* Effect.yieldNow
    yield* watcher.emit(update)
    yield* Deferred.await(deferred).pipe(Effect.timeout("2 seconds"))
    yield* Fiber.interrupt(fiber)
  })
}

describe("SkillFile.parse", () => {
  test("reads disable-model-invocation as autoinvoke", () => {
    const parse = (frontmatter: string) =>
      SkillFile.parse("/repo/skills", "/repo/skills/deploy/SKILL.md", `---\n${frontmatter}\n---\n# deploy`)
    expect(parse("disable-model-invocation: true")).toMatchObject({ skill: { autoinvoke: false } })
    expect(parse("disable-model-invocation: yes")).toMatchObject({ skill: { autoinvoke: false } })
    expect(parse("disable-model-invocation: false")).not.toMatchObject({ skill: { autoinvoke: expect.anything() } })
    expect(parse("disable-model-invocation: maybe")).not.toMatchObject({ skill: { autoinvoke: expect.anything() } })
    expect(
      parse("disable-model-invocation: true\nmetadata:\n  opencode/autoinvoke: true"),
    ).toMatchObject({ skill: { autoinvoke: true } })
  })

  test("parses root and nested skill ids and metadata flags", () => {
    const directory = "/repo/skills"
    expect(
      SkillFile.parse(
        directory,
        "/repo/skills/manual/SKILL.md",
        `---
name: Manual
description: Manual only
metadata:
  opencode/autoinvoke: false
---
# manual`,
      ),
    ).toEqual({
      _tag: "Parsed",
      skill: {
        id: Skill.ID.make("manual"),
        name: Skill.Name.make("Manual"),
        description: "Manual only",
        autoinvoke: false,
        path: AbsolutePath.make("/repo/skills/manual/SKILL.md"),
        content: "# manual",
      },
    })
    expect(SkillFile.parse(directory, "/repo/skills/foo.md", "# foo")).toMatchObject({
      _tag: "Parsed",
      skill: { id: Skill.ID.make("foo") },
    })
    expect(SkillFile.parse("/repo/skills/manual", "/repo/skills/manual/SKILL.md", "# manual")).toMatchObject({
      _tag: "Parsed",
      skill: { id: Skill.ID.make("manual"), name: Skill.Name.make("manual") },
    })
    expect(
      SkillFile.parse(directory, "/repo/skills/broken.md", "---\ndescription: foo: bar\nmetadata: [\n---\n# broken"),
    ).toEqual({ _tag: "Skipped", reason: "markdown" })
  })
})

describe("ConfigSkillPlugin.Plugin", () => {
  it.live("maps config entry types to skill directories", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const claude = path.join(tmp.path, "claude")
          const agents = path.join(tmp.path, "agents")
          const opencode = path.join(tmp.path, "opencode")
          const home = path.join(tmp.path, "home")
          const directory = path.join(tmp.path, "project")
          const expected = [
            path.join(claude, "skills"),
            path.join(agents, "skills"),
            path.join(opencode, "skill"),
            path.join(opencode, "skills"),
            path.join(home, "shared"),
            path.join(directory, "relative"),
          ]
          yield* Effect.promise(() => Promise.all(expected.map((item) => fs.mkdir(item, { recursive: true }))))

          yield* startEntries(
            [
              new Directory({ type: "directory", path: AbsolutePath.make(opencode) }),
              new Document({ type: "document", info: decode({ skills: ["~/shared", "./relative"] }) }),
            ],
            directory,
            home,
            emptyDiscovery,
            { claude: [AbsolutePath.make(claude)], agents: [AbsolutePath.make(agents)] },
          )
          const watcher = yield* Watcher.Test
          expect(yield* watcher.subscriptions()).toEqual(expected.map((item) => ({ path: item, type: "directory", ignore: SkillScan.ignore.toSorted() })))
        }),
      ),
    ),
  )

  it.live("loads directory and individual downloaded skill roots with later-source precedence", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const first = path.join(tmp.path, "first")
          const second = path.join(tmp.path, "second")
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(first, "review"), { recursive: true })
            await fs.mkdir(path.join(second, "deploy"), { recursive: true })
            await fs.mkdir(path.join(second, "review"), { recursive: true })
            await write(first, "review", "First")
            await write(second, "deploy", "Deploy")
            await write(second, "review", "Second")
          })
          const pulls: string[] = []
          const discovery = SkillDiscovery.Service.of({
            pull: (url) => {
              pulls.push(url)
              return Effect.succeed([
                AbsolutePath.make(path.join(second, "deploy")),
                AbsolutePath.make(path.join(second, "review")),
              ])
            },
          })

          const skill = yield* start([first, "https://example.test/skills/"], tmp.path, discovery)
          expect((yield* skill.list()).map((item) => item.id).toSorted()).toEqual([
            Skill.ID.make("deploy"),
            Skill.ID.make("review"),
          ])
          expect((yield* skill.list()).find((item) => item.id === "deploy")?.description).toBe("Deploy")
          expect((yield* skill.list()).find((item) => item.id === "review")?.description).toBe("Second")
          expect(pulls).toEqual(["https://example.test/skills/"])
        }),
      ),
    ),
  )

  it.live("prefers a worktree skill over the parent checkout copy", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const checkout = path.join(tmp.path, "repo")
          const worktree = path.join(checkout, ".worktrees", "feature")
          const parentSkills = path.join(checkout, ".agents", "skills")
          const worktreeSkills = path.join(worktree, ".agents", "skills")
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(checkout, ".git"), { recursive: true })
            await fs.mkdir(path.join(parentSkills, "review"), { recursive: true })
            await fs.mkdir(path.join(worktreeSkills, "review"), { recursive: true })
            await fs.writeFile(path.join(worktree, ".git"), "gitdir: ../../../.git/worktrees/feature\n")
            await write(parentSkills, "review", "Parent checkout")
            await write(worktreeSkills, "review", "Worktree")
          })

          const discovered = yield* discover(worktree, path.join(tmp.path, "global"))
          const skill = yield* startEntries(
            discovered.entries,
            worktree,
            worktree,
            emptyDiscovery,
            discovered.compatibility,
          )
          const review = (yield* skill.list()).find((item) => item.id === "review")

          expect(review?.description).toBe("Worktree")
          expect(review?.path).toBe(AbsolutePath.make(path.join(worktreeSkills, "review", "SKILL.md")))
        }),
      ),
    ),
  )

  it.live("keeps directory skills when a URL source fails", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(tmp.path, "review"), { recursive: true })
            await write(tmp.path, "review", "Available")
          })
          const url = "https://unreachable.example.test/skills/"
          const discovery = SkillDiscovery.Service.of({ pull: () => Effect.die(`failed to pull ${url}`) })

          const skill = yield* start([tmp.path, url], tmp.path, discovery)
          expect((yield* skill.list()).find((item) => item.id === "review")?.description).toBe("Available")
        }),
      ),
    ),
  )

  it.live("rescans directory sources when watched files change", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(tmp.path, "deploy"), { recursive: true })
            await write(tmp.path, "deploy", "Initial")
          })
          const skill = yield* start([tmp.path], tmp.path)
          const watcher = yield* Watcher.Test
          const subscriptions = yield* watcher.subscriptions()
          expect((yield* skill.list()).find((item) => item.id === "deploy")?.description).toBe("Initial")

          const deploy = path.join(tmp.path, "deploy", "SKILL.md")
          yield* Effect.promise(() => write(tmp.path, "deploy", "Updated"))
          yield* emitAndWait({ type: "update", path: deploy })
          expect((yield* skill.list()).find((item) => item.id === "deploy")?.description).toBe("Updated")
          expect(yield* watcher.subscriptions()).toEqual(subscriptions)

          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(tmp.path, "review"), { recursive: true })
            await write(tmp.path, "review", "Review")
          })
          yield* emitAndWait({ type: "create", path: path.join(tmp.path, "review", "SKILL.md") })
          expect((yield* skill.list()).map((item) => item.id)).toEqual([
            Skill.ID.make("deploy"),
            Skill.ID.make("review"),
          ])

          yield* Effect.promise(() => fs.rm(path.join(tmp.path, "review"), { recursive: true }))
          yield* emitAndWait({ type: "delete", path: path.join(tmp.path, "review", "SKILL.md") })
          expect((yield* skill.list()).map((item) => item.id)).toEqual([Skill.ID.make("deploy")])
        }),
      ),
    ),
  )

  it.live("watches canonical files behind symlinked skills", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const source = path.join(tmp.path, "source")
          const target = path.join(tmp.path, "target", "bro")
          const file = path.join(target, "SKILL.md")
          yield* Effect.promise(async () => {
            await fs.mkdir(source, { recursive: true })
            await fs.mkdir(target, { recursive: true })
            await fs.writeFile(file, "---\nname: bro\ndescription: Initial\n---\n# bro")
            await fs.symlink(target, path.join(source, "bro"), process.platform === "win32" ? "junction" : undefined)
          })

          const skill = yield* start([source], tmp.path)
          const watcher = yield* Watcher.Test
          expect((yield* skill.list()).find((item) => item.id === "bro")?.description).toBe("Initial")
          expect(yield* watcher.subscriptions()).toContainEqual({ path: file, type: "file" })

          yield* Effect.promise(() => fs.writeFile(file, "---\nname: bro\ndescription: Updated\n---\n# bro"))
          yield* emitAndWait({ type: "update", path: file })
          expect((yield* skill.list()).find((item) => item.id === "bro")?.description).toBe("Updated")
        }),
      ),
    ),
  )

  it.live("reloads symlinked sources when their target changes", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const source = path.join(tmp.path, "source")
          const first = path.join(tmp.path, "first")
          const second = path.join(tmp.path, "second")
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(first, "bro"), { recursive: true })
            await fs.mkdir(path.join(second, "bro"), { recursive: true })
            await write(first, "bro", "First")
            await write(second, "bro", "Second")
            await fs.symlink(first, source, process.platform === "win32" ? "junction" : undefined)
          })

          const skill = yield* start([source], tmp.path)
          const watcher = yield* Watcher.Test
          expect((yield* skill.list()).find((item) => item.id === "bro")?.description).toBe("First")
          expect(yield* watcher.subscriptions()).toEqual([
            { path: first, type: "directory", ignore: SkillScan.ignore.toSorted() },
            { path: source, type: "file" },
          ])

          yield* Effect.promise(async () => {
            await fs.unlink(source)
            await fs.symlink(second, source, process.platform === "win32" ? "junction" : undefined)
          })
          yield* emitAndWait({ type: "update", path: source })

          expect((yield* skill.list()).find((item) => item.id === "bro")?.description).toBe("Second")
          expect(yield* watcher.subscriptions()).toEqual([
            { path: first, type: "directory", ignore: SkillScan.ignore.toSorted() },
            { path: source, type: "file" },
            { path: second, type: "directory", ignore: SkillScan.ignore.toSorted() },
          ])
        }),
      ),
    ),
  )

  it.live("follows missing source directories as their parents appear", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const source = path.join(tmp.path, "generated", "skills")
          const skill = yield* start([source], tmp.path)
          const watcher = yield* Watcher.Test
          expect(yield* skill.list()).toEqual([])
          expect(yield* watcher.subscriptions()).toEqual([{ path: path.join(tmp.path, "generated"), type: "file" }])

          yield* Effect.promise(() => fs.mkdir(path.join(tmp.path, "generated")))
          yield* watcher.emit({ type: "create", path: path.join(tmp.path, "generated") })
          while ((yield* watcher.subscriptions()).at(-1)?.path !== source) yield* Effect.sleep("10 millis")
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(source, "deploy"), { recursive: true })
            await write(source, "deploy", "Deploy")
          })
          yield* emitAndWait({ type: "create", path: source })
          expect((yield* skill.list()).map((item) => item.id)).toEqual([Skill.ID.make("deploy")])
        }),
      ),
    ),
  )

  it.effect("rescans on a config update only when the skill sources changed", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const directory = path.join(tmp.path, "skills")
          const added = path.join(tmp.path, "added")
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(directory, "probe"), { recursive: true })
            await fs.mkdir(path.join(added, "review"), { recursive: true })
            await write(directory, "probe", "Initial")
            await write(added, "review", "Review")
          })
          const config = yield* Config.Test
          const watcher = yield* Watcher.Test
          const bus = yield* Bus.Service
          const service = yield* Skill.Service
          const entry = (shell: string, skills = [directory]) =>
            new Document({ type: "document", info: decode({ shell, skills }) })
          yield* config.setEntries([entry("first")])
          let reloads = 0
          yield* ConfigSkillPlugin.Plugin.effect(
            host({
              event: { subscribe: () => bus.subscribe(Event.Updated) },
              skill: {
                list: () => Effect.die("unused skill.list"),
                transform: service.transform,
                reload: () => service.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            }),
          )
          yield* drain
          const subscriptions = yield* watcher.subscriptions()

          yield* config.setEntries([entry("second")])
          yield* bus.publish(Event.Updated, {})
          yield* drain
          expect(reloads).toBe(0)
          expect(yield* watcher.subscriptions()).toEqual(subscriptions)

          // The watches left in place still deliver file changes.
          yield* Effect.promise(() => write(directory, "probe", "Updated"))
          yield* watcher.emit({ type: "update", path: path.join(directory, "probe", "SKILL.md") })
          yield* advance(() => reloads === 1)
          expect((yield* service.list()).map((skill) => skill.description)).toEqual(["Updated"])

          yield* config.setEntries([entry("second", [directory, added])])
          yield* bus.publish(Event.Updated, {})
          yield* advance(() => reloads === 2)
          expect((yield* service.list()).map((skill) => skill.description)).toEqual(["Updated", "Review"])
        }).pipe(
          Effect.provide(Config.testLayer()),
          Effect.provideService(SkillDiscovery.Service, emptyDiscovery),
          Effect.provideService(Global.Service, Global.Service.of({ ...Global.make(), home: tmp.path })),
          Effect.provideService(
            Location.Service,
            Location.Service.of(location({ directory: AbsolutePath.make(tmp.path) })),
          ),
        ),
      ),
    ),
  )

  it.effect("retries a remote source that loaded nothing on the next config update", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const url = "https://example.test/skills/"
          const review = path.join(tmp.path, "remote", "review")
          yield* Effect.promise(async () => {
            await fs.mkdir(review, { recursive: true })
            await write(path.dirname(review), "review", "Review")
          })
          let pulls = 0
          const discovery = SkillDiscovery.Service.of({
            pull: () =>
              Effect.suspend(() =>
                pulls++ === 0 ? Effect.die("offline") : Effect.succeed([AbsolutePath.make(review)]),
              ),
          })
          const config = yield* Config.Test
          const bus = yield* Bus.Service
          const service = yield* Skill.Service
          const entry = (shell: string) => new Document({ type: "document", info: decode({ shell, skills: [url] }) })
          yield* config.setEntries([entry("first")])
          let reloads = 0
          yield* ConfigSkillPlugin.Plugin.effect(
            host({
              event: { subscribe: () => bus.subscribe(Event.Updated) },
              skill: {
                list: () => Effect.die("unused skill.list"),
                transform: service.transform,
                reload: () => service.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            }),
          ).pipe(Effect.provideService(SkillDiscovery.Service, discovery))
          expect(yield* service.list()).toEqual([])
          expect(pulls).toBe(1)

          yield* config.setEntries([entry("second")])
          yield* bus.publish(Event.Updated, {})
          yield* advance(() => reloads === 1)
          expect((yield* service.list()).map((skill) => skill.description)).toEqual(["Review"])
          expect(pulls).toBe(2)

          // Once the source has loaded, an unrelated update leaves it alone.
          yield* config.setEntries([entry("third")])
          yield* bus.publish(Event.Updated, {})
          yield* drain
          expect(reloads).toBe(1)
          expect(pulls).toBe(2)
        }).pipe(
          Effect.provide(Config.testLayer()),
          Effect.provideService(Global.Service, Global.Service.of({ ...Global.make(), home: tmp.path })),
          Effect.provideService(
            Location.Service,
            Location.Service.of(location({ directory: AbsolutePath.make(tmp.path) })),
          ),
        ),
      ),
    ),
  )

  for (const source of ["configured", "compatibility"] as const) {
    it.live(`replaces ${source} directory watches after same-path recreation`, () =>
      Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
        Effect.flatMap((tmp) =>
          Effect.gen(function* () {
            const root =
              source === "configured" ? path.join(tmp.path, "source") : path.join(tmp.path, ".claude", "skills")
            const replacement = path.join(tmp.path, "replacement")
            yield* Effect.promise(async () => {
              await fs.mkdir(path.join(root, "probe"), { recursive: true })
              await fs.mkdir(path.join(replacement, "probe"), { recursive: true })
              await write(root, "probe", "Initial")
              await write(replacement, "probe", "Recreated")
            })
            const watched = yield* Effect.promise(() => fs.realpath(root))
            const skill =
              source === "configured"
                ? yield* start([root], tmp.path)
                : yield* startEntries([], tmp.path, tmp.path, emptyDiscovery, {
                    claude: [AbsolutePath.make(path.dirname(root))],
                    agents: [],
                  })
            const watcher = yield* Watcher.Test
            expect(
              (yield* watcher.subscriptions()).filter((item) => item.type === "directory" && item.path === watched),
            ).toHaveLength(1)

            // Allocate the replacement first so its inode cannot reuse the old directory's inode.
            yield* Effect.promise(async () => {
              await fs.rename(root, path.join(tmp.path, "previous"))
              await fs.rename(replacement, root)
            })
            yield* emitAndWait({ type: "update", path: watched })
            expect((yield* skill.list()).find((item) => item.id === "probe")?.description).toBe("Recreated")
            expect(
              (yield* watcher.subscriptions()).filter((item) => item.type === "directory" && item.path === watched),
            ).toHaveLength(2)
          }),
        ),
      ),
    )
  }

  it.effect("discovers skills created inside an existing compatibility root", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) => {
        const claude = path.join(tmp.path, ".claude")
        const skills = path.join(claude, "skills")
        return Effect.gen(function* () {
          yield* Effect.promise(() => fs.mkdir(claude, { recursive: true }))
          const service = yield* Skill.Service
          let reloads = 0
          yield* ConfigCompatibilityPlugin.Plugin.effect(
            host({
              skill: {
                list: () => Effect.die("unused skill.list"),
                transform: service.transform,
                reload: () => service.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            }),
          )
          const watcher = yield* Watcher.Test
          yield* drain
          expect(yield* watcher.subscriptions()).toEqual([{ path: skills, type: "file" }])

          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(skills, "late"), { recursive: true })
            await write(skills, "late", "Late discovery")
          })
          yield* watcher.emit({ type: "create", path: skills })
          yield* advance(() => reloads === 1)
          expect((yield* service.list()).find((item) => item.id === "late")?.description).toBe("Late discovery")
        }).pipe(Effect.provide(Config.testLayer([], { claude: [AbsolutePath.make(claude)], agents: [] })))
      }),
    ),
  )

  it.effect("reloads compatibility skills when their symlinked directory is retargeted", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) => {
        const claude = path.join(tmp.path, ".claude")
        const source = path.join(claude, "skills")
        const first = path.join(tmp.path, "first")
        const second = path.join(tmp.path, "second")
        return Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(first, "probe"), { recursive: true })
            await fs.mkdir(path.join(second, "probe"), { recursive: true })
            await fs.mkdir(claude, { recursive: true })
            await write(first, "probe", "First")
            await write(second, "probe", "Second")
            await fs.symlink(first, source, process.platform === "win32" ? "junction" : undefined)
          })
          const service = yield* Skill.Service
          let reloads = 0
          yield* ConfigCompatibilityPlugin.Plugin.effect(
            host({
              skill: {
                list: () => Effect.die("unused skill.list"),
                transform: service.transform,
                reload: () => service.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            }),
          )
          const watcher = yield* Watcher.Test
          yield* drain
          const subscriptions = yield* watcher.subscriptions()
          expect((yield* service.list()).find((item) => item.id === "probe")?.description).toBe("First")
          expect(subscriptions).toEqual([
            { path: first, type: "directory", ignore: SkillScan.ignore.toSorted() },
            { path: source, type: "file" },
          ])

          yield* Effect.promise(async () => {
            await fs.unlink(source)
            await fs.symlink(second, source, process.platform === "win32" ? "junction" : undefined)
          })
          yield* watcher.emit({ type: "update", path: source })
          yield* advance(() => reloads === 1)
          expect((yield* service.list()).find((item) => item.id === "probe")?.description).toBe("Second")
          expect(yield* watcher.subscriptions()).toEqual([
            ...subscriptions,
            { path: second, type: "directory", ignore: SkillScan.ignore.toSorted() },
          ])
        }).pipe(Effect.provide(Config.testLayer([], { claude: [AbsolutePath.make(claude)], agents: [] })))
      }),
    ),
  )

  it.effect("ignores unrelated config updates and coalesces compatibility bursts into one reload", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const claude = path.join(tmp.path, ".claude")
          const skills = path.join(claude, "skills")
          const service = yield* Skill.Service
          const configTest = yield* Config.Test
          let reloads = 0
          yield* ConfigCompatibilityPlugin.Plugin.effect(
            host({
              skill: {
                list: () => Effect.die("unused skill.list"),
                transform: service.transform,
                reload: () => service.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            }),
          )
          yield* Effect.yieldNow

          yield* configTest.emitChange({ type: "update", path: path.join(tmp.path, "opencode.json") })
          yield* configTest.emitChange({ type: "create", path: path.join(tmp.path, "commands", "review.md") })
          yield* configTest.emitChange({ type: "create", path: path.join(tmp.path, "agents", "reviewer.md") })
          yield* drain
          expect(reloads).toBe(0)

          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(skills, "review"), { recursive: true })
            await write(skills, "review", "Review once")
          })
          yield* configTest.emitChange({ type: "create", path: claude })
          yield* configTest.emitChange({ type: "create", path: path.join(skills, "review", "SKILL.md") })
          yield* configTest.emitChange({ type: "update", path: path.join(skills, "review", "SKILL.md") })
          yield* advance(() => reloads >= 1)
          yield* drain
          expect(reloads).toBe(1)
          expect((yield* service.list()).find((item) => item.id === "review")?.description).toBe("Review once")
        }).pipe(
          Effect.provide(
            Config.testLayer(
              [new Directory({ type: "directory", path: AbsolutePath.make(tmp.path) })],
              { claude: [AbsolutePath.make(path.join(tmp.path, ".claude"))], agents: [] },
            ),
          ),
        ),
      ),
    ),
  )
})
