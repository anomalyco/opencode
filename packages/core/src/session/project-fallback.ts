export * as SessionProjectFallback from "./project-fallback.js"

import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Hash } from "@opencode/util/hash"
import { collectStream } from "@opencode/util/process"
import { Cache, Duration, Effect, Exit, Option } from "effect"
import { ChildProcess } from "effect/process"
import path from "node:path"
import { fileURLToPath } from "node:url"
import { Environment } from "../environment/index.js"
import { EnvironmentPath } from "../environment/path.js"
import { Location } from "../location.js"
import { Project } from "../project.js"
import { AbsolutePath } from "../schema.js"
import type { SessionHookMessage } from "./hook-message.js"

const CACHE_CAPACITY = 512
const RESOLVE_TIMEOUT = Duration.seconds(2)
const FAILURE_TTL = Duration.seconds(30)
const MAX_CANDIDATES = 32
const REMOTE_STDOUT_BYTES = 16 * 1024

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

const miss = (cacheable: boolean): CacheEntry => ({ id: null, cacheable })
const hit = (id: Project.ID): CacheEntry => ({ id, cacheable: true })

const asRecord = (value: unknown): Record<string, unknown> | undefined =>
  typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : undefined

const nonEmptyString = (value: unknown): string | undefined => {
  if (typeof value !== "string") return undefined
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : undefined
}

const extractPatchPaths = (patchText: string, environmentID: Environment.ID): ReadonlyArray<string> => {
  const paths: Array<string> = []
  for (const rawLine of patchText.split(/\r?\n/)) {
    const line = rawLine.trim()
    const env = line.match(/^\*\*\*\s+Environment ID:\s*(.+)$/)
    if (env) {
      const target = env[1]?.trim()
      if (target && target !== environmentID) return []
      continue
    }
    const header = line.match(/^\*\*\*\s+(?:(?:Add|Update|Delete)\s+File|Move\s+to):\s*(.+)$/)
    if (!header) continue
    const target = header[1]?.trim()
    if (target) paths.push(target)
  }
  return paths.reverse()
}

const extractAttachment = (text: string): Candidate | undefined => {
  let start = 0
  while (start < text.length && (text[start] === "\n" || text[start] === "\r" || text[start] === " ")) start++
  const end = text.indexOf("\n", start)
  const first = (end === -1 ? text.slice(start, start + 4096) : text.slice(start, Math.min(end, start + 4096))).trim()
  if (first.startsWith("Attached directory:")) {
    const target = first.slice("Attached directory:".length).trim()
    return target ? { path: target, kind: "directory" } : undefined
  }
  const fileMatch = first.match(/^Attached file(?:\s*\([^)]*\))?:\s*(.+)$/)
  if (!fileMatch) return undefined
  const target = fileMatch[1]?.trim()
  return target ? { path: target, kind: "file" } : undefined
}

const extractTurns = (
  messages: ReadonlyArray<SessionHookMessage.RequestMessage>,
  environmentID: Environment.ID,
): ReadonlyArray<TurnCandidates> => {
  const groups: Array<Array<SessionHookMessage.RequestMessage>> = []
  for (const message of messages) {
    if (message.role === "user" || groups.length === 0) {
      groups.push([message])
      continue
    }
    groups[groups.length - 1]!.push(message)
  }

  const turns: Array<TurnCandidates> = []
  for (let groupIndex = groups.length - 1; groupIndex >= 0; groupIndex--) {
    const group = groups[groupIndex]!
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
          if (part.name === "edit" || part.name === "write") {
            const target = nonEmptyString(input.path) ?? nonEmptyString(input.filePath)
            if (target) primary.push({ path: target, kind: "file" })
            continue
          }
          if (part.name === "patch") {
            const patchText = nonEmptyString(input.patchText)
            if (!patchText) continue
            for (const target of extractPatchPaths(patchText, environmentID)) {
              primary.push({ path: target, kind: "file" })
            }
            continue
          }
          if (part.name === "shell" || part.name === "bash") {
            const workdir = nonEmptyString(input.workdir)
            if (workdir) primary.push({ path: workdir, kind: "directory" })
            continue
          }
          if (part.name === "cd") {
            const target = nonEmptyString(input.path)
            if (target) primary.push({ path: target, kind: "directory" })
            continue
          }
          if (part.name === "read") {
            const target = nonEmptyString(input.path) ?? nonEmptyString(input.filePath)
            if (target) secondary.push({ path: target, kind: "unknown" })
            continue
          }
          if (part.name === "grep") {
            const target = nonEmptyString(input.path)
            if (target) secondary.push({ path: target, kind: "unknown" })
            continue
          }
          if (part.name === "glob") {
            const target = nonEmptyString(input.path)
            if (target) secondary.push({ path: target, kind: "directory" })
          }
        }
        continue
      }
      if (message.role === "user") {
        for (let partIndex = message.content.length - 1; partIndex >= 0; partIndex--) {
          const part = message.content[partIndex]!
          if (part.type !== "text") continue
          const candidate = extractAttachment(part.text)
          if (candidate) secondary.push(candidate)
        }
      }
    }
    if (primary.length > 0 || secondary.length > 0) turns.push({ primary, secondary })
  }
  return turns
}

const normalizeRemoteUrl = (input: string) => {
  const value = input.trim()
  if (!value || value.startsWith("file:") || /^[A-Za-z]:[/\\]/.test(value)) return undefined
  if (value.includes("://")) {
    const parsed = URL.parse(value)
    if (!parsed || parsed.protocol === "file:") return undefined
    return remoteParts(parsed.hostname, parsed.pathname)
  }
  const scp = value.match(/^([^@/:]+@)?([^/:]+):(.+)$/)
  if (scp) return remoteParts(scp[2]!, scp[3]!)
  return undefined
}

const remoteParts = (host: string, name: string) => {
  const pathname = name
    .replace(/^\/+/, "")
    .replace(/\.git\/?$/, "")
    .replace(/\/+$/, "")
  if (!host || !pathname) return undefined
  return `${host.toLowerCase()}/${pathname.toLowerCase()}`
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

const remoteGitProject = Effect.fnUntraced(function* (environment: Environment.Interface, directory: string) {
  const remote = yield* runRemoteGit(environment, directory, ["remote", "get-url", "origin"])
  if (Option.isNone(remote)) return miss(false)
  if (remote.value.exitCode === 0) {
    const normalized = normalizeRemoteUrl(remote.value.stdout)
    if (normalized) return hit(Project.ID.make(Hash.fast(`git-remote:${normalized}`)))
  }
  if (remote.value.exitCode === 128) return miss(true)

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
    return { resolve: (fallback) => Effect.succeed(fallback) } satisfies Resolver
  }

  // Remote workspaces can carry a resolved Git project ID while leaving location.vcs unset.
  const directoryID = Project.ID.make(Hash.fast(`directory:${location.directory}`))
  const hasRemoteProject =
    location.workspaceID !== undefined &&
    location.project.id !== Project.ID.global &&
    !location.project.id.startsWith("scratch-") &&
    location.project.id !== directoryID
  if (hasRemoteProject) {
    return { resolve: (fallback) => Effect.succeed(fallback) } satisfies Resolver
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
      const realDir = fs ? yield* fs.resolve(directory) : directory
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
    return (yield* Cache.get(isDirCache, resolved)) ? resolved : rules.dirname(resolved)
  })

  const resolve: Resolver["resolve"] = Effect.fnUntraced(function* (fallback, messages) {
    const turns = extractTurns(messages, environmentID)
    if (turns.length === 0) return fallback
    const home = yield* getHome()
    const roots = internalRootsFor(home)
    const tried = new Set<string>()

    for (const turn of turns) {
      for (const bucket of [turn.primary, turn.secondary]) {
        for (const candidate of bucket) {
          const directory = yield* candidateDirectory(candidate, home)
          if (!directory) continue
          const key = normalizeForCompare(directory)
          if (tried.has(key)) continue
          tried.add(key)
          if (tried.size > MAX_CANDIDATES) return fallback
          if (isInternal(directory, roots)) continue
          const entry = yield* Cache.get(cache, directory)
          if (entry.id !== null) return entry.id
        }
      }
    }

    return fallback
  })

  return { resolve } satisfies Resolver
})
