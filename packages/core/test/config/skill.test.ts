import fs from "fs/promises"
import path from "path"
import { describe, expect, test } from "bun:test"
import { Deferred, Effect, Fiber, Layer, Logger, PubSub, Schema, Stream } from "effect"
import { Config } from "@opencode/core/config"
import { Directory, Document, type Entry, Event, Info } from "@opencode/schema/config"
import { ConfigSkillPlugin } from "@opencode/core/config/plugin/skill"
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
  yield* ConfigSkillPlugin.CompatibilityPlugin.effect(pluginHost).pipe(
    Effect.provide(Config.testLayer(entries, compatibility)),
  )
  yield* ConfigSkillPlugin.Plugin.effect(pluginHost).pipe(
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
    expect(parse("disable-model-invocation: true\nmetadata:\n  opencode/autoinvoke: true")).toMatchObject({
      skill: { autoinvoke: true },
    })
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
            home,
            // `~\` is a home path only on Windows.
            ...(process.platform === "win32" ? [path.join(home, "windows")] : []),
            path.join(directory, "relative"),
          ]
          yield* Effect.promise(() => Promise.all(expected.map((item) => fs.mkdir(item, { recursive: true }))))

          yield* startEntries(
            [
              new Directory({ type: "directory", path: AbsolutePath.make(opencode) }),
              new Document({
                type: "document",
                info: decode({
                  skills: ["~/shared", "~", ...(process.platform === "win32" ? ["~\\windows"] : []), "./relative"],
                }),
              }),
            ],
            directory,
            home,
            emptyDiscovery,
            { claude: [AbsolutePath.make(claude)], agents: [AbsolutePath.make(agents)] },
          )
          const watcher = yield* Watcher.Test
          expect(yield* watcher.subscriptions()).toEqual(
            expected.map((item) => ({ path: item, type: "directory", ignore: SkillScan.ignore.toSorted() })),
          )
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
          expect((yield* skill.list()).find((item) => item.id === "deploy")?.description).toBe("Initial")

          const deploy = path.join(tmp.path, "deploy", "SKILL.md")
          yield* Effect.promise(() => write(tmp.path, "deploy", "Updated"))
          yield* emitAndWait({ type: "update", path: deploy })
          expect((yield* skill.list()).find((item) => item.id === "deploy")?.description).toBe("Updated")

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
          // The new watch is listed once its native subscription starts, a moment before its stream listens, so an event
          // emitted in between is dropped. The rescan that adds the watch can also find the directory and load the skill
          // by itself, before emitAndWait would subscribe. Wait for the skill, emitting again while it is missing.
          const deadline = Date.now() + 10_000
          while (!(yield* skill.list()).some((item) => item.id === Skill.ID.make("deploy"))) {
            if (Date.now() > deadline) return yield* Effect.die(new Error("the deploy skill was never loaded"))
            yield* watcher.emit({ type: "create", path: source })
            yield* Effect.sleep("200 millis")
          }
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

  it.effect("ignores unrelated config updates and coalesces compatibility bursts into one reload", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const claude = path.join(tmp.path, ".claude")
          const skills = path.join(claude, "skills")
          const service = yield* Skill.Service
          const configTest = yield* Config.Test
          let reloads = 0
          yield* ConfigSkillPlugin.CompatibilityPlugin.effect(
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
            Config.testLayer([new Directory({ type: "directory", path: AbsolutePath.make(tmp.path) })], {
              claude: [AbsolutePath.make(path.join(tmp.path, ".claude"))],
              agents: [],
            }),
          ),
        ),
      ),
    ),
  )

  it.effect("keeps unchanged skill watches alive on rescan and drops only removed roots", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const first = path.join(tmp.path, "first")
          const second = path.join(tmp.path, "second")
          const claude = path.join(tmp.path, ".claude")
          const claudeSkills = path.join(claude, "skills")
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(first, "one"), { recursive: true })
            await fs.mkdir(path.join(second, "two"), { recursive: true })
            await fs.mkdir(path.join(claudeSkills, "compat"), { recursive: true })
            await write(first, "one", "v1")
            await write(second, "two", "v1")
            await write(claudeSkills, "compat", "v1")
          })
          const pubsub = yield* PubSub.unbounded<{
            readonly generation: number
            readonly target: string
            readonly update: Watcher.Update
          }>()
          const norm = (target: string) => path.resolve(target).toLowerCase()
          const subscribes: string[] = []
          const unsubscribes: string[] = []
          const latestGen = new Map<string, number>()
          const emit = (target: string, update: Watcher.Update, generation = latestGen.get(target) ?? 0) =>
            PubSub.publish(pubsub, { generation, target, update })
          const eventsLayer = Layer.succeed(
            Watcher.Service,
            Watcher.Service.of({
              subscribe: (input) =>
                Effect.sync(() => {
                  const key = norm(input.path)
                  const generation = (latestGen.get(key) ?? 0) + 1
                  latestGen.set(key, generation)
                  subscribes.push(key)
                  return Stream.fromPubSub(pubsub).pipe(
                    Stream.filter((item) => item.target === key && item.generation === generation),
                    Stream.map((item) => item.update),
                    Stream.ensuring(Effect.sync(() => unsubscribes.push(key))),
                  )
                }),
            }),
          )
          let reloads = 0
          yield* Effect.gen(function* () {
            const configTest = yield* Config.Test
            const bus = yield* Bus.Service
            const service = yield* Skill.Service
            const pluginHost = host({
              event: { subscribe: () => bus.subscribe(Event.Updated) },
              skill: {
                list: () => Effect.die("unused skill.list"),
                transform: service.transform,
                reload: () => service.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            })
            const doc = (skills: string[]) => new Document({ type: "document", info: decode({ skills }) })
            yield* configTest.setEntries([doc([first, second])])
            yield* ConfigSkillPlugin.Plugin.effect(pluginHost)
            yield* ConfigSkillPlugin.CompatibilityPlugin.effect(pluginHost)
            yield* drain
            const firstKey = norm(yield* Effect.promise(() => fs.realpath(first)))
            const secondKey = norm(yield* Effect.promise(() => fs.realpath(second)))
            const claudeKey = norm(yield* Effect.promise(() => fs.realpath(claudeSkills)))
            const initialSubscribes = [...subscribes]
            expect(initialSubscribes).toContain(firstKey)
            expect(initialSubscribes).toContain(secondKey)
            expect(initialSubscribes).toContain(claudeKey)
            expect(unsubscribes).toEqual([])

            // Editing a file inside an unchanged skill dir reloads without stopping or re-subscribing.
            yield* Effect.promise(() => write(first, "one", "v2"))
            yield* emit(firstKey, { type: "update", path: path.join(first, "one", "SKILL.md") })
            yield* advance(() => reloads === 1)
            expect(subscribes).toEqual(initialSubscribes)
            expect(unsubscribes).toEqual([])

            // Editing a file inside an unchanged compatibility dir also keeps its watch alive.
            yield* Effect.promise(() => write(claudeSkills, "compat", "v2"))
            yield* emit(claudeKey, { type: "update", path: path.join(claudeSkills, "compat", "SKILL.md") })
            yield* advance(() => reloads === 2)
            expect(subscribes).toEqual(initialSubscribes)
            expect(unsubscribes).toEqual([])

            // Removing one configured root drops only that root while keeping `first` alive.
            yield* configTest.setEntries([doc([first])])
            yield* bus.publish(Event.Updated, {})
            yield* advance(() => reloads === 3)
            yield* drain
            expect(subscribes).toEqual(initialSubscribes)
            expect(unsubscribes).toEqual([secondKey])

            // Replacing `first` (renamed aside across mkdir so the inode cannot be reused) replaces the
            // stale watch so subsequent skill `three` is reported.
            const oldGen = latestGen.get(firstKey)!
            const gone = `${first}.gone`
            yield* Effect.promise(async () => {
              await fs.rename(first, gone)
              try {
                await fs.mkdir(path.join(first, "two"), { recursive: true })
                await write(first, "two", "v1")
              } finally {
                await fs.rm(gone, { recursive: true, force: true })
              }
            })
            yield* emit(firstKey, { type: "create", path: path.join(first, "two", "SKILL.md") }, oldGen)
            yield* advance(() => reloads === 4)
            yield* drain
            expect(latestGen.get(firstKey)).toBe(oldGen + 1)
            expect(unsubscribes).toEqual([secondKey, firstKey])

            yield* Effect.promise(async () => {
              await fs.mkdir(path.join(first, "three"), { recursive: true })
              await write(first, "three", "v1")
            })
            yield* emit(firstKey, { type: "create", path: path.join(first, "three", "SKILL.md") }, oldGen + 1)
            yield* advance(() => reloads === 5)
            expect((yield* service.list()).map((item) => item.id)).toContain(Skill.ID.make("three"))
          }).pipe(
            Effect.provide(eventsLayer),
            Effect.provide(Config.testLayer([], { claude: [AbsolutePath.make(claude)], agents: [] })),
            Effect.provideService(SkillDiscovery.Service, emptyDiscovery),
            Effect.provideService(Global.Service, Global.Service.of(Global.make())),
            Effect.provideService(
              Location.Service,
              Location.Service.of(location({ directory: AbsolutePath.make(tmp.path) })),
            ),
          )
        }),
      ),
    ),
  )

  it.effect("removes the stale skill watch before subscribing the replacement identity", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const first = path.join(tmp.path, "first")
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(first, "one"), { recursive: true })
            await write(first, "one", "v1")
          })
          const pubsub = yield* PubSub.unbounded<Watcher.Update>()
          const order: string[] = []
          let calls = 0
          let releaseUnsub!: () => void
          const unsubGate = new Promise<void>((resolve) => {
            releaseUnsub = resolve
          })
          const watcherService = Layer.succeed(
            Watcher.Service,
            Watcher.Service.of({
              subscribe: () =>
                Effect.sync(() => {
                  const call = ++calls
                  order.push(`subscribe:${call}`)
                  return Stream.fromPubSub(pubsub).pipe(
                    Stream.ensuring(
                      Effect.promise(async () => {
                        order.push(`unsubscribe:${call}:start`)
                        if (call === 1) await unsubGate
                        order.push(`unsubscribe:${call}:end`)
                      }),
                    ),
                  )
                }),
            }),
          )
          let reloads = 0
          yield* Effect.gen(function* () {
            const bus = yield* Bus.Service
            const service = yield* Skill.Service
            const pluginHost = host({
              event: { subscribe: () => bus.subscribe(Event.Updated) },
              skill: {
                list: () => Effect.die("unused skill.list"),
                transform: service.transform,
                reload: () => service.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            })
            yield* ConfigSkillPlugin.Plugin.effect(pluginHost)
            yield* drain
            expect(order).toEqual(["subscribe:1"])

            const gone = `${first}.gone`
            yield* Effect.promise(async () => {
              await fs.rename(first, gone)
              try {
                await fs.mkdir(path.join(first, "two"), { recursive: true })
                await write(first, "two", "v1")
              } finally {
                await fs.rm(gone, { recursive: true, force: true })
              }
            })
            const update: Watcher.Update = { type: "create", path: path.join(first, "two", "SKILL.md") }
            yield* PubSub.publish(pubsub, update)
            yield* advance(() => order.includes("unsubscribe:1:start"))
            yield* drain
            expect(order).toEqual(["subscribe:1", "unsubscribe:1:start"])

            releaseUnsub()
            yield* advance(() => reloads === 1)
            yield* drain
            expect(order).toEqual(["subscribe:1", "unsubscribe:1:start", "unsubscribe:1:end", "subscribe:2"])
          }).pipe(
            Effect.ensuring(Effect.sync(() => releaseUnsub())),
            Effect.provide(watcherService),
            Effect.provide(Config.testLayer([new Document({ type: "document", info: decode({ skills: [first] }) })])),
            Effect.provideService(SkillDiscovery.Service, emptyDiscovery),
            Effect.provideService(Global.Service, Global.Service.of(Global.make())),
            Effect.provideService(
              Location.Service,
              Location.Service.of(location({ directory: AbsolutePath.make(tmp.path) })),
            ),
          )
        }),
      ),
    ),
  )

  it.effect("keeps receiving skill updates after replacing a directory with a path-deduplicating native watcher", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const first = path.join(tmp.path, "first")
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(first, "one"), { recursive: true })
            await write(first, "one", "v1")
          })
          const norm = (target: string) =>
            process.platform === "win32" ? path.resolve(target).toLowerCase() : path.resolve(target)
          const openByPath = new Map<string, number>()
          const liveByPath = new Map<string, (update: Watcher.Update) => void>()
          const order: string[] = []
          const blindCalls: number[] = []
          let calls = 0
          let releaseUnsub!: () => void
          const unsubGate = new Promise<void>((resolve) => {
            releaseUnsub = resolve
          })
          const native: Watcher.NativeInterface = {
            subscribe: (input) =>
              Effect.sync(() => {
                const call = ++calls
                const key = norm(input.target)
                const blind = (openByPath.get(key) ?? 0) > 0
                openByPath.set(key, (openByPath.get(key) ?? 0) + 1)
                order.push(`subscribe:${call}`)
                if (blind) blindCalls.push(call)
                else liveByPath.set(key, input.publish)
                return {
                  unsubscribe: async () => {
                    order.push(`unsubscribe:${call}:start`)
                    if (call === 1) await unsubGate
                    const remaining = (openByPath.get(key) ?? 1) - 1
                    if (remaining <= 0) openByPath.delete(key)
                    else openByPath.set(key, remaining)
                    if (liveByPath.get(key) === input.publish) liveByPath.delete(key)
                    order.push(`unsubscribe:${call}:end`)
                  },
                }
              }),
          }
          const emit = (target: string, update: Watcher.Update) =>
            Effect.sync(() => {
              liveByPath.get(norm(target))?.(update)
            })
          const nativeWatcher = Watcher.layer().pipe(Layer.provide(Layer.succeed(Watcher.Native, native)))
          let reloads = 0
          yield* Effect.gen(function* () {
            const bus = yield* Bus.Service
            const service = yield* Skill.Service
            const pluginHost = host({
              event: { subscribe: () => bus.subscribe(Event.Updated) },
              skill: {
                list: () => Effect.die("unused skill.list"),
                transform: service.transform,
                reload: () => service.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            })
            yield* ConfigSkillPlugin.Plugin.effect(pluginHost)
            yield* drain
            const firstReal = yield* Effect.promise(() => fs.realpath(first))
            expect(order).toEqual(["subscribe:1"])

            const gone = `${first}.gone`
            yield* Effect.promise(async () => {
              await fs.rename(first, gone)
              try {
                await fs.mkdir(path.join(first, "two"), { recursive: true })
                await write(first, "two", "v1")
              } finally {
                await fs.rm(gone, { recursive: true, force: true })
              }
            })
            yield* emit(firstReal, { type: "create", path: path.join(first, "two", "SKILL.md") })
            yield* advance(() => order.includes("unsubscribe:1:start"))
            yield* drain
            expect(order).toEqual(["subscribe:1", "unsubscribe:1:start"])

            releaseUnsub()
            yield* advance(() => reloads === 1)
            yield* drain
            expect(order).toEqual(["subscribe:1", "unsubscribe:1:start", "unsubscribe:1:end", "subscribe:2"])
            expect(blindCalls).toEqual([])

            yield* Effect.promise(async () => {
              await fs.mkdir(path.join(first, "three"), { recursive: true })
              await write(first, "three", "v1")
            })
            yield* emit(firstReal, { type: "create", path: path.join(first, "three", "SKILL.md") })
            yield* advance(() => reloads === 2)
            expect((yield* service.list()).map((item) => item.id)).toContain(Skill.ID.make("three"))
          }).pipe(
            Effect.ensuring(Effect.sync(() => releaseUnsub())),
            Effect.provide(nativeWatcher),
            Effect.provide(Config.testLayer([new Document({ type: "document", info: decode({ skills: [first] }) })])),
            Effect.provideService(SkillDiscovery.Service, emptyDiscovery),
            Effect.provideService(Global.Service, Global.Service.of(Global.make())),
            Effect.provideService(
              Location.Service,
              Location.Service.of(location({ directory: AbsolutePath.make(tmp.path) })),
            ),
          )
        }),
      ),
    ),
  )
})

describe("ConfigSkillPlugin.Plugin skipped skills", () => {
  it.live("warns at the default log level when a skill file cannot be loaded", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          yield* Effect.promise(async () => {
            // Unparseable YAML reaches gray-matter twice: directly and through the sanitize fallback.
            await fs.mkdir(path.join(tmp.path, "unparseable"), { recursive: true })
            await fs.writeFile(
              path.join(tmp.path, "unparseable", "SKILL.md"),
              "---\ndescription: foo: bar\nmetadata: [\n---\n# unparseable",
            )
            // Parses as YAML, but the frontmatter decodes into the wrong shape.
            await fs.mkdir(path.join(tmp.path, "mismatch"), { recursive: true })
            await fs.writeFile(
              path.join(tmp.path, "mismatch", "SKILL.md"),
              "---\nname: mismatch\ndescription: [not, a, string]\n---\n# mismatch",
            )
          })
          const warnings: string[] = []
          const skill = yield* start([tmp.path], tmp.path).pipe(
            Effect.withLogger(
              Logger.make((entry) => {
                if (entry.logLevel === "Warn") warnings.push(JSON.stringify([entry.message, entry.cause]))
              }),
            ),
          )

          expect(yield* skill.list()).toEqual([])
          expect(warnings.filter((line) => line.includes("skill file skipped"))).toHaveLength(2)
          expect(warnings.some((line) => line.includes("unparseable") && line.includes("markdown"))).toBe(true)
          expect(warnings.some((line) => line.includes("mismatch") && line.includes("frontmatter"))).toBe(true)
        }),
      ),
    ),
  )
})

describe("ConfigCompatibilityPlugin.Plugin skipped skills", () => {
  it.live("warns at the default log level when a Claude-compatible skill file cannot be loaded", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(tmp.path, ".claude", "skills", "broken"), { recursive: true })
            await fs.writeFile(
              path.join(tmp.path, ".claude", "skills", "broken", "SKILL.md"),
              [
                "---",
                "name: broken",
                "description: [not, a, string]",
                "---",
                "# broken",
              ].join(String.fromCharCode(10)),
            )
          })
          const warnings: string[] = []
          yield* startEntries([], tmp.path, tmp.path, emptyDiscovery, {
            claude: [AbsolutePath.make(path.join(tmp.path, ".claude"))],
            agents: [],
          }).pipe(
            Effect.withLogger(
              Logger.make((entry) => {
                if (entry.logLevel === "Warn") warnings.push(JSON.stringify([entry.message, entry.cause]))
              }),
            ),
          )

          expect(warnings.filter((line) => line.includes("skill file skipped"))).toHaveLength(1)
          expect(warnings.some((line) => line.includes("broken") && line.includes("frontmatter"))).toBe(true)
        }),
      ),
    ),
  )
})
