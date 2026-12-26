export * as Npm from "./npm.js"

import path from "path"
import { createHash, randomUUID } from "node:crypto"
import { Clock, Effect, Schema, Context, Layer, Option, FileSystem } from "effect"
import { FSUtil } from "./fs-util.js"
import { Global } from "./global.js"
import { EffectFlock } from "./effect-flock.js"
import { makeGlobalNode } from "./effect/app-node.js"
import { filesystem } from "./effect/app-node-platform.js"
import { NpmConfig } from "./npm-config.js"

export class InstallFailedError extends Schema.TaggedError<InstallFailedError>()("NpmInstallFailedError", {
  add: Schema.Array(Schema.String).pipe(Schema.optional),
  dir: Schema.String,
  cause: Schema.optional(Schema.Defect()),
}) {
  override get message() {
    const summary = `Failed to install ${this.add?.join(", ") || this.dir}`
    if (!(this.cause instanceof Error)) return summary
    // @npmcli/git reports most failures as "An unknown git error occurred" and keeps git's output on `stderr`.
    const stderr = "stderr" in this.cause && typeof this.cause.stderr === "string" ? this.cause.stderr.trim() : ""
    if (!stderr) return `${summary}: ${this.cause.message}`
    return `${summary}: ${this.cause.message}\n${stderr}`
  }
}

export interface Package {
  readonly directory: string
  readonly name: string
  readonly version?: string
  readonly revision?: string
}

export interface Interface {
  readonly add: (pkg: string) => Effect.Effect<Package, InstallFailedError | EffectFlock.LockError>
  readonly resolve: (pkg: string) => Effect.Effect<Package>
  readonly check: (pkg: string) => Effect.Effect<boolean, InstallFailedError>
  readonly update: (pkg: string) => Effect.Effect<Package, InstallFailedError | EffectFlock.LockError>
  /**
   * Whether newer versions should install on their own because the package names what to follow: `name@latest`, a
   * version range, a Git `semver:` range, or a Git ref the remote lists as a branch. A bare name or repository, other
   * dist-tags, Git tags and commits stay on what's installed.
   */
  readonly follows: (pkg: string) => Effect.Effect<boolean, InstallFailedError>
  /**
   * Stop using the newest installed version when it is `version`, so the previous one is current again. Its files stay
   * until they expire, for anything still running it. False when it isn't the newest or there is no previous one.
   */
  readonly reject: (pkg: string, version: string) => Effect.Effect<boolean, InstallFailedError | EffectFlock.LockError>
  readonly which: (pkg: string, bin?: string) => Effect.Effect<string | undefined>
  /**
   * Removes every cache key no configured spec uses. Keys are `<name>@<spec>`, so a plugin that changes its spec
   * leaves a directory behind that nothing collects. A key whose newest generation is younger than the staging window
   * is left alone: an install for a spec being added may be writing it right now.
   */
  readonly prune: (referenced: ReadonlySet<string>) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Npm") {}

const illegal = process.platform === "win32" ? new Set(["<", ">", ":", '"', "|", "?", "*"]) : undefined

export function sanitize(pkg: string) {
  if (!illegal) return pkg
  return Array.from(pkg, (char) => (illegal.has(char) || char.charCodeAt(0) < 32 ? "_" : char)).join("")
}

export async function isRegistryPackage(pkg: string) {
  return (await parse(pkg))?.type === "registry"
}

export async function isInstallablePackage(pkg: string) {
  return (await parse(pkg)) !== undefined
}

/**
 * What `pkg` installs: a registry package's name (for an alias, the real package's), a local source's absolute path,
 * or a Git or URL source as npm records it (`github:acme/plugin`, `git+https://…`), which no package name or path
 * matches. Undefined when npm can't parse it.
 */
export async function installs(pkg: string) {
  const { default: npa } = await import("npm-package-arg")
  try {
    const result = npa(pkg)
    // npm only aliases registry packages, as `name@npm:<spec>`.
    const spec = result.type === "alias" ? npa(result.rawSpec.slice("npm:".length)) : result
    if (spec.registry) return spec.name ?? undefined
    // Arborist resolves a local spec against the working directory too, so this is the path it installs.
    if (spec.type === "file" || spec.type === "directory") return spec.fetchSpec ?? undefined
    return spec.saveSpec ?? undefined
  } catch {
    return
  }
}

export async function cacheKey(pkg: string) {
  return key(pkg, await parse(pkg))
}

type Target =
  | {
      readonly type: "registry"
      readonly name: string
      readonly spec: string
      readonly mutable: boolean
      readonly follows: boolean
    }
  | {
      readonly type: "git"
      readonly name?: string
      readonly slug: string
      readonly mutable: boolean
      readonly follows: boolean
      /** A named ref that may be a branch or a tag. */
      readonly ref?: string
    }

async function parse(pkg: string): Promise<Target | undefined> {
  const { default: npa } = await import("npm-package-arg")
  try {
    const result = npa(pkg)
    if (result.type === "git") {
      const mutable = !isCommit(result.gitCommittish)
      return {
        type: "git",
        ...(result.name ? { name: result.name } : {}),
        slug: gitSlug(pkg),
        mutable,
        follows: Boolean(result.gitRange),
        ...(mutable && result.gitCommittish ? { ref: result.gitCommittish } : {}),
      }
    }
    if (!result.name || !["version", "range", "tag"].includes(result.type)) return
    return {
      type: "registry",
      name: result.name,
      spec: result.raw === result.name ? "latest" : result.rawSpec,
      mutable: result.type !== "version",
      // npm parses a bare name as the range `*`; only a written `@latest` or range follows.
      follows:
        result.raw !== result.name &&
        (result.type === "range" || (result.type === "tag" && result.rawSpec === "latest")),
    }
  } catch {
    return
  }
}

function key(pkg: string, target: Target | undefined) {
  if (target?.type === "git")
    return `git-${target.slug}-${createHash("sha256").update(pkg).digest("hex").slice(0, 12)}`
  if (target?.type === "registry") return sanitize(`${target.name}@${target.spec}`)
  return sanitize(pkg)
}

function gitSlug(pkg: string) {
  const target = (() => {
    try {
      return decodeURIComponent(pkg.split("#")[0])
    } catch {
      return pkg.split("#")[0]
    }
  })()
  return (
    target
      .replace(/\.git$/i, "")
      .split(/[/:\\]/)
      .at(-1)
      ?.replace(/[^a-zA-Z0-9._-]+/g, "-")
      .replace(/^-+|-+$/g, "") || "repository"
  )
}

interface ArboristNode {
  name: string
  path: string
  realpath: string
  isLink: boolean
}

interface ArboristTree {
  edgesOut: Map<string, { to?: ArboristNode }>
  inventory: { values(): IterableIterator<ArboristNode> }
}

const PackageJson = Schema.Struct({
  dependencies: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  version: Schema.optional(Schema.String),
})

const PackageLock = Schema.Struct({
  packages: Schema.optional(Schema.Record(Schema.String, Schema.Struct({ resolved: Schema.optional(Schema.String) }))),
})

const retention = 7 * 24 * 60 * 60 * 1_000
const stagingRetention = 60 * 60 * 1_000

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const afs = yield* FSUtil.Service
    const global = yield* Global.Service
    const fs = yield* FileSystem.FileSystem
    const flock = yield* EffectFlock.Service
    const directory = (pkg: string, target: Target | undefined) => path.join(global.cache, "npm", key(pkg, target))
    const generations = Effect.fnUntraced(function* (dir: string) {
      return yield* fs.readDirectory(dir).pipe(
        Effect.orElseSucceed(() => [] as string[]),
        Effect.map((entries) =>
          entries
            .filter((entry) => /^\d+$/.test(entry) && !entries.includes(`${entry}.rejected`))
            .toSorted((a, b) => Number(a) - Number(b)),
        ),
      )
    })
    const current = Effect.fnUntraced(function* (dir: string) {
      const latest = (yield* generations(dir)).at(-1)
      return latest ? path.join(dir, latest) : undefined
    })
    const mkdir = (dir: string) =>
      fs.makeDirectory(dir, { recursive: true }).pipe(
        Effect.mapError((cause) => new InstallFailedError({ dir, cause })),
      )
    const remove = (target: string, dir: string) =>
      fs.remove(target, { recursive: true, force: true }).pipe(
        Effect.mapError((cause) => new InstallFailedError({ dir, cause })),
      )
    const rename = (from: string, to: string, dir: string) =>
      fs.rename(from, to).pipe(Effect.mapError((cause) => new InstallFailedError({ dir, cause })))
    const installedName = Effect.fnUntraced(function* (pkg: string, dir: string, target?: Target) {
      if (target?.name) return target.name
      const manifest = yield* afs
        .readJson(path.join(dir, "package.json"))
        .pipe(Effect.flatMap(Schema.decodeUnknownEffect(PackageJson)), Effect.option)
      if (Option.isSome(manifest)) {
        const name = Object.keys(manifest.value.dependencies ?? {})[0]
        if (name) return name
      }
      return pkg
    })
    const installedRevision = Effect.fnUntraced(function* (root: string, name: string, target: Target) {
      const dir = path.join(root, "node_modules", name)
      if (target.type === "registry") {
        const manifest = yield* afs
          .readJson(path.join(dir, "package.json"))
          .pipe(Effect.flatMap(Schema.decodeUnknownEffect(PackageJson)), Effect.option)
        return Option.isSome(manifest) ? manifest.value.version : undefined
      }
      for (const file of [path.join(root, "package-lock.json"), path.join(root, "node_modules", ".package-lock.json")]) {
        const lock = yield* afs
          .readJson(file)
          .pipe(Effect.flatMap(Schema.decodeUnknownEffect(PackageLock)), Effect.option)
        const revision = gitRevision(
          Option.isSome(lock) ? lock.value.packages?.[`node_modules/${name}`]?.resolved : undefined,
        )
        if (revision) return revision
      }
    })
    const metadata = Effect.fnUntraced(function* (root: string, name: string, dir: string, target: Target | undefined) {
      const manifest = yield* afs
        .readJson(path.join(dir, "package.json"))
        .pipe(Effect.flatMap(Schema.decodeUnknownEffect(PackageJson)), Effect.option)
      const manifestVersion = Option.isSome(manifest) ? manifest.value.version : undefined
      const revision = target ? (yield* installedRevision(root, name, target)) ?? manifestVersion : undefined
      const version = target?.type === "git" ? revision : manifestVersion
      return {
        directory: dir,
        name,
        ...(version ? { version } : {}),
        ...(revision ? { revision } : {}),
      }
    })
    const reify = (input: { dir: string; config?: string; add?: string[]; update?: boolean }) =>
      Effect.gen(function* () {
        const { Arborist } = yield* Effect.promise(() => import("@npmcli/arborist"))
        const add = input.add ?? []
        const options = {
          ...(yield* NpmConfig.load(input.config ?? input.dir)),
          ...(input.update ? { preferOnline: true, noGitRevCache: true } : {}),
          // Arborist resolves an added dist-tag with the default (abbreviated) manifest, then fetches the full
          // packument for the same package to build the tree. Asking for full metadata up front lets the
          // second lookup reuse the first packument instead of downloading the package document twice.
          fullMetadata: true,
          // Audit reports are unused here, but Arborist waits for them before completing an install.
          audit: false,
          windowsHide: true,
        }
        const arborist = new Arborist({
          ...options,
          path: input.dir,
          binLinks: true,
          progress: false,
          savePrefix: "",
          ignoreScripts: true,
        })
        return yield* Effect.tryPromise({
          try: () =>
            arborist.reify({
              ...options,
              add,
              update: input.update,
              save: true,
              saveType: "prod",
            }),
          catch: (cause) =>
            new InstallFailedError({
              cause,
              add,
              dir: input.dir,
            }),
        }) as Effect.Effect<ArboristTree, InstallFailedError>
      }).pipe(
        Effect.withSpan("Npm.reify", {
          attributes: input,
        }),
      )

    const install = Effect.fnUntraced(function* (
      pkg: string,
      target: Target | undefined,
      dir: string,
      update: boolean,
    ) {
      yield* flock.acquire(`npm-install:${dir}`)
      const active = yield* current(dir)
      const name = yield* installedName(pkg, active ?? dir, target)
      if (active && !update && (yield* afs.existsSafe(path.join(active, "node_modules", name)))) {
        return yield* metadata(active, name, path.join(active, "node_modules", name), target)
      }

      yield* mkdir(dir)
      const startedAt = yield* Clock.currentTimeMillis
      // Arborist keys lockfile entries relative to the root's real path. When the cache
      // directory is reached through a symlink (macOS `/var` → `/private/var`, a linked
      // XDG cache), the keys become `../../…` paths that installedRevision never finds,
      // so Git checks report "not installed" and updates go undetected. Stage under the
      // resolved directory so the root path and real path agree.
      const root = yield* fs.realPath(dir).pipe(Effect.mapError((cause) => new InstallFailedError({ dir, cause })))
      const staging = path.join(root, `.staging-${startedAt}-${randomUUID()}`)
      const staged = yield* Effect.gen(function* () {
        const tree = yield* reify({ dir: staging, config: dir, add: [pkg], update })
        const installed = tree.edgesOut.values().next().value?.to
        const installedNameValue = installed?.name ?? (yield* installedName(pkg, staging, target))
        const result = yield* metadata(
          staging,
          installedNameValue,
          installed?.path ?? path.join(staging, "node_modules", installedNameValue),
          target,
        )
        if (!installed && !(yield* afs.isDir(result.directory)))
          return yield* new InstallFailedError({ add: [pkg], dir: staging })
        const links =
          process.platform === "win32"
            ? Array.from(tree.inventory.values()).filter(
                (node) => node.isLink && FSUtil.contains(staging, node.path) && FSUtil.contains(staging, node.realpath),
              )
            : []
        return { result, links }
      }).pipe(Effect.onError(() => remove(staging, dir).pipe(Effect.ignore)))

      if (active) {
        const activeEntry = yield* metadata(active, name, path.join(active, "node_modules", name), target)
        if (activeEntry.revision && activeEntry.revision === staged.result.revision) {
          yield* remove(staging, dir)
          return activeEntry
        }
      }

      const completedAt = yield* Clock.currentTimeMillis
      const newest = Number((yield* generations(dir)).at(-1) ?? 0)
      const generation = path.join(dir, String(Math.max(completedAt, newest + 1)))
      // Windows junctions use absolute targets, so rebase internal links before publishing the generation.
      if (staged.links.length > 0) {
        const { unlink, symlink } = yield* Effect.promise(() => import("node:fs/promises"))
        yield* Effect.forEach(
          staged.links,
          (link) =>
            Effect.tryPromise({
              try: async () => {
                await unlink(link.path)
                await symlink(path.join(generation, path.relative(staging, link.realpath)), link.path, "junction")
              },
              catch: (cause) => new InstallFailedError({ dir, cause }),
            }),
          { discard: true },
        ).pipe(Effect.onError(() => remove(staging, dir).pipe(Effect.ignore)))
      }
      yield* rename(staging, generation, dir)
      return { ...staged.result, directory: path.join(generation, "node_modules", staged.result.name) }
    })

    const collect = Effect.fnUntraced(function* (dir: string) {
      const now = yield* Clock.currentTimeMillis
      const completed = yield* generations(dir)
      const keep = new Set(completed.slice(-2))
      const entries = yield* fs.readDirectory(dir).pipe(Effect.orElseSucceed(() => [] as string[]))
      yield* Effect.forEach(
        entries,
        (name) => {
          const timestamp = /^\d+(\.rejected)?$/.test(name)
            ? Number(name.split(".")[0])
            : Number(name.match(/^\.staging-(\d+)-/)?.[1] ?? Number.NaN)
          const maximumAge = name.startsWith(".staging-") ? stagingRetention : retention
          if (!Number.isFinite(timestamp) || keep.has(name) || now - timestamp <= maximumAge) return Effect.void
          return remove(path.join(dir, name), dir).pipe(
            Effect.catchCause((cause) => Effect.logWarning("failed to remove stale npm generation", { dir, name, cause })),
          )
        },
        { concurrency: "unbounded", discard: true },
      )
    })

    // collect() only looks at one key's own generations, so a spec that is no longer configured keeps its directory,
    // and every generation in it, for good. Keys of a scoped name are one level deeper: `@scope/name@spec`.
    const prune = Effect.fn("Npm.prune")(function* (referenced: ReadonlySet<string>) {
      const root = path.join(global.cache, "npm")
      const names = yield* fs.readDirectory(root).pipe(Effect.orElseSucceed(() => [] as string[]))
      const keys = yield* Effect.forEach(names, (name) => {
        if (!name.startsWith("@")) return Effect.succeed([name])
        return fs
          .readDirectory(path.join(root, name))
          .pipe(
            Effect.orElseSucceed(() => [] as string[]),
            Effect.map((entries) => entries.map((entry) => `${name}/${entry}`)),
          )
      })
      const now = yield* Clock.currentTimeMillis
      yield* Effect.forEach(
        keys.flat(),
        (key) => {
          if (referenced.has(key)) return Effect.void
          const dir = path.join(root, key)
          return generations(dir).pipe(
            Effect.flatMap((completed) => {
              const newest = completed.at(-1)
              // Nothing finished here yet, and an install in flight must not lose its directory.
              if (!newest || now - Number(newest) <= stagingRetention) return Effect.void
              return remove(dir, root).pipe(
                Effect.catchCause((cause) =>
                  Effect.logWarning("failed to remove unused npm cache key", { dir, cause }),
                ),
              )
            }),
          )
        },
        { concurrency: "unbounded", discard: true },
      )
    })

    const add = Effect.fn("Npm.add")(function* (pkg: string) {
      const target = yield* Effect.promise(() => parse(pkg))
      const dir = directory(pkg, target)
      return yield* install(pkg, target, dir, false)
    }, Effect.scoped)

    const resolve = Effect.fn("Npm.resolve")(function* (pkg: string) {
      const target = yield* Effect.promise(() => parse(pkg))
      const root = directory(pkg, target)
      const generation = yield* current(root)
      const name = yield* installedName(pkg, generation ?? root, target)
      const dir = path.join(generation ?? root, "node_modules", name)
      if (!(yield* afs.existsSafe(dir))) return { directory: dir, name }
      return yield* metadata(generation ?? root, name, dir, target)
    })

    const check = Effect.fn("Npm.check")(function* (pkg: string) {
      const target = yield* Effect.promise(() => parse(pkg))
      const root = directory(pkg, target)
      if (!target)
        return yield* new InstallFailedError({
          dir: root,
          cause: new Error("Package checks only support registry and Git package specs"),
        })
      if (!target.mutable) return false
      const generation = yield* current(root)
      const name = yield* installedName(pkg, generation ?? root, target)
      const installed = generation ? yield* installedRevision(generation, name, target) : undefined
      if (!installed)
        return yield* new InstallFailedError({ dir: root, cause: new Error(`Package is not installed: ${pkg}`) })
      const { manifest, resolve } = yield* Effect.promise(() => import("pacote"))
      const options = {
        ...(yield* NpmConfig.load(root)),
        preferOnline: true,
        noGitRevCache: true,
        ignoreScripts: true,
        // Pacote spawns Git directly rather than through AppProcess.
        windowsHide: true,
      }
      const available = yield* Effect.tryPromise({
        try: async () =>
          target.type === "git" ? gitRevision(await resolve(pkg, options)) : (await manifest(pkg, options)).version,
        catch: (cause) => new InstallFailedError({ dir: root, cause }),
      })
      if (!available)
        return yield* new InstallFailedError({ dir: root, cause: new Error(`Package revision not found: ${pkg}`) })
      return installed !== available
    })

    const update = Effect.fn("Npm.update")(function* (pkg: string) {
      const target = yield* Effect.promise(() => parse(pkg))
      const dir = directory(pkg, target)
      if (!target)
        return yield* new InstallFailedError({
          dir,
          cause: new Error("Package updates only support registry and Git package specs"),
        })
      if (!target.mutable) return yield* add(pkg)
      const installed = yield* install(pkg, target, dir, true)
      yield* collect(dir)
      return installed
    }, Effect.scoped)

    const follows = Effect.fn("Npm.follows")(function* (pkg: string) {
      const target = yield* Effect.promise(() => parse(pkg))
      if (target?.type !== "git" || !target.ref) return target?.follows ?? false
      const root = directory(pkg, target)
      // Only the remote knows whether a ref is a branch or a tag. pacote keeps the ref it resolved, and Git reuses the
      // refs the update check just listed for a few minutes, so this usually doesn't ask the remote again.
      const { GitFetcher } = (yield* Effect.promise(() => import("pacote"))) as unknown as {
        GitFetcher: new (
          spec: string,
          options: Record<string, unknown>,
        ) => { resolve(): Promise<string>; resolvedRef: { readonly type: string } | null }
      }
      const fetcher = new GitFetcher(pkg, { ...(yield* NpmConfig.load(root)), ignoreScripts: true, windowsHide: true })
      yield* Effect.tryPromise({
        try: () => fetcher.resolve(),
        catch: (cause) => new InstallFailedError({ dir: root, cause }),
      })
      return fetcher.resolvedRef?.type === "branch"
    })

    const reject = Effect.fn("Npm.reject")(function* (pkg: string, version: string) {
      const target = yield* Effect.promise(() => parse(pkg))
      const dir = directory(pkg, target)
      yield* flock.acquire(`npm-install:${dir}`)
      const completed = yield* generations(dir)
      const newest = completed.at(-1)
      if (completed.length < 2 || !newest) return false
      const root = path.join(dir, newest)
      const name = yield* installedName(pkg, root, target)
      if ((yield* metadata(root, name, path.join(root, "node_modules", name), target)).version !== version) return false
      yield* fs
        .writeFileString(path.join(dir, `${newest}.rejected`), "")
        .pipe(Effect.mapError((cause) => new InstallFailedError({ dir, cause })))
      return true
    }, Effect.scoped)

    const which = Effect.fn("Npm.which")(function* (pkg: string, bin?: string) {
      const target = yield* Effect.promise(() => parse(pkg))
      const root = directory(pkg, target)

      const pick = Effect.fnUntraced(function* (dir: string) {
        const binDir = path.join(dir, "node_modules", ".bin")
        const files = yield* fs.readDirectory(binDir).pipe(Effect.orElseSucceed(() => [] as string[]))

        if (files.length === 0) return Option.none<string>()
        // Caller picked a specific bin (e.g. pyright exposes both `pyright` and
        // `pyright-langserver`); trust the hint if the package provides it.
        if (bin) return files.includes(bin) ? Option.some(path.join(binDir, bin)) : Option.none<string>()
        if (files.length === 1) return Option.some(path.join(binDir, files[0]))

        const packageName = target?.name ?? pkg
        const pkgJson = yield* afs.readJson(path.join(dir, "node_modules", packageName, "package.json")).pipe(Effect.option)

        if (Option.isSome(pkgJson)) {
          const parsed = pkgJson.value as { bin?: string | Record<string, string> }
          if (parsed?.bin) {
            const unscoped = packageName.startsWith("@") ? packageName.split("/")[1] : packageName
            const parsedBin = parsed.bin
            if (typeof parsedBin === "string") return Option.some(path.join(binDir, unscoped))
            const keys = Object.keys(parsedBin)
            const selected = parsedBin[unscoped] ? unscoped : keys[0]
            return selected ? Option.some(path.join(binDir, selected)) : Option.none<string>()
          }
        }

        return Option.some(path.join(binDir, files[0]))
      })

      return Option.getOrUndefined(
        yield* Effect.gen(function* () {
          const generation = yield* current(root)
          const selected = generation ? yield* pick(generation) : Option.none<string>()
          if (Option.isSome(selected)) return selected

          yield* add(pkg)

          const installed = yield* current(root)
          if (!installed) return Option.none<string>()
          return yield* pick(installed)
        }).pipe(
          Effect.scoped,
          Effect.orElseSucceed(() => Option.none<string>()),
        ),
      )
    })

    return Service.of({
      add,
      resolve,
      check,
      update,
      follows,
      reject,
      which,
      prune,
    })
  }),
)

const unsupported = (what: string, pkg: string) =>
  Effect.fail(
    new InstallFailedError({
      add: [pkg],
      dir: "",
      cause: new Error(`${what} is not supported in this runtime`),
    }),
  )

export const unsupportedService = Service.of({
  add: (pkg) => unsupported("Npm.add", pkg),
  resolve: (name) => Effect.succeed({ directory: "", name }),
  check: () => Effect.succeed(false),
  update: (pkg) => unsupported("Npm.update", pkg),
  follows: () => Effect.succeed(false),
  reject: () => Effect.succeed(false),
  which: () => Effect.undefined,
  prune: () => Effect.void,
})

export const unsupportedLayer = Layer.succeed(Service, unsupportedService)

export const node = makeGlobalNode({
  service: Service,
  layer: layer,
  deps: [FSUtil.node, Global.node, filesystem, EffectFlock.node],
})

function gitRevision(resolved: string | undefined) {
  return resolved?.match(/#([a-f0-9]{40}|[a-f0-9]{64})(?=::|$)/i)?.[1]
}

function isCommit(value: string | null | undefined) {
  return /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/i.test(value ?? "")
}
