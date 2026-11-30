export * as HomeMemoryPlugin from "./home-memory.js"

import { define } from "@opencode/plugin/effect/plugin"
import { AbsolutePath } from "@opencode/schema/schema"
import { SessionID } from "@opencode/schema/session-id"
import type { SessionMessage } from "@opencode/schema/session-message"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Clock, DateTime, Effect, Option, Schema, Semaphore } from "effect"
import path from "path"
import { Environment } from "../environment/index.js"
import { Flag } from "../flag.js"
import { Reference } from "../reference.js"

const LEGACY_PROJECT_ID = /^[0-9a-f]{40}$/
const STATE = "state/global"
const DAY = 24 * 60 * 60 * 1000
const MESSAGE_LIMIT = 4_000
const MESSAGE_HEAD_LIMIT = 1_500
const MESSAGE_TAIL_LIMIT = 2_500
const SESSION_LIMIT = 40_000
const TOTAL_LIMIT = 200_000
export const MAINTENANCE_METADATA_KEY = "homeMemoryMaintenance"

const State = Schema.Struct({ session: Schema.optional(SessionID), last: Schema.Finite })
const decodeState = Schema.decodeUnknownOption(State)

// Keep folder preparation and maintenance locks separate so a maintenance tick prompting global.home
// cannot deadlock when global.home activates this plugin on the same memory directory.
const prepareLocks = new Map<string, Semaphore.Semaphore>()
const maintenanceLocks = new Map<string, Semaphore.Semaphore>()
const lockFor = (map: Map<string, Semaphore.Semaphore>, directory: string) => {
  const current = map.get(directory)
  if (current) return current
  const created = Semaphore.makeUnsafe(1)
  map.set(directory, created)
  return created
}

const description = (directory: string, skills: string) =>
  [
    "Your own long-term workspace for helping this user across all projects and sessions. It persists between conversations and nothing in it is loaded automatically, so look here before asking the user something they may have told you before, and before redoing work.",
    `- ${path.join(directory, "memory")}: what you know about the user and want to remember: preferences, people, accounts, decisions, corrections they gave you. Keep project-specific memories in ${path.join(directory, "memory", "projects")} when something only applies to one project.`,
    `- ${path.join(directory, "docs")}: documents you write or manage for the user.`,
    `- ${path.join(directory, "scripts")}: reusable scripts you build for recurring tasks.`,
    `- ${skills}: skills you write for the user's recurring workflows, one per ${path.join(skills, "<name>", "SKILL.md")} in the standard SKILL.md format. They load automatically as available skills across sessions.`,
    "Read, write, reorganize and delete anything in it whenever it helps. Keep files small and well named so grep finds them. Don't use it for throwaway scratch work.",
  ].join("\n")

const maintenance = (
  directory: string,
  skills: string,
  transcripts: string,
) => `Daily memory maintenance. Nobody is watching; don't ask questions.

Your workspace is ${directory}, with memory/ (including memory/projects/ for project-specific memories when helpful), docs/ and scripts/ folders, plus the skills you wrote for the user in ${skills}, one per <name>/SKILL.md, which load automatically. Below are the conversations the user had since the last run (user and assistant text only, long messages cut).

1. Pick up anything worth remembering that isn't saved yet: preferences, facts about the user and the people and things in their life, decisions, corrections, recurring tasks. Keep project-specific details in memory/projects/ when they only apply to a particular project. Skip one-off details and anything already saved.
2. Update what changed and delete what's stale or wrong.
3. Reorganize: merge duplicates, split files that grew too big, rename unclear files, keep the layout easy to grep.
4. Keep skills accurate and working: fix steps, paths and commands that changed, and turn recurring workflows into skills.

Work only inside ${directory} and ${skills}. Finish with a short summary of what you added, changed and removed.

<conversations>
${transcripts}
</conversations>`

export const Plugin = define({
  id: "opencode.home-memory",
  effect: Effect.fn("HomeMemoryPlugin")(function* (ctx) {
    if (!(yield* Flag.enabled("home_memory"))) return
    const environment = yield* Effect.serviceOption(Environment.Service)
    if (Option.isSome(environment) && !environment.value.local) return
    const global = yield* Global.Service
    const fs = yield* FSUtil.Service
    const directory = path.join(global.data, "memory")
    const skills = path.join(global.config, "skills")
    const prepareLock = lockFor(prepareLocks, directory)
    const maintenanceLock = lockFor(maintenanceLocks, directory)

    yield* prepareLock
      .withPermit(
        Effect.gen(function* () {
          yield* Effect.forEach(
            [
              path.join(directory, "memory"),
              path.join(directory, "memory", "projects"),
              path.join(directory, "docs"),
              path.join(directory, "scripts"),
              skills,
            ],
            (target) => fs.ensureDir(target),
            { discard: true },
          )
          const entries = yield* fs.readDirectory(directory).pipe(Effect.orElseSucceed(() => [] as string[]))
          yield* Effect.forEach(
            entries.filter((name) => LEGACY_PROJECT_ID.test(name)).toSorted(),
            (name) =>
              Effect.gen(function* () {
                const source = path.join(directory, name)
                if (!(yield* fs.isDir(source))) return
                yield* copyMissing(fs, source, directory)
                yield* fs.remove(source, { recursive: true })
              }),
            { discard: true },
          )
        }),
      )
      .pipe(Effect.catchCause((cause) => Effect.logWarning("failed to prepare memory folders", { cause })))

    yield* ctx.reference.transform((editor) => {
      editor.add(
        "memory",
        Reference.LocalSource.make({
          type: "local",
          path: AbsolutePath.make(directory),
          description: description(directory, skills),
        }),
      )
    })

    // Locations unload when idle, so this runs at most daily while any local location is active.
    const tick = runMaintenance({
      storage: ctx.storage,
      session: ctx.session,
      directory,
      skills,
      home: AbsolutePath.make(global.home),
      lock: maintenanceLock,
    }).pipe(Effect.catchCause((cause) => Effect.logWarning("memory maintenance failed", { cause })))

    yield* tick.pipe(Effect.andThen(Effect.sleep("1 hour")), Effect.forever, Effect.forkScoped)
  }),
})

function copyMissing(fs: FSUtil.Interface, from: string, to: string): Effect.Effect<void, FSUtil.Error> {
  return Effect.gen(function* () {
    const entries = yield* fs.readDirectory(from)
    yield* Effect.forEach(
      entries,
      (name) =>
        Effect.gen(function* () {
          const source = path.join(from, name)
          const target = path.join(to, name)
          const info = yield* fs.stat(source).pipe(Effect.option)
          if (Option.isNone(info)) return
          if (info.value.type === "Directory") return yield* copyMissing(fs, source, target)
          if (info.value.type !== "File" || (yield* fs.existsSafe(target))) return
          yield* fs.ensureDir(path.dirname(target))
          yield* fs.copyFile(source, target)
        }),
      { discard: true },
    )
  })
}

function transcript(title: string, directory: string, messages: readonly SessionMessage.Info[]) {
  const lines = messages.flatMap((message) => {
    if (message.type === "user") return [`user: ${cut(message.text)}`]
    if (message.type !== "assistant") return []
    const text = message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("")
    return text.length === 0 ? [] : [`assistant: ${cut(text)}`]
  })
  if (!lines.some((line) => line.startsWith("user: "))) return ""
  const body = lines.join("\n")
  return `<conversation title="${title.replaceAll('"', "'")}" directory="${directory.replaceAll('"', "'")}">\n${body.length > SESSION_LIMIT ? body.slice(-SESSION_LIMIT) : body}\n</conversation>`
}

export interface MaintenanceStorage {
  readonly get: (key: string) => Effect.Effect<unknown, unknown>
  readonly set: (key: string, value: Schema.Json) => Effect.Effect<void, unknown>
  readonly remove: (key: string) => Effect.Effect<void, unknown>
  readonly scan: (options: {
    readonly prefix: string
    readonly limit?: number
  }) => Effect.Effect<{ readonly entries: ReadonlyArray<{ readonly key: string; readonly value: unknown }> }, unknown>
}

export interface MaintenanceSession {
  readonly list: (input: {
    readonly parentID: null
    readonly order: "desc"
    readonly limit: number
  }) => Effect.Effect<
    {
      readonly data: ReadonlyArray<{
        readonly id: SessionID
        readonly title?: string | undefined
        readonly location: { readonly directory: string }
        readonly metadata?: Readonly<Record<string, unknown>> | undefined
        readonly time: { readonly updated: DateTime.Utc }
      }>
    },
    unknown
  >
  readonly context: (input: { readonly sessionID: SessionID }) => Effect.Effect<ReadonlyArray<SessionMessage.Info>, unknown>
  readonly create: (input: {
    readonly title: string
    readonly location: { readonly directory: AbsolutePath }
    readonly metadata: Readonly<Record<string, Schema.Json>>
  }) => Effect.Effect<{ readonly id: SessionID }, unknown>
  readonly update: (input: { readonly sessionID: SessionID; readonly archived: boolean }) => Effect.Effect<unknown, unknown>
  readonly prompt: (input: {
    readonly sessionID: SessionID
    readonly text: string
    readonly delivery: "queue"
  }) => Effect.Effect<unknown, unknown>
}

export function runMaintenance(deps: {
  readonly storage: MaintenanceStorage
  readonly session: MaintenanceSession
  readonly directory: string
  readonly skills: string
  readonly home: AbsolutePath
  readonly lock?: Semaphore.Semaphore
}) {
  const loadState = Effect.gen(function* () {
    const current = decodeState(yield* deps.storage.get(STATE)).pipe(Option.getOrUndefined)
    if (current) return current
    const legacy = yield* deps.storage.scan({ prefix: "state/", limit: 10 })
    const migrated = legacy.entries
      .flatMap((entry) => {
        const parsed = decodeState(entry.value).pipe(Option.getOrUndefined)
        return parsed ? [parsed] : []
      })
      .toSorted((left, right) => right.last - left.last)[0]
    if (!migrated) return undefined
    yield* deps.storage.set(STATE, migrated)
    yield* Effect.forEach(
      legacy.entries.filter((entry) => entry.key !== STATE),
      (entry) => deps.storage.remove(entry.key),
      { discard: true },
    )
    return migrated
  })

  const createMaintenanceSession = Effect.fnUntraced(function* () {
    const created = yield* deps.session.create({
      title: "Memory maintenance",
      location: { directory: deps.home },
      metadata: { [MAINTENANCE_METADATA_KEY]: true },
    })
    yield* deps.session.update({ sessionID: created.id, archived: true })
    return created.id
  })

  const collect = Effect.fnUntraced(function* (since: number, exclude: SessionID | undefined) {
    const page = yield* deps.session.list({
      parentID: null,
      order: "desc",
      limit: 100,
    })
    const recent = page.data.filter(
      (session) =>
        session.id !== exclude &&
        !isMaintenanceSession(session.metadata) &&
        DateTime.toEpochMillis(session.time.updated) > since,
    )
    const sections = yield* Effect.forEach(recent, (session) =>
      deps.session.context({ sessionID: session.id }).pipe(
        Effect.map((messages) => transcript(session.title ?? session.id, session.location.directory, messages)),
        Effect.orElseSucceed(() => ""),
      ),
    )
    return sections
      .filter((section) => section.length > 0)
      .reduce((all, section) => (all.length + section.length > TOTAL_LIMIT ? all : `${all}${section}\n\n`), "")
      .trim()
  })

  const body = Effect.gen(function* () {
    const now = yield* Clock.currentTimeMillis
    const state = yield* loadState
    // The first run only marks where to start, since there's nothing to maintain yet.
    if (!state) return yield* deps.storage.set(STATE, { last: now })
    if (now - state.last < DAY) return
    const transcripts = yield* collect(state.last, state.session)
    if (transcripts.length === 0) return yield* deps.storage.set(STATE, { ...state, last: now })
    const session = yield* createMaintenanceSession()
    yield* deps.session.prompt({
      sessionID: session,
      text: maintenance(deps.directory, deps.skills, transcripts),
      delivery: "queue",
    })
    // Commit the watermark only after the prompt is accepted so a failed run retries on the next tick.
    yield* deps.storage.set(STATE, { session, last: now })
  })

  return deps.lock ? deps.lock.withPermit(body) : body
}

export function isMaintenanceSession(metadata: Readonly<Record<string, unknown>> | undefined): boolean {
  return metadata?.[MAINTENANCE_METADATA_KEY] === true
}

export function cut(text: string) {
  if (text.length <= MESSAGE_LIMIT) return text
  return `${text.slice(0, MESSAGE_HEAD_LIMIT)}\n[cut]\n${text.slice(-MESSAGE_TAIL_LIMIT)}`
}
