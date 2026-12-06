export * as Config from "./config.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import path from "path"
import { isDeepStrictEqual } from "node:util"
import { isRecord } from "@opencode/util/record"
import { applyEdits, modify, type ParseError, parse } from "jsonc-parser"
import { Context, Effect, FiberHandle, FiberMap, Layer, Option, PubSub, Ref, Schema, Semaphore, Stream } from "effect"
import { Directory, Document, Info, type Patch, type Entry, Event } from "@opencode/schema/config"
import { App } from "./app.js"
import { Credential } from "./credential.js"
import { FlagResolve } from "./flag/resolve.js"
import { Bus } from "./bus.js"
import { Watcher } from "./filesystem/watcher.js"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Hash } from "@opencode/util/hash"
import { Location } from "./location.js"
import { AbsolutePath } from "./schema.js"
import { ConfigVariable } from "./config/variable.js"
import { ConfigNormalize } from "./config/normalize.js"
import { ConfigDiscovery } from "./config/discovery.js"
import { ConfigWatch } from "./config/watch.js"
import { ConfigIntegration } from "./config/integration.js"
import { ManagedPolicy } from "./managed-policy.js"
import { Connection } from "@opencode/schema/connection"
import { WellKnown } from "./wellknown.js"
import { AppProcess } from "@opencode/util/process"
import { ChildProcess } from "effect/process"

const IO_CONCURRENCY = 16
const UPDATES_CAPACITY = 4096
const decodeOptions = { errors: "all", onExcessProperty: "ignore" } as const
const decodeInfo = Schema.decodeUnknownOption(Info, decodeOptions)

export function latest<K extends keyof Info>(entries: readonly Entry[], key: K): Info[K] | undefined {
  return entries.findLast((entry): entry is Document => entry.type === "document" && entry.info[key] !== undefined)
    ?.info[key]
}

/** Parses an inline JSON/JSONC config string into a Document without filesystem or Location services. */
export function parseInline(text: string): Option.Option<Document> {
  const errors: ParseError[] = []
  const input: unknown = parse(ConfigVariable.substituteEnv(text), errors, { allowTrailingComma: true })
  if (errors.length) return Option.none()
  const result = ConfigNormalize.normalize(input)
  if (result.type === "rejected") return Option.none()
  return Option.map(decodeInfo(result.encoded), (info) => new Document({ type: "document", info }))
}

export type IntegrationResult = ConfigIntegration.IntegrationResult

export interface Interface {
  /** Returns location config documents and discovery sources from lowest to highest priority. */
  readonly entries: () => Effect.Effect<Entry[]>
  /** Compatibility roots consumed by internal compatibility plugins. */
  readonly compatibility?: () => Effect.Effect<{
    readonly claude: readonly AbsolutePath[]
    readonly agents: readonly AbsolutePath[]
  }>
  /**
   * Streams raw filesystem updates under config roots. Config owns root
   * topology and watch reconciliation; domain owners filter this feed for the
   * source files they parse and rebuild their own state.
   */
  readonly changes: () => Stream.Stream<Watcher.Update>
  /** Updates supported global config fields while preserving unrelated JSONC content. */
  readonly update?: (patch: Patch) => Effect.Effect<void, FSUtil.Error>
  /**
   * Replaces, or clears with `undefined`, the document an integration connection contributes. It loads right after
   * managed policies: its settings layer below remote, user, and project config, while its policies outrank theirs.
   * Changing it reloads config like any other source.
   */
  readonly integration?: (
    integrationID: ConfigIntegration.Document["integrationID"],
    document: ConfigIntegration.Document | undefined,
  ) => Effect.Effect<IntegrationResult>
}

export const Options = Schema.Struct({
  project: Schema.optional(Schema.Boolean),
  // false skips the system and global config dirs, ~/.claude, and ~/.agents;
  // wellknown, file, and content entries still load.
  global: Schema.optional(Schema.Boolean),
  system: Schema.optional(Schema.Union([Schema.Boolean, Schema.String])),
  // false skips ~/.claude and project .claude dirs.
  claude: Schema.optional(Schema.Boolean),
  file: Schema.optional(Schema.String),
  content: Schema.optional(Schema.String),
  debounce: Schema.optional(Schema.DurationFromString),
})
export type Options = typeof Options.Type

export class Service extends Context.Service<Service, Interface>()("@opencode/Config") {}

export interface TestInterface extends Interface {
  /** Replaces the entries returned by subsequent entries() calls. */
  readonly setEntries: (entries: Entry[]) => Effect.Effect<void>
  /** Emits one filesystem update to every changes() subscriber. */
  readonly emitChange: (update: Watcher.Update) => Effect.Effect<void>
}

export class Test extends Context.Service<Test, TestInterface>()("@opencode/Config/Test") {}

/** In-memory config for tests: static entries with replaceable state and a test-driven change feed. */
export const testLayer = (
  initial: Entry[] = [],
  compatibility: { readonly claude: readonly AbsolutePath[]; readonly agents: readonly AbsolutePath[] } = {
    claude: [],
    agents: [],
  },
) =>
  Layer.effectContext(
    Effect.gen(function* () {
      const entries = yield* Ref.make(initial)
      const integrations = yield* Ref.make(new Map<string, ConfigIntegration.Document>())
      const updates = yield* PubSub.unbounded<Watcher.Update>()
      const service = Test.of({
        entries: () =>
          Effect.all([Ref.get(integrations), Ref.get(entries)]).pipe(
            Effect.map(([documents, entries]) => [...documents.values(), ...entries]),
          ),
        compatibility: () => Effect.succeed(compatibility),
        changes: () => Stream.fromPubSub(updates),
        setEntries: (next) => Ref.set(entries, next),
        emitChange: (update) => PubSub.publish(updates, update).pipe(Effect.asVoid),
        integration: (integrationID, document) =>
          Ref.update(integrations, (current) => {
            // Like config, keeps the document it holds when handed a deep-equal one.
            if (isDeepStrictEqual(current.get(integrationID), document)) return current
            const next = new Map(current)
            next.delete(integrationID)
            return document ? next.set(integrationID, document) : next
          }).pipe(
            Effect.andThen(Ref.get(integrations)),
            Effect.map((documents): IntegrationResult => {
              const document = documents.get(integrationID)
              return document ? { _tag: "Applied", document } : { _tag: "Cleared" }
            }),
          ),
      })
      return Context.empty().pipe(Context.add(Service, service), Context.add(Test, service))
    }),
  )

export const layer = (options?: Options) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const fs = yield* FSUtil.Service
      const location = yield* Location.Service
      const watcher = yield* Watcher.Service
      const bus = yield* Bus.Service
      const credentials = yield* Credential.Service
      const globalService = yield* Global.Service
      const wellknown = yield* WellKnown.Service
      const processes = yield* AppProcess.Service
      const app = yield* App.Service
      const overrides = yield* FlagResolve.Overrides
      const integrations = new Map<string, ConfigIntegration.Document>()
      // Integrations set their documents from outside this layer, so their reloads run with its services.
      const context = yield* Effect.context<FSUtil.Service | Global.Service | Location.Service>()
      const reloadLock = Semaphore.makeUnsafe(1)
      const updateLock = Semaphore.makeUnsafe(1)
      let loggedDiagnostics = new Set<string>()
      const fingerprintFile = (filepath: string) =>
        fs.stat(filepath).pipe(
          Effect.map(
            (info) =>
              `${info.type}:${Option.getOrUndefined(info.ino) ?? ""}:${info.size}:${Option.getOrUndefined(info.mtime)?.getTime() ?? ""}`,
          ),
          Effect.orElseSucceed(() => "missing"),
        )

      const parseInfo = Effect.fn("Config.parseInfo")(function* (
        text: string,
        source: string,
        seenDiagnostics: Set<string>,
      ) {
        let allowed: boolean | undefined
        const shouldLog = () => {
          if (allowed !== undefined) return allowed
          const key = `${source}\0${Hash.fast(text)}`
          allowed = !loggedDiagnostics.has(key) && !seenDiagnostics.has(key)
          seenDiagnostics.add(key)
          return allowed
        }
        const errors: ParseError[] = []
        const input: unknown = parse(text, errors, { allowTrailingComma: true })
        if (errors.length) {
          if (shouldLog()) {
            yield* Effect.logWarning("configuration normalization diagnostic", {
              source,
              path: "$",
              kind: "invalid",
              action: "rejected malformed JSON or JSONC document",
            })
          }
          return
        }
        const result = ConfigNormalize.normalize(input)
        // Every reload repeats routine notes. Rejected configs and dropped malformed or removed settings need a warning.
        if (result.diagnostics.length && shouldLog()) {
          yield* Effect.forEach(result.diagnostics, (diagnostic) => {
            const warn = result.type === "rejected" || diagnostic.kind === "invalid" || diagnostic.kind === "removed"
            const log = warn ? Effect.logWarning : Effect.logDebug
            return log("configuration normalization diagnostic", {
              source,
              path: diagnostic.path[0] === "$" ? "$" : `$.${diagnostic.path.join(".")}`,
              kind: diagnostic.kind,
              action: diagnostic.message,
            })
          })
        }
        if (result.type === "rejected") return
        const info = Option.getOrUndefined(decodeInfo(result.encoded))
        if (info) return info
        if (shouldLog()) {
          yield* Effect.logWarning("configuration normalization diagnostic", {
            source,
            path: "$",
            kind: "invalid",
            action: "rejected canonical configuration after final validation",
          })
        }
      })

      const loadFile = Effect.fnUntraced(function* (
        filepath: string,
        references: Set<string>,
        fingerprints: Map<string, string>,
        seenDiagnostics: Set<string>,
      ) {
        // Capture stat before reading so edits racing the initial load are caught on watch readiness.
        const stamp = yield* fingerprintFile(filepath)
        fingerprints.set(path.resolve(filepath), stamp)
        if (stamp === "missing") return
        const text = yield* fs.readFileStringSafe(filepath)
        if (text === undefined) return
        references.add(filepath)
        const substituted = yield* ConfigVariable.substitute({ type: "path", path: filepath, text, references })
        const info = yield* parseInfo(substituted, filepath, seenDiagnostics)
        if (!info) return
        return new Document({ type: "document", path: AbsolutePath.make(filepath), info })
      })

      const loadWellknownEntry = Effect.fnUntraced(function* (
        entry: WellKnown.Entry,
        references: Set<string>,
        seenDiagnostics: Set<string>,
      ) {
        const auth = entry.manifest.auth
        const credential = (yield* credentials.list(entry.integrationID)).at(-1)
        const variables = auth && credential?.value.type === "key" ? { [auth.env]: credential.value.key } : undefined
        // Logging out drops the saved remote config, so the source supplies nothing until a fresh fetch succeeds.
        if (!variables) return yield* wellknown.clearCached(entry.origin).pipe(Effect.as([]))
        // A failed refresh keeps the last resolved config so remote providers and allowlists do not disappear.
        const configs = yield* wellknown
          .resolve(entry, variables)
          .pipe(
            Effect.catch((error) =>
              Effect.logWarning("failed to load wellknown config", { source: entry.origin, error }).pipe(
                Effect.andThen(wellknown.cached(entry.origin)),
              ),
            ),
          )
        return yield* Effect.forEach(
          configs,
          (config) =>
            ConfigVariable.substitute({
              type: "virtual",
              source: entry.origin,
              dir: entry.origin,
              text: JSON.stringify(config),
              env: variables,
              references,
            }).pipe(
              Effect.flatMap((text) => parseInfo(text, entry.origin, seenDiagnostics)),
              Effect.map((info) =>
                info
                  ? new ConfigIntegration.WellKnownDocument({
                      type: "document",
                      info,
                      integrationID: entry.integrationID,
                    })
                  : undefined,
              ),
            ),
          { concurrency: IO_CONCURRENCY },
        ).pipe(Effect.map((documents) => documents.filter((document) => document !== undefined)))
      })

      const loadWellknown = Effect.fn("Config.loadWellknown")(function* (
        references: Set<string>,
        seenDiagnostics: Set<string>,
      ) {
        const entries = yield* wellknown
          .entries()
          .pipe(
            Effect.catch((error) =>
              Effect.logWarning("failed to discover wellknown config", { error }).pipe(Effect.as([] as const)),
            ),
          )
        return yield* Effect.forEach(
          entries,
          (entry) =>
            loadWellknownEntry(entry, references, seenDiagnostics).pipe(
              Effect.map((documents) => ({ integrationID: entry.integrationID, documents })),
            ),
          { concurrency: IO_CONCURRENCY },
        )
      })

      // `integration.use` decides whether an integration may supply anything. Only managed policies can withhold the
      // documents an integration delivers, so a project file can never strip the Console document carrying org policy.
      // A withheld document keeps its policies, so denying an integration never lifts the restrictions it carries.
      const supplies = Effect.fnUntraced(function* (
        lockdown: ReturnType<typeof ManagedPolicy.statements>,
        integrationID: string,
        connection?: Connection.Info,
      ) {
        const stored =
          connection?.type === "credential" ? yield* credentials.get(Credential.ID.make(connection.id)) : undefined
        const resource = ManagedPolicy.integrationResource(
          integrationID,
          stored ? ManagedPolicy.account(stored.value) : undefined,
        )
        return ManagedPolicy.decision(lockdown, "integration.use", resource) !== "deny"
      })

      const loadPreferences = Effect.fn("Config.loadPreferences")(function* (
        plist: AbsolutePath,
        references: Set<string>,
        seenDiagnostics: Set<string>,
      ) {
        const result = yield* processes
          .run(ChildProcess.make("plutil", ["-convert", "json", "-o", "-", plist], { stdin: "ignore" }), {
            timeout: "10 seconds",
          })
          .pipe(Effect.flatMap(AppProcess.requireSuccess), Effect.option)
        if (Option.isNone(result)) {
          yield* Effect.logWarning("failed to convert managed preferences", { source: plist })
          return []
        }
        references.add(plist)
        const text = yield* ConfigVariable.substitute({
          type: "virtual",
          source: plist,
          dir: path.dirname(plist),
          text: ConfigDiscovery.stripPreferenceMetadata(result.value.stdout.toString()),
          references,
        })
        const info = yield* parseInfo(text, plist, seenDiagnostics)
        return info ? [new Document({ type: "document", path: plist, info })] : []
      })

      const loadDirectory = Effect.fnUntraced(function* (
        directory: AbsolutePath,
        references: Set<string>,
        fingerprints: Map<string, string>,
        seenDiagnostics: Set<string>,
      ) {
        return [
          ...(yield* Effect.forEach(
            ConfigDiscovery.names,
            (file) => loadFile(path.join(directory, file), references, fingerprints, seenDiagnostics),
            { concurrency: "unbounded" },
          ).pipe(Effect.map((configs) => configs.filter((config): config is Document => config !== undefined)))),
          new Directory({ type: "directory", path: directory }),
        ]
      })

      const load = Effect.fn("Config.load")(function* (sources: ConfigDiscovery.Sources) {
        const references = new Set<string>()
        const fingerprints = new Map<string, string>()
        const seenDiagnostics = new Set<string>()
        const directCandidates = sources.direct.filter((filepath) => {
          if (!sources.missing?.has(filepath)) return true
          fingerprints.set(path.resolve(filepath), "missing")
          return false
        })
        const roots = [
          ...(sources.system ? [{ path: sources.system.path, missing: !sources.system.present }] : []),
          ...sources.project.map((root) => ({ path: root.path, missing: !root.present })),
          ...[...sources.claude, ...sources.agents].map((dir) => ({
            path: dir,
            missing: sources.missing?.has(dir) ?? false,
          })),
        ]
        for (const root of roots) {
          if (root.missing) fingerprints.set(path.resolve(root.path), "missing")
        }
        const presentRoots = [...new Set(roots.filter((root) => !root.missing).map((root) => path.resolve(root.path)))]

        const loaded = yield* Effect.all(
          {
            direct: Effect.forEach(
              directCandidates,
              (filepath) => loadFile(filepath, references, fingerprints, seenDiagnostics),
              { concurrency: IO_CONCURRENCY },
            ).pipe(
              Effect.orDie,
              Effect.map((entries) => entries.filter((entry): entry is Document => entry !== undefined)),
            ),
            explicit: sources.explicit
              ? loadFile(sources.explicit, references, fingerprints, seenDiagnostics).pipe(
                  Effect.map((config) => (config ? [config] : [])),
                  Effect.orDie,
                )
              : Effect.succeed([] as Document[]),
            content:
              options?.content !== undefined
                ? ConfigVariable.substitute({
                    type: "virtual",
                    source: "OPENCODE_CONFIG_CONTENT",
                    dir: location.directory,
                    text: options.content,
                    references,
                  }).pipe(
                    Effect.flatMap((text) => parseInfo(text, "OPENCODE_CONFIG_CONTENT", seenDiagnostics)),
                    Effect.map((info) => (info ? [new Document({ type: "document", info })] : [])),
                    Effect.orDie,
                  )
                : Effect.succeed([] as Document[]),
            managedSystem: sources.system?.present
              ? loadDirectory(sources.system.path, references, fingerprints, seenDiagnostics).pipe(Effect.orDie)
              : Effect.succeed([] as Entry[]),
            managedPrefs: sources.preferences
              ? loadPreferences(sources.preferences, references, seenDiagnostics).pipe(Effect.orDie)
              : Effect.succeed([] as Document[]),
            globalSupplementary: sources.global
              ? loadDirectory(sources.global, references, fingerprints, seenDiagnostics).pipe(Effect.orDie)
              : Effect.succeed([] as Entry[]),
            projectSupplementary: Effect.forEach(
              sources.project.filter((root) => root.present),
              (root) => loadDirectory(root.path, references, fingerprints, seenDiagnostics),
              { concurrency: IO_CONCURRENCY },
            ).pipe(
              Effect.orDie,
              Effect.map((entries) => entries.flat()),
            ),
            wellknownEntries: loadWellknown(references, seenDiagnostics).pipe(Effect.orDie),
            rootStamps: Effect.forEach(
              presentRoots,
              (root) =>
                fingerprintFile(root).pipe(
                  Effect.tap((stamp) => Effect.sync(() => void fingerprints.set(root, stamp))),
                ),
              { concurrency: IO_CONCURRENCY, discard: true },
            ),
          },
          { concurrency: "unbounded" },
        )

        // Managed settings load last so they override everything, and MDM
        // preferences outrank the system directory as in V1. Policies evaluate
        // in reverse load order, so managed policies split off and load first
        // to keep final file-based authority.
        const managed = [...loaded.managedSystem, ...loaded.managedPrefs]
        const managedPolicies = managed
          .flatMap((entry) =>
            entry.type === "document" && entry.info.policies
              ? [
                  new Document({
                    type: "document",
                    path: entry.path,
                    info: new Info({ policies: entry.info.policies }),
                  }),
                ]
              : [],
          )
          .toReversed()
        const managedSettings = managed.map((entry) =>
          entry.type === "document"
            ? new Document({ ...entry, info: new Info({ ...entry.info, policies: undefined }) })
            : entry,
        )
        // Integration documents load right after managed policies: every remote, user, and project layer overrides
        // their settings, and since policies evaluate earliest-loaded first, only managed policies outrank theirs.
        // Global entries sit below explicit and direct files; project directories rank above them.
        const lockdown = ManagedPolicy.statements(managedPolicies)
        const evaluated = yield* Effect.all(
          {
            integrated: Effect.forEach(
              integrations.values(),
              (document) =>
                supplies(lockdown, document.integrationID, document.connection).pipe(
                  Effect.map((allowed) => ConfigIntegration.result(document, allowed)),
                ),
              { concurrency: IO_CONCURRENCY },
            ),
            wellknownDocuments: Effect.forEach(
              loaded.wellknownEntries,
              (entry) =>
                supplies(lockdown, entry.integrationID).pipe(
                  Effect.map((allowed) =>
                    allowed
                      ? entry.documents
                      : entry.documents.map(
                          (document) =>
                            new ConfigIntegration.WellKnownDocument({
                              ...document,
                              info: new Info({ policies: document.info.policies }),
                            }),
                        ),
                  ),
                ),
              { concurrency: IO_CONCURRENCY },
            ),
          },
          { concurrency: "unbounded" },
        )
        const below = [
          ...managedPolicies,
          ...evaluated.integrated.map((result) => result.document),
          ...evaluated.wellknownDocuments.flat(),
          ...loaded.globalSupplementary,
          ...loaded.explicit,
          ...loaded.direct,
          ...loaded.projectSupplementary,
        ]
        const above = [...loaded.content, ...managedSettings]
        // Config can't read the Flag service, which reads Config, so it resolves project_overlay from everything but
        // the overlay itself.
        const overlay = FlagResolve.resolve({ entries: [...below, ...above], channel: app.channel, overrides })
          .project_overlay.enabled
          ? yield* ConfigDiscovery.overlay(options)
          : undefined
        const effective = overlay ? { ...sources, project: [...sources.project, overlay] } : sources
        const overlayEntries = overlay?.present
          ? yield* loadDirectory(overlay.path, references, fingerprints, seenDiagnostics).pipe(Effect.orDie)
          : []
        if (overlay) {
          fingerprints.set(
            path.resolve(overlay.path),
            overlay.present ? yield* fingerprintFile(overlay.path) : "missing",
          )
        }
        const extraReferences = [...references].filter((ref) => !fingerprints.has(path.resolve(ref)))
        if (extraReferences.length) {
          yield* Effect.forEach(
            extraReferences,
            (ref) =>
              fingerprintFile(ref).pipe(
                Effect.tap((stamp) => Effect.sync(() => void fingerprints.set(path.resolve(ref), stamp))),
              ),
            { concurrency: IO_CONCURRENCY, discard: true },
          )
        }
        loggedDiagnostics = seenDiagnostics
        return {
          integrationResults: new Map(evaluated.integrated.map((result) => [result.document.integrationID, result])),
          configs: [...below, ...overlayEntries, ...above],
          sources: effective,
          fingerprints,
          references: [...references],
          isInput: yield* ConfigWatch.inputs(effective, references),
        }
      })

      const initial = yield* ConfigDiscovery.discover(options)
      let { configs, isInput, sources, integrationResults, fingerprints, references: loadedReferences } =
        yield* load(initial)
      const updates = yield* PubSub.sliding<Watcher.Update>(UPDATES_CAPACITY)
      const reloads = yield* PubSub.sliding<void>(1)
      // Readiness rescans recover writes made before a watch attached without double-loading unchanged boots.
      const requestReload = PubSub.publish(reloads, undefined).pipe(Effect.asVoid)
      const targetChanged = Effect.fnUntraced(function* (target: Watcher.WatchInput) {
        if (target.type === "entries") {
          const listing = yield* fs.readDirectory(target.path).pipe(
            Effect.map((list) => new Set(list.map((entry) => entry.toLowerCase()))),
            Effect.orElseSucceed(() => undefined),
          )
          const checks = yield* Effect.forEach(
            target.names,
            (name) => {
              const candidate = path.resolve(target.path, name)
              const previous = fingerprints.get(candidate)
              if (previous === undefined) return Effect.succeed(true)
              if (listing && !listing.has(name.toLowerCase())) return Effect.succeed(previous !== "missing")
              return fingerprintFile(candidate).pipe(Effect.map((current) => current !== previous))
            },
            { concurrency: IO_CONCURRENCY },
          )
          return checks.some(Boolean)
        }
        if (target.type === "directory") {
          const candidates = new Set<string>([
            ...ConfigDiscovery.names.map((name) => path.resolve(target.path, name)),
            ...loadedReferences.filter((ref) => FSUtil.contains(target.path, ref)).map((ref) => path.resolve(ref)),
            ...[...fingerprints.keys()].filter((candidate) => FSUtil.contains(target.path, candidate)),
          ])
          if (sources.explicit && FSUtil.contains(target.path, sources.explicit)) {
            candidates.add(path.resolve(sources.explicit))
          }
          const checks = yield* Effect.forEach(
            candidates,
            (candidate) => {
              const previous = fingerprints.get(candidate)
              if (previous === undefined) return Effect.succeed(true)
              return fingerprintFile(candidate).pipe(Effect.map((current) => current !== previous))
            },
            { concurrency: IO_CONCURRENCY },
          )
          return checks.some(Boolean)
        }
        return true
      })
      const watched = yield* FiberMap.make<string>()
      const reconcile = Effect.fn("Config.reconcileWatches")(function* (sources: ConfigDiscovery.Sources) {
        const plan = ConfigWatch.plan(sources)
        for (const key of Array.from(watched, ([key]) => key)) {
          if (!plan.has(key)) yield* FiberMap.remove(watched, key)
        }
        for (const [key, target] of plan) {
          let real = target.path
          const ready = Effect.gen(function* () {
            real = yield* fs.resolve(target.path)
            if (yield* targetChanged(target)) yield* requestReload
          })
          yield* watcher.subscribe(target, ready).pipe(
            Effect.flatMap(
              Stream.runForEach((update) =>
                Effect.gen(function* () {
                  yield* PubSub.publish(updates, update)
                  if (isInput(update.path)) return yield* requestReload
                  // Native watches can report the canonical path even after the root was deleted.
                  if (real === target.path || !FSUtil.contains(real, update.path)) return
                  if (isInput(path.join(target.path, path.relative(real, update.path)))) yield* requestReload
                }),
              ),
            ),
            FiberMap.run(watched, key, { onlyIfMissing: true, startImmediately: true }),
          )
        }
      })

      const reloadUnlocked = Effect.fn("Config.reload")(function* () {
        const next = yield* load(yield* ConfigDiscovery.discover(options))
        isInput = next.isInput
        fingerprints = next.fingerprints
        loadedReferences = next.references
        integrationResults = next.integrationResults
        yield* reconcile(next.sources)
        const compatibilityChanged =
          !isDeepStrictEqual(sources.claude, next.sources.claude) ||
          !isDeepStrictEqual(sources.agents, next.sources.agents)
        if (isDeepStrictEqual(configs, next.configs) && !compatibilityChanged) return
        sources = next.sources
        configs = next.configs
        yield* bus.publish(Event.Updated, {})
      })

      const reload = () => reloadLock.withPermit(reloadUnlocked())

      // Subscribe eagerly so synchronous watch readiness isn't dropped.
      const pendingReloads = yield* PubSub.subscribe(reloads)
      yield* Stream.fromSubscription(pendingReloads).pipe(
        Stream.debounce(options?.debounce ?? "100 millis"),
        Stream.runForEach(() =>
          reload().pipe(Effect.catchCause((cause) => Effect.logError("failed to reload config", { cause }))),
        ),
        Effect.forkScoped({ startImmediately: true }),
      )
      yield* bus.subscribe(Credential.Event.Switched).pipe(
        Stream.filterEffect((event) =>
          wellknown.entries().pipe(
            Effect.map((entries) => entries.some((entry) => entry.integrationID === event.data.integrationID)),
            Effect.orElseSucceed(() => false),
          ),
        ),
        Stream.runForEach(() =>
          reload().pipe(Effect.catchCause((cause) => Effect.logError("failed to reload wellknown config", { cause }))),
        ),
        Effect.forkScoped({ startImmediately: true }),
      )
      const wellknownPolling = yield* FiberHandle.make<void, never>()
      const wellknownLoop = Effect.gen(function* () {
        while (wellknown.snapshot().length > 0) {
          yield* Effect.sleep("10 minutes")
          if (!wellknown.snapshot().length) return
          yield* Effect.gen(function* () {
            const changed = yield* wellknown
              .refresh()
              .pipe(
                Effect.catch((error) =>
                  Effect.logWarning("failed to refresh wellknown manifests", { error }).pipe(Effect.as(false)),
                ),
              )
            if (!changed) yield* reload()
          }).pipe(Effect.catchCause((cause) => Effect.logWarning("failed to refresh wellknown config", { cause })))
        }
      })
      const syncWellknownPoll = Effect.suspend(() =>
        wellknown.snapshot().length > 0
          ? FiberHandle.run(wellknownPolling, wellknownLoop, { onlyIfMissing: true })
          : FiberHandle.clear(wellknownPolling),
      )
      yield* bus.subscribe(WellKnown.Event.Updated).pipe(
        Stream.runForEach(() =>
          reload().pipe(
            Effect.catchCause((cause) => Effect.logError("failed to reload wellknown sources", { cause })),
            Effect.andThen(syncWellknownPoll),
          ),
        ),
        Effect.forkScoped({ startImmediately: true }),
      )
      yield* syncWellknownPoll
      yield* reloadLock.withPermit(reconcile(sources))

      const update = Effect.fn("Config.update")(
        function* (patch: Patch) {
          const directory = initial.global ?? AbsolutePath.make(globalService.config)
          const candidates = ConfigDiscovery.names.map((name) => path.join(directory, name))
          const filepath =
            (yield* Effect.filter(candidates, fs.isFile, { concurrency: "unbounded" })).at(-1) ??
            path.join(directory, "opencode.jsonc")
          const text = (yield* fs.readFileStringSafe(filepath)) ?? "{}\n"
          const updated = yield* Effect.try({
            try: () => applyPatch(text, patch),
            catch: (cause) => new FSUtil.FileSystemError({ method: "config.update", cause }),
          })
          yield* fs.writeWithDirs(filepath, updated.endsWith("\n") ? updated : `${updated}\n`)
          yield* reload().pipe(
            Effect.provide(context),
            Effect.catchCause((cause) => Effect.logError("failed to reload config", { cause })),
          )
        },
        (effect) => updateLock.withPermit(effect),
      )

      return Service.of({
        entries: Effect.fnUntraced(function* () {
          return configs
        }),
        compatibility: () =>
          Effect.all(
            {
              claude: Effect.filter(sources.claude, fs.isDir, { concurrency: IO_CONCURRENCY }),
              agents: Effect.filter(sources.agents, fs.isDir, { concurrency: IO_CONCURRENCY }),
            },
            { concurrency: "unbounded" },
          ),
        changes: () => Stream.fromPubSub(updates),
        update,
        integration: Effect.fn("Config.integration")(
          function* (integrationID, document) {
            if (!isDeepStrictEqual(integrations.get(integrationID), document)) {
              const previous = integrations.get(integrationID)
              integrations.delete(integrationID)
              if (document) integrations.set(integrationID, document)
              const failed = yield* reloadUnlocked().pipe(
                Effect.provide(context),
                Effect.as(false),
                Effect.catchCause((cause) =>
                  Effect.logError("failed to reload integration config", { integrationID, cause }).pipe(
                    Effect.as(true),
                  ),
                ),
              )
              if (failed) {
                integrations.delete(integrationID)
                if (previous) integrations.set(integrationID, previous)
                // Fail closed with a stripped policies-only document so a failed reload never registers denied providers.
                return document ? ConfigIntegration.result(document, false) : { _tag: "Cleared" as const }
              }
            }
            return integrationResults.get(integrationID) ?? { _tag: "Cleared" as const }
          },
          (effect) => reloadLock.withPermit(effect),
        ),
      })
    }),
  )

export function configured(options?: Options) {
  return makeLocationNode({
    service: Service,
    layer: layer(options),
    deps: [
      Watcher.node,
      Bus.node,
      FSUtil.node,
      Global.node,
      Location.node,
      Credential.node,
      WellKnown.node,
      AppProcess.node,
      App.node,
    ],
  })
}

export const node = configured()

function applyPatch(text: string, patch: Patch) {
  const withShell = patch.shell !== undefined ? editConfigJson(text, ["shell"], patch.shell ?? undefined) : text
  if (patch.agents?.title?.model === undefined) return withShell
  return applyTitleModelPatch(withShell, patch.agents.title.model)
}

function applyTitleModelPatch(text: string, model: string | null) {
  if (model !== null) return editConfigJson(text, ["agents", "title", "model"], model)
  const parsed: unknown = parse(text, [], { allowTrailingComma: true })
  if (!isRecord(parsed)) return text
  const nativeTitle = isRecord(parsed.agents) && isRecord(parsed.agents.title) ? parsed.agents.title : undefined
  const withoutModel =
    nativeTitle && "model" in nativeTitle ? editConfigJson(text, ["agents", "title", "model"], undefined) : text
  // Keep an explicit empty native `agents.title` when legacy V1 keys exist so ConfigNormalize clears
  // the title model without deleting `small_model` or `agent.title.model` for V1 installs.
  if (hasLegacyTitleModel(parsed))
    return nativeTitle ? withoutModel : editConfigJson(withoutModel, ["agents", "title"], {})
  return nativeTitle ? pruneEmptyObjectPath(withoutModel, ["agents", "title"]) : withoutModel
}

function hasLegacyTitleModel(parsed: Record<string, unknown>) {
  if (typeof parsed.small_model === "string") return true
  return isRecord(parsed.agent) && isRecord(parsed.agent.title) && parsed.agent.title.model !== undefined
}

function pruneEmptyObjectPath(text: string, [rootKey, childKey]: readonly [string, string]) {
  const parsed: unknown = parse(text, [], { allowTrailingComma: true })
  if (!isRecord(parsed)) return text
  const root = parsed[rootKey]
  if (!isRecord(root)) return text
  const child = root[childKey]
  const emptyChild = isRecord(child) && Object.keys(child).length === 0
  const withoutChild = emptyChild ? editConfigJson(text, [rootKey, childKey], undefined) : text
  const remaining = Object.keys(root).filter((key) => key !== childKey || !emptyChild)
  return remaining.length === 0 ? editConfigJson(withoutChild, [rootKey], undefined) : withoutChild
}

function editConfigJson(text: string, jsonPath: string[], value: unknown) {
  return applyEdits(text, modify(text, jsonPath, value, { formattingOptions: { tabSize: 2, insertSpaces: true } }))
}
