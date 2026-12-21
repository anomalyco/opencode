import { describe, expect } from "bun:test"
import { $ } from "bun"
import fs from "fs/promises"
import path from "path"
import { Effect, Layer, Stream } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { Project } from "@opencode/core/project"
import { ProjectSchema } from "@opencode/core/project/schema"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath, RelativePath } from "@opencode/core/schema"
import { Session } from "@opencode/schema/session"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Worktree } from "@opencode/schema/worktree"
import { WorktreeTable } from "@opencode/core/worktree/sql"
import { Workspace } from "@opencode/schema/workspace"
import { eq } from "drizzle-orm"
import { Hash } from "@opencode/util/hash"
import { initGit } from "./fixture/git"
import { countingSpawner } from "./fixture/spawn"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const it = testEffect(AppNodeBuilder.build(LayerNode.group([Project.node, SessionStore.node, Database.node, Bus.node])))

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

  it.live("rejects nonexistent, non-directory, and relative canonical paths", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const dir = path.join(tmp.path, "repo")
      const file = path.join(tmp.path, "not-a-dir")
      yield* Effect.promise(async () => {
        await fs.mkdir(dir)
        await Bun.write(file, "content")
      })
      const project = yield* Project.Service
      const initial = yield* project.resolve(abs(dir))

      for (const candidate of [abs(path.join(tmp.path, "missing")), abs(file), abs("relative/dir"), abs("")]) {
        const error = yield* Effect.flip(project.update({ projectID: initial.id, canonical: candidate }))
        expect(error._tag).toBe("Project.InvalidCanonicalError")
      }

      expect((yield* project.list()).find((item) => item.id === initial.id)?.canonical).toBe(initial.canonical)

      const missingProject = yield* Effect.flip(
        project.update({ projectID: Project.ID.make("missing"), canonical: abs(path.join(tmp.path, "missing")) }),
      )
      expect(missingProject._tag).toBe("Project.NotFoundError")
    }),
  )

  it.live("rejects canonical paths already owned by another unarchived project", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const first = path.join(tmp.path, "first")
      const second = path.join(tmp.path, "second")
      const archived = path.join(tmp.path, "archived")
      yield* Effect.promise(() => Promise.all([fs.mkdir(first), fs.mkdir(second), fs.mkdir(archived)]))
      const db = (yield* Database.Service).db
      const project = yield* Project.Service
      const p1 = yield* project.resolve(abs(first))
      const p2 = yield* project.resolve(abs(second))
      const pArchived = yield* project.resolve(abs(archived))
      yield* db.update(ProjectTable).set({ time_archived: 1 }).where(eq(ProjectTable.id, pArchived.id)).run()

      const conflict = yield* Effect.flip(project.update({ projectID: p1.id, canonical: abs(second) }))
      expect(conflict).toMatchObject({ _tag: "Project.CanonicalConflictError", projectID: p2.id })
      expect((yield* project.list()).find((item) => item.id === p1.id)?.canonical).toBe(p1.canonical)

      const updated = yield* project.update({ projectID: p1.id, canonical: abs(archived) })
      expect(updated.canonical).toBe(yield* real(archived))

      const same = yield* project.update({ projectID: p1.id, canonical: abs(archived), name: "Kept" })
      expect(same).toMatchObject({ id: p1.id, canonical: yield* real(archived), name: "Kept" })
    }),
  )

  it.live("remaps matching worktrees and sessions in one transaction when canonical changes", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const oldDir = path.join(tmp.path, "old-name")
      const newDir = path.join(tmp.path, "new-name")
      const siblingDir = path.join(tmp.path, "old-name-2")
      const externalWt = path.join(tmp.path, "external-wt")
      const subDir = path.join(oldDir, "packages", "app")
      const nestedWt = path.join(oldDir, ".worktrees", "feat")
      yield* Effect.promise(async () => {
        await Promise.all([fs.mkdir(oldDir), fs.mkdir(newDir), fs.mkdir(siblingDir)])
        await initRepo(oldDir, { commit: true, remote: "git@github.com:owner/relocate.git" })
        await fs.mkdir(subDir, { recursive: true })
        await fs.mkdir(nestedWt, { recursive: true })
        await $`git worktree add --detach ${externalWt} HEAD`.cwd(oldDir).quiet()
      })

      const db = (yield* Database.Service).db
      const project = yield* Project.Service
      const store = yield* SessionStore.Service
      const bus = yield* Bus.Service
      const initial = yield* project.resolve(abs(oldDir))
      yield* project.resolve(abs(externalWt))
      const oldReal = initial.canonical
      const externalReal = yield* real(externalWt)
      const siblingReal = yield* real(siblingDir)
      const nestedReal = yield* real(nestedWt)
      const gitStrategy = Worktree.StrategyID.make("git")

      yield* db
        .insert(WorktreeTable)
        .values({ project_id: initial.id, directory: nestedReal, strategy: gitStrategy, time_created: 50 })
        .run()

      const ids = {
        root: Session.ID.create(),
        legacy: Session.ID.create(),
        sub: Session.ID.create(),
        nestedWt: Session.ID.create(),
        external: Session.ID.create(),
        sibling: Session.ID.create(),
        remote: Session.ID.create(),
      }
      yield* db
        .insert(SessionTable)
        .values([
          {
            id: ids.root,
            project_id: initial.id,
            slug: "root",
            directory: oldReal,
            path: "",
            version: "2",
            time_created: 100,
            time_updated: 100,
          },
          {
            id: ids.legacy,
            project_id: initial.id,
            slug: "legacy",
            directory: oldReal,
            path: null,
            version: "1",
            time_created: 101,
            time_updated: 101,
          },
          {
            id: ids.sub,
            project_id: initial.id,
            slug: "sub",
            directory: path.join(oldReal, "packages", "app"),
            path: "packages/app",
            version: "2",
            time_created: 102,
            time_updated: 102,
          },
          {
            id: ids.nestedWt,
            project_id: initial.id,
            slug: "nested-wt",
            directory: path.join(nestedReal, "sub"),
            path: "sub",
            version: "2",
            time_created: 103,
            time_updated: 103,
          },
          {
            id: ids.external,
            project_id: initial.id,
            slug: "external",
            directory: externalReal,
            path: "",
            version: "2",
            time_created: 104,
            time_updated: 104,
          },
          {
            id: ids.sibling,
            project_id: initial.id,
            slug: "sibling",
            directory: siblingReal,
            path: "",
            version: "2",
            time_created: 105,
            time_updated: 105,
          },
          {
            id: ids.remote,
            project_id: initial.id,
            workspace_id: Workspace.ID.make("wrk_remote"),
            slug: "remote",
            directory: oldReal,
            path: "",
            version: "2",
            time_created: 106,
            time_updated: 106,
          },
        ])
        .run()

      const newReal = yield* real(newDir)

      const projectEvents: Project.Info[] = []
      const worktreeEvents: Project.ID[] = []
      yield* bus.subscribe(ProjectSchema.Event.Updated).pipe(
        Stream.runForEach((event) => Effect.sync(() => projectEvents.push(event.data))),
        Effect.forkScoped({ startImmediately: true }),
      )
      yield* bus.subscribe(Worktree.Event.Updated).pipe(
        Stream.runForEach((event) => Effect.sync(() => worktreeEvents.push(event.data.projectID))),
        Effect.forkScoped({ startImmediately: true }),
      )

      const updated = yield* project.update({ projectID: initial.id, canonical: abs(newDir) })
      yield* Effect.yieldNow

      expect(updated.canonical).toBe(newReal)
      expect(projectEvents).toHaveLength(1)
      expect(worktreeEvents).toEqual([initial.id])

      const worktrees = yield* db
        .select({ directory: WorktreeTable.directory, strategy: WorktreeTable.strategy })
        .from(WorktreeTable)
        .where(eq(WorktreeTable.project_id, initial.id))
        .all()
      expect(worktrees).toEqual(
        expect.arrayContaining([
          { directory: newReal, strategy: null },
          { directory: abs(path.join(newReal, ".worktrees", "feat")), strategy: gitStrategy },
          { directory: externalReal, strategy: gitStrategy },
        ]),
      )
      expect(worktrees).toHaveLength(3)

      const atNewRoot = yield* store.list({ directory: newReal })
      expect(atNewRoot.map((item) => item.id).toSorted()).toEqual([ids.legacy, ids.root].toSorted())
      expect(yield* store.list({ directory: oldReal })).toEqual([expect.objectContaining({ id: ids.remote })])

      const atNewSub = yield* store.list({ directory: abs(path.join(newReal, "packages", "app")) })
      expect(atNewSub).toEqual([expect.objectContaining({ id: ids.sub, subpath: RelativePath.make("packages/app") })])

      const nestedSession = yield* store.get(ids.nestedWt)
      expect(nestedSession).toMatchObject({
        location: { directory: abs(path.join(newReal, ".worktrees", "feat", "sub")) },
        subpath: RelativePath.make("sub"),
      })

      expect((yield* store.get(ids.external))?.location.directory).toBe(externalReal)
      expect((yield* store.get(ids.sibling))?.location.directory).toBe(siblingReal)

      const rows = yield* db
        .select({ id: SessionTable.id, updated: SessionTable.time_updated })
        .from(SessionTable)
        .where(eq(SessionTable.project_id, initial.id))
        .all()
      const timestamps = new Map(rows.map((row) => [row.id, row.updated]))
      expect(timestamps.get(ids.root)).toBe(100)
      expect(timestamps.get(ids.legacy)).toBe(101)
      expect(timestamps.get(ids.sub)).toBe(102)
      expect(timestamps.get(ids.nestedWt)).toBe(103)
    }),
  )

  it.live("handles a pre-existing worktree row at the new canonical path without conflict", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const first = path.join(tmp.path, "first")
      const second = path.join(tmp.path, "second")
      yield* Effect.promise(async () => {
        await fs.mkdir(first)
        await initRepo(first, { commit: true, remote: "git@github.com:owner/two-clones.git" })
        await $`git clone --no-hardlinks ${first} ${second}`.quiet()
        await $`git remote set-url origin git@github.com:owner/two-clones.git`.cwd(second).quiet()
      })
      const db = (yield* Database.Service).db
      const project = yield* Project.Service
      const initial = yield* project.resolve(abs(first))
      yield* project.resolve(abs(second))
      const secondReal = yield* real(second)

      const updated = yield* project.update({ projectID: initial.id, canonical: abs(second) })
      expect(updated.canonical).toBe(secondReal)

      const worktrees = yield* db
        .select({ directory: WorktreeTable.directory })
        .from(WorktreeTable)
        .where(eq(WorktreeTable.project_id, initial.id))
        .all()
      expect(worktrees).toEqual([{ directory: secondReal }])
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

      expect(result.id).toBe(remoteID("github.com/Acme/App"))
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
})
