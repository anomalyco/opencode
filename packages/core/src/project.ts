export * as Project from "./project.js"

import { Cache, Context, Duration, Effect, Exit, Layer, Option, Schedule, Schema, Scope } from "effect"
import { ChildProcess, type ChildProcessSpawner } from "effect/process"
import { and, asc, desc, eq, gte, inArray, isNotNull, isNull, lt, lte, ne, notLike, sql } from "drizzle-orm"
import path, { type PlatformPath } from "path"
import { AbsolutePath, RelativePath } from "./schema.js"
import { Bus } from "./bus.js"
import { Database } from "./database/database.js"
import { EnvironmentHost } from "./environment/host.js"
import { WorkspaceConnector } from "./environment/workspace-connector.js"
import { Workspace } from "@opencode/schema/workspace"
import { Worktree } from "@opencode/schema/worktree"
import { FSUtil } from "@opencode/util/fs-util"
import { Git } from "./git.js"
import { AppProcess, collectStream } from "@opencode/util/process"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Global } from "@opencode/util/global"
import { Hash } from "@opencode/util/hash"
import { ProjectSchema } from "./project/schema.js"
import { ProjectTable, upsertProject, visibleProject } from "./project/sql.js"
import { KV } from "./kv.js"
import { ArtifactTable } from "./artifact/sql.js"
import { PermissionTable } from "./permission/sql.js"
import { ProjectIcon } from "./project/icon.js"
import { SessionTable } from "./session/sql.js"
import { WorktreeTable } from "./worktree/sql.js"

export const ID = ProjectSchema.ID
export type ID = ProjectSchema.ID

export const Vcs = ProjectSchema.Vcs
export type Vcs = ProjectSchema.Vcs

export const Current = ProjectSchema.Current
export type Current = ProjectSchema.Current

export const Info = ProjectSchema.Info
export interface Info extends Schema.Schema.Type<typeof Info> {}

export const UpdateInput = ProjectSchema.UpdateInput
export type UpdateInput = ProjectSchema.UpdateInput

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("Project.NotFoundError", {
  projectID: ID,
}) {}

export interface Resolved {
  readonly previous?: ID
  readonly id: ID
  readonly directory: AbsolutePath
  // This checkout's main directory; the stored project canonical may be another clone.
  readonly canonical: AbsolutePath
  readonly vcs?: Vcs
}

// Keep this filesystem-only; permission checks use it and should not execute VCS commands.
export const root = Effect.fn("Project.root")(
  function* (
    fs: { readonly exists: (path: string) => Effect.Effect<boolean, unknown> },
    input: AbsolutePath,
    markers: readonly string[] = [".git", ".hg"],
    rules: Pick<PlatformPath, "dirname" | "join"> = path,
  ) {
    for (let current: string = input; ; current = rules.dirname(current)) {
      for (const marker of markers) {
        if (yield* fs.exists(rules.join(current, marker))) return AbsolutePath.make(current)
      }
      if (rules.dirname(current) === current) return undefined
    }
  },
  Effect.orElseSucceed(() => undefined),
)

const uuid = Schema.is(Schema.String.check(Schema.isUUID(4)))
export const ACTIVATE_INTERVAL = 60_000
const SWEEP_INTERVAL = Duration.hours(1)
const REMOTE_GIT_TIMEOUT = Duration.seconds(5)
const REMOTE_CACHE_TTL = Duration.minutes(5)
const REMOTE_FAILURE_TTL = Duration.seconds(30)
const REMOTE_GIT_MAX_BYTES = 64 * 1024
const utf8 = new TextDecoder()

const CASE_INSENSITIVE_HOSTS = new Set([
  "github.com",
  "gitlab.com",
  "bitbucket.org",
  "dev.azure.com",
  "ssh.dev.azure.com",
  "vs-ssh.visualstudio.com",
])

export interface ParsedRemote {
  readonly normalized: string
  readonly legacy?: string
  readonly userlessScp: boolean
}

function remoteParts(host: string, name: string, userlessScp: boolean): ParsedRemote | undefined {
  const clean = (pattern: RegExp) => name.replace(/^\/+/, "").replace(pattern, "").replace(/\/+$/, "")
  const lowerHost = host.toLowerCase()
  const caseInsensitive = CASE_INSENSITIVE_HOSTS.has(lowerHost)
  const pathname = clean(caseInsensitive ? /\.git\/?$/i : /\.git\/?$/)
  if (!host || !pathname) return undefined
  const normalized = `${lowerHost}/${caseInsensitive ? pathname.toLowerCase() : pathname}`
  const legacy = `${lowerHost}/${clean(/\.git\/?$/)}`
  return {
    normalized,
    legacy: !userlessScp && legacy !== normalized ? legacy : undefined,
    userlessScp,
  }
}

export function parseRemote(input: string): ParsedRemote | undefined {
  const value = input.trim()
  if (!value) return undefined

  if (value.includes("://")) {
    const parsed = URL.parse(value)
    if (!parsed || parsed.protocol === "file:") return undefined
    return remoteParts(parsed.hostname, parsed.pathname, false)
  }
  if (/^file:/i.test(value) || /^[a-zA-Z]:[\\/]/.test(value)) return undefined
  const scp = value.match(/^([^@/\\:]+@)?([^/\\:]+):(.+)$/)
  if (scp) return remoteParts(scp[2], scp[3], !scp[1])
  return undefined
}

export function remoteID(input: string): ID | undefined {
  const parsed = parseRemote(input)
  return parsed ? ID.make(Hash.fast(`git-remote:${parsed.normalized}`)) : undefined
}

export function cachedID(raw: string): ID | undefined {
  const value = raw.trim()
  return value && !/[\u0000-\u001f\u007f]/.test(value) ? ID.make(value) : undefined
}

export interface Options {
  readonly now?: () => number
}

const Now = Context.Reference<() => number>("@opencode/Project/Now", { defaultValue: () => Date.now })

export interface ListInput {
  /** Includes archived Projects when true. */
  readonly archived?: boolean
}

export interface ResolveOptions {
  /** Discover ownership without persisting or announcing it. */
  readonly persist?: boolean
  /** Whether the path lives on this host's filesystem. Defaults to true. */
  readonly local?: boolean
  /** Remote workspace hosting the directory when not local. */
  readonly workspaceID?: Workspace.ID
}

export interface ActivateOptions {
  /** Forks unthrottled persistence writes into `forkIn` instead of blocking the caller. */
  readonly forkIn?: Scope.Scope
}

export interface Interface {
  readonly list: (input?: ListInput) => Effect.Effect<ReadonlyArray<Info>>
  readonly update: (input: UpdateInput) => Effect.Effect<Info, NotFoundError>
  /** Records Project activity for recency ordering, at most once per minute per Project. */
  readonly activate: (projectID: ID, options?: ActivateOptions) => Effect.Effect<void>
  /** Resolves the owning Project, persisting it unless `persist` is false. */
  readonly resolve: (input: AbsolutePath, options?: ResolveOptions) => Effect.Effect<Resolved>
  /** Archives Projects whose known directories are all gone; resolving a Project unarchives it. */
  readonly sweep: () => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Project") {}

function fromRow(row: typeof ProjectTable.$inferSelect): Info {
  const icon =
    row.icon_url || row.icon_url_override || row.icon_color
      ? {
          url: row.icon_url ?? undefined,
          override: row.icon_url_override ?? undefined,
          color: row.icon_color ?? undefined,
        }
      : undefined
  return {
    id: row.id,
    canonical: row.worktree,
    vcs: row.vcs ?? undefined,
    name: row.name ?? undefined,
    icon,
    commands: row.commands ?? undefined,
    time: {
      created: row.time_created,
      updated: row.time_updated,
      active: row.time_active,
      archived: row.time_archived ?? undefined,
    },
    sandboxes: row.sandboxes,
  }
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const now = yield* Now
    const fs = yield* FSUtil.Service
    const git = yield* Git.Service
    const proc = yield* AppProcess.Service
    const bus = yield* Bus.Service
    const db = (yield* Database.Service).db
    const scope = yield* Scope.Scope
    const host = yield* EnvironmentHost.Service
    const hostLocal = host.available
    const connector = yield* WorkspaceConnector.Service
    const global = yield* Global.Service
    const scratchRoot = path.join(yield* fs.resolve(global.data), "scratch")

    const directoryID = (directory: AbsolutePath) => ID.make(Hash.fast(`directory:${directory}`))
    const announcing = new Set<string>()
    const refreshingIcons = new Set<ID>()
    const migrateSnapshot = Effect.fnUntraced(function* (fromID: ID, toID: ID, directory: AbsolutePath) {
      const worktree = yield* fs.realPath(directory).pipe(Effect.catch(() => fs.resolve(directory)))
      const key = Hash.fast(worktree)
      const source = path.join(global.data, "snapshot", fromID, key)
      const target = path.join(global.data, "snapshot", toID, key)
      if (!(yield* fs.existsSafe(source))) return
      if (yield* fs.existsSafe(target)) return
      yield* fs.ensureDir(path.dirname(target))
      yield* fs.rename(source, target)
    })

    const persist = Effect.fnUntraced(function* (
      project: Resolved,
      local = true,
      legacy?: ID,
      remoteContext?: { readonly workspaceID: Workspace.ID; readonly input: AbsolutePath },
    ) {
      if (!local) {
        yield* upsertProject(db, project, false).pipe(Effect.orDie)
        const unarchived = yield* db
          .update(ProjectTable)
          .set({ time_archived: null, time_updated: sql`${ProjectTable.time_updated}` })
          .where(and(eq(ProjectTable.id, project.id), isNotNull(ProjectTable.time_archived)))
          .returning()
          .get()
          .pipe(Effect.orDie)
        if (unarchived) yield* bus.publish(ProjectSchema.Event.Updated, fromRow(unarchived))
        if (remoteContext) {
          const inputDirID = directoryID(remoteContext.input)
          const rootDirID = directoryID(project.directory)
          const staleDirIDs = [...new Set([inputDirID, rootDirID])].filter((id) => id !== project.id)
          const candidates = [...new Set([...staleDirIDs, ID.global])].filter((id) => id !== project.id)
          if (candidates.length > 0 && project.id !== inputDirID) {
            const rows = yield* db
              .select({ id: SessionTable.id, directory: SessionTable.directory })
              .from(SessionTable)
              .where(
                and(
                  eq(SessionTable.workspace_id, remoteContext.workspaceID),
                  inArray(SessionTable.project_id, candidates),
                ),
              )
              .all()
              .pipe(Effect.orDie)
            const prefix = project.directory === "/" ? "/" : `${project.directory}/`
            const matching = rows.filter(
              (row) =>
                row.directory === remoteContext.input ||
                row.directory === project.directory ||
                row.directory.startsWith(prefix),
            )
            yield* Effect.forEach(
              matching,
              (row) =>
                db
                  .update(SessionTable)
                  .set({
                    project_id: project.id,
                    path: RelativePath.make(path.posix.relative(project.directory, row.directory)),
                    time_updated: sql`${SessionTable.time_updated}`,
                  })
                  .where(eq(SessionTable.id, row.id))
                  .run()
                  .pipe(Effect.orDie),
              { discard: true },
            )
            for (const oldID of staleDirIDs) {
              const remaining = yield* db
                .select({ id: SessionTable.id })
                .from(SessionTable)
                .where(eq(SessionTable.project_id, oldID))
                .get()
                .pipe(Effect.orDie)
              if (remaining) continue
              const archived = yield* db
                .update(ProjectTable)
                .set({ time_archived: now(), time_updated: sql`${ProjectTable.time_updated}` })
                .where(and(eq(ProjectTable.id, oldID), isNull(ProjectTable.vcs), isNull(ProjectTable.time_archived)))
                .returning()
                .get()
                .pipe(Effect.orDie)
              if (archived) yield* bus.publish(ProjectSchema.Event.Updated, fromRow(archived))
            }
          }
        }
        return project
      }
      const existing = yield* db
        .select({ canonical: ProjectTable.worktree })
        .from(ProjectTable)
        .where(eq(ProjectTable.id, project.id))
        .get()
        .pipe(Effect.orDie)
      const legacyRow =
        legacy && legacy !== project.id
          ? yield* db.select().from(ProjectTable).where(eq(ProjectTable.id, legacy)).get().pipe(Effect.orDie)
          : undefined
      yield* upsertProject(db, project).pipe(Effect.orDie)
      if (!existing && legacyRow) {
        yield* db
          .update(ProjectTable)
          .set({
            name: legacyRow.name,
            icon_url: legacyRow.icon_url,
            icon_url_override: legacyRow.icon_url_override,
            icon_color: legacyRow.icon_color,
            commands: legacyRow.commands,
            sandboxes: legacyRow.sandboxes,
            time_created: legacyRow.time_created,
            time_updated: legacyRow.time_updated,
            time_active: legacyRow.time_active,
          })
          .where(eq(ProjectTable.id, project.id))
          .run()
          .pipe(Effect.orDie)
      }
      if (legacyRow && legacyRow.id !== ID.global) {
        // Keep rules already on the new ID and drop leftover duplicates so revoked rules cannot resurrect.
        yield* db
          .run(
            sql`UPDATE OR IGNORE ${PermissionTable} SET project_id = ${project.id} WHERE project_id = ${legacyRow.id}`,
          )
          .pipe(Effect.orDie)
        yield* db.delete(PermissionTable).where(eq(PermissionTable.project_id, legacyRow.id)).run().pipe(Effect.orDie)
        yield* db
          .update(ArtifactTable)
          .set({ project_id: project.id, time_updated: sql`${ArtifactTable.time_updated}` })
          .where(eq(ArtifactTable.project_id, legacyRow.id))
          .run()
          .pipe(Effect.orDie)
      }
      const unarchived = yield* db
        .update(ProjectTable)
        .set({ time_archived: null, time_updated: sql`${ProjectTable.time_updated}` })
        .where(and(eq(ProjectTable.id, project.id), isNotNull(ProjectTable.time_archived)))
        .returning()
        .get()
        .pipe(Effect.orDie)
      // Clones share a project ID; only replace a canonical directory that is gone.
      const replaced =
        existing &&
        existing.canonical !== project.canonical &&
        !(yield* fs.exists(existing.canonical).pipe(Effect.orElseSucceed(() => true)))
          ? yield* db
              .update(ProjectTable)
              .set({ worktree: project.canonical })
              .where(eq(ProjectTable.id, project.id))
              .returning()
              .get()
              .pipe(Effect.orDie)
          : undefined
      const changed = replaced ?? unarchived
      if (changed) yield* bus.publish(ProjectSchema.Event.Updated, fromRow(changed))
      if (!refreshingIcons.has(project.id)) {
        refreshingIcons.add(project.id)
        yield* ProjectIcon.refresh(fs, db, project.id, project.directory).pipe(
          Effect.ensuring(Effect.sync(() => refreshingIcons.delete(project.id))),
          Effect.flatMap((row) => (row ? bus.publish(ProjectSchema.Event.Updated, fromRow(row)) : Effect.void)),
          Effect.ignoreCause,
          Effect.forkIn(scope),
        )
      }
      if (!project.vcs) return project
      const directories: Array<{ projectID: ID; directory: AbsolutePath; strategy?: Worktree.StrategyID }> = [
        { projectID: project.id, directory: project.canonical },
      ]
      if (project.directory !== project.canonical)
        directories.push({
          projectID: project.id,
          directory: project.directory,
          strategy: project.vcs.type === "git" ? Worktree.StrategyID.make("git") : undefined,
        })
      // A missing directory row means this directory's resolution is a new durable
      // fact. The row insert commits atomically with the event, so a crash between
      // checks retries on the next resolve instead of stranding the announcement.
      // The in-flight set keeps concurrent resolves from publishing the same fact
      // twice.
      for (const item of directories) {
        const key = item.projectID + "\u0000" + item.directory
        if (announcing.has(key)) continue
        announcing.add(key)
        yield* Effect.gen(function* () {
          const stored = yield* db
            .select({ directory: WorktreeTable.directory })
            .from(WorktreeTable)
            .where(and(eq(WorktreeTable.project_id, item.projectID), eq(WorktreeTable.directory, item.directory)))
            .get()
            .pipe(Effect.orDie)
          const directory = AbsolutePath.make(yield* fs.resolve(item.directory))
          const targetDirs = directory === item.directory ? [item.directory] : [item.directory, directory]
          const priorWorktrees = yield* db
            .select({ id: WorktreeTable.project_id })
            .from(WorktreeTable)
            .where(and(inArray(WorktreeTable.directory, targetDirs), ne(WorktreeTable.project_id, item.projectID)))
            .all()
            .pipe(Effect.orDie)
          const priorProjects = yield* db
            .select({ id: ProjectTable.id })
            .from(ProjectTable)
            .where(
              and(
                inArray(ProjectTable.worktree, targetDirs),
                isNull(ProjectTable.time_archived),
                ne(ProjectTable.id, item.projectID),
                ne(ProjectTable.id, ID.global),
              ),
            )
            .all()
            .pipe(Effect.orDie)
          const superseded = [
            ...new Set([...priorWorktrees.map((row) => row.id), ...priorProjects.map((row) => row.id)]),
          ].filter((id) => id !== item.projectID && id !== ID.global)
          if (stored && superseded.length === 0) return
          if (!stored && legacy && legacy !== item.projectID) {
            yield* migrateSnapshot(legacy, item.projectID, item.directory).pipe(Effect.ignore)
          }
          const dirID = directoryID(directory)
          const markerless = yield* db
            .select({ id: ProjectTable.id, directory: ProjectTable.worktree })
            .from(ProjectTable)
            .where(
              and(
                isNull(ProjectTable.vcs),
                gte(ProjectTable.worktree, directory),
                lte(ProjectTable.worktree, AbsolutePath.make(directory + "\uffff")),
              ),
            )
            .all()
            .pipe(Effect.orDie)
          const adopted = yield* Effect.filter(markerless, (candidate) =>
            Effect.gen(function* () {
              if (candidate.id === item.projectID) return false
              if (!FSUtil.contains(directory, candidate.directory)) return false
              const found = yield* fs
                .up({ targets: [".git", ".hg"], start: candidate.directory, stop: directory, mode: "first" })
                .pipe(Effect.orElseSucceed(() => []))
              if (!found[0]) return false
              return (yield* fs.resolve(path.dirname(found[0]))) === directory
            }),
          )
          const dirRow =
            legacy && dirID !== item.projectID
              ? yield* db
                  .select({ id: ProjectTable.id })
                  .from(ProjectTable)
                  .where(eq(ProjectTable.id, dirID))
                  .get()
                  .pipe(Effect.orDie)
              : undefined
          const fallbackPrevious = item.projectID === dirID ? ID.global : dirID
          const cachedPrevious = project.previous && project.previous !== legacy ? project.previous : undefined
          const resolvedPrevious = legacyRow
            ? legacyRow.id
            : (cachedPrevious ?? (dirRow ? dirID : (project.previous ?? fallbackPrevious)))
          const adoptedIDs = [
            ...new Set([
              ...adopted.map((candidate) => candidate.id),
              ...superseded,
              ...(legacyRow && cachedPrevious && cachedPrevious !== item.projectID ? [cachedPrevious] : []),
              ...(legacyRow && dirRow && dirID !== item.projectID ? [dirID] : []),
            ]),
          ].filter((id) => id !== item.projectID && id !== resolvedPrevious)
          yield* bus.publish(
            Worktree.Event.Resolved,
            {
              projectID: item.projectID,
              directory: item.directory,
              previous: resolvedPrevious,
              ...(adoptedIDs.length ? { adopted: adoptedIDs } : {}),
            },
            {
              commit: () =>
                Effect.gen(function* () {
                  yield* db
                    .insert(WorktreeTable)
                    .values({ project_id: item.projectID, directory: item.directory, strategy: item.strategy })
                    .onConflictDoNothing()
                    .run()
                    .pipe(Effect.orDie)
                  yield* db
                    .delete(WorktreeTable)
                    .where(
                      and(inArray(WorktreeTable.directory, targetDirs), ne(WorktreeTable.project_id, item.projectID)),
                    )
                    .run()
                    .pipe(Effect.orDie)
                }),
            },
          )
          const retiredIDs = [...new Set([...superseded, ...adopted.map((candidate) => candidate.id)])].filter(
            (id) => id !== item.projectID && id !== ID.global,
          )
          for (const oldID of retiredIDs) {
            const remaining = yield* db
              .select()
              .from(WorktreeTable)
              .where(eq(WorktreeTable.project_id, oldID))
              .all()
              .pipe(Effect.orDie)
            if (remaining.length > 0) {
              const replacement = remaining.find((row) => !row.strategy) ?? remaining[0]
              if (!replacement) continue
              const moved = yield* db
                .update(ProjectTable)
                .set({ worktree: replacement.directory })
                .where(and(eq(ProjectTable.id, oldID), inArray(ProjectTable.worktree, targetDirs)))
                .returning()
                .get()
                .pipe(Effect.orDie)
              if (moved) yield* bus.publish(ProjectSchema.Event.Updated, fromRow(moved))
              continue
            }
            const archived = yield* db
              .update(ProjectTable)
              .set({ time_archived: now(), time_updated: sql`${ProjectTable.time_updated}` })
              .where(and(eq(ProjectTable.id, oldID), isNull(ProjectTable.time_archived)))
              .returning()
              .get()
              .pipe(Effect.orDie)
            if (archived) yield* bus.publish(ProjectSchema.Event.Updated, fromRow(archived))
          }
        }).pipe(Effect.ensuring(Effect.sync(() => announcing.delete(key))))
      }
      if (legacyRow && legacyRow.time_archived === null) {
        const archived = yield* db
          .update(ProjectTable)
          .set({ time_archived: now(), time_updated: sql`${ProjectTable.time_updated}` })
          .where(and(eq(ProjectTable.id, legacyRow.id), isNull(ProjectTable.time_archived)))
          .returning()
          .get()
          .pipe(Effect.orDie)
        if (archived) yield* bus.publish(ProjectSchema.Event.Updated, fromRow(archived))
      }
      return project
    })

    const list = Effect.fn("Project.list")(function* (input?: ListInput) {
      const rows = yield* db
        .select()
        .from(ProjectTable)
        .where(and(visibleProject, input?.archived ? undefined : isNull(ProjectTable.time_archived)))
        .orderBy(desc(ProjectTable.time_active), asc(ProjectTable.id))
        .all()
        .pipe(Effect.orDie)
      return rows.map(fromRow)
    })

    const update = Effect.fn("Project.update")(function* (input: UpdateInput) {
      const row = yield* db
        .update(ProjectTable)
        .set({
          worktree: input.canonical,
          name: input.name === undefined ? undefined : input.name || null,
          icon_url_override: input.icon?.override === undefined ? undefined : input.icon.override || null,
          icon_color: input.icon?.color === undefined ? undefined : input.icon.color || null,
          commands:
            input.commands?.start === undefined
              ? undefined
              : input.commands.start
                ? { start: input.commands.start }
                : null,
          time_updated: Date.now(),
        })
        .where(and(visibleProject, eq(ProjectTable.id, input.projectID)))
        .returning()
        .get()
        .pipe(Effect.orDie)
      if (!row) return yield* new NotFoundError({ projectID: input.projectID })
      const project = fromRow(row)
      yield* bus.publish(ProjectSchema.Event.Updated, project)
      return project
    })

    const activated = new Map<ID, number>()
    const persistActivate = Effect.fn("Project.activate")(function* (projectID: ID, timestamp: number) {
      const row = yield* db
        .update(ProjectTable)
        // Activity is not a metadata edit, so keep time_updated out of the implicit bump.
        .set({ time_active: timestamp, time_updated: sql`${ProjectTable.time_updated}` })
        .where(eq(ProjectTable.id, projectID))
        .returning()
        .get()
        .pipe(Effect.orDie)
      if (row) yield* bus.publish(ProjectSchema.Event.Updated, fromRow(row))
    })
    const activate = (projectID: ID, options?: ActivateOptions): Effect.Effect<void> =>
      Effect.suspend(() => {
        if (projectID.startsWith("scratch-")) return Effect.void
        const timestamp = now()
        const last = activated.get(projectID)
        if (last !== undefined && timestamp - last < ACTIVATE_INTERVAL) return Effect.void
        activated.set(projectID, timestamp)
        const write = persistActivate(projectID, timestamp)
        return options?.forkIn ? write.pipe(Effect.forkIn(options.forkIn), Effect.asVoid) : write
      })

    const cached = Effect.fnUntraced(function* (dir: string) {
      return yield* fs.readFileString(path.join(dir, "opencode")).pipe(
        Effect.map(cachedID),
        Effect.orElseSucceed(() => undefined),
      )
    })

    const remote = Effect.fnUntraced(function* (repo: Git.Repository) {
      const origin = yield* git.remote.get(repo)
      if (!origin) return undefined
      const parsed = parseRemote(origin)
      if (!parsed) return undefined
      return {
        id: ID.make(Hash.fast(`git-remote:${parsed.normalized}`)),
        legacy: parsed.legacy ? ID.make(Hash.fast(`git-remote:${parsed.legacy}`)) : undefined,
        userlessScp: parsed.userlessScp,
      }
    })

    const rootCommit = Effect.fnUntraced(function* (repo: Git.Repository) {
      const root = (yield* git.history.rootCommits(repo))[0]
      return root ? ID.make(root) : undefined
    })

    // Failures resolve like dev (no remote / no root / own worktree) but aren't cached.
    const gitDiscover = Effect.fnUntraced(function* (dotGit: AbsolutePath) {
      const repo = yield* git.repo.discover(AbsolutePath.make(path.dirname(dotGit)))
      if (!repo) return { resolved: undefined, legacy: undefined, cacheable: false }
      let cacheable = true
      const fallback = <A>(value: A) =>
        Effect.orElseSucceed(() => {
          cacheable = false
          return value
        })
      const cachedID = yield* cached(repo.commonDirectory)
      const origin = yield* remote(repo).pipe(fallback(undefined))
      const root = !origin || origin.userlessScp ? yield* rootCommit(repo).pipe(fallback(undefined)) : undefined
      const id = origin?.id ?? cachedID ?? root
      const legacyCandidate = origin?.userlessScp ? root : origin?.legacy
      const legacy = legacyCandidate && legacyCandidate !== id ? legacyCandidate : undefined
      const canonical =
        repo.gitDirectory === repo.commonDirectory
          ? repo.worktree
          : yield* git.worktree.list(repo).pipe(
              Effect.map((items) => items.find((item) => item.kind === "main")?.directory ?? repo.worktree),
              fallback(repo.worktree),
            )
      const resolved: Resolved = {
        previous: cachedID ?? legacy,
        id: id ?? directoryID(AbsolutePath.make(yield* fs.resolve(canonical))),
        directory: repo.worktree,
        canonical,
        vcs: { type: "git" as const, store: repo.commonDirectory },
      }
      return { resolved, legacy, cacheable }
    })

    // Keyed by `.git` path plus its metadata fingerprint, so repeat resolves spawn no git.
    const gitCache = yield* Cache.make({
      capacity: 512,
      lookup: (key: string) => gitDiscover(AbsolutePath.make(key.slice(0, key.indexOf("\u0000")))),
    })

    const runRemoteGit = Effect.fnUntraced(function* (
      spawner: ChildProcessSpawner.ChildProcessSpawner["Service"],
      cwd: string,
      args: readonly string[],
    ) {
      return yield* Effect.scoped(
        Effect.gen(function* () {
          const command = ChildProcess.make("git", args, {
            cwd,
            stdin: "ignore",
            env: { GIT_TERMINAL_PROMPT: "0", LC_ALL: "C" },
            extendEnv: true,
          })
          const handle = yield* spawner.spawn(command)
          const [stdout, , exitCode] = yield* Effect.all(
            [
              collectStream(handle.stdout, REMOTE_GIT_MAX_BYTES),
              collectStream(handle.stderr, REMOTE_GIT_MAX_BYTES),
              handle.exitCode,
            ],
            { concurrency: "unbounded" },
          )
          if (stdout.truncated) return undefined
          return { exitCode: Number(exitCode), text: utf8.decode(stdout.buffer).trim() }
        }),
      )
    })

    type RemoteDiscovery =
      | { readonly status: "ok"; readonly resolved: Resolved | undefined }
      | { readonly status: "cold"; readonly resolved: undefined }
      | { readonly status: "failed"; readonly resolved: undefined }

    const remoteDiscover = Effect.fnUntraced(function* (workspaceID: Workspace.ID, input: AbsolutePath) {
      // Never wake or provision a cold workspace just to inspect Git metadata.
      if (!(yield* connector.connected(workspaceID)))
        return { status: "cold", resolved: undefined } satisfies RemoteDiscovery
      let failed = false
      const probe = Effect.gen(function* () {
        const driver = yield* connector.connect(workspaceID)
        const run = (cwd: string, args: readonly string[]) =>
          runRemoteGit(driver.spawner, cwd, args).pipe(
            Effect.orElseSucceed(() => {
              failed = true
              return undefined
            }),
          )
        const top = yield* run(input, ["rev-parse", "--show-toplevel"])
        if (!top) return undefined
        if (top.exitCode !== 0 || !top.text) {
          // Exit 128 is git's clean "not a git repository" signal; any other failure uses the short failure TTL.
          if (top.exitCode !== 128) failed = true
          return undefined
        }
        const root = top.text.split(/\r?\n/)[0]?.trim()
        if (!root) return undefined
        const directory = AbsolutePath.make(root)
        const origin = yield* run(directory, ["remote", "get-url", "origin"])
        if (origin && origin.exitCode !== 0 && origin.exitCode !== 2) failed = true
        const originID = origin?.exitCode === 0 && origin.text ? remoteID(origin.text) : undefined
        const rootID = originID
          ? undefined
          : yield* run(directory, ["rev-list", "--max-parents=0", "HEAD"]).pipe(
              Effect.map((roots) => {
                if (!roots) return undefined
                if (roots.exitCode !== 0) {
                  // Exit 128 on an unborn repo has no commits yet; other failures use the short failure TTL.
                  if (roots.exitCode !== 128) failed = true
                  return undefined
                }
                const commit = roots.text
                  .split(/\r?\n/)
                  .map((item) => item.trim())
                  .filter(Boolean)
                  .toSorted()[0]
                return commit ? ID.make(commit) : undefined
              }),
            )
        return {
          id: originID ?? rootID ?? directoryID(directory),
          directory,
          canonical: directory,
          vcs: undefined,
        } satisfies Resolved
      })
      const timed = yield* probe.pipe(Effect.timeoutOption(REMOTE_GIT_TIMEOUT))
      if (Option.isNone(timed)) return { status: "failed", resolved: undefined } satisfies RemoteDiscovery
      if (failed) return { status: "failed", resolved: undefined } satisfies RemoteDiscovery
      return { status: "ok", resolved: timed.value } satisfies RemoteDiscovery
    })

    const remoteCache = yield* Cache.makeWith<string, RemoteDiscovery>(
      (key) => {
        const split = key.indexOf("\u0000")
        return remoteDiscover(Workspace.ID.make(key.slice(0, split)), AbsolutePath.make(key.slice(split + 1)))
      },
      {
        capacity: 512,
        timeToLive: (exit) => {
          if (!Exit.isSuccess(exit)) return Duration.zero
          if (exit.value.status === "cold") return Duration.zero
          if (exit.value.status === "failed") return REMOTE_FAILURE_TTL
          return REMOTE_CACHE_TTL
        },
      },
    )

    const rememberedRemote = Effect.fnUntraced(function* (workspaceID: Workspace.ID, input: AbsolutePath) {
      const dirID = directoryID(input)
      const row = yield* db
        .select({ projectID: SessionTable.project_id, subpath: SessionTable.path })
        .from(SessionTable)
        .where(
          and(
            eq(SessionTable.workspace_id, workspaceID),
            eq(SessionTable.directory, input),
            ne(SessionTable.project_id, dirID),
            ne(SessionTable.project_id, ID.global),
            notLike(SessionTable.project_id, "scratch-%"),
          ),
        )
        .orderBy(desc(SessionTable.time_updated), desc(SessionTable.time_created))
        .get()
        .pipe(Effect.orDie)
      if (!row) return undefined
      const suffix = row.subpath ? `/${row.subpath.replace(/^\/+/, "")}` : ""
      const directory =
        suffix && input.endsWith(suffix) && input.length > suffix.length
          ? AbsolutePath.make(input.slice(0, -suffix.length))
          : input
      return {
        id: row.projectID,
        directory,
        canonical: directory,
        vcs: undefined,
      } satisfies Resolved
    })

    const remoteResolve = Effect.fnUntraced(function* (workspaceID: Workspace.ID, input: AbsolutePath) {
      // Never wake or provision a cold workspace just to inspect Git metadata.
      if (!(yield* connector.connected(workspaceID))) return yield* rememberedRemote(workspaceID, input)
      const key = `${workspaceID}\u0000${input}`
      const discovered = yield* Cache.get(remoteCache, key)
      if (discovered.status === "cold") return yield* rememberedRemote(workspaceID, input)
      return discovered.resolved
    })

    // Mercurial identity uses the cached ID or the first root changeset; remote-derived
    // identity (the git `remote()` path) is a follow-up.
    const hgRoot = Effect.fnUntraced(function* (worktree: AbsolutePath) {
      const result = yield* proc
        .run(
          ChildProcess.make("hg", ["log", "-r", "roots(all())", "-T", "{node}\n"], {
            cwd: worktree,
            env: { HGPLAIN: "1" },
            extendEnv: true,
            stdin: "ignore",
          }),
        )
        .pipe(Effect.orElseSucceed(() => undefined))
      if (!result || result.exitCode !== 0) return undefined
      const node = result.stdout
        .toString("utf8")
        .split("\n")
        .map((item) => item.trim())
        .filter(Boolean)
        .toSorted()[0]
      return node ? ID.make(node) : undefined
    })

    const hgDiscover = Effect.fnUntraced(function* (dotHg: AbsolutePath) {
      const worktree = AbsolutePath.make(path.dirname(dotHg))
      const previous = yield* cached(dotHg)
      const id = previous ?? (yield* hgRoot(worktree))
      return {
        previous,
        id: id ?? directoryID(worktree),
        directory: worktree,
        vcs: { type: "hg" as const, store: dotHg },
      }
    })

    const resolve = Effect.fn("Project.resolve")(function* (input: AbsolutePath, options?: ResolveOptions) {
      const local = hostLocal && options?.local !== false
      const save = (
        project: Resolved,
        legacy?: ID,
        remoteContext?: { readonly workspaceID: Workspace.ID; readonly input: AbsolutePath },
      ) => (options?.persist === false ? Effect.succeed(project) : persist(project, local, legacy, remoteContext))
      if (!local) {
        const resolved = options?.workspaceID ? yield* remoteResolve(options.workspaceID, input) : undefined
        return yield* save(
          resolved ?? {
            id: directoryID(input),
            directory: input,
            canonical: input,
            vcs: undefined,
          },
          undefined,
          options?.workspaceID ? { workspaceID: options.workspaceID, input } : undefined,
        )
      }
      const directory = AbsolutePath.make(yield* fs.resolve(input))
      // Sessions started with the removed no_project experiment each keep their own scratch folder and project.
      if (path.dirname(directory) === scratchRoot && uuid(path.basename(directory))) {
        const project = { id: ID.make(`scratch-${path.basename(directory)}`), directory, canonical: directory }
        if (options?.persist !== false) yield* upsertProject(db, project).pipe(Effect.orDie)
        return project
      }
      const native = yield* fs.up({ targets: [".git", ".hg"], start: directory, mode: "first" }).pipe(
        Effect.map((matches) => matches[0]),
        Effect.orElseSucceed(() => undefined),
      )
      if (native && path.basename(native) === ".git") {
        const dotGit = AbsolutePath.make(native)
        const fingerprint = yield* git.repo.fingerprint(dotGit)
        const key = `${dotGit}\u0000${fingerprint}`
        const discovered = fingerprint
          ? yield* Cache.get(gitCache, key).pipe(
              Effect.tap((entry) => (entry.cacheable ? Effect.void : Cache.invalidate(gitCache, key))),
            )
          : yield* gitDiscover(dotGit)
        if (discovered.resolved) return yield* save(discovered.resolved, discovered.legacy)
      }

      const hg = native && path.basename(native) === ".hg" ? yield* hgDiscover(AbsolutePath.make(native)) : undefined
      if (hg) {
        return yield* save({
          ...hg,
          canonical: hg.directory,
        })
      }

      return yield* save({
        id: directoryID(directory),
        directory,
        canonical: directory,
        vcs: undefined,
      })
    })

    const sweep = Effect.fn("Project.sweep")(function* () {
      if (!hostLocal) return
      const cutoff = Date.now() - Duration.toMillis(SWEEP_INTERVAL)
      // Projects touched since the cutoff are left alone. Checking again in the update means a
      // resolve that moves the canonical directory mid-sweep bumps time_updated and wins.
      const idle = and(
        isNull(ProjectTable.time_archived),
        lt(ProjectTable.time_updated, cutoff),
        lt(ProjectTable.time_active, cutoff),
      )
      const projects = yield* db
        .select({ id: ProjectTable.id, canonical: ProjectTable.worktree })
        .from(ProjectTable)
        .where(and(visibleProject, idle, ne(ProjectTable.id, ID.global)))
        .all()
        .pipe(Effect.orDie)
      const worktrees = yield* db.select().from(WorktreeTable).all().pipe(Effect.orDie)
      // Treat unreadable paths as present so transient filesystem errors never archive a Project.
      const exists = (directory: AbsolutePath) => fs.exists(directory).pipe(Effect.orElseSucceed(() => true))
      yield* Effect.forEach(
        projects,
        Effect.fnUntraced(function* (project) {
          if (yield* exists(project.canonical)) return
          const known = worktrees.filter(
            (item) => item.project_id === project.id && item.directory !== project.canonical,
          )
          const surviving = yield* Effect.filter(known, (item) => exists(item.directory))
          // Linked worktrees carry a strategy; only another main checkout can become the canonical directory.
          const main = surviving.find((item) => !item.strategy)
          if (!main && surviving.length) return
          const row = yield* db
            .update(ProjectTable)
            .set(
              main
                ? { worktree: main.directory }
                : { time_archived: Date.now(), time_updated: sql`${ProjectTable.time_updated}` },
            )
            .where(and(eq(ProjectTable.id, project.id), idle))
            .returning()
            .get()
            .pipe(Effect.orDie)
          if (row) yield* bus.publish(ProjectSchema.Event.Updated, fromRow(row))
        }),
        { concurrency: 8, discard: true },
      )
    })

    return Service.of({ list, update, activate, resolve, sweep })
  }),
)

export function configured(options?: Options) {
  return makeGlobalNode({
    service: Service,
    layer: options?.now ? layer.pipe(Layer.provide(Layer.succeed(Now, options.now))) : layer,
    deps: [
      Bus.node,
      EnvironmentHost.node,
      Database.node,
      FSUtil.node,
      Global.node,
      Git.node,
      AppProcess.node,
      WorkspaceConnector.node,
    ],
  })
}

export const node = configured()

export const sweepNode = makeGlobalNode({
  name: "project-archive-sweep",
  layer: Layer.effectDiscard(
    Effect.gen(function* () {
      const host = yield* EnvironmentHost.Service
      if (!host.available) return
      const project = yield* Service
      const fs = yield* FSUtil.Service
      const database = yield* Database.Service
      const kv = yield* KV.Service
      const bus = yield* Bus.Service
      yield* project
        .sweep()
        .pipe(
          Effect.ignoreCause({ log: "Error", message: "Project archive sweep failed" }),
          Effect.repeat(Schedule.spaced(SWEEP_INTERVAL)),
          Effect.forkScoped,
        )
      yield* ProjectIcon.refreshStale(fs, database.db, kv, (row) =>
        bus.publish(ProjectSchema.Event.Updated, fromRow(row)),
      ).pipe(Effect.ignoreCause({ log: "Error", message: "Project icon refresh failed" }), Effect.forkScoped)
    }),
  ),
  deps: [EnvironmentHost.node, FSUtil.node, Database.node, KV.node, Bus.node, node],
})
