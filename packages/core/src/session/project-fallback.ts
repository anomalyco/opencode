export * as SessionProjectFallback from "./project-fallback.js"

import type { FileAttachment } from "@opencode/schema/prompt"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Hash } from "@opencode/util/hash"
import { Patch } from "@opencode/util/patch"
import { collectStream } from "@opencode/util/process"
import { Cache, Context, Duration, Effect, Exit, Option, Result, Tracer } from "effect"
import { ChildProcess } from "effect/process"
import path from "node:path"
import { fileURLToPath } from "node:url"
import { Environment } from "../environment/index.js"
import { EnvironmentPath } from "../environment/path.js"
import { Location } from "../location.js"
import { Project } from "../project.js"
import { AbsolutePath } from "../schema.js"
import type { CdTool } from "../tool/plugin/cd.js"
import type { EditTool } from "../tool/plugin/edit.js"
import type { GlobTool } from "../tool/plugin/glob.js"
import type { GrepTool } from "../tool/plugin/grep.js"
import type { PatchTool } from "../tool/plugin/patch.js"
import type { ReadTool } from "../tool/plugin/read.js"
import type { ShellTool } from "../tool/plugin/shell.js"
import type { WriteTool } from "../tool/plugin/write.js"
import type { SessionHookMessage } from "./hook-message.js"
import type { SessionSchema } from "./schema.js"

const CACHE_CAPACITY = 512
const SESSION_CACHE_CAPACITY = 256
const RESOLVE_TIMEOUT = Duration.seconds(2)
const FAILURE_TTL = Duration.seconds(30)
const MAX_CANDIDATES = 32
const REMOTE_STDOUT_BYTES = 16 * 1024
const CACHED_ID_MAX_BYTES = 256

// Cache entries retain their lookup fibers, including the parent span's exit value.
// Keep trace correlation without retaining the prepared model request and its full history.
const getCached = <K, A, E, R>(cache: Cache.Cache<K, A, E, R>, key: K) =>
  Cache.get(cache, key).pipe(
    Effect.updateContext<R, R>((context) => {
      const parent = Context.getOrUndefined(context, Tracer.ParentSpan)
      return parent === undefined || parent._tag === "ExternalSpan"
        ? context
        : Context.add(
            context,
            Tracer.ParentSpan,
            Tracer.externalSpan({
              traceId: parent.traceId,
              spanId: parent.spanId,
              sampled: parent.sampled,
            }),
          )
    }),
  )

const TOOL = {
  edit: "edit" satisfies typeof EditTool.name,
  write: "write" satisfies typeof WriteTool.name,
  patch: "patch" satisfies typeof PatchTool.name,
  shell: "shell" satisfies typeof ShellTool.name,
  read: "read" satisfies typeof ReadTool.name,
  grep: "grep" satisfies typeof GrepTool.name,
  glob: "glob" satisfies typeof GlobTool.name,
  cd: "cd",
  // Legacy V1 tool name preserved for migrated session histories.
  bash: "bash",
} as const

const KEY = {
  editPath: "path" satisfies keyof typeof EditTool.Input.Type,
  writePath: "path" satisfies keyof typeof WriteTool.Input.Type,
  patchText: "patchText" satisfies keyof typeof PatchTool.Input.Type,
  shellWorkdir: "workdir" satisfies keyof typeof ShellTool.Input.Type,
  cdPath: "path" satisfies keyof typeof CdTool.Input.Type,
  readPath: "path" satisfies keyof typeof ReadTool.Input.Type,
  grepPath: "path" satisfies keyof typeof GrepTool.Input.Type,
  globPath: "path" satisfies keyof typeof GlobTool.Input.Type,
  // Legacy V1 parameter name preserved for migrated session histories.
  legacyFilePath: "filePath",
} as const

type CandidateKind = "file" | "directory" | "unknown"

interface Candidate {
  readonly path: string
  readonly kind: CandidateKind
}

interface TurnCandidates {
  readonly primary: ReadonlyArray<Candidate>
  readonly secondary: ReadonlyArray<Candidate>
}

interface CacheEntry {
  readonly id: Project.ID | null
  readonly cacheable: boolean
}

interface SessionCursor {
  readonly messageCount: number
  readonly headKey: string
  readonly tailKey: string
  readonly resolved: Project.ID | null
  readonly currentTurnHasPrimary: boolean
}

const miss = (cacheable: boolean): CacheEntry => ({ id: null, cacheable })
const hit = (id: Project.ID): CacheEntry => ({ id, cacheable: true })

// Structured file:// attachments recorded by SessionModelRequest.replay without altering RequestMessage shape.
const messageAttachments = new WeakMap<object, ReadonlyArray<Candidate>>()

export const attachFiles = (message: object, files: ReadonlyArray<FileAttachment>) => {
  const candidates: Array<Candidate> = []
  for (let index = files.length - 1; index >= 0; index--) {
    const file = files[index]!
    if (file.source.type !== "uri" || !file.source.uri.startsWith("file:")) continue
    candidates.push({
      path: file.source.uri,
      kind: file.mime === "application/x-directory" ? "directory" : "file",
    })
  }
  if (candidates.length > 0) messageAttachments.set(message, candidates)
}

const asRecord = (value: unknown): Record<string, unknown> | undefined =>
  typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : undefined

const nonEmptyString = (value: unknown): string | undefined => {
  if (typeof value !== "string") return undefined
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : undefined
}

const patchEnvironment = (patchText: string): string | undefined => {
  const lines = patchText.trim().split(/\r?\n/, 3)
  const header = lines[1]?.trim()
  if (!header?.startsWith("*** Environment ID:")) return undefined
  return header.slice("*** Environment ID:".length).trim() || undefined
}

const extractPatchPaths = (patchText: string, environmentID: Environment.ID): ReadonlyArray<string> => {
  const targetEnv = patchEnvironment(patchText)
  if (targetEnv !== undefined && targetEnv !== environmentID) return []
  const parsed = Patch.parse(patchText)
  if (Result.isFailure(parsed)) return []
  const paths: Array<string> = []
  for (const hunk of parsed.success) {
    if (hunk.path) paths.push(hunk.path)
    if (hunk.type === "update" && hunk.movePath) paths.push(hunk.movePath)
  }
  return paths.reverse()
}

const collectMessageCandidates = (
  group: ReadonlyArray<SessionHookMessage.RequestMessage>,
  environmentID: Environment.ID,
): TurnCandidates => {
  const primary: Array<Candidate> = []
  const secondary: Array<Candidate> = []
  for (let msgIndex = group.length - 1; msgIndex >= 0; msgIndex--) {
    const message = group[msgIndex]!
    if (message.role === "assistant") {
      for (let partIndex = message.content.length - 1; partIndex >= 0; partIndex--) {
        const part = message.content[partIndex]!
        if (part.type !== "tool-call" || part.namespace !== undefined || part.providerExecuted === true) continue
        const input = asRecord(part.input)
        if (!input) continue
        if (part.name === TOOL.edit) {
          const target = nonEmptyString(input[KEY.editPath]) ?? nonEmptyString(input[KEY.legacyFilePath])
          if (target) primary.push({ path: target, kind: "file" })
          continue
        }
        if (part.name === TOOL.write) {
          const target = nonEmptyString(input[KEY.writePath]) ?? nonEmptyString(input[KEY.legacyFilePath])
          if (target) primary.push({ path: target, kind: "file" })
          continue
        }
        if (part.name === TOOL.patch) {
          const patchText = nonEmptyString(input[KEY.patchText])
          if (!patchText) continue
          for (const target of extractPatchPaths(patchText, environmentID)) {
            primary.push({ path: target, kind: "file" })
          }
          continue
        }
        if (part.name === TOOL.shell || part.name === TOOL.bash) {
          const workdir = nonEmptyString(input[KEY.shellWorkdir])
          if (workdir) primary.push({ path: workdir, kind: "directory" })
          continue
        }
        if (part.name === TOOL.cd) {
          const target = nonEmptyString(input[KEY.cdPath])
          if (target) primary.push({ path: target, kind: "directory" })
          continue
        }
        if (part.name === TOOL.read) {
          const target = nonEmptyString(input[KEY.readPath]) ?? nonEmptyString(input[KEY.legacyFilePath])
          if (target) secondary.push({ path: target, kind: "unknown" })
          continue
        }
        if (part.name === TOOL.grep) {
          const target = nonEmptyString(input[KEY.grepPath])
          if (target) secondary.push({ path: target, kind: "unknown" })
          continue
        }
        if (part.name === TOOL.glob) {
          const target = nonEmptyString(input[KEY.globPath])
          if (target) secondary.push({ path: target, kind: "directory" })
        }
      }
      continue
    }
    if (message.role === "user") {
      const attached = messageAttachments.get(message)
      if (attached) {
        for (const candidate of attached) secondary.push(candidate)
      }
      for (let partIndex = message.content.length - 1; partIndex >= 0; partIndex--) {
        const part = message.content[partIndex]!
        if (part.type === "media" && part.media.source.type === "url" && part.media.source.url.startsWith("file:")) {
          secondary.push({ path: part.media.source.url, kind: "file" })
        }
      }
    }
  }
  return { primary, secondary }
}

const groupTurns = (
  messages: ReadonlyArray<SessionHookMessage.RequestMessage>,
): ReadonlyArray<ReadonlyArray<SessionHookMessage.RequestMessage>> => {
  const groups: Array<Array<SessionHookMessage.RequestMessage>> = []
  for (const message of messages) {
    if (message.role === "user" || groups.length === 0) {
      groups.push([message])
      continue
    }
    groups[groups.length - 1]!.push(message)
  }
  return groups
}

const messageKey = (message: SessionHookMessage.RequestMessage | undefined): string => {
  if (!message) return ""
  const last = message.content[message.content.length - 1]
  const tail =
    last === undefined
      ? ""
      : last.type === "tool-call" || last.type === "tool-result"
        ? `${last.type}:${last.id}:${last.name}`
        : last.type === "text"
          ? `${last.type}:${last.text.length}:${last.text.slice(0, 64)}`
          : last.type
  return `${message.id ?? ""}|${message.role}|${message.content.length}|${tail}`
}

const runRemoteGit = (
  environment: Environment.Interface,
  directory: string,
  args: ReadonlyArray<string>,
): Effect.Effect<Option.Option<{ readonly exitCode: number; readonly stdout: string }>> =>
  Effect.scoped(
    Effect.gen(function* () {
      const handle = yield* environment.spawner.spawn(
        ChildProcess.make("git", ["-C", directory, ...args], {
          extendEnv: true,
          stdin: "ignore",
        }),
      )
      const [stdout, exitCode] = yield* Effect.all(
        [
          collectStream(handle.stdout, REMOTE_STDOUT_BYTES).pipe(
            Effect.map((collected) => collected.buffer.toString("utf8")),
          ),
          handle.exitCode,
        ],
        { concurrency: "unbounded" },
      )
      return { exitCode: Number(exitCode), stdout }
    }),
  ).pipe(
    Effect.timeoutOption(RESOLVE_TIMEOUT),
    Effect.catchCause(() => Effect.succeed(Option.none())),
  )

// Matches Project.resolve precedence: origin remote -> `<commonDir>/opencode` -> root commit.
const remoteGitProject = Effect.fnUntraced(function* (environment: Environment.Interface, directory: string) {
  const remote = yield* runRemoteGit(environment, directory, ["remote", "get-url", "origin"])
  if (Option.isNone(remote)) return miss(false)
  if (remote.value.exitCode === 0) {
    const id = Project.remoteID(remote.value.stdout)
    if (id) return hit(id)
  }
  if (remote.value.exitCode === 128) return miss(true)

  const common = yield* runRemoteGit(environment, directory, ["rev-parse", "--git-common-dir"])
  if (Option.isNone(common)) return miss(false)
  if (common.value.exitCode === 128) return miss(true)
  if (common.value.exitCode === 0) {
    const rawCommon = common.value.stdout.trim()
    if (rawCommon) {
      const opencodeFile = environment.path.join(environment.path.resolve(directory, rawCommon), "opencode")
      const cached = yield* environment.files.read(opencodeFile, { offset: 0, length: CACHED_ID_MAX_BYTES }).pipe(
        Effect.map((result) => Project.cachedID(new TextDecoder().decode(result.bytes))),
        Effect.timeoutOption(RESOLVE_TIMEOUT),
        Effect.map(Option.getOrUndefined),
        Effect.catchCause(() => Effect.succeed(undefined)),
      )
      if (cached) return hit(cached)
    }
  }

  const roots = yield* runRemoteGit(environment, directory, ["rev-list", "--max-parents=0", "HEAD"])
  if (Option.isNone(roots)) return miss(false)
  if (roots.value.exitCode !== 0) return miss(true)
  const root = roots.value.stdout
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)
    .toSorted()[0]
  return root ? hit(Project.ID.make(root)) : miss(true)
})

export interface Resolver {
  readonly resolve: (
    sessionID: SessionSchema.ID,
    fallback: Project.ID,
    messages: ReadonlyArray<SessionHookMessage.RequestMessage>,
  ) => Effect.Effect<Project.ID>
}

export const make = Effect.gen(function* () {
  const location = Option.getOrUndefined(yield* Effect.serviceOption(Location.Service))
  const project = Option.getOrUndefined(yield* Effect.serviceOption(Project.Service))
  const environment = Option.getOrUndefined(yield* Effect.serviceOption(Environment.Service))
  const fs = Option.getOrUndefined(yield* Effect.serviceOption(FSUtil.Service))
  const global = Option.getOrUndefined(yield* Effect.serviceOption(Global.Service))

  if (!location || location.vcs !== undefined) {
    return { resolve: (_sessionID, fallback) => Effect.succeed(fallback) } satisfies Resolver
  }

  // Remote workspaces can carry a resolved Git project ID while leaving location.vcs unset.
  const directoryID = Project.ID.make(Hash.fast(`directory:${location.directory}`))
  const hasRemoteProject =
    location.workspaceID !== undefined &&
    location.project.id !== Project.ID.global &&
    !location.project.id.startsWith("scratch-") &&
    location.project.id !== directoryID
  if (hasRemoteProject) {
    return { resolve: (_sessionID, fallback) => Effect.succeed(fallback) } satisfies Resolver
  }

  const isLocal = location.workspaceID === undefined && environment?.local !== false
  const rules = environment?.path ?? (isLocal ? path : path.posix)
  const caseInsensitive =
    environment?.caseInsensitive ?? (isLocal && (process.platform === "darwin" || process.platform === "win32"))
  const environmentID = environment?.id ?? Environment.localID

  const normalizeForCompare = (value: string) => {
    const resolved = rules.resolve(value)
    return caseInsensitive ? resolved.toLowerCase() : resolved
  }

  const localGlobal = global ?? Global.Path
  const localInternalRoots = isLocal
    ? Array.from(
        new Set(
          [
            localGlobal.data,
            localGlobal.config,
            localGlobal.cache,
            localGlobal.state,
            localGlobal.tmp,
            localGlobal.bin,
            localGlobal.log,
            localGlobal.repos,
          ].map(normalizeForCompare),
        ),
      )
    : []

  const getHome = Effect.fnUntraced(function* () {
    if (isLocal) return localGlobal.home
    if (!environment?.home) return undefined
    return yield* environment.home.pipe(
      Effect.timeoutOption(RESOLVE_TIMEOUT),
      Effect.map(Option.getOrUndefined),
      Effect.catchCause(() => Effect.succeed(undefined)),
    )
  })

  const internalRootsFor = (home: string | undefined): ReadonlyArray<string> => {
    if (isLocal) return localInternalRoots
    if (!home) return []
    return [
      rules.join(home, ".local/share/opencode"),
      rules.join(home, ".config/opencode"),
      rules.join(home, ".cache/opencode"),
      rules.join(home, ".local/state/opencode"),
    ].map(normalizeForCompare)
  }

  const isInternal = (directory: string, roots: ReadonlyArray<string>) => {
    const target = normalizeForCompare(directory)
    return roots.some((root) => FSUtil.contains(root, target, rules))
  }

  const lookupDirectory = Effect.fnUntraced(function* (directory: string) {
    if (isLocal) {
      if (!project) return miss(true)
      // Tool inputs can hold paths realpath rejects (NUL bytes, a file as a parent); those must not fail the request.
      const realDir = fs
        ? yield* fs.resolve(directory).pipe(Effect.catchDefect(() => Effect.succeed(undefined)))
        : directory
      if (realDir === undefined) return miss(true)
      if (realDir !== directory && isInternal(realDir, localInternalRoots)) return miss(true)
      const resolved = yield* project.resolve(AbsolutePath.make(directory), { persist: false, local: true }).pipe(
        Effect.timeoutOption(RESOLVE_TIMEOUT),
        Effect.catchCause(() => Effect.succeed(Option.none())),
      )
      if (Option.isNone(resolved)) return miss(false)
      const found = resolved.value
      if (found.vcs === undefined) return miss(true)
      const canonical = fs ? yield* fs.resolve(found.canonical) : found.canonical
      const dirHash = Project.ID.make(Hash.fast(`directory:${canonical}`))
      const rawDirHash = Project.ID.make(Hash.fast(`directory:${found.canonical}`))
      if (found.id === dirHash || found.id === rawDirHash) return miss(true)
      return hit(found.id)
    }
    if (!environment?.available) return miss(true)
    return yield* remoteGitProject(environment, directory)
  })

  const cache = yield* Cache.makeWith(lookupDirectory, {
    capacity: CACHE_CAPACITY,
    timeToLive: (exit) => (Exit.isSuccess(exit) && exit.value.cacheable ? Duration.infinity : FAILURE_TTL),
  })

  const isDirCache = yield* Cache.make({
    capacity: CACHE_CAPACITY,
    lookup: (resolved: string) => {
      if (isLocal && fs) return fs.isDir(resolved)
      if (!isLocal && environment?.available) {
        return environment.files.stat(resolved).pipe(
          Effect.map((info) => info.type === "directory"),
          Effect.timeoutOption(RESOLVE_TIMEOUT),
          Effect.map((result) => Option.getOrElse(result, () => false)),
          Effect.catchCause(() => Effect.succeed(false)),
        )
      }
      return Effect.succeed(false)
    },
  })

  const sessions = new Map<SessionSchema.ID, SessionCursor>()
  const setCursor = (sessionID: SessionSchema.ID, cursor: SessionCursor) => {
    sessions.delete(sessionID)
    sessions.set(sessionID, cursor)
    if (sessions.size > SESSION_CACHE_CAPACITY) {
      const oldest = sessions.keys().next().value
      if (oldest !== undefined) sessions.delete(oldest)
    }
  }

  const normalizePath = Effect.fnUntraced(function* (input: string, home: string | undefined) {
    const trimmed = input.trim()
    if (!trimmed) return undefined
    const unwrapped = trimmed.startsWith("file:")
      ? yield* Effect.suspend(() => {
          const parsed = URL.parse(trimmed)
          if (parsed?.protocol !== "file:") return Effect.succeed(undefined)
          return Effect.try(() => fileURLToPath(parsed)).pipe(Effect.option, Effect.map(Option.getOrUndefined))
        })
      : /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(trimmed) || trimmed.startsWith("data:") || trimmed.startsWith("media:")
        ? undefined
        : trimmed
    if (!unwrapped) return undefined

    const prefixed = EnvironmentPath.parse(unwrapped)
    if (prefixed && prefixed.environment !== environmentID) return undefined
    const target = prefixed ? prefixed.path : unwrapped

    const expanded = EnvironmentPath.isHomePath(target, rules)
      ? home
        ? rules.join(home, target.slice(1))
        : undefined
      : target
    if (!expanded) return undefined
    return rules.resolve(location.directory, expanded)
  })

  const candidateDirectory = Effect.fnUntraced(function* (candidate: Candidate, home: string | undefined) {
    const resolved = yield* normalizePath(candidate.path, home)
    if (!resolved) return undefined
    if (candidate.kind === "file") return rules.dirname(resolved)
    if (candidate.kind === "directory") return resolved
    return (yield* getCached(isDirCache, resolved)) ? resolved : rules.dirname(resolved)
  })

  const resolveBucket = Effect.fnUntraced(function* (
    candidates: ReadonlyArray<Candidate>,
    home: string | undefined,
    roots: ReadonlyArray<string>,
    tried: Set<string>,
  ) {
    let transient = false
    for (const candidate of candidates) {
      const directory = yield* candidateDirectory(candidate, home)
      if (!directory) continue
      const key = normalizeForCompare(directory)
      if (tried.has(key)) continue
      tried.add(key)
      if (tried.size > MAX_CANDIDATES) return { id: undefined, capped: true, transient }
      if (isInternal(directory, roots)) continue
      const entry = yield* getCached(cache, directory)
      if (entry.id !== null) return { id: entry.id, capped: false, transient: false }
      if (!entry.cacheable) transient = true
    }
    return { id: undefined, capped: false, transient }
  })

  const resolveTurns = Effect.fnUntraced(function* (
    groups: ReadonlyArray<ReadonlyArray<SessionHookMessage.RequestMessage>>,
    options: { readonly allowOldestSecondary: boolean },
  ) {
    const candidates = groups.map((group) => collectMessageCandidates(group, environmentID))
    if (candidates.every((turn) => turn.primary.length === 0 && turn.secondary.length === 0)) {
      return { id: null as Project.ID | null, newestTurnHasPrimary: false, transient: false }
    }
    const home = yield* getHome()
    const roots = internalRootsFor(home)
    const tried = new Set<string>()
    const newestIndex = candidates.length - 1
    let transient = false

    for (let index = newestIndex; index >= 0; index--) {
      const turn = candidates[index]!
      const primary = yield* resolveBucket(turn.primary, home, roots, tried)
      if (primary.transient) transient = true
      if (primary.id !== undefined) {
        return { id: primary.id, newestTurnHasPrimary: index === newestIndex, transient: false }
      }
      if (primary.capped) return { id: null as Project.ID | null, newestTurnHasPrimary: false, transient }
      if (index === 0 && !options.allowOldestSecondary) continue
      const secondary = yield* resolveBucket(turn.secondary, home, roots, tried)
      if (secondary.transient) transient = true
      if (secondary.id !== undefined) {
        return { id: secondary.id, newestTurnHasPrimary: false, transient: false }
      }
      if (secondary.capped) return { id: null as Project.ID | null, newestTurnHasPrimary: false, transient }
    }
    return { id: null as Project.ID | null, newestTurnHasPrimary: false, transient }
  })

  const resolve: Resolver["resolve"] = Effect.fnUntraced(function* (sessionID, fallback, messages) {
    if (messages.length === 0) {
      sessions.delete(sessionID)
      return fallback
    }
    const headKey = messageKey(messages[0])
    const tailKey = messageKey(messages[messages.length - 1])
    const prev = sessions.get(sessionID)
    const canResume =
      prev !== undefined &&
      messages.length >= prev.messageCount &&
      prev.headKey === headKey &&
      messageKey(messages[prev.messageCount - 1]) === prev.tailKey

    if (canResume) {
      if (messages.length === prev.messageCount) {
        setCursor(sessionID, prev)
        return prev.resolved ?? fallback
      }
      const delta = messages.slice(prev.messageCount)
      const startedNewTurn = delta.some((message) => message.role === "user")
      const deltaGroups = groupTurns(delta)
      const continuesPrevTurn = delta[0]?.role !== "user"
      const scanned = yield* resolveTurns(deltaGroups, {
        allowOldestSecondary: !(continuesPrevTurn && prev.currentTurnHasPrimary),
      })
      if (scanned.id === null && scanned.transient) {
        // Leave the cursor behind the transient miss so it retries once the failure TTL expires.
        return prev.resolved ?? fallback
      }
      const resolved = scanned.id ?? prev.resolved
      const currentTurnHasPrimary = startedNewTurn
        ? scanned.newestTurnHasPrimary
        : prev.currentTurnHasPrimary || scanned.newestTurnHasPrimary
      setCursor(sessionID, {
        messageCount: messages.length,
        headKey,
        tailKey,
        resolved,
        currentTurnHasPrimary,
      })
      return resolved ?? fallback
    }

    const groups = groupTurns(messages)
    const scanned = yield* resolveTurns(groups, { allowOldestSecondary: true })
    if (scanned.id === null && scanned.transient) {
      sessions.delete(sessionID)
      return fallback
    }
    setCursor(sessionID, {
      messageCount: messages.length,
      headKey,
      tailKey,
      resolved: scanned.id,
      currentTurnHasPrimary: scanned.newestTurnHasPrimary,
    })
    return scanned.id ?? fallback
  })

  return { resolve } satisfies Resolver
})
