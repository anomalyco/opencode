export * as ProjectEnvironment from "./manifest.js"

import { Manifest } from "@opencode/schema/environment"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer, Option, Ref, Result, Schema, Stream } from "effect"
import { ChildProcess } from "effect/process"
import type { PlatformPath } from "node:path"
import { Config } from "../config.js"
import { Git } from "../git.js"
import { Location } from "../location.js"
import { Project } from "../project.js"
import { EnvironmentService } from "./environment.js"
import { exists } from "./files.js"

/** One disagreement between what the manifest declares and what the environment provides. */
export interface Drift {
  readonly field: string
  readonly expected: string
  readonly actual: string
}

export interface ObservedGit {
  readonly branch?: string
  readonly commit?: string
}

/** Facts read from the environment itself, each independently optional. */
export interface Observed {
  readonly packageManager?: string
  readonly lockfile?: string
  readonly tools: Readonly<Record<string, string>>
  readonly git?: ObservedGit
}

export interface Report {
  readonly manifest?: Manifest
  readonly manifestPath?: string
  readonly manifestError?: string
  readonly observed: Observed
  readonly drift: ReadonlyArray<Drift>
}

export interface Interface {
  /** Resolves and observes the project environment. Cached until the manifest changes. */
  readonly read: () => Effect.Effect<Report>
  /** Records that the project environment was initialized. */
  readonly markInitialized: () => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ProjectEnvironment") {}

const MANIFEST = [".opencode", "environment.json"] as const

const LOCKFILES: ReadonlyArray<readonly [string, string]> = [
  ["bun", "bun.lock"],
  ["bun", "bun.lockb"],
  ["npm", "package-lock.json"],
  ["pnpm", "pnpm-lock.yaml"],
  ["yarn", "yarn.lock"],
  ["cargo", "Cargo.lock"],
  ["go", "go.sum"],
  ["python", "pyproject.toml"],
]

const RUNTIME: Readonly<Record<string, string>> = {
  bun: "bun",
  npm: "node",
  pnpm: "node",
  yarn: "node",
  cargo: "rustc",
  go: "go",
  python: "python3",
}

const MANAGERS = new Set(["bun", "npm", "pnpm", "yarn"])

// `bun --version` prints a bare version while `node`, `cargo`, `go` and `python3` prefix it. The first
// dotted number is the version in every case.
const parseVersion = (output: string) => output.match(/\d+(?:\.\d+)+/u)?.[0]

const isManifest = (file: string, rules: PlatformPath) =>
  rules.basename(file) === MANIFEST[1] && rules.basename(rules.dirname(file)) === MANIFEST[0]

const driftOf = (manifest: Manifest, observed: Observed): Drift[] => {
  const declared = manifest.toolchain
  if (!declared) return []
  const drift: Drift[] = []
  if (declared.packageManager && observed.packageManager && declared.packageManager !== observed.packageManager)
    drift.push({ field: "toolchain.packageManager", expected: declared.packageManager, actual: observed.packageManager })
  const actualRuntime = observed.packageManager ? RUNTIME[observed.packageManager] : undefined
  if (declared.runtime && actualRuntime && declared.runtime !== actualRuntime)
    drift.push({ field: "toolchain.runtime", expected: declared.runtime, actual: actualRuntime })
  for (const [tool, expected] of Object.entries(declared.versions ?? {})) {
    const actual = observed.tools[tool]
    if (actual !== undefined && actual !== expected)
      drift.push({ field: `toolchain.versions.${tool}`, expected, actual })
  }
  for (const [name, command] of Object.entries(manifest.commands ?? {})) {
    if (command === undefined) continue
    const binary = command.trim().split(/\s+/u)[0]
    if (!MANAGERS.has(binary)) continue
    const expected = declared.packageManager
    if (expected !== undefined && expected !== binary) drift.push({ field: `commands.${name}`, expected, actual: binary })
  }
  return drift
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const config = yield* Config.Service
    const environment = yield* EnvironmentService.Service
    const git = yield* Git.Service
    const location = yield* Location.Service
    const project = yield* Project.Service
    const rules = environment.path
    const cache = yield* Ref.make<Option.Option<Report>>(Option.none())
    const decode = Schema.decodeUnknownOption(Schema.fromJsonString(Manifest), { onExcessProperty: "ignore" })
    const present = (filepath: string) => exists(environment.files, filepath).pipe(Effect.orElseSucceed(() => false))

    const find = Effect.fnUntraced(function* () {
      const stop = location.project.directory
      let current: string = location.directory
      while (true) {
        const candidate = rules.join(current, ...MANIFEST)
        if (yield* present(candidate)) return candidate
        if (current === stop) return undefined
        const parent = rules.dirname(current)
        if (parent === current) return undefined
        current = parent
      }
    })

    const resolveManifest = Effect.fnUntraced(function* () {
      const filepath = yield* find()
      if (filepath === undefined)
        return { manifestPath: undefined, manifest: undefined, manifestError: undefined } as const
      const file = yield* environment.files.read(filepath).pipe(Effect.option)
      if (Option.isNone(file))
        return { manifestPath: filepath, manifest: undefined, manifestError: `Unable to read ${filepath}` } as const
      const manifest = decode(new TextDecoder().decode(file.value.bytes))
      return {
        manifestPath: filepath,
        manifest: Option.getOrUndefined(manifest),
        manifestError: Option.isSome(manifest) ? undefined : `Invalid environment manifest at ${filepath}`,
      } as const
    })

    const detectPackageManager = Effect.fnUntraced(function* () {
      for (const [packageManager, lockfile] of LOCKFILES) {
        const filepath = rules.join(location.project.directory, lockfile)
        if (yield* present(filepath)) return { packageManager, lockfile: filepath }
      }
      return { packageManager: undefined, lockfile: undefined }
    })

    const versionOf = (tool: string): Effect.Effect<Option.Option<string>> =>
      Effect.scoped(
        Effect.gen(function* () {
          const handle = yield* environment.spawner.spawn(
            ChildProcess.make(tool, tool === "go" ? ["version"] : ["--version"], {
              extendEnv: true,
              stdin: "ignore",
            }),
          )
          const [stdout, code] = yield* Effect.all(
            [Stream.mkString(Stream.decodeText(handle.stdout)), handle.exitCode],
            { concurrency: "unbounded" },
          )
          return code === 0 ? Option.fromUndefinedOr(parseVersion(stdout)) : Option.none<string>()
        }),
      ).pipe(
        Effect.timeoutOption("2 seconds"),
        Effect.result,
        Effect.map((result) =>
          Result.isSuccess(result) ? Option.flatMap(result.success, (version) => version) : Option.none<string>(),
        ),
      )

    const readTools = Effect.fnUntraced(function* (manifest: Manifest | undefined) {
      const declared = manifest?.toolchain
      const tools = [...new Set([declared?.runtime, declared?.packageManager, ...Object.keys(declared?.versions ?? {})])]
        .filter((tool): tool is string => typeof tool === "string" && tool.length > 0)
        .slice(0, 5)
      const probed = yield* Effect.forEach(
        tools,
        (tool) =>
          versionOf(tool).pipe(
            Effect.map((version) => (Option.isSome(version) ? ([tool, version.value] as const) : undefined)),
          ),
        { concurrency: 3 },
      )
      return Object.fromEntries(probed.filter((item): item is readonly [string, string] => item !== undefined))
    })

    const readGit = Effect.gen(function* () {
      const repository = yield* git.repo.discover(location.project.directory).pipe(Effect.option)
      if (Option.isNone(repository) || repository.value === undefined) return undefined
      const branch = Option.getOrUndefined(yield* git.history.branch(repository.value).pipe(Effect.option))
      const commit = Option.getOrUndefined(yield* git.history.head(repository.value).pipe(Effect.option))
      if (branch === undefined && commit === undefined) return undefined
      return { ...(branch !== undefined ? { branch } : {}), ...(commit !== undefined ? { commit } : {}) }
    })

    const read = Effect.fn("ProjectEnvironment.read")(function* () {
      const cached = yield* Ref.get(cache)
      if (Option.isSome(cached)) return cached.value
      const resolved = yield* resolveManifest()
      const detected = yield* detectPackageManager()
      const tools = yield* readTools(resolved.manifest)
      const gitState = yield* readGit
      const observed: Observed = {
        ...(detected.packageManager !== undefined ? { packageManager: detected.packageManager } : {}),
        ...(detected.lockfile !== undefined ? { lockfile: detected.lockfile } : {}),
        tools,
        ...(gitState !== undefined ? { git: gitState } : {}),
      }
      const report: Report = {
        ...(resolved.manifest !== undefined ? { manifest: resolved.manifest } : {}),
        ...(resolved.manifestPath !== undefined ? { manifestPath: resolved.manifestPath } : {}),
        ...(resolved.manifestError !== undefined ? { manifestError: resolved.manifestError } : {}),
        observed,
        drift: resolved.manifest !== undefined ? driftOf(resolved.manifest, observed) : [],
      }
      yield* Ref.set(cache, Option.some(report))
      return report
    })

    const markInitialized = Effect.fn("ProjectEnvironment.markInitialized")(function* () {
      yield* project.markInitialized(location.project.id)
    })

    const scope = yield* Effect.scope
    yield* config.changes().pipe(
      Stream.filter((update) => isManifest(update.path, rules)),
      Stream.runForEach(() => Ref.set(cache, Option.none())),
      Effect.forkIn(scope, { startImmediately: true }),
    )

    return Service.of({ read, markInitialized })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Config.node, EnvironmentService.node, Git.node, Location.node, Project.node],
})
