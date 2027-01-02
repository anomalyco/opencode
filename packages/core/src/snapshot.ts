export * as Snapshot from "./snapshot.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import path from "path"
import { Clock, Context, Deferred, Effect, Exit, Fiber, Layer, Option, Schema, Scope } from "effect"
import { FileDiff } from "@opencode/schema/file-diff"
import { FSUtil } from "@opencode/util/fs-util"
import { Environment } from "./environment/index.js"
import { Git } from "./git.js"
import { Global } from "@opencode/util/global"
import { Location } from "./location.js"
import { AbsolutePath, RelativePath } from "./schema.js"
import { ID } from "@opencode/schema/snapshot"
import { Hash } from "@opencode/util/hash"
import { State } from "./state.js"

export { ID }

const DIFF_CACHE_MAX_BYTES = 32 * 1024 * 1024
const DIFF_CACHE_MAX_ENTRY_BYTES = 16 * 1024 * 1024
const DIFF_CACHE_MAX_ENTRIES = 128
const IGNORE_CACHE_TTL_MS = 5_000

interface CachedDiff {
  readonly diffs: readonly FileDiff.Info[]
  readonly paths: readonly RelativePath[]
  readonly ignoreFiles: readonly string[]
  readonly bytes: number
  ignoreStamp: string
  ignoreExpiresAt: number
  filtered: readonly FileDiff.Info[]
}

interface InflightDiff {
  readonly deferred: Deferred.Deferred<CachedDiff, Error>
  waiters: number
  done: boolean
  fiber?: Fiber.Fiber<void>
}

export class Error extends Schema.TaggedError<Error>()("Snapshot.Error", {
  operation: Schema.Literals(["capture", "files", "diff", "restore"]),
  message: Schema.String,
  cause: Schema.optional(Schema.Defect()),
}) {}

export interface CompareInput {
  readonly from: ID
  readonly to: ID
}

export interface DiffInput extends CompareInput {
  readonly context?: number
  readonly paths?: readonly RelativePath[]
}

export interface RestoreInput {
  /** Paths are relative to the project root. */
  readonly files: ReadonlyMap<RelativePath, ID>
}

export type Editor = {
  configure: (enabled: boolean) => void
}

export interface Interface extends State.Transformable<Editor> {
  /**
   * Capture the current Location-scoped filesystem state as a content-addressed
   * tree. Returns `undefined` when snapshots are disabled, unsupported, or the
   * best-effort capture fails.
   */
  readonly capture: () => Effect.Effect<ID | undefined>

  /**
   * List project-relative paths changed between two captured trees without
   * loading file contents or generating patches.
   */
  readonly files: (input: CompareInput) => Effect.Effect<readonly RelativePath[], Error>

  /**
   * Generate structured per-file diffs between two captured trees. `context`
   * controls unchanged lines around each unified diff hunk.
   */
  readonly diff: (input: DiffInput) => Effect.Effect<readonly FileDiff.Info[], Error>

  /**
   * Restore selected project-relative paths from their associated trees. A path
   * absent from its selected tree is removed; paths outside the map are untouched.
   */
  readonly restore: (input: RestoreInput) => Effect.Effect<void, Error>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Snapshot") {}

const noop: Interface = {
  transform: () => Effect.succeed({ dispose: Effect.void }),
  reload: () => Effect.void,
  capture: () => Effect.undefined,
  files: () => Effect.succeed([]),
  diff: () => Effect.succeed([]),
  restore: () => Effect.void,
}

const estimateDiffBytes = (diffs: readonly FileDiff.Info[]) =>
  diffs.reduce((sum, item) => sum + item.file.length * 2 + item.patch.length * 2 + 128, 64)

const collectIgnoreFiles = (source: Git.Repository, paths: readonly RelativePath[]) => {
  const dirs = new Set<string>()
  for (const file of paths) {
    let idx = file.lastIndexOf("/")
    while (idx > 0) {
      const dir = file.slice(0, idx)
      if (dirs.has(dir)) break
      dirs.add(dir)
      idx = dir.lastIndexOf("/")
    }
  }
  const files = [
    path.join(source.commonDirectory, "info", "exclude"),
    path.join(source.commonDirectory, "config"),
    path.join(source.worktree, ".gitignore"),
  ]
  for (const dir of dirs) files.push(path.join(source.worktree, dir, ".gitignore"))
  return files
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const environment = yield* Environment.Service
    if (!environment.local) return Service.of(noop)
    const fs = yield* FSUtil.Service
    const git = yield* Git.Service
    const global = yield* Global.Service
    const location = yield* Location.Service
    const lifetime = yield* Scope.Scope
    const state = State.create<{ enabled: boolean }, Editor>({
      name: "snapshot",
      initial: () => ({ enabled: true }),
      editor: (editor) => ({
        configure: (enabled) => {
          editor.enabled = enabled
        },
      }),
    })
    // Cache a scope-owned fiber so caller cancellation stops waiting without poisoning shared initialization.
    const repositoryFiber = yield* Effect.cached(
      Effect.gen(function* () {
        const source = yield* git.repo.discover(location.project.directory)
        if (!source) return yield* new Error({ operation: "capture", message: "Project is not a Git repository" })
        const worktree = AbsolutePath.make(yield* fs.realPath(source.worktree).pipe(Effect.orDie))
        const gitDirectory = AbsolutePath.make(
          path.join(global.data, "snapshot", location.project.id, Hash.fast(worktree)),
        )
        const existing = new Git.Repository({ worktree, gitDirectory, commonDirectory: gitDirectory })
        // A store whose object format differs from the project's can't read its objects; `create` replaces it.
        const reusable =
          (yield* fs.existsSafe(path.join(gitDirectory, "HEAD"))) &&
          (yield* git.repo.objectFormat(existing).pipe(Effect.mapError((cause) => failure("capture", cause)))) ===
            (yield* git.repo.objectFormat(source).pipe(Effect.mapError((cause) => failure("capture", cause))))
        if (reusable) {
          // A linked worktree keeps its store path when the main repo moves, so refresh stale alternates in place.
          const alternates = path.join(gitDirectory, "objects", "info", "alternates")
          const expected = path.join(source.commonDirectory, "objects") + "\n"
          const current = yield* fs
            .readFileStringSafe(alternates)
            .pipe(Effect.mapError((cause) => failure("capture", cause)))
          if (current !== expected)
            yield* fs.writeWithDirs(alternates, expected).pipe(Effect.mapError((cause) => failure("capture", cause)))
        }
        const snapshotRepository = reusable
          ? existing
          : yield* git.repo
              .create({ worktree, gitDirectory, seed: source })
              .pipe(Effect.mapError((cause) => failure("capture", cause)))
        return { source, worktree, snapshotRepository }
      }).pipe(Effect.forkIn(lifetime)),
    )
    const repository = repositoryFiber.pipe(Effect.uninterruptible, Effect.flatMap(Fiber.join))

    // The worktree is a real path, so the Location must be one too: a symlinked or junctioned path would fall outside
    // it, and a path in another letter case would become a pathspec that matches nothing.
    const scope = Effect.fnUntraced(function* (worktree: AbsolutePath) {
      const directory = yield* fs
        .realPath(location.directory)
        .pipe(Effect.mapError((cause) => failure("capture", cause)))
      if (!FSUtil.contains(worktree, directory))
        return yield* new Error({ operation: "capture", message: "Location is outside the project" })
      return RelativePath.make(path.relative(worktree, directory).replaceAll("\\", "/") || ".")
    })

    const enabled = () => location.vcs?.type === "git" && state.get().enabled

    // A home folder or the filesystem root, opened as a Git worktree (a dotfiles repository), would be copied into the
    // store on every turn, the store's own files included. Such a folder isn't snapshotted.
    const tooBroad = yield* Effect.cached(
      Effect.gen(function* () {
        const real = (value: string) => fs.realPath(value).pipe(Effect.orElseSucceed(() => path.resolve(value)))
        const directory = yield* real(location.directory)
        const reason =
          directory === path.parse(directory).root
            ? "the filesystem root"
            : directory === (yield* real(global.home))
              ? "the home folder"
              : FSUtil.contains(directory, yield* real(global.data))
                ? "a folder that holds OpenCode's own data"
                : undefined
        if (reason) yield* Effect.logWarning(`snapshots are off because ${directory} is ${reason}`)
        return reason !== undefined
      }),
    )

    // `objects.pack` takes a cross-process lock, so a run that outlasts the interval never overlaps the next.
    let lastPackCheck = Number.NEGATIVE_INFINITY
    const packWhenDue = Effect.fnUntraced(function* (repository: Git.Repository) {
      const now = yield* Clock.currentTimeMillis
      if (now - lastPackCheck < 10 * 60 * 1000) return
      lastPackCheck = now
      yield* git.objects.pack(repository).pipe(
        Effect.catch((cause) => Effect.logWarning("failed to pack snapshot objects", { cause })),
        Effect.forkIn(lifetime),
      )
    })

    const statToken = (file: string) =>
      fs.stat(file).pipe(
        Effect.map(
          (info) =>
            `${Option.getOrUndefined(info.ino) ?? ""}:${info.size}:${Option.getOrUndefined(info.mtime)?.getTime() ?? ""}`,
        ),
        Effect.orElseSucceed(() => ""),
      )

    const readIgnoreStamp = (files: readonly string[]) =>
      files.length === 0
        ? Effect.succeed("")
        : Effect.forEach(files, statToken, { concurrency: "unbounded" }).pipe(Effect.map((tokens) => tokens.join("|")))

    // Tree OIDs are content-addressed and immutable; cache raw tree diffs in a byte-bounded LRU
    // and re-check ignore rules only when local ignore files change or the ignore TTL expires.
    const diffCache = new Map<string, CachedDiff>()
    const inflightDiffs = new Map<string, InflightDiff>()
    let diffCacheBytes = 0

    const storeDiffCache = (key: string, entry: CachedDiff) => {
      if (entry.bytes > DIFF_CACHE_MAX_ENTRY_BYTES) return
      const previous = diffCache.get(key)
      if (previous) {
        diffCacheBytes -= previous.bytes
        diffCache.delete(key)
      }
      diffCache.set(key, entry)
      diffCacheBytes += entry.bytes
      while (diffCacheBytes > DIFF_CACHE_MAX_BYTES || diffCache.size > DIFF_CACHE_MAX_ENTRIES) {
        const oldestKey = diffCache.keys().next().value
        if (oldestKey === undefined) break
        const oldest = diffCache.get(oldestKey)
        diffCache.delete(oldestKey)
        if (oldest) diffCacheBytes -= oldest.bytes
      }
    }

    const releaseInflight = (key: string, entry: InflightDiff) => {
      entry.waiters--
      if (entry.waiters > 0 || entry.done) return Effect.void
      if (inflightDiffs.get(key) === entry) inflightDiffs.delete(key)
      return entry.fiber ? Fiber.interrupt(entry.fiber) : Effect.void
    }

    const capture = Effect.fn("Snapshot.capture")(function* () {
      if (!enabled() || (yield* tooBroad)) return undefined
      return yield* Effect.gen(function* () {
        const repo = yield* repository
        const tree = yield* git.tree.capture({
          repository: repo.snapshotRepository,
          scopes: [yield* scope(repo.worktree)],
          ignores: repo.source,
          maximumUntrackedFileBytes: 2 * 1024 * 1024,
        })
        yield* packWhenDue(repo.snapshotRepository)
        return ID.make(tree)
      }).pipe(
        Effect.catch((cause) => Effect.logWarning("failed to capture snapshot", { cause }).pipe(Effect.as(undefined))),
      )
    })

    const comparison = Effect.fnUntraced(function* (operation: "files" | "diff", input: CompareInput) {
      const repo = yield* repository.pipe(Effect.mapError((cause) => failure(operation, cause)))
      return {
        source: repo.source,
        repository: repo.snapshotRepository,
        from: Git.TreeID.make(input.from),
        to: Git.TreeID.make(input.to),
      }
    })

    // Snapshots track every scoped file; the source repository's ignore rules decide what callers see.
    const ignored = Effect.fnUntraced(function* (
      operation: "files" | "diff",
      source: Git.Repository,
      paths: readonly RelativePath[],
    ) {
      return yield* git.index
        .ignored({ repository: source, paths })
        .pipe(Effect.mapError((cause) => failure(operation, cause)))
    })

    const files = Effect.fn("Snapshot.files")(function* (input: CompareInput) {
      if (input.from === input.to) return []
      const compared = yield* comparison("files", input)
      const changed = yield* git.tree
        .files({ repository: compared.repository, from: compared.from, to: compared.to })
        .pipe(Effect.mapError((cause) => failure("files", cause)))
      if (changed.length === 0) return []
      const skipped = yield* ignored("files", compared.source, changed)
      return changed.filter((file) => !skipped.has(file))
    })

    const applyIgnores = Effect.fnUntraced(function* (source: Git.Repository, entry: CachedDiff) {
      if (entry.diffs.length === 0) return entry.filtered
      const [now, stamp] = yield* Effect.all([Clock.currentTimeMillis, readIgnoreStamp(entry.ignoreFiles)], {
        concurrency: 2,
      })
      if (now < entry.ignoreExpiresAt && entry.ignoreStamp === stamp) return entry.filtered
      const skipped = yield* ignored("diff", source, entry.paths)
      const filtered = entry.diffs.filter((_, index) => !skipped.has(entry.paths[index]!))
      entry.filtered = filtered
      entry.ignoreStamp = stamp
      entry.ignoreExpiresAt = now + IGNORE_CACHE_TTL_MS
      return filtered
    })

    const diff = Effect.fn("Snapshot.diff")(function* (input: DiffInput) {
      if (input.from === input.to || input.paths?.length === 0) return []
      const compared = yield* comparison("diff", input)
      const key = `${compared.repository.gitDirectory}\0${compared.from}\0${compared.to}\0${input.context ?? 3}${input.paths ? `\x01${input.paths.join("\0")}` : ""}`
      const cached = diffCache.get(key)
      if (cached) {
        diffCache.delete(key)
        diffCache.set(key, cached)
        return yield* applyIgnores(compared.source, cached)
      }
      const entry = yield* Effect.uninterruptibleMask((restore) =>
        Effect.gen(function* () {
          const existing = inflightDiffs.get(key)
          if (existing) {
            existing.waiters++
            return yield* restore(Deferred.await(existing.deferred)).pipe(
              Effect.onExit(() => releaseInflight(key, existing)),
            )
          }
          const deferred = Deferred.makeUnsafe<CachedDiff, Error>()
          const pending: InflightDiff = { deferred, waiters: 1, done: false }
          inflightDiffs.set(key, pending)
          const compute = Effect.gen(function* () {
            // Only an explicit selection becomes a pathspec; ignored paths are dropped from the result instead.
            const diffs = yield* git.tree
              .diff({
                repository: compared.repository,
                from: compared.from,
                to: compared.to,
                context: input.context,
                paths: input.paths,
              })
              .pipe(Effect.mapError((cause) => failure("diff", cause)))
            if (diffs.length === 0) {
              return {
                diffs: [],
                paths: [],
                ignoreFiles: [],
                bytes: 64,
                ignoreStamp: "",
                ignoreExpiresAt: Number.POSITIVE_INFINITY,
                filtered: [],
              } satisfies CachedDiff
            }
            const paths = diffs.map((file) => RelativePath.make(file.file))
            const ignoreFiles = collectIgnoreFiles(compared.source, paths)
            const [now, ignoreStamp] = yield* Effect.all([Clock.currentTimeMillis, readIgnoreStamp(ignoreFiles)], {
              concurrency: 2,
            })
            const skipped = yield* ignored("diff", compared.source, paths)
            return {
              diffs,
              paths,
              ignoreFiles,
              bytes: estimateDiffBytes(diffs),
              ignoreStamp,
              ignoreExpiresAt: now + IGNORE_CACHE_TTL_MS,
              filtered: diffs.filter((_, index) => !skipped.has(paths[index]!)),
            } satisfies CachedDiff
          })
          const fiber = yield* compute.pipe(
            Effect.onExit((exit) =>
              Effect.sync(() => {
                pending.done = true
                if (inflightDiffs.get(key) === pending) inflightDiffs.delete(key)
                if (Exit.isSuccess(exit)) storeDiffCache(key, exit.value)
                Deferred.doneUnsafe(deferred, exit)
              }),
            ),
            Effect.ignoreCause,
            Effect.forkIn(lifetime, { startImmediately: true }),
          )
          pending.fiber = fiber
          return yield* restore(Deferred.await(deferred)).pipe(Effect.onExit(() => releaseInflight(key, pending)))
        }),
      )
      return entry.filtered
    })

    const plan = Effect.fnUntraced(function* (worktree: AbsolutePath, input: RestoreInput) {
      const files = new Map<RelativePath, Git.TreeID>()
      for (const [file, snapshot] of input.files) {
        const absolute = path.resolve(worktree, file)
        if (!FSUtil.contains(worktree, absolute))
          return yield* new Error({ operation: "restore", message: `Path escapes the project: ${file}` })
        files.set(file, Git.TreeID.make(snapshot))
      }
      return files
    })

    const restore = Effect.fn("Snapshot.restore")(function* (input: RestoreInput) {
      if (!enabled()) return yield* new Error({ operation: "restore", message: "Snapshots are disabled" })
      const repo = yield* repository.pipe(Effect.mapError((cause) => failure("restore", cause)))
      yield* git.tree
        .restore({ repository: repo.snapshotRepository, files: yield* plan(repo.worktree, input) })
        .pipe(Effect.mapError((cause) => failure("restore", cause)))
    })

    return Service.of({ transform: state.transform, reload: state.reload, capture, files, diff, restore })
  }).pipe(Effect.withSpan("Snapshot.boot")),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Environment.node, FSUtil.node, Git.node, Global.node, Location.node],
})

export const noopLayer = Layer.succeed(Service, Service.of(noop))

function failure(operation: Error["operation"], cause: unknown) {
  if (cause instanceof Error && cause.operation === operation) return cause
  return new Error({
    operation,
    message: cause instanceof globalThis.Error ? cause.message : String(cause),
    cause,
  })
}
