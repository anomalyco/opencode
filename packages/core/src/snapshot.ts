export * as Snapshot from "./snapshot.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import path from "path"
import { Clock, Context, Effect, Exit, Fiber, Layer, Schema, Scope } from "effect"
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
    // A renamed or moved project folder resolves to a new store key, while its old store records the previous
    // worktree in Git's config. Adopt that store when its worktree is gone and it is the only one, so another live
    // worktree of the same project never loses its snapshots.
    const adoptMovedStore = Effect.fnUntraced(function* (directory: string, gitDirectory: string, worktree: string) {
      const entries = yield* fs.readDirectory(directory).pipe(Effect.orElseSucceed(() => [] as string[]))
      const stores = yield* Effect.forEach(entries, (entry) =>
        Effect.gen(function* () {
          const store = path.join(directory, entry)
          if (entry.includes(".init-") || store === gitDirectory) return undefined
          if (!(yield* fs.existsSafe(path.join(store, "HEAD")))) return undefined
          const config = yield* fs.readFileStringSafe(path.join(store, "config"))
          const previous = config === undefined ? undefined : recordedWorktree(config)
          return previous === undefined ? null : { directory: store, previous }
        }),
      )
      if (stores.some((store) => store === null)) return false
      const present = stores.filter((store) => store !== undefined)
      if (present.length !== 1) return false
      const store = present[0]!
      if (yield* fs.existsSafe(store.previous)) return false
      const renamed = yield* fs.rename(store.directory, gitDirectory).pipe(Effect.exit)
      if (Exit.isFailure(renamed) && !(yield* fs.existsSafe(path.join(gitDirectory, "HEAD")))) return false
      const config = yield* fs.readFileStringSafe(path.join(gitDirectory, "config"))
      if (config !== undefined) {
        yield* fs
          .writeFileString(path.join(gitDirectory, "config"), withRecordedWorktree(config, worktree))
          .pipe(Effect.ignore)
      }
      return true
    })

    // Cache a scope-owned fiber so caller cancellation stops waiting without poisoning shared initialization.
    const repositoryFiber = yield* Effect.cached(
      Effect.gen(function* () {
        const source = yield* git.repo.discover(location.project.directory)
        if (!source) return yield* new Error({ operation: "capture", message: "Project is not a Git repository" })
        const worktree = AbsolutePath.make(yield* fs.realPath(source.worktree).pipe(Effect.orDie))
        const stores = path.join(global.data, "snapshot", location.project.id)
        const gitDirectory = AbsolutePath.make(path.join(stores, Hash.fast(worktree)))
        const existing =
          (yield* fs.existsSafe(path.join(gitDirectory, "HEAD"))) ||
          (yield* adoptMovedStore(stores, gitDirectory, worktree))
        const snapshotRepository = existing
          ? new Git.Repository({ worktree, gitDirectory, commonDirectory: gitDirectory })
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
      const compared = yield* comparison("files", input)
      const changed = yield* git.tree
        .files({ repository: compared.repository, from: compared.from, to: compared.to })
        .pipe(Effect.mapError((cause) => failure("files", cause)))
      if (changed.length === 0) return []
      const skipped = yield* ignored("files", compared.source, changed)
      return changed.filter((file) => !skipped.has(file))
    })

    const diff = Effect.fn("Snapshot.diff")(function* (input: DiffInput) {
      if (input.paths?.length === 0) return []
      const compared = yield* comparison("diff", input)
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
      if (diffs.length === 0) return []
      const paths = diffs.map((file) => RelativePath.make(file.file))
      const skipped = yield* ignored("diff", compared.source, paths)
      return diffs.filter((_, index) => !skipped.has(paths[index]!))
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

function recordedWorktree(config: string) {
  let core = false
  for (const line of config.split(/\r?\n/)) {
    const trimmed = line.trim()
    if (trimmed.startsWith("[")) {
      core = trimmed.toLowerCase() === "[core]"
      continue
    }
    const match = core ? /^worktree\s*=\s*(.*)$/.exec(trimmed) : null
    if (!match) continue
    const value = match[1]!.trim()
    return value.startsWith('"') && value.endsWith('"')
      ? value.slice(1, -1).replaceAll('\\"', '"').replaceAll("\\\\", "\\")
      : value
  }
  return undefined
}

function withRecordedWorktree(config: string, worktree: string) {
  const normalized = worktree.replaceAll("\\", "/")
  const path = /[\s"#;]/.test(normalized) ? `"${normalized.replaceAll('"', '\\"')}"` : normalized
  let core = false
  let replaced = false
  return config
    .split(/\r?\n/)
    .map((line) => {
      const trimmed = line.trim()
      if (trimmed.startsWith("[")) {
        core = trimmed.toLowerCase() === "[core]"
        return line
      }
      if (!core || replaced || !/^worktree\s*=/.test(trimmed)) return line
      replaced = true
      return `\tworktree = ${path}`
    })
    .join("\n")
}

function failure(operation: Error["operation"], cause: unknown) {
  if (cause instanceof Error && cause.operation === operation) return cause
  return new Error({
    operation,
    message: cause instanceof globalThis.Error ? cause.message : String(cause),
    cause,
  })
}
