import { describe, expect } from "bun:test"
import { $ } from "bun"
import { eq } from "drizzle-orm"
import fs from "fs/promises"
import path from "path"
import { Duration, Effect, Fiber, Layer, PlatformError, Sink, Stream } from "effect"
import { ChildProcessSpawner } from "effect/process"
import { ExitCode, makeHandle, ProcessId } from "effect/process/ChildProcessSpawner"
import { TestClock } from "effect/testing"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { ArtifactTable } from "@opencode/core/artifact/sql"
import { Bus } from "@opencode/core/bus"
import { Artifact } from "@opencode/schema/artifact"
import { PermissionSaved } from "@opencode/schema/permission-saved"
import { Worktree } from "@opencode/schema/worktree"
import { Database } from "@opencode/core/database/database"
import { WorkspaceConnector } from "@opencode/core/environment/workspace-connector"
import { Location } from "@opencode/core/location"
import { PermissionTable } from "@opencode/core/permission/sql"
import { Project } from "@opencode/core/project"
import { ProjectSchema } from "@opencode/core/project/schema"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath, RelativePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionTable } from "@opencode/core/session/sql"
import { Workspace } from "@opencode/core/workspace"
import { WorktreeTable } from "@opencode/core/worktree/sql"
import { Global } from "@opencode/util/global"
import { Hash } from "@opencode/util/hash"
import { initGit } from "./fixture/git"
import { countingSpawner } from "./fixture/spawn"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const it = testEffect(AppNodeBuilder.build(LayerNode.group([Project.node, Database.node, Bus.node])))

describe("Project.list", () => {
  it.effect("returns complete projects ordered by recent activity", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const project = yield* Project.Service
      yield* db
        .insert(ProjectTable)
        .values([
          {
            id: Project.ID.make("older"),
            worktree: abs("/older"),
            vcs: "git",
            name: "Older",
            icon_color: "#000000",
            commands: { start: "bun dev" },
            sandboxes: [abs("/older/sandbox")],
            time_created: 1,
            time_updated: 1,
            time_active: 4,
          },
          {
            id: Project.ID.make("newer"),
            worktree: abs("/newer"),
            sandboxes: [],
            time_created: 2,
            time_updated: 2,
            time_initialized: 3,
            time_active: 3,
          },
        ])
        .run()

      expect(yield* project.list()).toEqual([
        {
          id: Project.ID.make("older"),
          canonical: abs("/older"),
          vcs: "git",
          name: "Older",
          icon: { color: "#000000" },
          commands: { start: "bun dev" },
          time: { created: 1, updated: 1, active: 4 },
          sandboxes: [abs("/older/sandbox")],
        },
        {
          id: Project.ID.make("newer"),
          canonical: abs("/newer"),
          time: { created: 2, updated: 2, active: 3 },
          sandboxes: [],
        },
      ])
    }),
  )
})

describe("Project.update", () => {
  it.effect("updates and clears project metadata", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const project = yield* Project.Service
      const id = Project.ID.make("update")
      yield* db
        .insert(ProjectTable)
        .values({
          id,
          worktree: abs("/update"),
          sandboxes: [],
          time_created: 1,
          time_updated: 1,
          time_active: 1,
        })
        .run()

      expect(
        yield* project.update({
          projectID: id,
          name: "Updated",
          icon: { color: "blue", override: "data:image/png;base64,test" },
          commands: { start: "bun install" },
        }),
      ).toMatchObject({
        id,
        name: "Updated",
        icon: { color: "blue", override: "data:image/png;base64,test" },
        commands: { start: "bun install" },
      })

      expect(
        yield* project.update({
          projectID: id,
          name: "",
          icon: { color: "", override: "" },
          commands: { start: "" },
        }),
      ).toMatchObject({ id })
      expect((yield* project.list())[0]).toEqual({
        id,
        canonical: abs("/update"),
        time: { created: 1, updated: expect.any(Number), active: 1 },
        sandboxes: [],
      })
    }),
  )
})

describe("Project.activate", () => {
  it.effect("records activity without editing metadata time and throttles repeats", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const project = yield* Project.Service
      const id = Project.ID.make("activate")
      yield* db
        .insert(ProjectTable)
        .values({ id, worktree: abs("/activate"), sandboxes: [], time_created: 1, time_updated: 1, time_active: 1 })
        .run()

      yield* project.activate(id)
      const first = (yield* project.list())[0]
      expect(first?.time.updated).toBe(1)
      expect(first?.time.active).toBeGreaterThan(1)

      yield* db.update(ProjectTable).set({ time_active: 2, time_updated: 1 }).run()
      yield* project.activate(id)
      expect((yield* project.list())[0]?.time).toEqual({ created: 1, updated: 1, active: 2 })
    }),
  )
})

describe("Project archiving", () => {
  it.effect("lists archived projects only when requested", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const project = yield* Project.Service
      yield* db
        .insert(ProjectTable)
        .values([
          { id: Project.ID.make("active"), worktree: abs("/active"), sandboxes: [], time_active: 2 },
          {
            id: Project.ID.make("archived"),
            worktree: abs("/archived"),
            sandboxes: [],
            time_active: 1,
            time_archived: 5,
          },
        ])
        .run()

      expect((yield* project.list()).map((item) => item.id)).toEqual([Project.ID.make("active")])
      const all = yield* project.list({ archived: true })
      expect(all.map((item) => item.id)).toEqual([Project.ID.make("active"), Project.ID.make("archived")])
      expect(all[1]?.time.archived).toBe(5)
    }),
  )

  it.live("archives projects whose directories are gone and unarchives them on resolve", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const kept = path.join(tmp.path, "kept")
      const removed = path.join(tmp.path, "removed")
      yield* Effect.promise(() => Promise.all([fs.mkdir(kept), fs.mkdir(removed)]))
      const project = yield* Project.Service
      const bus = yield* Bus.Service
      const keptProject = yield* project.resolve(abs(kept))
      const removedProject = yield* project.resolve(abs(removed))
      yield* project.update({ projectID: removedProject.id, name: "Removed" })
      yield* idle()
      const updated = (yield* project.list()).find((item) => item.id === removedProject.id)?.time.updated
      const updates: Project.Info[] = []
      yield* bus.subscribe(ProjectSchema.Event.Updated).pipe(
        Stream.runForEach((event) => Effect.sync(() => updates.push(event.data))),
        Effect.forkScoped({ startImmediately: true }),
      )

      yield* Effect.promise(() => fs.rm(removed, { recursive: true }))
      yield* project.sweep()
      yield* project.sweep()
      yield* Effect.yieldNow

      expect((yield* project.list()).map((item) => item.id)).toEqual([keptProject.id])
      const archived = (yield* project.list({ archived: true })).find((item) => item.id === removedProject.id)
      expect(archived?.time.archived).toBeNumber()
      expect(archived?.time.updated).toBe(updated)
      expect(updates).toEqual([archived!])

      yield* Effect.promise(() => fs.mkdir(removed))
      yield* project.resolve(abs(removed))
      yield* project.resolve(abs(removed))
      yield* Effect.yieldNow

      const restored = (yield* project.list()).find((item) => item.id === removedProject.id)
      expect(restored).toMatchObject({ name: "Removed", time: { updated } })
      expect(restored?.time.archived).toBeUndefined()
      expect(updates).toEqual([archived!, restored!])
    }),
  )

  it.live("moves the canonical directory to a surviving clone instead of archiving", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const main = path.join(tmp.path, "repo")
      const clone = path.join(tmp.path, "clone")
      const linked = path.join(tmp.path, "linked")
      yield* Effect.promise(async () => {
        await fs.mkdir(main)
        await initRepo(main, { commit: true, remote: "git@github.com:owner/repo.git" })
        await $`git clone --no-hardlinks ${main} ${clone}`.quiet()
        await $`git remote set-url origin git@github.com:owner/repo.git`.cwd(clone).quiet()
        await $`git worktree add ${linked} -b linked`.cwd(main).quiet()
      })
      const project = yield* Project.Service
      const initial = yield* project.resolve(abs(main))
      yield* project.resolve(abs(linked))
      yield* project.resolve(abs(clone))
      yield* idle()

      yield* Effect.promise(() => fs.rm(main, { recursive: true }))
      yield* project.sweep()

      const info = (yield* project.list()).find((item) => item.id === initial.id)
      expect(info?.canonical).toBe(yield* real(clone))
      expect(info?.time.archived).toBeUndefined()
    }),
  )

  it.live("skips projects updated or active within the last sweep interval", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const project = yield* Project.Service
      const old = Date.now() - 2 * 60 * 60 * 1000
      yield* db
        .insert(ProjectTable)
        .values([
          {
            id: Project.ID.make("updated"),
            worktree: abs("/opencode-missing-updated"),
            sandboxes: [],
            time_active: old,
          },
          {
            id: Project.ID.make("active"),
            worktree: abs("/opencode-missing-active"),
            sandboxes: [],
            time_updated: old,
          },
          {
            id: Project.ID.make("idle"),
            worktree: abs("/opencode-missing-idle"),
            sandboxes: [],
            time_updated: old,
            time_active: old,
          },
        ])
        .run()

      yield* project.sweep()

      expect((yield* project.list()).map((item) => item.id).toSorted()).toEqual([
        Project.ID.make("active"),
        Project.ID.make("updated"),
      ])
    }),
  )

  it.effect("never archives the global project", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const project = yield* Project.Service
      yield* db
        .insert(ProjectTable)
        .values({
          id: Project.ID.global,
          worktree: abs("/opencode-missing-global"),
          sandboxes: [],
          time_updated: 1,
          time_active: 1,
        })
        .run()

      yield* project.sweep()

      expect((yield* project.list()).map((item) => item.id)).toEqual([Project.ID.global])
    }),
  )
})

// Backdates every Project past the sweep's recent-activity window.
const idle = Effect.fn(function* () {
  const db = (yield* Database.Service).db
  yield* db.update(ProjectTable).set({ time_updated: 1, time_active: 1 }).run()
})

function remoteID(remote: string) {
  return Project.ID.make(Hash.fast(`git-remote:${remote}`))
}

function abs(value: string) {
  return AbsolutePath.make(value)
}

function real(value: string) {
  return Effect.promise(() => fs.realpath(value)).pipe(Effect.map((value) => AbsolutePath.make(value)))
}

async function initRepo(dir: string, opts?: { commit?: boolean; remote?: string }) {
  await initGit(dir)
  if (opts?.commit) await $`git commit --allow-empty -m root`.cwd(dir).quiet()
  if (opts?.remote) await $`git remote add origin ${opts.remote}`.cwd(dir).quiet()
}

async function rootCommit(dir: string) {
  return (await $`git rev-list --max-parents=0 HEAD`.cwd(dir).text()).trim()
}

describe("Project.resolve", () => {
  it.live("creates distinct deterministic projects for exact markerless directories", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const project = yield* Project.Service
      const nested = path.join(tmp.path, "notes", "drafts")
      yield* Effect.promise(() => fs.mkdir(nested, { recursive: true }))

      const result = yield* project.resolve(abs(tmp.path))
      const repeated = yield* project.resolve(abs(`${tmp.path}${path.sep}.`))
      const child = yield* project.resolve(abs(nested))

      expect(result.id).not.toBe(Project.ID.global)
      expect(repeated.id).toBe(result.id)
      expect(child.id).not.toBe(result.id)
      expect(result.directory).toBe(yield* real(tmp.path))
      expect(child.directory).toBe(yield* real(nested))
      expect(result.canonical).toBe(result.directory)
      expect(result.previous).toBeUndefined()
      expect(result.vcs).toBeUndefined()
    }),
  )

  it.live("repository markers override markerless directory projects", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const nested = path.join(tmp.path, "packages", "app")
      yield* Effect.promise(() => fs.mkdir(nested, { recursive: true }))
      const project = yield* Project.Service
      const root = yield* project.resolve(abs(tmp.path))
      const child = yield* project.resolve(abs(nested))

      yield* Effect.promise(() => initRepo(tmp.path, { commit: true }))
      const repository = yield* project.resolve(abs(nested))

      expect(root.id).not.toBe(child.id)
      expect(repository.id).not.toBe(root.id)
      expect(repository.id).not.toBe(child.id)
      expect(repository.directory).toBe(yield* real(tmp.path))
      expect(repository.vcs?.type).toBe("git")
    }),
  )

  it.live("does not publish project updates for first or repeated resolutions", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(tmp.path, { commit: true, remote: "git@github.com:owner/repo.git" }))
      const project = yield* Project.Service
      const bus = yield* Bus.Service
      const updates: Project.Info[] = []
      yield* bus.subscribe(ProjectSchema.Event.Updated).pipe(
        Stream.runForEach((event) => Effect.sync(() => updates.push(event.data))),
        Effect.forkScoped({ startImmediately: true }),
      )

      yield* project.resolve(abs(tmp.path))
      yield* project.resolve(abs(tmp.path))
      yield* Effect.yieldNow

      expect(updates).toEqual([])
    }),
  )

  it.live("publishes preserved project metadata when its canonical directory is renamed", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const before = path.join(tmp.path, "before")
      const after = path.join(tmp.path, "after")
      yield* Effect.promise(() => fs.mkdir(before))
      yield* Effect.promise(() => initRepo(before, { commit: true, remote: "git@github.com:owner/repo.git" }))
      const project = yield* Project.Service
      const bus = yield* Bus.Service
      const initial = yield* project.resolve(abs(before))
      yield* project.update({ projectID: initial.id, name: "Preserved name" })
      const updates: Project.Info[] = []
      yield* bus.subscribe(ProjectSchema.Event.Updated).pipe(
        Stream.runForEach((event) => Effect.sync(() => updates.push(event.data))),
        Effect.forkScoped({ startImmediately: true }),
      )

      yield* Effect.promise(() => fs.rename(before, after))
      const renamed = yield* project.resolve(abs(after))
      yield* Effect.yieldNow

      expect(renamed.id).toBe(initial.id)
      expect(renamed.canonical).toBe(yield* real(after))
      expect(updates).toHaveLength(1)
      expect(updates).toEqual((yield* project.list()).filter((item) => item.id === initial.id))
      expect(updates[0]).toMatchObject({
        id: initial.id,
        canonical: yield* real(after),
        name: "Preserved name",
      })
    }),
  )

  it.live("keeps the canonical project directory when opening another clone", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const main = path.join(tmp.path, "repo")
      const clone = path.join(tmp.path, "other-clone")
      const linked = path.join(tmp.path, "linked")
      yield* Effect.promise(async () => {
        await fs.mkdir(main)
        await initRepo(main, { commit: true, remote: "git@github.com:owner/repo.git" })
        await $`git clone --no-hardlinks ${main} ${clone}`.quiet()
        await $`git remote set-url origin https://github.com/owner/repo.git`.cwd(clone).quiet()
        await $`git worktree add ${linked} -b linked`.cwd(main).quiet()
      })
      const project = yield* Project.Service
      const bus = yield* Bus.Service
      const initial = yield* project.resolve(abs(main))
      const updates: Project.Info[] = []
      yield* bus.subscribe(ProjectSchema.Event.Updated).pipe(
        Stream.runForEach((event) => Effect.sync(() => updates.push(event.data))),
        Effect.forkScoped({ startImmediately: true }),
      )

      for (const directory of [clone, linked, main, clone]) {
        const resolved = yield* project.resolve(abs(directory))
        expect(resolved.id).toBe(initial.id)
        expect(resolved.directory).toBe(abs(directory))
        expect(resolved.canonical).toBe(abs(directory === clone ? clone : main))
        expect((yield* project.list()).find((item) => item.id === initial.id)?.canonical).toBe(abs(main))
      }
      yield* Effect.yieldNow

      expect(updates).toEqual([])
    }),
  )

  it.live("returns deterministic directory project for git repo with no commits and no remote", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const first = path.join(tmp.path, "first")
      const second = path.join(tmp.path, "second")
      yield* Effect.promise(async () => {
        await Promise.all([fs.mkdir(first), fs.mkdir(second)])
        await Promise.all([initRepo(first), initRepo(second)])
      })
      const db = (yield* Database.Service).db
      yield* db
        .insert(ProjectTable)
        .values({ id: Project.ID.global, worktree: abs("/"), sandboxes: [] })
        .onConflictDoNothing()
        .run()
      const project = yield* Project.Service

      const result = yield* project.resolve(abs(first))
      const other = yield* project.resolve(abs(second))
      const expected = yield* real(first)

      expect(result.id).toBe(Project.ID.make(Hash.fast(`directory:${expected}`)))
      expect(result.id).not.toBe(Project.ID.global)
      expect(other.id).not.toBe(result.id)
      expect(result.directory).toBe(expected)
      expect(result.canonical).toBe(expected)
      expect(result.previous).toBeUndefined()
      expect(result.vcs?.type).toBe("git")
      expect((yield* project.list()).find((item) => item.id === result.id)?.canonical).toBe(expected)
    }),
  )

  it.live("falls back to root commit when origin is missing and the cached id is corrupt", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(tmp.path, { commit: true }))
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, ".git", "opencode"), "\u0000".repeat(40)))
      const project = yield* Project.Service

      const result = yield* project.resolve(abs(tmp.path))

      expect(result.id).toBe(Project.ID.make(yield* Effect.promise(() => rootCommit(tmp.path))))
      expect(result.directory).toBe(yield* real(tmp.path))
      expect(result.canonical).toBe(result.directory)
      expect(result.previous).toBeUndefined()
      expect(result.vcs?.type).toBe("git")
    }),
  )

  it.live("prefers normalized origin over root commit", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(tmp.path, { commit: true, remote: "git@github.com:Acme/App.git" }))
      const project = yield* Project.Service

      const result = yield* project.resolve(abs(tmp.path))

      expect(result.id).toBe(remoteID("github.com/acme/app"))
      expect(result.id).not.toBe(Project.ID.make(yield* Effect.promise(() => rootCommit(tmp.path))))
      expect(result.directory).toBe(yield* real(tmp.path))
      expect(result.vcs?.type).toBe("git")
    }),
  )

  it.live("normalizes ssh and https remotes to the same id", () =>
    Effect.gen(function* () {
      const ssh = yield* tmpdirScoped()
      const https = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(ssh.path, { commit: true, remote: "git@github.com:owner/repo.git" }))
      yield* Effect.promise(() => initRepo(https.path, { commit: true, remote: "https://github.com/owner/repo.git" }))
      const project = yield* Project.Service

      const a = yield* project.resolve(abs(ssh.path))
      const b = yield* project.resolve(abs(https.path))

      expect(a.id).toBe(remoteID("github.com/owner/repo"))
      expect(b.id).toBe(a.id)
    }),
  )

  it.live("ignores file remotes and falls back to root commit", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(tmp.path, { commit: true, remote: `file://${tmp.path}` }))
      const project = yield* Project.Service

      const result = yield* project.resolve(abs(tmp.path))

      expect(result.id).toBe(Project.ID.make(yield* Effect.promise(() => rootCommit(tmp.path))))
    }),
  )

  it.live("returns previous cached id from common dir", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(tmp.path, { commit: true, remote: "git@github.com:owner/repo.git" }))
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, ".git", "opencode"), "old-id"))
      const project = yield* Project.Service

      const result = yield* project.resolve(abs(tmp.path))

      expect(result.previous).toBe(Project.ID.make("old-id"))
      expect(result.id).toBe(remoteID("github.com/owner/repo"))
    }),
  )

  it.live("does not write the cache while resolving", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(tmp.path, { commit: true, remote: "git@github.com:owner/repo.git" }))
      const project = yield* Project.Service

      yield* project.resolve(abs(tmp.path))

      expect(yield* Effect.promise(() => Bun.file(path.join(tmp.path, ".git", "opencode")).exists())).toBe(false)
    }),
  )

  it.live("prefers git when both git and mercurial metadata exist", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(tmp.path, { commit: true }))
      yield* Effect.promise(() => fs.mkdir(path.join(tmp.path, ".hg")))
      const project = yield* Project.Service

      const result = yield* project.resolve(abs(tmp.path))

      expect(result.vcs?.type).toBe("git")
    }),
  )

  it.live("prefers the nearest mercurial marker over an outer git repository", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const nested = path.join(tmp.path, "nested")
      yield* Effect.promise(async () => {
        await initRepo(tmp.path, { commit: true })
        await fs.mkdir(path.join(nested, ".hg"), { recursive: true })
        await fs.mkdir(path.join(nested, "app"))
      })
      const project = yield* Project.Service

      const result = yield* project.resolve(abs(path.join(nested, "app")))

      expect(result.vcs?.type).toBe("hg")
      expect(result.directory).toBe(yield* real(nested))
    }),
  )

  it.live("prefers the nearest git marker over an outer mercurial repository", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const nested = path.join(tmp.path, "nested")
      yield* Effect.promise(async () => {
        await fs.mkdir(path.join(tmp.path, ".hg"))
        await fs.mkdir(path.join(nested, "app"), { recursive: true })
        await initRepo(nested, { commit: true })
      })
      const project = yield* Project.Service

      const result = yield* project.resolve(abs(path.join(nested, "app")))

      expect(result.vcs?.type).toBe("git")
      expect(result.directory).toBe(yield* real(nested))
    }),
  )

  it.live("returns directory project for unreadable mercurial metadata", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.promise(() => fs.mkdir(path.join(tmp.path, ".hg")))
      const project = yield* Project.Service

      const result = yield* project.resolve(abs(tmp.path))
      const expected = yield* real(tmp.path)

      expect(result.vcs?.type).toBe("hg")
      expect(result.id).toBe(Project.ID.make(Hash.fast(`directory:${expected}`)))
      expect(result.id).not.toBe(Project.ID.global)
    }),
  )

  it.live("linked worktree returns opened worktree directory and previous from common dir", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const worktree = `${tmp.path}-worktree`
      yield* Effect.addFinalizer(() =>
        Effect.promise(() => $`rm -rf ${worktree}`.quiet().nothrow()).pipe(Effect.ignore),
      )
      yield* Effect.promise(() => initRepo(tmp.path, { commit: true, remote: "git@github.com:owner/repo.git" }))
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, ".git", "opencode"), "old-id"))
      yield* Effect.promise(() => $`git worktree add ${worktree} -b test-${Date.now()}`.cwd(tmp.path).quiet())
      const project = yield* Project.Service
      const db = (yield* Database.Service).db
      const id = remoteID("github.com/owner/repo")
      yield* db
        .insert(ProjectTable)
        .values({
          id,
          worktree: abs("/stale-worktree"),
          vcs: "hg",
          name: "Preserved name",
          icon_color: "#123456",
          commands: { start: "bun dev" },
          sandboxes: [abs("/preserved-sandbox")],
          time_created: 1,
          time_updated: 1,
          time_initialized: 2,
        })
        .run()

      const result = yield* project.resolve(abs(worktree))

      expect(result.directory).toBe(yield* real(worktree))
      expect(result.canonical).toBe(yield* real(tmp.path))
      expect(result.previous).toBe(Project.ID.make("old-id"))
      expect(result.id).toBe(id)
      expect(result.vcs?.type).toBe("git")
      expect((yield* project.list()).find((item) => item.id === id)).toMatchObject({
        canonical: yield* real(tmp.path),
        vcs: "git",
        name: "Preserved name",
        icon: { color: "#123456" },
        commands: { start: "bun dev" },
        sandboxes: [abs("/preserved-sandbox")],
        time: { created: 1 },
      })
    }),
  )

  const counted = (fail?: (args: readonly string[]) => boolean) => {
    const counter = countingSpawner(fail)
    return {
      spawns: counter.spawns,
      layer: AppNodeBuilder.build(LayerNode.group([Project.node, Database.node, Bus.node]), [counter.node]),
    }
  }

  testEffect(Layer.empty).live("reuses git discovery until git metadata changes", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const nested = path.join(tmp.path, "packages", "app")
      yield* Effect.promise(async () => {
        await initRepo(tmp.path, { commit: true })
        await fs.mkdir(nested, { recursive: true })
      })
      const rootSha = Project.ID.make(yield* Effect.promise(() => rootCommit(tmp.path)))
      const { layer, spawns } = counted()
      yield* Effect.gen(function* () {
        const project = yield* Project.Service
        expect((yield* project.resolve(abs(nested))).id).toBe(rootSha)
        expect(spawns()).toBeGreaterThan(0)

        const before = spawns()
        expect((yield* project.resolve(abs(nested))).id).toBe(rootSha)
        expect((yield* project.resolve(abs(tmp.path))).id).toBe(rootSha)
        expect(spawns()).toBe(before)

        yield* Effect.promise(() => $`git remote add origin git@github.com:owner/repo.git`.cwd(tmp.path).quiet())
        expect((yield* project.resolve(abs(nested))).id).toBe(remoteID("github.com/owner/repo"))
        expect(spawns()).toBeGreaterThan(before)
      }).pipe(Effect.provide(layer))
    }),
  )

  testEffect(Layer.empty).live("does not cache a transient git failure", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(tmp.path, { commit: true, remote: "git@github.com:owner/repo.git" }))
      let failRemote = true
      const { layer } = counted((args) => {
        if (!failRemote || !args.includes("remote")) return false
        failRemote = false
        return true
      })
      yield* Effect.gen(function* () {
        const project = yield* Project.Service
        // Falls back like dev: the remote spawn failed, so identity comes from the root commit.
        expect((yield* project.resolve(abs(tmp.path))).id).toBe(
          Project.ID.make(yield* Effect.promise(() => rootCommit(tmp.path))),
        )
        expect((yield* project.resolve(abs(tmp.path))).id).toBe(remoteID("github.com/owner/repo"))
      }).pipe(Effect.provide(layer))
    }),
  )

  testEffect(Layer.empty).live("sees the first commit in a reftable repository", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const supported = yield* Effect.promise(
        async () => (await $`git init -q --ref-format=reftable ${tmp.path}`.nothrow().quiet()).exitCode === 0,
      )
      if (!supported) return
      yield* Effect.gen(function* () {
        const project = yield* Project.Service
        const expected = yield* real(tmp.path)
        expect((yield* project.resolve(abs(tmp.path))).id).toBe(Project.ID.make(Hash.fast(`directory:${expected}`)))
        yield* Effect.promise(() =>
          $`git -c user.name=Test -c user.email=test@opencode.test -c commit.gpgsign=false commit --allow-empty -qm root`
            .cwd(tmp.path)
            .quiet(),
        )
        expect((yield* project.resolve(abs(tmp.path))).id).toBe(
          Project.ID.make(yield* Effect.promise(() => rootCommit(tmp.path))),
        )
      }).pipe(Effect.provide(counted().layer))
    }),
  )

  it.live("parses scp remotes without user@ and still rejects local paths", () =>
    Effect.gen(function* () {
      const bare = yield* tmpdirScoped()
      const dotGit = yield* tmpdirScoped()
      const fileUrl = yield* tmpdirScoped()
      const localPath = yield* tmpdirScoped()
      const drivePath = yield* tmpdirScoped()
      yield* Effect.promise(() =>
        Promise.all([
          initRepo(bare.path, { commit: true, remote: "github.com:owner/repo" }),
          initRepo(dotGit.path, { commit: true, remote: "github.com:owner/repo.git" }),
          initRepo(fileUrl.path, { commit: true, remote: `file:${fileUrl.path}` }),
          initRepo(localPath.path, { commit: true, remote: "/tmp/local/repo" }),
          initRepo(drivePath.path, { commit: true, remote: "C:/Users/me/repo.git" }),
        ]),
      )
      const project = yield* Project.Service

      const a = yield* project.resolve(abs(bare.path))
      const b = yield* project.resolve(abs(dotGit.path))
      const c = yield* project.resolve(abs(fileUrl.path))
      const d = yield* project.resolve(abs(localPath.path))
      const e = yield* project.resolve(abs(drivePath.path))

      expect(a.id).toBe(remoteID("github.com/owner/repo"))
      expect(b.id).toBe(remoteID("github.com/owner/repo"))
      expect(c.id).toBe(Project.ID.make(yield* Effect.promise(() => rootCommit(fileUrl.path))))
      expect(d.id).toBe(Project.ID.make(yield* Effect.promise(() => rootCommit(localPath.path))))
      expect(e.id).toBe(Project.ID.make(yield* Effect.promise(() => rootCommit(drivePath.path))))
    }),
  )

  it.live("normalizes mixed-case remote paths to the same id", () =>
    Effect.gen(function* () {
      const mixedHttps = yield* tmpdirScoped()
      const mixedSsh = yield* tmpdirScoped()
      const lower = yield* tmpdirScoped()
      yield* Effect.promise(() =>
        Promise.all([
          initRepo(mixedHttps.path, { commit: true, remote: "https://github.com/Owner/Repo.git" }),
          initRepo(mixedSsh.path, { commit: true, remote: "git@github.com:OWNER/REPO.git" }),
          initRepo(lower.path, { commit: true, remote: "github.com:owner/repo" }),
        ]),
      )
      const project = yield* Project.Service

      const a = yield* project.resolve(abs(mixedHttps.path))
      const b = yield* project.resolve(abs(mixedSsh.path))
      const c = yield* project.resolve(abs(lower.path))

      expect(a.id).toBe(remoteID("github.com/owner/repo"))
      expect(b.id).toBe(a.id)
      expect(c.id).toBe(a.id)
    }),
  )

  testEffect(Layer.empty).live(
    "adopts sessions and metadata from legacy mixed-case remote ids without duplicating projects",
    () =>
      Effect.gen(function* () {
        const tmp = yield* tmpdirScoped()
        const nested = path.join(tmp.path, "packages", "app")
        yield* Effect.promise(async () => {
          await initRepo(tmp.path, { commit: true, remote: "git@github.com:Acme/App.git" })
          await fs.mkdir(nested, { recursive: true })
        })
        const root = yield* real(tmp.path)
        const sub = yield* real(nested)
        const legacyID = remoteID("github.com/Acme/App")
        const normalizedID = remoteID("github.com/acme/app")

        const layer = AppNodeBuilder.build(
          LayerNode.group([Project.node, Session.node, SessionProjector.node, Database.node, Bus.node, Global.node]),
        )
        yield* Effect.gen(function* () {
          const db = (yield* Database.Service).db
          const global = yield* Global.Service
          const project = yield* Project.Service
          const session = yield* Session.Service
          const snapshotKey = Hash.fast(root)
          const oldSnapshot = path.join(global.data, "snapshot", legacyID, snapshotKey)
          const newSnapshot = path.join(global.data, "snapshot", normalizedID, snapshotKey)
          yield* Effect.promise(async () => {
            await fs.mkdir(oldSnapshot, { recursive: true })
            await Bun.write(path.join(oldSnapshot, "HEAD"), "ref: refs/heads/main\n")
          })

          yield* db
            .insert(ProjectTable)
            .values({
              id: legacyID,
              worktree: root,
              vcs: "git",
              name: "Acme App",
              icon_color: "#123456",
              commands: { start: "bun dev" },
              sandboxes: [],
              time_created: 10,
              time_updated: 20,
              time_active: 30,
            })
            .run()
          const rootSession = yield* session.create({ location: Location.Ref.make({ directory: root }) })
          const subSession = yield* session.create({ location: Location.Ref.make({ directory: sub }) })
          // Simulate sessions created before case normalization.
          yield* db
            .update(SessionTable)
            .set({ project_id: legacyID })
            .where(eq(SessionTable.id, rootSession.id))
            .run()
          yield* db
            .update(SessionTable)
            .set({ project_id: legacyID, path: RelativePath.make("packages/app") })
            .where(eq(SessionTable.id, subSession.id))
            .run()
          // Remove the normalized row created by session.create so resolve performs the fresh migration.
          yield* db.delete(ProjectTable).where(eq(ProjectTable.id, normalizedID)).run()

          const resolved = yield* project.resolve(root)
          const repeat = yield* project.resolve(root)

          expect(resolved.id).toBe(normalizedID)
          expect(resolved.previous).toBe(legacyID)
          expect(repeat.id).toBe(normalizedID)
          expect((yield* session.get(rootSession.id)).projectID).toBe(normalizedID)
          expect(yield* session.get(subSession.id)).toMatchObject({
            projectID: normalizedID,
            subpath: RelativePath.make("packages/app"),
          })
          const active = yield* project.list()
          expect(active.map((item) => item.id)).toEqual([normalizedID])
          expect(active[0]).toMatchObject({
            id: normalizedID,
            name: "Acme App",
            icon: { color: "#123456" },
            commands: { start: "bun dev" },
          })
          const archived = (yield* project.list({ archived: true })).find((item) => item.id === legacyID)
          expect(archived?.time.archived).toBeNumber()
          expect(yield* Effect.promise(() => Bun.file(path.join(newSnapshot, "HEAD")).exists())).toBe(true)
          expect(yield* Effect.promise(() => Bun.file(path.join(oldSnapshot, "HEAD")).exists())).toBe(false)
        }).pipe(Effect.provide(layer))
      }),
  )

  it.live("moves saved permissions and artifacts from an archived legacy mixed-case id without resurrecting", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      yield* Effect.promise(() => initRepo(tmp.path, { commit: true, remote: "git@github.com:Acme/App.git" }))
      const root = yield* real(tmp.path)
      const legacyID = remoteID("github.com/Acme/App")
      const normalizedID = remoteID("github.com/acme/app")
      const db = (yield* Database.Service).db
      const project = yield* Project.Service

      yield* db
        .insert(ProjectTable)
        .values([
          { id: legacyID, worktree: root, vcs: "git", sandboxes: [], time_archived: 50 },
          { id: normalizedID, worktree: root, vcs: "git", sandboxes: [] },
        ])
        .run()

      const movedPerm = PermissionSaved.ID.create()
      const duplicatePerm = PermissionSaved.ID.create()
      const keptPerm = PermissionSaved.ID.create()
      yield* db
        .insert(PermissionTable)
        .values([
          {
            id: movedPerm,
            project_id: legacyID,
            action: "shell",
            resource: "bun test",
            time_created: 100,
            time_updated: 200,
          },
          {
            id: duplicatePerm,
            project_id: legacyID,
            action: "edit",
            resource: "src/*",
            time_created: 110,
            time_updated: 210,
          },
          {
            id: keptPerm,
            project_id: normalizedID,
            action: "edit",
            resource: "src/*",
            time_created: 300,
            time_updated: 400,
          },
        ])
        .run()

      const artifactID = Artifact.ID.create()
      yield* db
        .insert(ArtifactTable)
        .values({
          id: artifactID,
          project_id: legacyID,
          directory: root,
          provider: Artifact.ProviderID.make("local"),
          title: "Report",
          entry: "index.html",
          url: "http://localhost/report",
          time_created: 150,
          time_updated: 250,
        })
        .run()

      yield* project.resolve(root)

      const migrated = yield* db
        .select()
        .from(PermissionTable)
        .where(eq(PermissionTable.project_id, normalizedID))
        .all()
      expect(migrated.map((row) => ({ id: row.id, time_updated: row.time_updated }))).toEqual(
        expect.arrayContaining([
          { id: movedPerm, time_updated: 200 },
          { id: keptPerm, time_updated: 400 },
        ]),
      )
      expect(migrated).toHaveLength(2)
      expect(yield* db.select().from(PermissionTable).where(eq(PermissionTable.project_id, legacyID)).all()).toEqual([])
      expect(yield* db.select().from(ArtifactTable).where(eq(ArtifactTable.id, artifactID)).get()).toMatchObject({
        project_id: normalizedID,
        time_updated: 250,
      })

      // Revoking a rule on the normalized project must not resurrect the old duplicate on the next resolve.
      yield* db.delete(PermissionTable).where(eq(PermissionTable.id, keptPerm)).run()
      yield* project.resolve(root)

      const afterRevoke = yield* db
        .select({ id: PermissionTable.id })
        .from(PermissionTable)
        .where(eq(PermissionTable.project_id, normalizedID))
        .all()
      expect(afterRevoke).toEqual([{ id: movedPerm }])
      expect(yield* db.select().from(ArtifactTable).where(eq(ArtifactTable.id, artifactID)).get()).toMatchObject({
        project_id: normalizedID,
        time_updated: 250,
      })
    }),
  )

  it.live("adopts both legacy mixed-case and .git/opencode ids without breaking unborn or v1-only adoption", () =>
    Effect.gen(function* () {
      const both = yield* tmpdirScoped()
      const v1Only = yield* tmpdirScoped()
      const unborn = yield* tmpdirScoped()
      yield* Effect.promise(async () => {
        await initRepo(both.path, { commit: true, remote: "git@github.com:Acme/App.git" })
        await Bun.write(path.join(both.path, ".git", "opencode"), "v1-cached-id")
        await initRepo(v1Only.path, { commit: true, remote: "git@github.com:Beta/App.git" })
        await Bun.write(path.join(v1Only.path, ".git", "opencode"), "v1-only-id")
        await initRepo(unborn.path)
      })
      const bothRoot = yield* real(both.path)
      const v1Root = yield* real(v1Only.path)
      const unbornRoot = yield* real(unborn.path)
      const db = (yield* Database.Service).db
      const bus = yield* Bus.Service
      const project = yield* Project.Service
      const events: Array<{ projectID: Project.ID; previous: Project.ID; adopted?: readonly Project.ID[] }> = []
      yield* bus.subscribe(Worktree.Event.Resolved).pipe(
        Stream.runForEach((event) => Effect.sync(() => events.push(event.data))),
        Effect.forkScoped({ startImmediately: true }),
      )

      // Both .git/opencode and an existing legacy mixed-case row: adopt both.
      const legacyAcme = remoteID("github.com/Acme/App")
      const normalizedAcme = remoteID("github.com/acme/app")
      yield* db.insert(ProjectTable).values({ id: legacyAcme, worktree: bothRoot, vcs: "git", sandboxes: [] }).run()
      const bothResolved = yield* project.resolve(bothRoot)
      expect(bothResolved.id).toBe(normalizedAcme)
      expect(bothResolved.previous).toBe(Project.ID.make("v1-cached-id"))

      // Only .git/opencode (no legacy mixed-case row in DB): preserve .git/opencode as previous.
      const v1Resolved = yield* project.resolve(v1Root)
      expect(v1Resolved.id).toBe(remoteID("github.com/beta/app"))
      expect(v1Resolved.previous).toBe(Project.ID.make("v1-only-id"))

      // Unborn repo transitioning directly to a mixed-case remote: preserve dirID as previous.
      const unbornInitial = yield* project.resolve(unbornRoot)
      yield* Effect.promise(async () => {
        await $`git commit --allow-empty -qm root`.cwd(unborn.path).quiet()
        await $`git remote add origin git@github.com:Gamma/App.git`.cwd(unborn.path).quiet()
      })
      const unbornResolved = yield* project.resolve(unbornRoot)
      expect(unbornResolved.id).toBe(remoteID("github.com/gamma/app"))
      yield* Effect.yieldNow

      expect(events.find((e) => e.projectID === normalizedAcme)).toMatchObject({
        projectID: normalizedAcme,
        previous: legacyAcme,
        adopted: expect.arrayContaining([Project.ID.make("v1-cached-id")]),
      })
      expect(events.find((e) => e.projectID === v1Resolved.id)).toMatchObject({
        projectID: v1Resolved.id,
        previous: Project.ID.make("v1-only-id"),
      })
      expect(events.find((e) => e.projectID === unbornResolved.id)).toMatchObject({
        projectID: unbornResolved.id,
        previous: unbornInitial.id,
      })
    }),
  )

  const remoteConnector = (
    handler: (
      cwd: string | undefined,
      args: readonly string[],
    ) => Effect.Effect<{ readonly exitCode: number; readonly stdout?: string }, PlatformError.PlatformError>,
    isConnected: () => boolean = () => true,
  ) => {
    const calls: Array<{ cwd: string | undefined; args: readonly string[] }> = []
    const spawner = ChildProcessSpawner.make((command) => {
      if (command._tag !== "StandardCommand") {
        return Effect.fail(PlatformError.systemError({ _tag: "Unknown", module: "Test", method: "spawn" }))
      }
      const cwd = command.options.cwd
      const args = command.args.map(String)
      calls.push({ cwd, args })
      return Effect.map(handler(cwd, args), (result) =>
        makeHandle({
          pid: ProcessId(1),
          exitCode: Effect.succeed(ExitCode(result.exitCode)),
          isRunning: Effect.succeed(false),
          kill: () => Effect.void,
          unref: Effect.succeed(Effect.void),
          stdin: Sink.drain,
          stdout: result.stdout ? Stream.make(new TextEncoder().encode(result.stdout)) : Stream.empty,
          stderr: Stream.empty,
          all: Stream.empty,
          getInputFd: () => Sink.drain,
          getOutputFd: () => Stream.empty,
        }),
      )
    })
    return {
      calls,
      node: WorkspaceConnector.node.replace(
        Layer.succeed(
          WorkspaceConnector.Service,
          WorkspaceConnector.Service.of({
            connect: () => Effect.succeed({ spawner }),
            connected: () => Effect.sync(isConnected),
          }),
        ),
      ),
    }
  }

  testEffect(Layer.empty).effect("resolves normalized git origin inside a remote workspace and caches per workspace+dir", () =>
    Effect.gen(function* () {
      const workspaceID = Workspace.ID.make("wrk_remote_origin")
      const connector = remoteConnector((_cwd, args) => {
        if (args[0] === "rev-parse") return Effect.succeed({ exitCode: 0, stdout: "/workspace/repo\n" })
        if (args[0] === "remote") return Effect.succeed({ exitCode: 0, stdout: "github.com:Acme/Repo.git\n" })
        return Effect.succeed({ exitCode: 1 })
      })
      const layer = AppNodeBuilder.build(LayerNode.group([Project.node, Database.node, Bus.node]), [connector.node])

      yield* Effect.gen(function* () {
        const db = (yield* Database.Service).db
        const project = yield* Project.Service
        const expectedID = remoteID("github.com/acme/repo")
        // Pre-seed a local project row to confirm remote resolution does not clobber local canonical/vcs.
        yield* db
          .insert(ProjectTable)
          .values({ id: expectedID, worktree: abs("/local/repo"), vcs: "git", sandboxes: [] })
          .run()

        const first = yield* project.resolve(abs("/workspace/repo/packages/app"), { local: false, workspaceID })
        const second = yield* project.resolve(abs("/workspace/repo/packages/app"), { local: false, workspaceID })

        expect(first).toEqual({
          id: expectedID,
          directory: abs("/workspace/repo"),
          canonical: abs("/workspace/repo"),
          vcs: undefined,
        })
        expect(second).toEqual(first)
        expect(connector.calls).toHaveLength(2)
        expect((yield* project.list()).find((item) => item.id === expectedID)).toMatchObject({
          canonical: abs("/local/repo"),
          vcs: "git",
        })
      }).pipe(Effect.provide(layer))
    }),
  )

  testEffect(Layer.empty).effect("falls back to root commit inside a remote workspace without origin", () =>
    Effect.gen(function* () {
      const workspaceID = Workspace.ID.make("wrk_remote_root")
      const commit = "0123456789abcdef0123456789abcdef01234567"
      const connector = remoteConnector((_cwd, args) => {
        if (args[0] === "rev-parse") return Effect.succeed({ exitCode: 0, stdout: "/workspace/repo\n" })
        if (args[0] === "remote") return Effect.succeed({ exitCode: 2 })
        if (args[0] === "rev-list") return Effect.succeed({ exitCode: 0, stdout: `${commit}\n` })
        return Effect.succeed({ exitCode: 1 })
      })
      const layer = AppNodeBuilder.build(LayerNode.group([Project.node, Database.node, Bus.node]), [connector.node])

      yield* Effect.gen(function* () {
        const project = yield* Project.Service
        const resolved = yield* project.resolve(abs("/workspace/repo"), { local: false, workspaceID })
        expect(resolved).toEqual({
          id: Project.ID.make(commit),
          directory: abs("/workspace/repo"),
          canonical: abs("/workspace/repo"),
          vcs: undefined,
        })
      }).pipe(Effect.provide(layer))
    }),
  )

  testEffect(Layer.empty).effect(
    "falls back to directoryID and caches remote git timeouts and transient errors for 30s",
    () =>
      Effect.gen(function* () {
        const workspaceID = Workspace.ID.make("wrk_remote_timeout")
        let mode: "hang" | "error" | "ok" = "hang"
        const connector = remoteConnector((_cwd, args) => {
          if (mode === "hang") return Effect.never
          if (mode === "error") {
            return Effect.fail(PlatformError.systemError({ _tag: "NotFound", module: "Test", method: "spawn" }))
          }
          if (args[0] === "rev-parse") return Effect.succeed({ exitCode: 0, stdout: "/workspace/repo\n" })
          if (args[0] === "remote") return Effect.succeed({ exitCode: 0, stdout: "https://github.com/owner/repo.git\n" })
          return Effect.succeed({ exitCode: 1 })
        })
        const layer = AppNodeBuilder.build(LayerNode.group([Project.node, Database.node, Bus.node]), [connector.node])

        yield* Effect.gen(function* () {
          const project = yield* Project.Service
          const input = abs("/workspace/repo")
          const fallbackID = Project.ID.make(Hash.fast(`directory:${input}`))

          const fiber = yield* project
            .resolve(input, { local: false, workspaceID })
            .pipe(Effect.forkChild({ startImmediately: true }))
          yield* TestClock.adjust(Duration.seconds(5))
          expect((yield* Fiber.join(fiber)).id).toBe(fallbackID)
          expect(connector.calls).toHaveLength(1)

          // Cached negative entry avoids another 5s stall within 30s.
          expect((yield* project.resolve(input, { local: false, workspaceID })).id).toBe(fallbackID)
          expect(connector.calls).toHaveLength(1)

          yield* TestClock.adjust(Duration.seconds(30))
          mode = "error"
          expect((yield* project.resolve(input, { local: false, workspaceID })).id).toBe(fallbackID)
          expect(connector.calls).toHaveLength(2)

          // Transient spawn error is also cached for 30s.
          expect((yield* project.resolve(input, { local: false, workspaceID })).id).toBe(fallbackID)
          expect(connector.calls).toHaveLength(2)

          yield* TestClock.adjust(Duration.seconds(30))
          mode = "ok"
          expect((yield* project.resolve(input, { local: false, workspaceID })).id).toBe(
            remoteID("github.com/owner/repo"),
          )
        }).pipe(Effect.provide(layer))
      }),
  )

  testEffect(Layer.empty).effect(
    "skips git probing while a remote workspace is cold and resolves once connected",
    () =>
      Effect.gen(function* () {
        const workspaceID = Workspace.ID.make("wrk_remote_cold")
        let warm = false
        const connector = remoteConnector(
          (_cwd, args) => {
            if (args[0] === "rev-parse") return Effect.succeed({ exitCode: 0, stdout: "/workspace/repo\n" })
            if (args[0] === "remote") return Effect.succeed({ exitCode: 0, stdout: "github.com:owner/repo.git\n" })
            return Effect.succeed({ exitCode: 1 })
          },
          () => warm,
        )
        const layer = AppNodeBuilder.build(LayerNode.group([Project.node, Database.node, Bus.node]), [connector.node])

        yield* Effect.gen(function* () {
          const project = yield* Project.Service
          const input = abs("/workspace/repo")

          expect((yield* project.resolve(input, { local: false, workspaceID })).id).toBe(
            Project.ID.make(Hash.fast(`directory:${input}`)),
          )
          expect(connector.calls).toEqual([])

          warm = true
          expect((yield* project.resolve(input, { local: false, workspaceID })).id).toBe(
            remoteID("github.com/owner/repo"),
          )
          expect(connector.calls).toHaveLength(2)
        }).pipe(Effect.provide(layer))
      }),
  )

  it.effect("lowercases paths only on case-insensitive hosts and preserves case on generic SSH hosts", () =>
    Effect.sync(() => {
      for (const host of [
        "github.com",
        "gitlab.com",
        "bitbucket.org",
        "dev.azure.com",
        "ssh.dev.azure.com",
        "vs-ssh.visualstudio.com",
      ]) {
        expect(Project.remoteID(`https://${host}/Owner/Repo.git`)).toBe(Project.remoteID(`https://${host}/owner/repo`))
      }

      const upper = Project.remoteID("git@git.example.com:srv/git/Foo.git")
      const lower = Project.remoteID("git@git.example.com:srv/git/foo.git")
      expect(upper).toBe(remoteID("git.example.com/srv/git/Foo"))
      expect(lower).toBe(remoteID("git.example.com/srv/git/foo"))
      expect(upper).not.toBe(lower)
      expect(Project.parseRemote("git.example.com:/srv/git/Foo.git")).toEqual({
        normalized: "git.example.com/srv/git/Foo",
        legacy: undefined,
        userlessScp: true,
      })
    }),
  )

  testEffect(Layer.empty).live(
    "adopts legacy root-commit sessions, metadata, and snapshots for userless scp remotes",
    () =>
      Effect.gen(function* () {
        const tmp = yield* tmpdirScoped()
        yield* Effect.promise(() => initRepo(tmp.path, { commit: true, remote: "github.com:owner/repo" }))
        const root = yield* real(tmp.path)
        const legacyRootID = Project.ID.make(yield* Effect.promise(() => rootCommit(tmp.path)))
        const normalizedID = remoteID("github.com/owner/repo")

        const layer = AppNodeBuilder.build(
          LayerNode.group([Project.node, Session.node, SessionProjector.node, Database.node, Bus.node, Global.node]),
        )
        yield* Effect.gen(function* () {
          const db = (yield* Database.Service).db
          const global = yield* Global.Service
          const project = yield* Project.Service
          const session = yield* Session.Service
          const snapshotKey = Hash.fast(root)
          const oldSnapshot = path.join(global.data, "snapshot", legacyRootID, snapshotKey)
          const newSnapshot = path.join(global.data, "snapshot", normalizedID, snapshotKey)
          yield* Effect.promise(async () => {
            await fs.mkdir(oldSnapshot, { recursive: true })
            await Bun.write(path.join(oldSnapshot, "HEAD"), "ref: refs/heads/main\n")
          })

          yield* db
            .insert(ProjectTable)
            .values({
              id: legacyRootID,
              worktree: root,
              vcs: "git",
              name: "Legacy SCP",
              icon_color: "#abcdef",
              sandboxes: [],
            })
            .run()
          const existing = yield* session.create({ location: Location.Ref.make({ directory: root }) })
          yield* db
            .update(SessionTable)
            .set({ project_id: legacyRootID })
            .where(eq(SessionTable.id, existing.id))
            .run()
          yield* db.delete(ProjectTable).where(eq(ProjectTable.id, normalizedID)).run()

          const resolved = yield* project.resolve(root)

          expect(resolved.id).toBe(normalizedID)
          expect(resolved.previous).toBe(legacyRootID)
          expect((yield* session.get(existing.id)).projectID).toBe(normalizedID)
          expect(yield* project.list()).toMatchObject([
            { id: normalizedID, name: "Legacy SCP", icon: { color: "#abcdef" } },
          ])
          expect(
            (yield* project.list({ archived: true })).find((item) => item.id === legacyRootID)?.time.archived,
          ).toBeNumber()
          expect(yield* Effect.promise(() => Bun.file(path.join(newSnapshot, "HEAD")).exists())).toBe(true)
          expect(yield* Effect.promise(() => Bun.file(path.join(oldSnapshot, "HEAD")).exists())).toBe(false)
        }).pipe(Effect.provide(layer))
      }),
  )

  testEffect(Layer.empty).live("moves a checkout's root-commit project to its remote once one is added", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const app = path.join(tmp.path, "app")
      const clone = path.join(tmp.path, "clone")
      yield* Effect.promise(async () => {
        await fs.mkdir(app)
        await initRepo(app, { commit: true })
        await $`git clone -q ${app} ${clone}`.quiet()
        await $`git remote remove origin`.cwd(clone).quiet()
      })
      const root = yield* real(app)
      const cloneRoot = yield* real(clone)
      const rootID = Project.ID.make(yield* Effect.promise(() => rootCommit(app)))
      const addedID = remoteID("github.com/owner/added")

      const layer = AppNodeBuilder.build(
        LayerNode.group([Project.node, Session.node, SessionProjector.node, Database.node, Bus.node]),
      )
      yield* Effect.gen(function* () {
        const db = (yield* Database.Service).db
        const bus = yield* Bus.Service
        const project = yield* Project.Service
        const session = yield* Session.Service
        const create = (directory: AbsolutePath) => session.create({ location: Location.Ref.make({ directory }) })
        const projectOf = (id: Session.ID) => session.get(id).pipe(Effect.map((info) => info.projectID))

        const before = yield* create(root)
        const other = yield* create(cloneRoot)
        yield* project.update({ projectID: rootID, name: "Named" })
        yield* Effect.promise(() => $`git remote add origin git@github.com:owner/added.git`.cwd(app).quiet())
        const after = yield* create(root)

        expect([before.projectID, other.projectID, after.projectID]).toEqual([rootID, rootID, addedID])
        expect(yield* projectOf(before.id)).toBe(addedID)
        // The clone has no remote, so it keeps the root-commit project.
        expect(yield* projectOf(other.id)).toBe(rootID)
        expect((yield* project.list()).map((item) => item.id).toSorted()).toEqual([rootID, addedID].toSorted())
        expect((yield* project.list()).find((item) => item.id === addedID)?.name).toBe("Named")

        // Checkouts split by earlier versions have both rows registered; the next resolve repairs them once.
        yield* db.insert(WorktreeTable).values({ project_id: rootID, directory: root }).run()
        yield* db.update(SessionTable).set({ project_id: rootID }).where(eq(SessionTable.id, before.id)).run()
        const announced: string[] = []
        yield* bus.subscribe(Worktree.Event.Resolved).pipe(
          Stream.runForEach((event) => Effect.sync(() => announced.push(event.data.previous))),
          Effect.forkScoped({ startImmediately: true }),
        )
        yield* project.resolve(root)
        yield* project.resolve(root)
        expect(yield* projectOf(before.id)).toBe(addedID)

        // The last checkout to leave archives the root-commit project.
        yield* Effect.promise(() => $`git remote add origin git@github.com:owner/added.git`.cwd(clone).quiet())
        yield* project.resolve(cloneRoot)
        expect(yield* projectOf(other.id)).toBe(addedID)
        expect((yield* project.list()).map((item) => item.id)).toEqual([addedID])
        expect(announced).toEqual([rootID, rootID])

        // An unrelated repository at the same path adopts nothing.
        yield* Effect.promise(async () => {
          await fs.rm(app, { recursive: true, force: true })
          await fs.mkdir(app)
          await initRepo(app, { commit: true, remote: "git@github.com:owner/unrelated.git" })
          await $`git -c user.name=a -c user.email=a@example.com commit -q --amend --allow-empty -m unrelated`
            .cwd(app)
            .quiet()
        })
        expect((yield* project.resolve(root)).id).toBe(remoteID("github.com/owner/unrelated"))
        expect(yield* projectOf(before.id)).toBe(addedID)
      }).pipe(Effect.provide(layer), Effect.scoped)
    }),
  )

  testEffect(Layer.empty).effect(
    "reuses last-known git project id while a remote workspace is cold",
    () =>
      Effect.gen(function* () {
        const workspaceID = Workspace.ID.make("wrk_cold_remember")
        const connector = remoteConnector(
          () => Effect.succeed({ exitCode: 1 }),
          () => false,
        )
        const layer = AppNodeBuilder.build(
          LayerNode.group([Project.node, Session.node, SessionProjector.node, Database.node, Bus.node, Global.node]),
          [connector.node],
        )

        yield* Effect.gen(function* () {
          const db = (yield* Database.Service).db
          const project = yield* Project.Service
          const input = abs("/workspace/repo/packages/app")
          const gitID = remoteID("github.com/owner/repo")

          yield* db
            .insert(ProjectTable)
            .values({ id: gitID, worktree: abs("/workspace/repo"), sandboxes: [] })
            .run()
          yield* db
            .insert(SessionTable)
            .values({
              id: Session.ID.create(),
              project_id: gitID,
              workspace_id: workspaceID,
              slug: "remembered",
              directory: input,
              path: RelativePath.make("packages/app"),
              version: "1",
              time_created: 100,
              time_updated: 200,
            })
            .run()

          const resolved = yield* project.resolve(input, { local: false, workspaceID })

          expect(connector.calls).toEqual([])
          expect(resolved).toEqual({
            id: gitID,
            directory: abs("/workspace/repo"),
            canonical: abs("/workspace/repo"),
            vcs: undefined,
          })

          // Directory with no stored Git ID still falls back to directoryID.
          const fresh = abs("/workspace/other")
          expect((yield* project.resolve(fresh, { local: false, workspaceID })).id).toBe(
            Project.ID.make(Hash.fast(`directory:${fresh}`)),
          )
        }).pipe(Effect.provide(layer))
      }),
  )

  testEffect(Layer.empty).effect(
    "reconciles cold remote workspace sessions to the resolved git project without duplicating projects",
    () =>
      Effect.gen(function* () {
        const workspaceID = Workspace.ID.make("wrk_reconcile")
        const otherWorkspaceID = Workspace.ID.make("wrk_other")
        let warm = false
        const connector = remoteConnector(
          (_cwd, args) => {
            if (args[0] === "rev-parse") return Effect.succeed({ exitCode: 0, stdout: "/workspace/repo\n" })
            if (args[0] === "remote") return Effect.succeed({ exitCode: 0, stdout: "https://github.com/Owner/Repo.git\n" })
            return Effect.succeed({ exitCode: 1 })
          },
          () => warm,
        )
        const layer = AppNodeBuilder.build(
          LayerNode.group([Project.node, Session.node, SessionProjector.node, Database.node, Bus.node, Global.node]),
          [connector.node],
        )

        yield* Effect.gen(function* () {
          const project = yield* Project.Service
          const session = yield* Session.Service
          const root = abs("/workspace/repo")
          const sub = abs("/workspace/repo/packages/app")
          const gitID = remoteID("github.com/owner/repo")

          // Created while cold -> stored under directoryID projects.
          const coldRoot = yield* session.create({ location: Location.Ref.make({ directory: root, workspaceID }) })
          const coldSub = yield* session.create({ location: Location.Ref.make({ directory: sub, workspaceID }) })
          const otherWs = yield* session.create({
            location: Location.Ref.make({ directory: root, workspaceID: otherWorkspaceID }),
          })
          expect(coldRoot.projectID).toBe(Project.ID.make(Hash.fast(`directory:${root}`)))
          expect(coldSub.projectID).toBe(Project.ID.make(Hash.fast(`directory:${sub}`)))

          // Once connected, resolving reconciles workspaceID's sessions and archives empty directory projects.
          warm = true
          const resolvedSub = yield* project.resolve(sub, { local: false, workspaceID })
          expect(resolvedSub.id).toBe(gitID)
          expect((yield* session.get(coldRoot.id)).projectID).toBe(gitID)
          expect(yield* session.get(coldSub.id)).toMatchObject({
            projectID: gitID,
            subpath: RelativePath.make("packages/app"),
          })
          // Sessions in another workspace remain untouched, and its shared root directory project stays unarchived.
          expect((yield* session.get(otherWs.id)).projectID).toBe(Project.ID.make(Hash.fast(`directory:${root}`)))
          const activeIDs = (yield* project.list()).map((item) => item.id)
          expect(activeIDs).toContain(gitID)
          expect(activeIDs).not.toContain(Project.ID.make(Hash.fast(`directory:${sub}`)))
          expect(activeIDs).toContain(Project.ID.make(Hash.fast(`directory:${root}`)))
        }).pipe(Effect.provide(layer))
      }),
  )
})
