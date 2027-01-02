export * as ConfigInstructionPlugin from "./instruction.js"

import { define } from "@opencode/plugin/effect/plugin"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { comparablePathKey, containsDirectory } from "@opencode/util/path"
import path from "path"
import { Effect, FiberMap, PlatformError, PubSub, Result, Semaphore, Stream } from "effect"
import { HttpClient, HttpClientRequest } from "effect/http"
import { Config } from "../../config.js"
import { Environment } from "../../environment/index.js"
import { Watcher } from "../../filesystem/watcher.js"
import { InstructionDiscovery } from "../../instruction-discovery.js"
import { Instructions } from "../../instructions/index.js"
import { Location } from "../../location.js"
import { SessionInstructions } from "../../session/instructions.js"

const decoder = new TextDecoder()

type Loaded =
  | { readonly type: "available"; readonly files: InstructionDiscovery.File[] }
  | { readonly type: "unavailable" }

export const Plugin = define({
  id: "opencode.config.instruction",
  effect: Effect.fn(function* (ctx) {
    const discovery = yield* InstructionDiscovery.Service
    // Activate even when both discovery scopes are disabled: configured `instructions`
    // entries are explicit requests, not discovery.
    yield* Effect.gen(function* () {
      const config = yield* Config.Service
      const environment = yield* Environment.Service
      const fs = yield* FSUtil.Service
      const global = yield* Global.Service
      const http = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
      const location = yield* Location.Service
      const watcher = yield* Watcher.Service
      const changes = yield* PubSub.sliding<string>(1)
      const watches = yield* FiberMap.make<string>()
      const globalWatches = yield* FiberMap.make<string>()
      const lock = Semaphore.makeUnsafe(1)
      const rules = environment.path
      const start = environment.local ? yield* fs.resolve(location.directory) : location.directory
      const root = environment.local ? yield* fs.resolve(location.project.directory) : location.project.directory
      const home = environment.available ? yield* fs.resolve(global.home) : undefined
      // Non-local locations (remote workspaces, bare workerd) skip the eager project walk and host
      // watchers here; SessionCwdInstructions loads remote workspace instructions lazily per step.
      const project = environment.local && discovery.project && containsDirectory(root, start)
      const stop = home !== undefined && containsDirectory(home, start) ? home : root
      const names = InstructionDiscovery.filenames(discovery)
      const resolveGlobalEntry = (directory: string, name: string) =>
        fs.resolve(directory).pipe(
          Effect.flatMap((resolvedDir) => {
            const entry = path.join(resolvedDir, name)
            return fs.resolve(entry).pipe(Effect.map((target) => ({ entry, target })))
          }),
        )
      // ~/.claude/CLAUDE.md stands in for the global AGENTS.md when it is missing.
      const rawGlobalEntries =
        home !== undefined
          ? yield* Effect.forEach(
              [
                ...global.configDirs.toReversed().map((directory) => [directory, "AGENTS.md"] as const),
                ...(discovery.claude ? [[path.join(home, ".claude"), "CLAUDE.md"] as const] : []),
              ],
              ([directory, name]) => resolveGlobalEntry(directory, name),
            )
          : []
      const globalFileKeys = rawGlobalEntries.map((item) => comparablePathKey(item.target))
      const globalFiles = rawGlobalEntries
        .filter((_, index) => globalFileKeys.indexOf(globalFileKeys[index]) === index)
        .map((item) => item.target)
      const globalFileKeySet = new Set([
        ...globalFileKeys,
        ...rawGlobalEntries.map((item) => comparablePathKey(item.entry)),
      ])
      const loaded: { current: Loaded } = { current: { type: "available", files: [] } }
      const configured: { sources: string[]; remote: Map<string, InstructionDiscovery.File> } = {
        sources: [],
        remote: new Map(),
      }

      const publish = (update: Watcher.Update) => PubSub.publish(changes, update.path).pipe(Effect.asVoid)
      const projectCandidates =
        environment.local && project
          ? SessionInstructions.ancestors(start, stop, rules).flatMap((directory) =>
              names.map((name) => rules.join(directory, name)),
            )
          : []
      const excludedProjectFiles = discovery.global
        ? undefined
        : new Set(projectCandidates.filter((file) => globalFileKeySet.has(comparablePathKey(file))))
      // The ancestor walk can reach the global file when the location sits
      // beneath the global config dir; global: false excludes it there too.
      const candidates = environment.local
        ? [
            ...(discovery.global ? globalFiles : []),
            ...projectCandidates.filter((file) => !excludedProjectFiles?.has(file)),
          ]
        : []
      const candidateGroups = Array.from(
        Map.groupBy(candidates, (file) => comparablePathKey(path.dirname(file))),
        ([key, files]) => ({
          key,
          input: {
            path: path.dirname(files[0]),
            type: "entries" as const,
            names: [...new Set(files.map((file) => path.basename(file)))].toSorted(),
          },
        }),
      )
      const globalDirKeys = new Set(
        discovery.global ? globalFiles.map((file) => comparablePathKey(path.dirname(file))) : [],
      )
      const globalGroups = candidateGroups.filter((group) => globalDirKeys.has(group.key))
      const projectGroups = candidateGroups.filter((group) => !globalDirKeys.has(group.key))
      const syncGlobalWatches = () =>
        Effect.forEach(
          globalGroups,
          (group) =>
            Effect.suspend(() => watcher.subscribe(group.input)).pipe(
              Effect.flatMap(Stream.runForEach(publish)),
              FiberMap.run(globalWatches, group.key, { onlyIfMissing: true, startImmediately: true }),
            ),
          { discard: true },
        )
      yield* syncGlobalWatches()
      for (const group of projectGroups) {
        const updates = yield* watcher.subscribe(group.input)
        yield* updates.pipe(Stream.runForEach(publish), Effect.forkScoped({ startImmediately: true }))
      }

      // Host-local global and configured files live on this server, never inside a remote workspace sandbox.
      const readHost = (filepath: string) =>
        environment.local ? SessionInstructions.readFile(environment, filepath) : readHostFile(fs, filepath)

      const globalSource = Effect.fn("ConfigInstructionPlugin.globalSource")(function* () {
        if (!discovery.global || globalFiles.length === 0) return []
        const outcomes = yield* Effect.forEach(globalFiles, readHost, { concurrency: "unbounded" })
        const found = outcomes.find((outcome) => outcome !== undefined)
        return found instanceof InstructionDiscovery.File ? [found] : found === undefined ? [] : found
      })

      const projectSource = Effect.fn("ConfigInstructionPlugin.projectSource")(function* () {
        if (!project) return []
        const discovered = yield* SessionInstructions.discoverUp({
          environment,
          start,
          stop,
          names,
          exclude: excludedProjectFiles,
        })
        return discovered.unavailable ? Instructions.unavailable : discovered.files
      })

      // Relative patterns search upward from the location to the project root. Without
      // project discovery they resolve against the global config directory instead.
      const match = Effect.fn("ConfigInstructionPlugin.match")(function* (source: string) {
        const expanded = FSUtil.expandHome(source, global.home)
        const options = { absolute: true, include: "file", dot: true } as const
        if (path.isAbsolute(expanded)) {
          // Keep literal directories working as before. When no literal parent exists, treat
          // the whole source as a glob (`~/notes/**/*.md`) with `/` separators.
          const directory = path.dirname(expanded)
          const hasLiteralParent = yield* fs.isDir(directory)
          return yield* fs
            .scan(hasLiteralParent ? path.basename(expanded) : expanded.replaceAll(path.sep, "/"), {
              ...options,
              ...(hasLiteralParent ? { cwd: directory } : {}),
            })
            .pipe(
              Effect.map((items) => items.toSorted()),
              Effect.orElseSucceed(() => [] as string[]),
            )
        }
        if (project) return yield* fs.globUp(expanded, start, root).pipe(Effect.map((items) => items.toSorted()))
        if (!discovery.global) return []
        const matches = yield* Effect.forEach(global.configDirs, (cwd) =>
          fs.scan(expanded, { ...options, cwd }).pipe(
            Effect.map((items) => items.toSorted()),
            Effect.orElseSucceed(() => [] as string[]),
          ),
        )
        return matches.flat()
      })

      const configuredSource = Effect.fn("ConfigInstructionPlugin.configuredSource")(function* () {
        const files: InstructionDiscovery.File[] = []
        const watched = new Set<string>()
        let unavailable = false
        for (const source of configured.sources) {
          if (isUrl(source)) {
            const file = configured.remote.get(source)
            if (file) files.push(file)
            continue
          }
          if (!environment.available) continue
          for (const item of yield* match(source)) {
            const resolved = yield* fs.resolve(item)
            if (watched.has(resolved)) continue
            watched.add(resolved)
            const found = yield* readHost(resolved)
            if (found === Instructions.unavailable) {
              unavailable = true
              continue
            }
            if (found instanceof InstructionDiscovery.File) files.push(found)
          }
        }
        if (!environment.local) return unavailable ? Instructions.unavailable : files
        for (const entry of Array.from(watches)) if (!watched.has(entry[0])) yield* FiberMap.remove(watches, entry[0])
        for (const file of watched) {
          const updates = yield* watcher.subscribe({ path: file, type: "file" })
          yield* FiberMap.run(watches, file, updates.pipe(Stream.runForEach(publish)), {
            onlyIfMissing: true,
            startImmediately: true,
          })
        }
        return unavailable ? Instructions.unavailable : files
      })

      // Remote instructions are fetched only when config loads, not on every file rescan.
      // A failed fetch keeps the last good copy or skips the URL, so an unreachable URL
      // never makes the whole instruction set unavailable.
      const reconfigure = Effect.fn("ConfigInstructionPlugin.reconfigure")(
        function* () {
          const entries = yield* config.entries()
          const sources = Array.from(
            new Set(entries.flatMap((entry) => (entry.type === "document" ? (entry.info.instructions ?? []) : []))),
          )
          const fetched = yield* Effect.forEach(
            sources.filter(isUrl),
            (url) =>
              HttpClientRequest.get(url).pipe(
                http.execute,
                Effect.flatMap((response) => response.text),
                Effect.timeout("5 seconds"),
                Effect.map((content) => new InstructionDiscovery.File({ path: url, content })),
                Effect.catchCause((cause) =>
                  Effect.logWarning("failed to fetch instruction url", { url, cause }).pipe(
                    Effect.as(configured.remote.get(url)),
                  ),
                ),
              ),
            { concurrency: 4 },
          )
          configured.sources = sources
          configured.remote = new Map(
            fetched.filter((file) => file !== undefined).map((file) => [file.path, file] as const),
          )
        },
        (effect) => lock.withPermit(effect),
      )

      const isolate = <A, E, R>(source: string, effect: Effect.Effect<A, E, R>) =>
        effect.pipe(
          Effect.catchCause((cause) =>
            Effect.logWarning("failed to load instruction source", { source, cause }).pipe(
              Effect.as(Instructions.unavailable),
            ),
          ),
        )

      const dedupeFiles = Effect.fnUntraced(function* (files: readonly InstructionDiscovery.File[]) {
        const keys = yield* Effect.forEach(
          files,
          (item) =>
            isUrl(item.path)
              ? Effect.succeed(item.path)
              : environment.local
                ? fs.resolve(item.path).pipe(Effect.map(comparablePathKey))
                : Effect.succeed(comparablePathKey(item.path)),
          { concurrency: "unbounded" },
        )
        const seen = new Set<string>()
        return files.filter((_, index) => {
          const key = keys[index]
          if (seen.has(key)) return false
          seen.add(key)
          return true
        })
      })

      const refresh = Effect.fn("ConfigInstructionPlugin.refresh")(
        function* (file?: string) {
          const sources = yield* Effect.all({
            global: isolate("global", globalSource()),
            project: isolate("project", projectSource()),
            configured: isolate("configured", configuredSource()),
          })
          const files =
            Array.isArray(sources.global) && Array.isArray(sources.project) && Array.isArray(sources.configured)
              ? yield* isolate("dedupe", dedupeFiles([...sources.global, ...sources.project, ...sources.configured]))
              : Instructions.unavailable
          loaded.current = Array.isArray(files) ? { type: "available", files } : { type: "unavailable" }
          if (!file) return
          yield* Effect.logDebug("instructions rescanned", {
            file,
            instructions:
              loaded.current.type === "available" ? loaded.current.files.map((item) => item.path) : "unavailable",
          })
        },
        (effect, _file?: string) => lock.withPermit(effect),
      )

      // Editor saves arrive as bursts of watcher events; settle before rescanning once. Subscribe
      // before debouncing so no update slips through while the debounce starts its pull.
      const updates = yield* PubSub.subscribe(changes)
      yield* Stream.fromSubscription(updates).pipe(
        Stream.debounce("100 millis"),
        Stream.runForEach((file) => refresh(file).pipe(Effect.andThen(discovery.reload()))),
        Effect.forkScoped({ startImmediately: true }),
      )
      // Subscribe before the first config read so an update in between still triggers a reload.
      yield* ctx.event.subscribe({ types: ["config.updated"] }).pipe(
        Stream.runForEach(() =>
          syncGlobalWatches().pipe(
            Effect.andThen(reconfigure()),
            Effect.andThen(refresh()),
            Effect.andThen(discovery.reload()),
          ),
        ),
        Effect.forkScoped({ startImmediately: true }),
      )
      yield* reconfigure()
      yield* refresh()
      yield* discovery.transform((editor) => {
        if (loaded.current.type === "unavailable") {
          editor.unavailable()
          return
        }
        for (const file of loaded.current.files) editor.add(file)
      })
    }).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("failed to activate instruction source", { cause }).pipe(
          Effect.andThen(discovery.transform((editor) => editor.unavailable())),
          Effect.asVoid,
        ),
      ),
    )
  }),
})

const readHostFile = Effect.fn("ConfigInstructionPlugin.readHostFile")(function* (
  fs: FSUtil.Interface,
  filepath: string,
) {
  const info = yield* Effect.result(fs.stat(filepath))
  if (Result.isFailure(info)) return isMissingOrDenied(info.failure) ? undefined : Instructions.unavailable
  if (info.success.type !== "File" || info.success.size > BigInt(SessionInstructions.MAX_BYTES)) return undefined
  const bytes = yield* Effect.result(
    Stream.mkUint8Array(fs.stream(filepath, { bytesToRead: SessionInstructions.MAX_BYTES + 1 })),
  )
  if (Result.isFailure(bytes)) return isMissingOrDenied(bytes.failure) ? undefined : Instructions.unavailable
  if (bytes.success.byteLength > SessionInstructions.MAX_BYTES) return undefined
  return new InstructionDiscovery.File({ path: filepath, content: decoder.decode(bytes.success) })
})

function isMissingOrDenied(error: PlatformError.PlatformError) {
  if (error.reason._tag === "NotFound" || FSUtil.isAccessDenied(error)) return true
  const cause = error.reason.cause
  return (
    cause !== null &&
    typeof cause === "object" &&
    "code" in cause &&
    (cause.code === "ENOTDIR" || cause.code === "EISDIR")
  )
}

function isUrl(source: string) {
  return URL.canParse(source) && /^https?:$/.test(new URL(source).protocol)
}
