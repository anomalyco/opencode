export * as SessionInstructions from "./instructions.js"

import type { PlatformPath } from "path"
import { Context, Effect, Layer, Option, Ref, Result, Schema } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { comparablePathKey, containsDirectory, sameDirectory } from "@opencode/util/path"
import { Bus } from "../bus.js"
import { Database } from "../database/database.js"
import { Environment } from "../environment/index.js"
import { EnvironmentPath } from "../environment/path.js"
import type { FileAccess } from "../file-access.js"
import { InstructionDiscovery } from "../instruction-discovery.js"
import { Instructions } from "../instructions/index.js"
import { Location } from "../location.js"
import { Skill } from "../skill.js"
import { SessionEvent } from "./event.js"
import { MessageDecodeError } from "./error.js"
import { SessionHistory } from "./history.js"
import { SessionMessage } from "./message.js"
import { SessionSchema } from "./schema.js"

// Guidance belongs in context; a file this large is not guidance, so it is skipped instead of crowding out history.
export const MAX_BYTES = 512 * 1024
const decoder = new TextDecoder()

const InjectedMetadata = Schema.Struct({
  instruction: Schema.Struct({ paths: Schema.Array(Schema.String) }),
})

interface Interface {
  readonly discover: (input: {
    readonly sessionID: SessionSchema.ID
    readonly target: FileAccess.Target
    readonly workingDirectory: { readonly absolute: string; readonly environment: Environment.Interface }
    readonly isDirectory: boolean
    readonly names: ReadonlyArray<string>
  }) => Effect.Effect<void, MessageDecodeError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionInstructions") {}

/** Walks upward from `start` via `rules`, stopping inclusively at `stop` (when given) or the filesystem root. */
export function ancestors(start: string, stop: string | undefined, rules: PlatformPath): string[] {
  const dirs: string[] = []
  let current = start
  while (true) {
    dirs.push(current)
    if (stop !== undefined && sameDirectory(current, stop)) break
    const parent = rules.dirname(current)
    if (parent === current) break
    current = parent
  }
  return dirs
}

export const readFile = (
  environment: Pick<Environment.Interface, "files" | "available">,
  target: string,
  displayPath = target,
): Effect.Effect<InstructionDiscovery.File | Instructions.Unavailable | undefined> =>
  !environment.available
    ? Effect.undefined
    : // One bounded read follows symlinks and rejects oversized targets before decoding.
      Effect.result(environment.files.read(target, { offset: 0, length: MAX_BYTES + 1 })).pipe(
        Effect.map((file) => {
          if (Result.isFailure(file))
            return file.failure._tag === "Environment.Failed" && !Environment.isAccessDenied(file.failure)
              ? Instructions.unavailable
              : undefined
          if (file.success.info.size > MAX_BYTES || file.success.bytes.byteLength > MAX_BYTES) return undefined
          return new InstructionDiscovery.File({
            path: displayPath,
            content: decoder.decode(file.success.bytes),
          })
        }),
      )

/** Reads candidate paths in priority order; returns the first found file, `unavailable`, or `undefined`. */
const readFirst = (
  environment: Pick<Environment.Interface, "files" | "available">,
  targets: ReadonlyArray<string>,
  formatPath: (filepath: string) => string = (filepath) => filepath,
): Effect.Effect<InstructionDiscovery.File | Instructions.Unavailable | undefined> =>
  Effect.forEach(targets, (target) => readFile(environment, target, formatPath(target)), {
    concurrency: "unbounded",
  }).pipe(Effect.map((outcomes) => outcomes.find((outcome) => outcome !== undefined)))

/** Walks upward through `environment.files`, picking the highest-priority instruction file per directory. */
export const discoverUp = Effect.fn("SessionInstructions.discoverUp")(function* (options: {
  readonly environment: Pick<Environment.Interface, "files" | "path" | "available">
  readonly start: string
  readonly stop?: string
  readonly names: ReadonlyArray<string>
  readonly exclude?: ReadonlySet<string>
  readonly formatPath?: (filepath: string) => string
}) {
  const outcomes = yield* Effect.forEach(
    ancestors(options.start, options.stop, options.environment.path),
    (dir) =>
      readFirst(
        options.environment,
        options.names
          .map((name) => options.environment.path.join(dir, name))
          .filter((target) => !options.exclude?.has(target)),
        options.formatPath,
      ),
    { concurrency: "unbounded" },
  )
  return {
    files: outcomes.filter((item): item is InstructionDiscovery.File => item instanceof InstructionDiscovery.File),
    unavailable: outcomes.some((item) => item === Instructions.unavailable),
  }
})

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const database = yield* Database.Service
    const environment = yield* Environment.Service
    const fs = yield* FSUtil.Service
    const location = yield* Location.Service
    const skills = yield* Skill.Service
    const root = environment.local
      ? yield* fs.resolve(location.project.directory)
      : environment.path.resolve(location.project.directory)
    // In-memory claim guards concurrent same-step reads; released on settle so compaction/revert re-injects.
    const inFlight = yield* Ref.make<Map<SessionSchema.ID, Set<string>>>(new Map())

    const discover = Effect.fn("SessionInstructions.discover")(function* (input: Parameters<Interface["discover"]>[0]) {
      const targetEnv = input.target.environment
      // Skip external reads on this Location's environment; paired-machine reads still walk their ancestors.
      if (targetEnv.id === environment.id && input.target.externalDirectory !== undefined) return
      const rules = targetEnv.path
      const resolve = (value: string) => (targetEnv.local ? fs.resolve(value) : Effect.succeed(rules.resolve(value)))
      // Stop exclusive of the active cwd on the target environment and (on this Location's
      // environment) the Location root, both already covered by initial/cwd instructions.
      // For paired-machine reads inside that machine's home directory, stop inclusively at home.
      const cwd =
        targetEnv.id === input.workingDirectory.environment.id
          ? rules.resolve(input.workingDirectory.absolute)
          : undefined
      const exclusiveStop = cwd !== undefined ? yield* resolve(cwd) : undefined
      const locationDir = targetEnv.id === environment.id ? rules.resolve(location.directory) : undefined
      const resolvedLocation = locationDir !== undefined ? yield* resolve(locationDir) : undefined
      // Walk the lexical read path so an in-project symlink into another tree stops at the cwd or
      // Location root instead of climbing above the link target. Canonicalize only the deepest
      // matching anchor prefix (e.g. macOS /var -> /private/var or a symlinked project root).
      const lexical = rules.resolve(input.target.absolute)
      const anchors: ReadonlyArray<readonly [string, string]> = targetEnv.local
        ? [
            ...(cwd !== undefined && exclusiveStop !== undefined ? [[cwd, exclusiveStop] as const] : []),
            ...(locationDir !== undefined && resolvedLocation !== undefined
              ? [[locationDir, resolvedLocation] as const]
              : []),
            ...(targetEnv.id === environment.id ? [[rules.resolve(location.project.directory), root] as const] : []),
          ]
        : []
      const anchor = anchors
        .filter(([prefix]) => containsDirectory(prefix, lexical))
        .sort((a, b) => b[0].length - a[0].length)[0]
      const targetPath =
        anchor !== undefined && !sameDirectory(anchor[0], anchor[1])
          ? rules.resolve(anchor[1], rules.relative(anchor[0], lexical))
          : lexical
      const start = input.isDirectory ? targetPath : rules.dirname(targetPath)
      const home =
        targetEnv.id !== environment.id && targetEnv.home
          ? yield* targetEnv.home.pipe(Effect.catchCause(() => Effect.undefined))
          : undefined
      const resolvedHome = home ? yield* resolve(home) : undefined
      const inclusiveStop =
        resolvedHome !== undefined && containsDirectory(resolvedHome, start) ? resolvedHome : undefined
      const format = (filepath: string) =>
        targetEnv.id === environment.id ? filepath : EnvironmentPath.format(targetEnv.id, filepath)
      // A skill's own AGENTS.md is part of that skill, not guidance for the project, so reading one of its files
      // skips instruction files inside any skill folder on this Location's environment.
      const skillDirs =
        targetEnv.id === environment.id
          ? yield* Effect.forEach(
              (yield* skills.list()).flatMap((skill) => {
                const located = Skill.locate(skill)
                return located._tag === "disk" ? [located.directory] : []
              }),
              resolve,
              { concurrency: "unbounded" },
            )
          : []
      const isExcluded = (dir: string) =>
        (exclusiveStop !== undefined && containsDirectory(dir, exclusiveStop)) ||
        (resolvedLocation !== undefined && containsDirectory(dir, resolvedLocation))
      const walked: string[] = []
      let current = start
      while (true) {
        if (isExcluded(current) || (targetEnv.local && isExcluded(yield* resolve(current)))) break
        walked.push(current)
        if (inclusiveStop !== undefined && sameDirectory(current, inclusiveStop)) break
        const parent = rules.dirname(current)
        if (parent === current) break
        current = parent
      }
      // If the read file itself is the top-priority instruction in its directory, skip that directory so we
      // neither re-inject it nor fall back to CLAUDE.md in the same directory.
      const dirs = walked
        .filter(
          (dir) =>
            input.isDirectory ||
            input.names.length === 0 ||
            !sameDirectory(rules.join(dir, input.names[0]), targetPath),
        )
        .filter((dir) => !skillDirs.some((skillDir) => containsDirectory(skillDir, dir)))
        .map((dir) => ({ dir, key: normalizeKey(format(dir)) }))
      if (dirs.length === 0) return

      const claimed = yield* Ref.modify(inFlight, (map) => {
        const existing = map.get(input.sessionID) ?? new Set<string>()
        const newlyClaimed = dirs.filter((entry) => !existing.has(entry.key))
        if (newlyClaimed.length === 0) return [newlyClaimed, map]
        const next = new Map(map)
        next.set(input.sessionID, new Set([...existing, ...newlyClaimed.map((entry) => entry.key)]))
        return [newlyClaimed, next]
      })
      if (claimed.length === 0) return

      yield* Effect.gen(function* () {
        const priorPaths = yield* previouslyInjected(database.db, input.sessionID)
        const alreadyInjected = new Set(priorPaths.map(normalizeKey))
        // Skip already-injected files and lower-priority fallbacks before hitting the wire, while still
        // probing higher-priority names (e.g. a newly created AGENTS.md above a previously injected CLAUDE.md).
        const pending = claimed
          .map((entry) => {
            const injected = input.names.findIndex((name) =>
              alreadyInjected.has(normalizeKey(format(rules.join(entry.dir, name)))),
            )
            return (injected < 0 ? input.names : input.names.slice(0, injected))
              .map((name) => rules.join(entry.dir, name))
              .filter((target) => input.isDirectory || !sameDirectory(target, targetPath))
          })
          .filter((targets) => targets.length > 0)
        if (pending.length === 0) return
        const outcomes = yield* Effect.forEach(pending, (targets) => readFirst(targetEnv, targets, format), {
          concurrency: "unbounded",
        })
        const found = outcomes.filter(
          (item): item is InstructionDiscovery.File => item instanceof InstructionDiscovery.File,
        )
        if (found.length === 0) return
        // Deduplicate local files by resolved target so two symlinked paths to the same AGENTS.md inject once.
        const readable =
          targetEnv.local && targetEnv.id === environment.id
            ? yield* Effect.gen(function* () {
                const seen = new Set(
                  (yield* Effect.forEach(
                    priorPaths.filter((entry) => !EnvironmentPath.parse(entry)),
                    (entry) => fs.resolve(entry),
                    { concurrency: "unbounded" },
                  )).map(normalizeKey),
                )
                const unique: InstructionDiscovery.File[] = []
                for (const file of found) {
                  const key = normalizeKey(yield* fs.resolve(file.path))
                  if (seen.has(key)) continue
                  seen.add(key)
                  unique.push(file)
                }
                return unique
              })
            : found
        if (readable.length === 0) return
        // Publish directly rather than through Session.synthetic to avoid a LocationServiceMap layer cycle.
        yield* bus.publish(SessionEvent.Synthetic, {
          sessionID: input.sessionID,
          text: InstructionDiscovery.render(readable),
          description: `Loaded ${readable.map((file) => describePath(root, file.path, environment.path)).join(", ")}`,
          metadata: { instruction: { paths: readable.map((file) => file.path) } },
        })
      }).pipe(
        Effect.ensuring(
          Ref.update(inFlight, (map) => {
            const existing = map.get(input.sessionID)
            if (!existing) return map
            const keys = new Set(claimed.map((entry) => entry.key))
            const remaining = new Set([...existing].filter((key) => !keys.has(key)))
            const next = new Map(map)
            if (remaining.size === 0) {
              next.delete(input.sessionID)
              return next
            }
            next.set(input.sessionID, remaining)
            return next
          }),
        ),
      )
    })

    return Service.of({ discover })
  }),
)

function normalizeKey(filepath: string) {
  const parsed = EnvironmentPath.parse(filepath)
  return parsed ? `${parsed.environment}:${comparablePathKey(parsed.path)}` : comparablePathKey(filepath)
}

function previouslyInjected(db: Database.Interface["db"], sessionID: SessionSchema.ID) {
  return Effect.gen(function* () {
    const history = yield* SessionHistory.synthetics(db, sessionID)
    return history
      .filter((message): message is SessionMessage.Synthetic => message.type === "synthetic")
      .flatMap(
        (message) =>
          Option.getOrUndefined(Schema.decodeUnknownOption(InjectedMetadata)(message.metadata))?.instruction.paths ??
          [],
      )
  })
}

function describePath(root: string, filepath: string, rules: PlatformPath) {
  return !EnvironmentPath.parse(filepath) && containsDirectory(root, filepath)
    ? rules.relative(root, filepath)
    : filepath
}

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Bus.node, Database.node, Environment.node, FSUtil.node, Location.node, Skill.node],
})
