export * as ConfigAgentPlugin from "./agent.js"

import { define } from "@opencode/plugin/effect/plugin"
import { Document, Info, type Entry } from "@opencode/schema/config"
import { ConfigAgent } from "@opencode/schema/config/agent"
import path from "path"
import { Effect, FiberMap, PubSub, Result, SchemaIssue, SchemaParser, Semaphore, Stream } from "effect"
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
    const loadEntry = Effect.fnUntraced(function* (entry: Entry, references: Set<string>) {
      if (entry.type === "document") return [entry]
      if (entry.type !== "directory") return []
      const files = yield* discover(fs, entry.path)
      return yield* Effect.forEach(files, (file) =>
        fs.readFileStringSafe(file.filepath).pipe(
          Effect.flatMap((content) =>
            content
              ? decode(file, content, references).pipe(Effect.provideService(FSUtil.Service, fs))
              : Effect.succeed(undefined),
          ),
          Effect.orElseSucceed(() => undefined),
        ),
      ).pipe(Effect.map((documents) => documents.filter((document): document is Document => document !== undefined)))
    })
    const load = Effect.fn("ConfigAgentPlugin.load")(
      function* () {
        const entries = yield* config.entries()
        const references = new Set<string>()
        const documents = yield* Effect.forEach(entries, (entry) => loadEntry(entry, references)).pipe(
          Effect.map((documents) => documents.flat()),
        )
        yield* promptWatches.sync(references, entries)
        return documents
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
  const fs = yield* FSUtil.Service
  const watcher = yield* Watcher.Service
  const watches = yield* FiberMap.make<string>()
  const changes = yield* PubSub.sliding<void>(1)
  const key = (target: string) => {
    const resolved = path.resolve(target)
    return process.platform === "win32" ? resolved.toLowerCase() : resolved
  }
  let kept: Set<string> | undefined

  // Watch the first missing path component so creating deeper parent directories can advance the subscription.
  const firstMissing: (target: string) => Effect.Effect<string | undefined> = (target) => {
    const parent = path.dirname(target)
    if (parent === target) return Effect.undefined
    return fs.isDir(parent).pipe(Effect.flatMap((exists) => (exists ? Effect.succeed(target) : firstMissing(parent))))
  }

  const watch = Effect.fn("ConfigAgentPlugin.watchPromptReference")(function* (target: string) {
    const resolved = path.resolve(target)
    const targetToWatch = (yield* firstMissing(resolved)) ?? resolved
    const id = key(targetToWatch)
    kept?.add(id)
    const updates = yield* watcher.subscribe({ path: targetToWatch, type: "file", sensitive: true })
    yield* FiberMap.run(
      watches,
      id,
      updates.pipe(Stream.runForEach(() => PubSub.publish(changes, undefined).pipe(Effect.asVoid))),
      { onlyIfMissing: true, startImmediately: true },
    )
  })

  const sync = (references: ReadonlySet<string>, entries: readonly Entry[]) =>
    Effect.suspend(() => {
      const desired = new Set<string>()
      kept = desired
      const targets = new Map<string, string>()
      return Effect.gen(function* () {
        for (const reference of references) {
          const real = yield* fs.realPath(reference).pipe(Effect.orElseSucceed(() => undefined))
          for (const target of real && real !== reference ? [reference, real] : [reference]) {
            if (ConfigEntryObserver.isDirectorySource(entries, target, sourceDirectories)) continue
            targets.set(key(target), target)
          }
        }
        yield* Effect.forEach(targets.values(), watch, { discard: true })
        yield* Effect.forEach(
          Array.from(watches, ([id]) => id).filter((id) => !desired.has(id)),
          (id) => FiberMap.remove(watches, id),
          { discard: true },
        )
      }).pipe(
        Effect.ensuring(
          Effect.sync(() => {
            if (kept === desired) kept = undefined
          }),
        ),
      )
    })

  return { changes: () => Stream.fromPubSub(changes), sync }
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
  references: Set<string>,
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
    references,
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
