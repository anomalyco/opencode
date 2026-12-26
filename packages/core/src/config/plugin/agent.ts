export * as ConfigAgentPlugin from "./agent.js"

import { define } from "@opencode/plugin/effect/plugin"
import { Document, Info, type Entry } from "@opencode/schema/config"
import { ConfigAgent } from "@opencode/schema/config/agent"
import path from "path"
import { lstat, readlink } from "node:fs/promises"
import { Deferred, Effect, Fiber, FiberMap, PubSub, Result, SchemaIssue, SchemaParser, Semaphore, Stream } from "effect"
import { Agent } from "../../agent.js"
import { Config } from "../../config.js"
import { ConfigMarkdown } from "../markdown.js"
import { ConfigVariable } from "../variable.js"
import { ConfigEntryObserver } from "./entry-observer.js"
import { Watcher } from "../../filesystem/watcher.js"
import { FSUtil } from "@opencode/util/fs-util"
import { ConfigAgentV1 } from "../../v1/config/agent.js"
import { ConfigMigrateV1 } from "../../v1/config/migrate.js"
import { Global } from "@opencode/util/global"
import { Permission } from "../../permission.js"
import type { FileAccess } from "../../file-access.js"
import type { ReadTool } from "../../tool/plugin/read.js"
import type { EditTool } from "../../tool/plugin/edit.js"
import { AbsolutePath } from "../../schema.js"

const agentSources = ConfigMarkdown.sources("agent")
const modeSources = ConfigMarkdown.sources("mode", "*.md")
const legacySources = [
  { pattern: agentSources.pattern, primary: false },
  { pattern: modeSources.pattern, primary: true },
] as const
const sourceDirectories = [...agentSources.directories, ...modeSources.directories]
const decodeAgent = SchemaParser.decodeUnknownResult(ConfigAgent.Info)
const decodeLegacyAgent = SchemaParser.decodeUnknownResult(ConfigAgentV1.Info)
const formatIssue = SchemaIssue.makeFormatterDefault()
type PathAction = FileAccess.ExternalDirectoryAuthorization["action"] | typeof ReadTool.name | typeof EditTool.name
const agentKeys = new Set(["name", "variant", ...Object.keys(ConfigAgent.Info.fields)])
// Fields only V2 understands. A file that uses any of them is read as V2, whatever else it contains.
const nativeKeys = ["permissions", "request", "system"]

export const Plugin = define({
  id: "opencode.config.agent",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const fs = yield* FSUtil.Service
    const global = yield* Global.Service
    const promptWatches = yield* promptReferenceWatches()
    const loadLock = Semaphore.makeUnsafe(1)
    const loadEntry = Effect.fnUntraced(function* (
      entry: Entry,
      beforeRead: (reference: string) => Effect.Effect<void>,
    ) {
      if (entry.type === "document") return [entry]
      if (entry.type !== "directory") return []
      const files = yield* discover(fs, entry.path)
      return yield* Effect.forEach(files, (file) =>
        fs.readFileStringSafe(file.filepath).pipe(
          Effect.flatMap((content) =>
            content
              ? decode(file, content, beforeRead).pipe(Effect.provideService(FSUtil.Service, fs))
              : Effect.succeed(undefined),
          ),
          Effect.orElseSucceed(() => undefined),
        ),
      ).pipe(Effect.map((documents) => documents.filter((document): document is Document => document !== undefined)))
    })
    const load = Effect.fn("ConfigAgentPlugin.load")(
      function* () {
        const entries = yield* config.entries()
        const tracking = promptWatches.begin(entries)
        return yield* Effect.forEach(entries, (entry) => loadEntry(entry, tracking.beforeRead)).pipe(
          Effect.map((documents) => documents.flat()),
          Effect.ensuring(tracking.finish()),
        )
      },
      (effect) => loadLock.withPermit(effect),
    )
    const loaded = yield* ConfigEntryObserver.observeSources({
      config,
      event: ctx.event,
      directories: sourceDirectories,
      additionalChanges: promptWatches.changes(),
      load,
      reload: ctx.agent.reload(),
    })
    yield* ctx.agent.transform((editor) => {
      const permissions = expandPermissions(
        loaded.documents.flatMap((document) => document.info.permissions ?? []),
        global.home,
      )
      const configuredDefault = Config.latest(loaded.documents, "default_agent")
      if (configuredDefault !== undefined) editor.default(Agent.ID.make(configuredDefault))
      for (const current of editor.list()) {
        editor.update(current.id, (agent) => agent.permissions.push(...permissions))
      }

      const disabled = new Map<Agent.ID, boolean>()
      for (const document of loaded.documents) {
        for (const [id, item] of Object.entries(document.info.agents ?? {})) {
          const agentID = Agent.ID.make(id)
          if (item.disabled !== undefined) disabled.set(agentID, item.disabled)

          const exists = editor.get(agentID) !== undefined
          editor.update(agentID, (agent) => {
            if (!exists) agent.permissions.push(...permissions)
            if (item.model !== undefined)
              agent.model = {
                id: item.model.model,
                providerID: item.model.providerID,
                ...(item.model.variant === undefined ? {} : { variant: item.model.variant }),
              }
            if (item.request !== undefined) {
              Object.assign(agent.request.headers, item.request.headers ?? {})
              Object.assign(agent.request.body, item.request.body ?? {})
            }
            if (item.system !== undefined) agent.system = item.system
            if (item.description !== undefined) agent.description = item.description
            if (item.mode !== undefined) agent.mode = item.mode
            if (item.hidden !== undefined) agent.hidden = item.hidden
            if (item.color !== undefined) agent.color = item.color
            if (item.steps !== undefined) agent.steps = item.steps
            if (item.permissions !== undefined) {
              agent.permissions.push(...expandPermissions(item.permissions, global.home))
            }
          })
        }
      }
      // Definitions still merge while disabled so a later layer can re-enable them without losing their fields.
      for (const [agentID, isDisabled] of disabled) {
        if (isDisabled) editor.remove(agentID)
      }
    })
  }),
})

const promptReferenceWatches = Effect.fnUntraced(function* () {
  type Request =
    | {
        readonly type: "watch"
        readonly target: string
        readonly desired: Set<string>
        readonly complete: Deferred.Deferred<void>
      }
    | { readonly type: "finish"; readonly desired: Set<string>; readonly complete: Deferred.Deferred<void> }

  const fs = yield* FSUtil.Service
  const watcher = yield* Watcher.Service
  const watches = yield* FiberMap.make<string>()
  const requests = yield* PubSub.unbounded<Request>()
  const requestUpdates = yield* PubSub.subscribe(requests)
  const changes = yield* PubSub.sliding<void>(1)
  const states = new Set<string>()
  const key = (target: string) => {
    const resolved = path.resolve(target)
    return process.platform === "win32" ? resolved.toLowerCase() : resolved
  }

  const firstMissing: (target: string) => Effect.Effect<string | undefined> = (target) => {
    const parent = path.dirname(target)
    if (parent === target) return Effect.undefined
    return fs.isDir(parent).pipe(Effect.flatMap((exists) => (exists ? Effect.succeed(target) : firstMissing(parent))))
  }
  const resolveLinks = Effect.fnUntraced(function* (input: string) {
    const links = new Set<string>()
    const visited = new Set<string>()
    let target = path.resolve(input)
    for (let depth = 0; depth <= 40; depth++) {
      const root = path.parse(target).root
      const parts = target.slice(root.length).split(path.sep).filter(Boolean)
      let current = root
      let redirected = false
      for (let index = 0; index < parts.length; index++) {
        const component = path.join(current, parts[index]!)
        const info = yield* Effect.tryPromise({
          try: () => lstat(component),
          catch: () => new Error("unable to inspect prompt reference"),
        }).pipe(Effect.orElseSucceed(() => undefined))
        if (!info)
          return { target: path.resolve(current, ...parts.slice(index)), links: Array.from(links), cycle: false }
        if (!info.isSymbolicLink()) {
          current = component
          continue
        }
        links.add(component)
        const id = key(component)
        if (visited.has(id) || depth === 40) return { target: component, links: Array.from(links), cycle: true }
        visited.add(id)
        const link = yield* Effect.tryPromise({
          try: () => readlink(component),
          catch: () => new Error("unable to read prompt reference link"),
        }).pipe(Effect.orElseSucceed(() => undefined))
        if (!link) return { target: component, links: Array.from(links), cycle: true }
        const destination = path.isAbsolute(link) ? link : path.resolve(path.dirname(component), link)
        target = path.resolve(destination, ...parts.slice(index + 1))
        redirected = true
        break
      }
      if (!redirected) return { target: current, links: Array.from(links), cycle: false }
    }
    return { target, links: Array.from(links), cycle: true }
  })
  const signature = (resolution: {
    readonly target: string
    readonly links: readonly string[]
    readonly cycle: boolean
  }) => [key(resolution.target), resolution.cycle, ...resolution.links.map(key).toSorted()].join("\0")

  const watch = Effect.fn("ConfigAgentPlugin.watchPromptReference")(function* (target: string, desired: Set<string>) {
    const resolved = path.resolve(target)
    const targetToWatch = (yield* firstMissing(resolved)) ?? resolved
    const id = key(targetToWatch)
    desired.add(id)
    if (states.has(id)) return true
    states.add(id)

    const ready = yield* Deferred.make<void>()
    const fiber = yield* FiberMap.run(
      watches,
      id,
      watcher
        .subscribe(
          { path: targetToWatch, type: "file", sensitive: true },
          Deferred.succeed(ready, undefined).pipe(Effect.asVoid),
        )
        .pipe(
          Effect.flatMap((updates) =>
            updates.pipe(Stream.runForEach(() => PubSub.publish(changes, undefined).pipe(Effect.asVoid))),
          ),
          Effect.ensuring(Effect.sync(() => states.delete(id)).pipe(Effect.asVoid)),
        ),
      { onlyIfMissing: true, startImmediately: true },
    )
    const active = yield* Effect.race(
      Deferred.await(ready).pipe(Effect.as(true)),
      Fiber.await(fiber).pipe(Effect.as(false)),
    )
    if (!active) states.delete(id)
    return active
  })

  const finish = (desired: Set<string>) =>
    Effect.forEach(
      Array.from(watches, ([id]) => id).filter((id) => !desired.has(id)),
      (id) => FiberMap.remove(watches, id),
      { discard: true },
    )

  const handleRequest = Effect.fnUntraced(function* (request: Request) {
    const complete = Deferred.succeed(request.complete, undefined).pipe(Effect.asVoid)
    if (request.type === "finish")
      return yield* finish(request.desired).pipe(
        Effect.catchCause(() => Effect.logWarning("prompt reference watcher cleanup failed").pipe(Effect.asVoid)),
        Effect.ensuring(complete),
      )
    return yield* watch(request.target, request.desired).pipe(
      Effect.tap((active) => (active ? Effect.void : Effect.logWarning("prompt reference watcher unavailable"))),
      Effect.catchCause(() => Effect.logWarning("prompt reference watcher unavailable")),
      Effect.ensuring(complete),
      Effect.asVoid,
    )
  })
  yield* Stream.fromSubscription(requestUpdates).pipe(
    Stream.runForEach(handleRequest),
    Effect.forkScoped({ startImmediately: true }),
  )

  const begin = (entries: readonly Entry[]) => {
    const desired = new Set<string>()
    const beforeRead = Effect.fn("ConfigAgentPlugin.watchPromptReferenceBeforeRead")(function* (reference: string) {
      const resolved = path.resolve(reference)
      const ensure = Effect.fnUntraced(function* (
        resolution: { readonly target: string; readonly links: readonly string[]; readonly cycle: boolean },
        targetSet: Set<string>,
      ) {
        for (const target of new Set([resolved, ...resolution.links, resolution.target])) {
          if (ConfigEntryObserver.isDirectorySource(entries, target, sourceDirectories)) continue
          const complete = yield* Deferred.make<void>()
          yield* PubSub.publish(requests, { type: "watch", target, desired: targetSet, complete })
          yield* Deferred.await(complete)
        }
      })
      const keep = (targetSet: Set<string>) => Effect.sync(() => targetSet.forEach((target) => desired.add(target)))
      let current = yield* resolveLinks(resolved)
      for (let attempt = 0; attempt < 8; attempt++) {
        const targetSet = new Set<string>()
        yield* ensure(current, targetSet)
        const verified = yield* resolveLinks(resolved)
        if (signature(current) === signature(verified)) {
          yield* keep(targetSet)
          return
        }
        current = verified
      }
      const targetSet = new Set<string>()
      yield* ensure(current, targetSet)
      const verified = yield* resolveLinks(resolved)
      if (signature(current) === signature(verified)) {
        yield* keep(targetSet)
        return
      }
      const latest = new Set<string>()
      yield* ensure(verified, latest)
      yield* keep(latest)
      yield* Effect.logWarning("prompt reference changed repeatedly during watcher setup")
    })
    const finish = () =>
      Effect.gen(function* () {
        const complete = yield* Deferred.make<void>()
        yield* PubSub.publish(requests, { type: "finish", desired, complete })
        yield* Deferred.await(complete)
      })
    return { beforeRead, finish }
  }

  return { begin, changes: () => Stream.fromPubSub(changes) }
})

function expandPermissions(rules: Permission.Ruleset, home: string): Permission.Ruleset {
  // Expand only resources tools resolve as filesystem paths. Bash resources are raw shell text:
  // rewriting `$HOME/private/**` would miss `$HOME/private/key`, and safe expansion needs shell-aware parsing.
  return rules.map((rule) =>
    isPathAction(rule.action) ? { ...rule, resource: expandHome(rule.resource, home) } : rule,
  )
}

function isPathAction(action: string): action is PathAction {
  return (Permission.pathActions satisfies readonly PathAction[]).some((item) => item === action)
}

function expandHome(resource: string, home: string) {
  if (resource === "$HOME") return home
  if (resource.startsWith("$HOME/") || resource.startsWith("$HOME\\"))
    return FSUtil.expandHome(`~/${resource.slice(6)}`, home)
  return FSUtil.expandHome(resource, home)
}

function discover(fs: FSUtil.Interface, directory: string) {
  return Effect.forEach(legacySources, (source) =>
    fs
      .scan(source.pattern, { cwd: directory, absolute: true, dot: true, symlink: true, ignore: FSUtil.ignoreGlobs })
      .pipe(
        Effect.map((files) => files.toSorted().map((filepath) => ({ directory, filepath, primary: source.primary }))),
      ),
  ).pipe(
    Effect.map((files) => files.flat()),
    Effect.orElseSucceed(() => []),
  )
}

const decode = Effect.fnUntraced(function* (
  file: { directory: string; filepath: string; primary: boolean },
  content: string,
  beforeRead: (reference: string) => Effect.Effect<void>,
) {
  const markdown = ConfigMarkdown.parseOption(content)
  if (!markdown) {
    yield* Effect.logWarning("agent file skipped", { filepath: file.filepath, reason: "markdown" })
    return
  }
  const name =
    typeof markdown.data.name === "string"
      ? markdown.data.name
      : path
          .relative(file.directory, file.filepath)
          .replaceAll("\\", "/")
          .replace(new RegExp(`^(${sourceDirectories.join("|")})/`), "")
          .replace(/\.md$/, "")
  const body = yield* ConfigVariable.substitute({
    type: "path",
    path: file.filepath,
    text: markdown.content.trim() || String(markdown.data.prompt ?? ""),
    format: "text",
    beforeRead,
  })
  const keys = Object.keys(markdown.data)
  const unsupported = keys.filter((key) => !agentKeys.has(key))
  const legacy = unsupported.length > 0 && !keys.some((key) => nativeKeys.includes(key))
  if (!legacy && unsupported.length > 0)
    yield* Effect.logWarning("ignored unsupported agent fields", { path: file.filepath, fields: unsupported })
  const frontmatter = { ...markdown.data }
  // A disabled toggle does not make an otherwise-legacy file native; migrate it without dropping V1 fields.
  if (legacy) {
    frontmatter.disable = frontmatter.disabled ?? frontmatter.disable
    delete frontmatter.disabled
  }
  // Native files join a legacy model + variant without sending request/permissions through migration.
  const decoded = legacy
    ? Result.map(
        decodeLegacyAgent({ name, ...frontmatter, prompt: body }, { errors: "all" }),
        ConfigMigrateV1.migrateAgent,
      )
    : decodeAgent({ ...ConfigMarkdown.joinLegacyVariant(frontmatter), system: body }, { errors: "all" })
  if (Result.isFailure(decoded)) {
    yield* Effect.logWarning("agent file skipped", {
      filepath: file.filepath,
      reason: "frontmatter",
      issue: formatIssue(decoded.failure),
    })
    return
  }
  // Native rules may still name the media tools by their old experimental names.
  const permissions = decoded.success.permissions?.map((rule) => ({
    ...rule,
    action: ConfigMigrateV1.renamedTool(rule.action),
  }))
  const agent = permissions ? ConfigAgent.Info.make({ ...decoded.success, permissions }) : decoded.success
  const info = Info.make({
    agents: { [name]: file.primary ? ConfigAgent.Info.make({ ...agent, mode: "primary" }) : agent },
  })
  return new Document({ type: "document", path: AbsolutePath.make(file.filepath), info })
})
