import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { EventTable } from "@opencode/core/event/sql"
import { Form } from "@opencode/core/form"
import { LocationServiceMap } from "@opencode/core/location-services"
import { Permission } from "@opencode/core/permission"
import { Session } from "@opencode/core/session"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionInboxTable, SessionMessageTable, SessionPartTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { asc, eq } from "drizzle-orm"
import { Context, Effect, Option } from "effect"
import type { ModelSlice } from "../compose"
import { eventBusSimpleSlice } from "../event-bus/simple"
import {
  awaitSettledFibers,
  ensureInteractionsSeed,
  getLocationTracker,
  startFormAsk,
  startPermissionAssert,
} from "../interactions/app"
import { interactionsSimpleSlice } from "../interactions/simple"
import { locationLifecycleSimpleSlice } from "../location-lifecycle/simple"
import {
  getShTracker,
  resolveShSessionId,
  SH_BASE_SLOTS,
  SH_DIRS,
  shBaseSessionId,
  type SessionHistoryApp,
  type ShBaseSlot,
  type ShDirSlot,
} from "./app"

const SH_AGENT_ID = Agent.ID.make("sh-agent-detailed")
const SH_RULES: Permission.Ruleset = [{ action: "sh-op", resource: "*", effect: "ask" }]
const SH_PERM_PREFIX = "per_sh_d_"
const SH_FORM_PREFIX = "frm_sh_d_"
const SH_MISSING_ID = SessionSchema.ID.make("ses_sh_missing")
const FORK_ALIASES = ["fork_sh_0", "fork_sh_1"] as const

export type SessionHistoryDetailedAction =
  | { readonly op: "create"; readonly slot: ShBaseSlot; readonly dirSlot: ShDirSlot; readonly title: string }
  | { readonly op: "rename"; readonly alias: string; readonly title: string }
  | { readonly op: "renameMissing" }
  | {
      readonly op: "appendPrompt"
      readonly alias: string
      readonly text: string
      readonly promote: boolean
    }
  | { readonly op: "archive"; readonly alias: string }
  | { readonly op: "unarchive"; readonly alias: string }
  | { readonly op: "stageRevert"; readonly alias: string; readonly msgIndex: number }
  | { readonly op: "clearRevert"; readonly alias: string }
  | { readonly op: "commitRevert"; readonly alias: string }
  | {
      readonly op: "fork"
      readonly parentAlias: string
      readonly mode: "latest" | "before"
      readonly beforeIndex: number
    }
  | { readonly op: "forkEmpty"; readonly alias: string }
  | { readonly op: "openInteraction"; readonly alias: string; readonly kind: "perm" | "form" }
  | { readonly op: "move"; readonly alias: string; readonly targetDir: ShDirSlot }
  | { readonly op: "moveMissing"; readonly alias: string }
  | { readonly op: "compact"; readonly alias: string; readonly compactSeq: number }
  | { readonly op: "remove"; readonly alias: string }

interface TrackedDetailedSession {
  readonly alias: string
  readonly isFork: boolean
  readonly forkParentAlias: string | null
  title: string
  dirSlot: ShDirSlot
  archived: boolean
  hasStagedRevert: boolean
  compacted: boolean
  lastMessageCount: number
  lastInboxCount: number
  lastCompletedCompactions: number
  minEventCount: number
}

interface RestartCheckpoint {
  readonly alias: string
  readonly title: string
  readonly dirSlot: ShDirSlot
  readonly archived: boolean
  readonly hasStagedRevert: boolean
  readonly messageCount: number
  readonly inboxCount: number
  readonly completedCompactions: number
  readonly forkParentAlias: string | null
}

export interface SessionHistoryDetailedState {
  live: Record<string, TrackedDetailedSession>
  removedAliases: string[]
  titleCounter: number
  msgCounter: number
  compactCounter: number
  restartCheckpoints: Record<string, RestartCheckpoint>
}

export interface DetailedSessionSnap {
  readonly alias: string
  readonly storePresent: boolean
  readonly storeTitle: string | null
  readonly storeDirSlot: ShDirSlot | null
  readonly storeArchived: boolean
  readonly storeRevertMsgId: string | null
  readonly storeForkParentAlias: string | null
  readonly tableRowCount: number
  readonly tableTitle: string | null
  readonly tableDirSlot: ShDirSlot | null
  readonly messageCount: number
  readonly userTexts: string[]
  readonly messageSeqs: number[]
  readonly completedCompactions: number
  readonly contextReadable: boolean
  readonly partRowCount: number
  readonly inboxCount: number
  readonly eventCount: number
  readonly eventSeqs: number[]
  readonly pendingPermsByDir: Record<ShDirSlot, number>
  readonly pendingFormsByDir: Record<ShDirSlot, number>
}

export interface SessionHistoryDetailedSnap {
  readonly sessions: Record<string, DetailedSessionSnap>
}

function errorTagOf(error: unknown): string {
  if (typeof error === "object" && error !== null && "_tag" in error) {
    return String((error as { readonly _tag: unknown })._tag)
  }
  return String(error)
}

function settleTrackedFibersForSession(
  permission: Permission.Interface,
  sessionID: SessionSchema.ID,
): Effect.Effect<number> {
  const tracker = getLocationTracker(permission)
  const fibers = [
    ...Array.from(tracker.perms.values())
      .filter((p) => p.id.startsWith(SH_PERM_PREFIX) && p.session === sessionID)
      .map((p) => p.fiber),
    ...Array.from(tracker.forms.values())
      .filter((f) => f.id.startsWith(SH_FORM_PREFIX) && f.session === sessionID)
      .map((f) => f.fiber),
  ]
  return awaitSettledFibers(fibers)
}

type DetailedReply =
  | {
      readonly op: "create"
      readonly alias: string
      readonly ok: boolean
      readonly adopted: boolean
      readonly title: string | null
      readonly dirSlot: ShDirSlot | null
      readonly archived: boolean
      readonly prevTitle: string | null
      readonly prevMsgCount: number
      readonly afterMsgCount: number
    }
  | {
      readonly op: "rename"
      readonly alias: string
      readonly title: string
      readonly ok: boolean
      readonly errorTag: string | null
    }
  | { readonly op: "renameMissing"; readonly ok: boolean; readonly errorTag: string | null }
  | {
      readonly op: "appendPrompt"
      readonly alias: string
      readonly text: string
      readonly promote: boolean
      readonly ok: boolean
      readonly errorTag: string | null
    }
  | { readonly op: "archive"; readonly alias: string; readonly ok: boolean; readonly errorTag: string | null }
  | { readonly op: "unarchive"; readonly alias: string; readonly ok: boolean; readonly errorTag: string | null }
  | {
      readonly op: "stageRevert"
      readonly alias: string
      readonly ok: boolean
      readonly errorTag: string | null
      readonly beforeCount: number
      readonly afterCount: number
      readonly revertSet: boolean
    }
  | {
      readonly op: "clearRevert"
      readonly alias: string
      readonly ok: boolean
      readonly errorTag: string | null
      readonly beforeCount: number
      readonly afterCount: number
      readonly revertCleared: boolean
    }
  | {
      readonly op: "commitRevert"
      readonly alias: string
      readonly ok: boolean
      readonly errorTag: string | null
      readonly hadRevert: boolean
      readonly beforeCount: number
      readonly afterCount: number
      readonly revertCleared: boolean
    }
  | {
      readonly op: "fork"
      readonly parentAlias: string
      readonly childAlias: string | null
      readonly ok: boolean
      readonly errorTag: string | null
      readonly expectedChildTexts: string[]
      readonly actualChildTexts: string[]
      readonly parentTextsBefore: string[]
      readonly parentTextsAfter: string[]
      readonly childDirSlot: ShDirSlot | null
      readonly childTitle: string | null
    }
  | { readonly op: "forkEmpty"; readonly alias: string; readonly ok: boolean; readonly errorTag: string | null }
  | {
      readonly op: "openInteraction"
      readonly alias: string
      readonly kind: "perm" | "form"
      readonly ok: boolean
      readonly outcome: string
    }
  | {
      readonly op: "move"
      readonly alias: string
      readonly targetDir: ShDirSlot
      readonly ok: boolean
      readonly errorTag: string | null
      readonly dirSlotAfter: ShDirSlot | null
      readonly msgCountBefore: number
      readonly msgCountAfter: number
      readonly inboxCountBefore: number
      readonly inboxCountAfter: number
      readonly oldDirHungFibers: number
      readonly oldDirRemainingPerms: number
      readonly oldDirRemainingForms: number
    }
  | {
      readonly op: "moveMissing"
      readonly alias: string
      readonly ok: boolean
      readonly errorTag: string | null
      readonly dirSlotBefore: ShDirSlot | null
      readonly dirSlotAfter: ShDirSlot | null
    }
  | {
      readonly op: "compact"
      readonly alias: string
      readonly ok: boolean
      readonly errorTag: string | null
      readonly afterUserCount: number
      readonly completedCompactionsAfter: number
      readonly contextReadable: boolean
    }
  | {
      readonly op: "remove"
      readonly alias: string
      readonly ok: boolean
      readonly errorTag: string | null
      readonly hungFibers: number
      readonly remainingPerms: number
      readonly remainingForms: number
    }

function allTrackedAliases(state: SessionHistoryDetailedState): string[] {
  const set = new Set<string>()
  for (const slot of SH_BASE_SLOTS) set.add(shBaseSessionId(slot))
  for (const alias of FORK_ALIASES) {
    if (state.live[alias] || state.removedAliases.includes(alias)) {
      set.add(alias)
    }
  }
  return Array.from(set).sort()
}

export const sessionHistoryDetailedSlice: ModelSlice<
  SessionHistoryApp,
  SessionHistoryDetailedAction,
  SessionHistoryDetailedState,
  SessionHistoryDetailedSnap,
  "detailed"
> = {
  name: "session-history",
  tier: "detailed",
  deps: [eventBusSimpleSlice, interactionsSimpleSlice, locationLifecycleSimpleSlice],
  state: () => ({
    live: {},
    removedAliases: [],
    titleCounter: 1,
    msgCounter: 1,
    compactCounter: 1,
    restartCheckpoints: {},
  }),
  choices: ({ state, snap }) => {
    const out: Choice<SessionHistoryDetailedAction>[] = []

    // Base session create / adopt
    for (const slot of SH_BASE_SLOTS) {
      const alias = shBaseSessionId(slot)
      const exists = state.live[alias] !== undefined
      out.push(
        choice(
          {
            op: "create",
            slot,
            dirSlot: slot === 2 ? "sh-dir-1" : "sh-dir-0",
            title: `SHD-${slot}-t${state.titleCounter}`,
          },
          exists ? 2 : 5,
        ),
      )
    }

    // Negative test: rename non-existent session
    out.push(choice({ op: "renameMissing" }, 1))

    const liveEntries = Object.values(state.live)
    const forkCount = FORK_ALIASES.filter((a) => state.live[a] !== undefined).length

    for (const entry of liveEntries) {
      const s = snap.sessions[entry.alias]
      const msgCount = s?.messageCount ?? 0
      const inboxCount = s?.inboxCount ?? 0
      const hasStagedRevert = s?.storeRevertMsgId !== null && s?.storeRevertMsgId !== undefined
      const curDir = s?.storeDirSlot ?? entry.dirSlot

      out.push(choice({ op: "rename", alias: entry.alias, title: `SHD-r${state.titleCounter}` }, 2))

      if (msgCount + inboxCount < 5) {
        out.push(
          choice(
            {
              op: "appendPrompt",
              alias: entry.alias,
              text: `msg-${state.msgCounter}`,
              promote: true,
            },
            4,
          ),
        )
        out.push(
          choice(
            {
              op: "appendPrompt",
              alias: entry.alias,
              text: `inb-${state.msgCounter}`,
              promote: false,
            },
            2,
          ),
        )
      }

      out.push(choice({ op: "archive", alias: entry.alias }, entry.archived ? 1 : 2))
      out.push(choice({ op: "unarchive", alias: entry.alias }, entry.archived ? 2 : 1))

      // Revert operations
      if (msgCount >= 1) {
        const targetIdx = msgCount >= 2 ? msgCount - 2 : 0
        out.push(choice({ op: "stageRevert", alias: entry.alias, msgIndex: targetIdx }, hasStagedRevert ? 1 : 3))
      }
      if (hasStagedRevert) {
        out.push(choice({ op: "clearRevert", alias: entry.alias }, 3))
        out.push(choice({ op: "commitRevert", alias: entry.alias }, 3))
      }

      // Fork operations
      if (msgCount >= 1 && forkCount < FORK_ALIASES.length) {
        out.push(choice({ op: "fork", parentAlias: entry.alias, mode: "latest", beforeIndex: 0 }, 2))
        if (msgCount >= 2) {
          out.push(choice({ op: "fork", parentAlias: entry.alias, mode: "before", beforeIndex: msgCount - 1 }, 2))
        }
      }
      if (msgCount === 0) {
        out.push(choice({ op: "forkEmpty", alias: entry.alias }, 1))
      }

      // Interactions on the session's location (to test settlement on move/remove)
      const permsHere = s?.pendingPermsByDir[curDir] ?? 0
      const formsHere = s?.pendingFormsByDir[curDir] ?? 0
      if (permsHere < 2) {
        out.push(choice({ op: "openInteraction", alias: entry.alias, kind: "perm" }, 2))
      }
      if (formsHere < 2) {
        out.push(choice({ op: "openInteraction", alias: entry.alias, kind: "form" }, 2))
      }

      // Move between sh-dir-0 and sh-dir-1
      const otherDir: ShDirSlot = curDir === "sh-dir-0" ? "sh-dir-1" : "sh-dir-0"
      out.push(choice({ op: "move", alias: entry.alias, targetDir: otherDir }, 3))
      out.push(choice({ op: "moveMissing", alias: entry.alias }, 1))

      // Compaction (when session has >= 1 projected user message, no staged revert, and hasn't compacted too many times)
      if ((s?.userTexts.length ?? 0) >= 1 && !hasStagedRevert && (s?.completedCompactions ?? 0) < 2) {
        out.push(choice({ op: "compact", alias: entry.alias, compactSeq: state.compactCounter }, 2))
      }

      // Remove
      out.push(choice({ op: "remove", alias: entry.alias }, 2))
    }

    return out
  },
  act: async (app, action): Promise<DetailedReply> => {
    const tracker = getShTracker(app)

    if (action.op === "create") {
      const sessionID = shBaseSessionId(action.slot)
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const store = yield* SessionStore.Service
          const before = yield* store.get(sessionID)
          const beforeMsgs = before ? yield* store.messages({ sessionID, order: "asc" }) : []
          const info = yield* sessions.create({
            id: sessionID,
            location: app.shRef(action.dirSlot),
            title: action.title,
          })
          const afterMsgs = yield* store.messages({ sessionID, order: "asc" })
          return {
            op: "create" as const,
            alias: sessionID,
            ok: true,
            adopted: before !== undefined,
            title: info.title ?? null,
            dirSlot: app.shDirSlotFor(info.location.directory) ?? null,
            archived: info.time.archived !== undefined,
            prevTitle: before?.title ?? null,
            prevMsgCount: beforeMsgs.length,
            afterMsgCount: afterMsgs.length,
          }
        }),
      )
    }

    if (action.op === "renameMissing") {
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(sessions.rename({ sessionID: SH_MISSING_ID, title: "nope" }))
          return {
            op: "renameMissing" as const,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? errorTagOf(res.failure) : null,
          }
        }),
      )
    }

    if (action.op === "rename") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) {
        return { op: "rename", alias: action.alias, title: action.title, ok: false, errorTag: "Session.NotFoundError" }
      }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(sessions.rename({ sessionID, title: action.title }))
          return {
            op: "rename" as const,
            alias: action.alias,
            title: action.title,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? errorTagOf(res.failure) : null,
          }
        }),
      )
    }

    if (action.op === "appendPrompt") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) {
        return {
          op: "appendPrompt",
          alias: action.alias,
          text: action.text,
          promote: action.promote,
          ok: false,
          errorTag: "Session.NotFoundError",
        }
      }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const { db } = yield* Database.Service
          const bus = yield* Bus.Service
          const safeAlias = action.alias.replaceAll("-", "_")
          const msgID = SessionMessage.ID.make(`msg_${safeAlias}_${action.text.replaceAll("-", "_")}`)
          const res = yield* Effect.result(
            sessions.prompt({
              sessionID,
              id: msgID,
              text: action.text,
              resume: false,
            }),
          )
          if (res._tag !== "Success") {
            return {
              op: "appendPrompt" as const,
              alias: action.alias,
              text: action.text,
              promote: action.promote,
              ok: false,
              errorTag: errorTagOf(res.failure),
            }
          }
          if (action.promote) {
            yield* SessionInbox.promote(db, bus, sessionID, "steer").pipe(Effect.ignore)
          }
          return {
            op: "appendPrompt" as const,
            alias: action.alias,
            text: action.text,
            promote: action.promote,
            ok: true,
            errorTag: null,
          }
        }),
      )
    }

    if (action.op === "archive") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) return { op: "archive", alias: action.alias, ok: false, errorTag: "Session.NotFoundError" }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(sessions.archive(sessionID))
          return {
            op: "archive" as const,
            alias: action.alias,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? errorTagOf(res.failure) : null,
          }
        }),
      )
    }

    if (action.op === "unarchive") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) return { op: "unarchive", alias: action.alias, ok: false, errorTag: "Session.NotFoundError" }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(sessions.unarchive(sessionID))
          return {
            op: "unarchive" as const,
            alias: action.alias,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? errorTagOf(res.failure) : null,
          }
        }),
      )
    }

    if (action.op === "stageRevert") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) {
        return {
          op: "stageRevert",
          alias: action.alias,
          ok: false,
          errorTag: "Session.NotFoundError",
          beforeCount: 0,
          afterCount: 0,
          revertSet: false,
        }
      }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const store = yield* SessionStore.Service
          const beforeMsgs = yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
          const target = beforeMsgs[Math.min(action.msgIndex, Math.max(0, beforeMsgs.length - 1))]
          if (!target) {
            return {
              op: "stageRevert" as const,
              alias: action.alias,
              ok: false,
              errorTag: "Session.MessageNotFoundError",
              beforeCount: beforeMsgs.length,
              afterCount: beforeMsgs.length,
              revertSet: false,
            }
          }
          const res = yield* Effect.result(sessions.revert.stage({ sessionID, messageID: target.id, files: false }))
          const afterInfo = yield* store.get(sessionID)
          const afterMsgs = afterInfo
            ? yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
            : []
          return {
            op: "stageRevert" as const,
            alias: action.alias,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? errorTagOf(res.failure) : null,
            beforeCount: beforeMsgs.length,
            afterCount: afterMsgs.length,
            revertSet: afterInfo?.revert?.messageID === target.id,
          }
        }),
      )
    }

    if (action.op === "clearRevert") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) {
        return {
          op: "clearRevert",
          alias: action.alias,
          ok: false,
          errorTag: "Session.NotFoundError",
          beforeCount: 0,
          afterCount: 0,
          revertCleared: false,
        }
      }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const store = yield* SessionStore.Service
          const beforeMsgs = yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
          const res = yield* Effect.result(sessions.revert.clear(sessionID))
          const afterInfo = yield* store.get(sessionID)
          const afterMsgs = afterInfo
            ? yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
            : []
          return {
            op: "clearRevert" as const,
            alias: action.alias,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? errorTagOf(res.failure) : null,
            beforeCount: beforeMsgs.length,
            afterCount: afterMsgs.length,
            revertCleared: afterInfo?.revert === undefined,
          }
        }),
      )
    }

    if (action.op === "commitRevert") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) {
        return {
          op: "commitRevert",
          alias: action.alias,
          ok: false,
          errorTag: "Session.NotFoundError",
          hadRevert: false,
          beforeCount: 0,
          afterCount: 0,
          revertCleared: false,
        }
      }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const store = yield* SessionStore.Service
          const beforeInfo = yield* store.get(sessionID)
          const hadRevert = beforeInfo?.revert !== undefined
          const beforeMsgs = beforeInfo
            ? yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
            : []
          const res = yield* Effect.result(sessions.revert.commit(sessionID))
          const afterInfo = yield* store.get(sessionID)
          const afterMsgs = afterInfo
            ? yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
            : []
          return {
            op: "commitRevert" as const,
            alias: action.alias,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? errorTagOf(res.failure) : null,
            hadRevert,
            beforeCount: beforeMsgs.length,
            afterCount: afterMsgs.length,
            revertCleared: afterInfo?.revert === undefined,
          }
        }),
      )
    }

    if (action.op === "forkEmpty") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) {
        return { op: "forkEmpty", alias: action.alias, ok: false, errorTag: "Session.NotFoundError" }
      }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(sessions.fork({ sessionID }))
          return {
            op: "forkEmpty" as const,
            alias: action.alias,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? errorTagOf(res.failure) : null,
          }
        }),
      )
    }

    if (action.op === "fork") {
      const parentID = resolveShSessionId(app, action.parentAlias)
      if (!parentID) {
        return {
          op: "fork",
          parentAlias: action.parentAlias,
          childAlias: null,
          ok: false,
          errorTag: "Session.NotFoundError",
          expectedChildTexts: [],
          actualChildTexts: [],
          parentTextsBefore: [],
          parentTextsAfter: [],
          childDirSlot: null,
          childTitle: null,
        }
      }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const store = yield* SessionStore.Service
          const parentMsgsBefore = yield* store
            .messages({ sessionID: parentID, order: "asc" })
            .pipe(Effect.orElseSucceed(() => []))
          const parentTextsBefore = parentMsgsBefore.flatMap((m) => (m.type === "user" ? [m.text] : []))
          const beforeTarget =
            action.mode === "before" && parentMsgsBefore.length > 0
              ? parentMsgsBefore[Math.min(action.beforeIndex, parentMsgsBefore.length - 1)]
              : undefined
          const expectedSlice = beforeTarget
            ? parentMsgsBefore.slice(
                0,
                parentMsgsBefore.findIndex((m) => m.id === beforeTarget.id),
              )
            : parentMsgsBefore
          const expectedChildTexts = expectedSlice
            .filter((m): m is SessionMessage.User => m.type === "user")
            .map((m) => m.text)

          const res = yield* Effect.result(
            sessions.fork({
              sessionID: parentID,
              ...(beforeTarget ? { before: beforeTarget.id } : {}),
            }),
          )
          if (res._tag !== "Success") {
            return {
              op: "fork" as const,
              parentAlias: action.parentAlias,
              childAlias: null,
              ok: false,
              errorTag: errorTagOf(res.failure),
              expectedChildTexts,
              actualChildTexts: [],
              parentTextsBefore,
              parentTextsAfter: parentTextsBefore,
              childDirSlot: null,
              childTitle: null,
            }
          }
          const forked = res.success
          const freeAlias = FORK_ALIASES.find((a) => !tracker.forkAliasToId.has(a))
          const childAlias = freeAlias ?? `fork_sh_extra_${tracker.nextForkIndex}`
          tracker.nextForkIndex += 1
          tracker.forkAliasToId.set(childAlias, forked.id)
          tracker.idToForkAlias.set(forked.id, childAlias)

          const childMsgs = yield* store.messages({ sessionID: forked.id, order: "asc" })
          const actualChildTexts = childMsgs
            .filter((m): m is SessionMessage.User => m.type === "user")
            .map((m) => m.text)
          const parentMsgsAfter = yield* store
            .messages({ sessionID: parentID, order: "asc" })
            .pipe(Effect.orElseSucceed(() => []))
          const parentTextsAfter = parentMsgsAfter.flatMap((m) => (m.type === "user" ? [m.text] : []))

          return {
            op: "fork" as const,
            parentAlias: action.parentAlias,
            childAlias,
            ok: true,
            errorTag: null,
            expectedChildTexts,
            actualChildTexts,
            parentTextsBefore,
            parentTextsAfter,
            childDirSlot: app.shDirSlotFor(forked.location.directory) ?? null,
            childTitle: forked.title ?? null,
          }
        }),
      )
    }

    if (action.op === "openInteraction") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) {
        return { op: "openInteraction", alias: action.alias, kind: action.kind, ok: false, outcome: "missing" }
      }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const store = yield* SessionStore.Service
          const map = yield* LocationServiceMap.Service
          const info = yield* store.get(sessionID)
          if (!info) {
            return {
              op: "openInteraction" as const,
              alias: action.alias,
              kind: action.kind,
              ok: false,
              outcome: "missing",
            }
          }
          const context = yield* map.contextEffect(info.location).pipe(Effect.scoped)
          const seed = ensureInteractionsSeed({
            sessions: [sessionID],
            agentID: SH_AGENT_ID,
            rules: SH_RULES,
          })

          if (action.kind === "perm") {
            const id = Permission.ID.make(`${SH_PERM_PREFIX}${tracker.nextPermSeq}`)
            tracker.nextPermSeq += 1
            const res = yield* Effect.gen(function* () {
              yield* seed
              return yield* startPermissionAssert({
                id,
                session: sessionID,
                request: {
                  sessionID,
                  agent: SH_AGENT_ID,
                  action: "sh-op",
                  resources: ["sh-resource"],
                },
              })
            }).pipe(Effect.provideContext(context))
            return {
              op: "openInteraction" as const,
              alias: action.alias,
              kind: "perm" as const,
              ok: true,
              outcome: res.outcome,
            }
          }

          const id = Form.ID.make(`${SH_FORM_PREFIX}${tracker.nextFormSeq}`)
          tracker.nextFormSeq += 1
          const res = yield* Effect.gen(function* () {
            yield* seed
            return yield* startFormAsk({
              id,
              session: sessionID,
              form: {
                sessionID,
                title: `SH Form ${id}`,
                fields: [{ key: "note", type: "string", required: true }],
              },
            })
          }).pipe(Effect.provideContext(context))
          return {
            op: "openInteraction" as const,
            alias: action.alias,
            kind: "form" as const,
            ok: true,
            outcome: res.outcome,
          }
        }),
      )
    }

    if (action.op === "moveMissing") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) {
        return {
          op: "moveMissing",
          alias: action.alias,
          ok: false,
          errorTag: "Session.NotFoundError",
          dirSlotBefore: null,
          dirSlotAfter: null,
        }
      }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const store = yield* SessionStore.Service
          const before = yield* store.get(sessionID)
          const res = yield* Effect.result(sessions.move({ sessionID, directory: app.shMissingDir() }))
          const after = yield* store.get(sessionID)
          return {
            op: "moveMissing" as const,
            alias: action.alias,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? errorTagOf(res.failure) : null,
            dirSlotBefore: before ? (app.shDirSlotFor(before.location.directory) ?? null) : null,
            dirSlotAfter: after ? (app.shDirSlotFor(after.location.directory) ?? null) : null,
          }
        }),
      )
    }

    if (action.op === "move") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) {
        return {
          op: "move",
          alias: action.alias,
          targetDir: action.targetDir,
          ok: false,
          errorTag: "Session.NotFoundError",
          dirSlotAfter: null,
          msgCountBefore: 0,
          msgCountAfter: 0,
          inboxCountBefore: 0,
          inboxCountAfter: 0,
          oldDirHungFibers: 0,
          oldDirRemainingPerms: 0,
          oldDirRemainingForms: 0,
        }
      }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const store = yield* SessionStore.Service
          const map = yield* LocationServiceMap.Service
          const { db } = yield* Database.Service
          const before = yield* store.get(sessionID)
          if (!before) {
            return {
              op: "move" as const,
              alias: action.alias,
              targetDir: action.targetDir,
              ok: false,
              errorTag: "Session.NotFoundError",
              dirSlotAfter: null,
              msgCountBefore: 0,
              msgCountAfter: 0,
              inboxCountBefore: 0,
              inboxCountAfter: 0,
              oldDirHungFibers: 0,
              oldDirRemainingPerms: 0,
              oldDirRemainingForms: 0,
            }
          }
          const oldRef = before.location
          const oldCtxOpt = yield* map.contextEffectOption(oldRef).pipe(Effect.scoped)
          const msgCountBefore = (yield* store
            .messages({ sessionID, order: "asc" })
            .pipe(Effect.orElseSucceed(() => []))).length
          const inboxCountBefore = (yield* db
            .select({ id: SessionInboxTable.id })
            .from(SessionInboxTable)
            .where(eq(SessionInboxTable.session_id, sessionID))
            .all()
            .pipe(Effect.orDie)).length

          const targetRef = app.shRef(action.targetDir)
          const res = yield* Effect.result(sessions.move({ sessionID, directory: targetRef.directory }))
          const after = yield* store.get(sessionID)
          const msgCountAfter = after
            ? (yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))).length
            : 0
          const inboxCountAfter = (yield* db
            .select({ id: SessionInboxTable.id })
            .from(SessionInboxTable)
            .where(eq(SessionInboxTable.session_id, sessionID))
            .all()
            .pipe(Effect.orDie)).length

          let oldDirHungFibers = 0
          let oldDirRemainingPerms = 0
          let oldDirRemainingForms = 0
          const movedToDifferentDir =
            res._tag === "Success" && oldRef.directory !== targetRef.directory && Option.isSome(oldCtxOpt)

          if (movedToDifferentDir) {
            const oldCtx = oldCtxOpt.value
            const oldPerm = Context.get(oldCtx, Permission.Service)
            const oldForms = Context.get(oldCtx, Form.Service)
            oldDirHungFibers = yield* settleTrackedFibersForSession(oldPerm, sessionID)
            oldDirRemainingPerms = (yield* oldPerm.forSession(sessionID)).filter((p) =>
              p.id.startsWith(SH_PERM_PREFIX),
            ).length
            oldDirRemainingForms = (yield* oldForms.list({ sessionID })).filter((f) =>
              f.id.startsWith(SH_FORM_PREFIX),
            ).length
          }

          return {
            op: "move" as const,
            alias: action.alias,
            targetDir: action.targetDir,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? errorTagOf(res.failure) : null,
            dirSlotAfter: after ? (app.shDirSlotFor(after.location.directory) ?? null) : null,
            msgCountBefore,
            msgCountAfter,
            inboxCountBefore,
            inboxCountAfter,
            oldDirHungFibers,
            oldDirRemainingPerms,
            oldDirRemainingForms,
          }
        }),
      )
    }

    if (action.op === "compact") {
      const sessionID = resolveShSessionId(app, action.alias)
      if (!sessionID) {
        return {
          op: "compact",
          alias: action.alias,
          ok: false,
          errorTag: "Session.NotFoundError",
          afterUserCount: 0,
          completedCompactionsAfter: 0,
          contextReadable: false,
        }
      }
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const store = yield* SessionStore.Service
          const safeAlias = action.alias.replaceAll("-", "_")
          const compactId = SessionMessage.ID.make(`msg_cmp_${safeAlias}_${action.compactSeq}`)
          const admitted = yield* Effect.result(sessions.compact({ sessionID, id: compactId }))
          if (admitted._tag !== "Success") {
            return {
              op: "compact" as const,
              alias: action.alias,
              ok: false,
              errorTag: errorTagOf(admitted.failure),
              afterUserCount: 0,
              completedCompactionsAfter: 0,
              contextReadable: false,
            }
          }
          const waited = yield* Effect.result(sessions.wait(sessionID))
          if (waited._tag !== "Success") {
            return {
              op: "compact" as const,
              alias: action.alias,
              ok: false,
              errorTag: errorTagOf(waited.failure),
              afterUserCount: 0,
              completedCompactionsAfter: 0,
              contextReadable: false,
            }
          }
          const msgs = yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
          const afterUserCount = msgs.filter((m) => m.type === "user").length
          const completedCompactionsAfter = msgs.filter(
            (m) => m.type === "compaction" && m.status === "completed",
          ).length
          const ctxRes = yield* Effect.result(sessions.context(sessionID))
          return {
            op: "compact" as const,
            alias: action.alias,
            ok: true,
            errorTag: null,
            afterUserCount,
            completedCompactionsAfter,
            contextReadable: ctxRes._tag === "Success",
          }
        }),
      )
    }

    // remove
    const sessionID = resolveShSessionId(app, action.alias)
    if (!sessionID) {
      return {
        op: "remove",
        alias: action.alias,
        ok: false,
        errorTag: "Session.NotFoundError",
        hungFibers: 0,
        remainingPerms: 0,
        remainingForms: 0,
      }
    }
    return app.runSessionHistory(
      Effect.gen(function* () {
        const sessions = yield* Session.Service
        const store = yield* SessionStore.Service
        const map = yield* LocationServiceMap.Service
        const before = yield* store.get(sessionID)
        const locCtxOpt = before ? yield* map.contextEffectOption(before.location).pipe(Effect.scoped) : Option.none()

        const res = yield* Effect.result(sessions.remove(sessionID))

        let hungFibers = 0
        let remainingPerms = 0
        let remainingForms = 0
        if (res._tag === "Success" && Option.isSome(locCtxOpt)) {
          const ctx = locCtxOpt.value
          const perm = Context.get(ctx, Permission.Service)
          const forms = Context.get(ctx, Form.Service)
          hungFibers = yield* settleTrackedFibersForSession(perm, sessionID)
          remainingPerms = (yield* perm.forSession(sessionID)).filter((p) => p.id.startsWith(SH_PERM_PREFIX)).length
          remainingForms = (yield* forms.list({ sessionID })).filter((f) => f.id.startsWith(SH_FORM_PREFIX)).length
        }

        if (res._tag === "Success" && !action.alias.startsWith("ses_sh_")) {
          // Keep mapping in forkAliasToId? No, remove alias from live map after checking snap, or keep so observe checks 0 rows!
          // Keeping forkAliasToId lets observe() verify 0 rows in all tables for the removed fork!
        }

        return {
          op: "remove" as const,
          alias: action.alias,
          ok: res._tag === "Success",
          errorTag: res._tag === "Failure" ? errorTagOf(res.failure) : null,
          hungFibers,
          remainingPerms,
          remainingForms,
        }
      }),
    )
  },
  reply: ({ state, reply, snap, emit }) => {
    const r = reply as DetailedReply

    // Clear restart checkpoints once we start mutating post-restart
    if (Object.keys(state.restartCheckpoints).length > 0) {
      state.restartCheckpoints = {}
    }

    // Keep pre-restart durability baselines synchronized from the quiet snapshot
    for (const entry of Object.values(state.live)) {
      const s = snap.sessions[entry.alias]
      if (!s?.storePresent) continue
      entry.title = s.storeTitle ?? entry.title
      entry.dirSlot = s.storeDirSlot ?? entry.dirSlot
      entry.archived = s.storeArchived
      entry.hasStagedRevert = s.storeRevertMsgId !== null
      entry.lastMessageCount = s.messageCount
      entry.lastInboxCount = s.inboxCount
      entry.lastCompletedCompactions = s.completedCompactions
    }

    if (r.op === "create") {
      state.titleCounter += 1
      if (r.adopted) {
        assert(
          r.title === r.prevTitle,
          "session-history.detailed.adopt-preserves-title",
          JSON.stringify({ alias: r.alias, prevTitle: r.prevTitle, title: r.title }),
        )
        assert(
          r.afterMsgCount >= r.prevMsgCount,
          "session-history.detailed.adopt-preserves-messages",
          JSON.stringify({ alias: r.alias, prevMsgCount: r.prevMsgCount, afterMsgCount: r.afterMsgCount }),
        )
        emit("adopt", { alias: r.alias })
        return
      }
      state.removedAliases = state.removedAliases.filter((a) => a !== r.alias)
      const s = snap.sessions[r.alias]
      if (s?.storePresent) {
        state.live[r.alias] = {
          alias: r.alias,
          isFork: false,
          forkParentAlias: null,
          title: s.storeTitle ?? r.title ?? "",
          dirSlot: s.storeDirSlot ?? r.dirSlot ?? "sh-dir-0",
          archived: s.storeArchived,
          hasStagedRevert: s.storeRevertMsgId !== null,
          compacted: s.completedCompactions > 0,
          lastMessageCount: s.messageCount,
          lastInboxCount: s.inboxCount,
          lastCompletedCompactions: s.completedCompactions,
          minEventCount: 1,
        }
      }
      emit("create", { alias: r.alias })
      return
    }

    if (r.op === "renameMissing") {
      assert(!r.ok, "session-history.detailed.rename-missing-fails", JSON.stringify(r))
      assert(
        r.errorTag === "Session.NotFoundError",
        "session-history.detailed.rename-missing-not-found",
        JSON.stringify(r),
      )
      emit("rename-missing", {})
      return
    }

    if (r.op === "rename") {
      state.titleCounter += 1
      if (r.ok && state.live[r.alias]) {
        const s = snap.sessions[r.alias]
        if (s?.storePresent && s.storeTitle !== null) {
          state.live[r.alias]!.title = s.storeTitle
        }
      }
      emit("rename", { alias: r.alias, ok: r.ok })
      return
    }

    if (r.op === "appendPrompt") {
      state.msgCounter += 1
      if (r.ok && state.live[r.alias]) {
        const s = snap.sessions[r.alias]
        if (s?.storePresent) {
          state.live[r.alias]!.hasStagedRevert = s.storeRevertMsgId !== null
        }
      }
      emit("prompt", { alias: r.alias, promote: r.promote, ok: r.ok })
      return
    }

    if (r.op === "archive" || r.op === "unarchive") {
      if (r.ok && state.live[r.alias]) {
        const s = snap.sessions[r.alias]
        if (s?.storePresent) {
          state.live[r.alias]!.archived = s.storeArchived
        }
      }
      emit(r.op, { alias: r.alias, ok: r.ok })
      return
    }

    if (r.op === "stageRevert") {
      if (r.ok) {
        assert(
          r.afterCount >= r.beforeCount,
          "session-history.detailed.stage-revert-preserves-rows-until-commit",
          JSON.stringify(r),
        )
        const s = snap.sessions[r.alias]
        if (state.live[r.alias] && s?.storePresent) {
          state.live[r.alias]!.hasStagedRevert = s.storeRevertMsgId !== null
        }
      }
      emit("stage-revert", { alias: r.alias, ok: r.ok })
      return
    }

    if (r.op === "clearRevert") {
      if (r.ok) {
        assert(
          r.afterCount >= r.beforeCount,
          "session-history.detailed.clear-revert-restores-without-deleting",
          JSON.stringify(r),
        )
        const s = snap.sessions[r.alias]
        if (state.live[r.alias] && s?.storePresent) {
          state.live[r.alias]!.hasStagedRevert = s.storeRevertMsgId !== null
        }
      }
      emit("clear-revert", { alias: r.alias, ok: r.ok })
      return
    }

    if (r.op === "commitRevert") {
      if (r.ok && r.hadRevert) {
        assert(
          r.afterCount < r.beforeCount,
          "session-history.detailed.commit-revert-removes-reverted-messages",
          JSON.stringify(r),
        )
        const s = snap.sessions[r.alias]
        if (state.live[r.alias] && s?.storePresent) {
          state.live[r.alias]!.hasStagedRevert = s.storeRevertMsgId !== null
        }
      }
      emit("commit-revert", { alias: r.alias, ok: r.ok, hadRevert: r.hadRevert })
      return
    }

    if (r.op === "forkEmpty") {
      if (!r.ok) {
        assert(
          r.errorTag === "Session.ForkEmptyError" || r.errorTag === "Session.NotFoundError",
          "session-history.detailed.fork-empty-error-tag",
          JSON.stringify(r),
        )
      }
      emit("fork-empty", { alias: r.alias, errorTag: r.errorTag })
      return
    }

    if (r.op === "fork") {
      if (r.ok && r.childAlias) {
        assert(
          JSON.stringify(r.actualChildTexts) === JSON.stringify(r.expectedChildTexts),
          "session-history.detailed.fork-copies-exact-prefix",
          JSON.stringify(r),
        )
        assert(
          r.parentTextsAfter.length >= r.parentTextsBefore.length,
          "session-history.detailed.fork-does-not-mutate-parent",
          JSON.stringify(r),
        )
        const s = snap.sessions[r.childAlias]
        if (s?.storePresent) {
          state.live[r.childAlias] = {
            alias: r.childAlias,
            isFork: true,
            forkParentAlias: r.parentAlias,
            title: s.storeTitle ?? r.childTitle ?? "",
            dirSlot: s.storeDirSlot ?? r.childDirSlot ?? "sh-dir-0",
            archived: s.storeArchived,
            hasStagedRevert: s.storeRevertMsgId !== null,
            compacted: s.completedCompactions > 0,
            lastMessageCount: s.messageCount,
            lastInboxCount: s.inboxCount,
            lastCompletedCompactions: s.completedCompactions,
            minEventCount: 1,
          }
        }
      }
      emit("fork", { parentAlias: r.parentAlias, childAlias: r.childAlias, ok: r.ok })
      return
    }

    if (r.op === "openInteraction") {
      emit("open-interaction", { alias: r.alias, kind: r.kind, outcome: r.outcome })
      return
    }

    if (r.op === "moveMissing") {
      assert(!r.ok, "session-history.detailed.move-missing-fails", JSON.stringify(r))
      assert(
        r.errorTag === "Session.DestinationNotFoundError" || r.errorTag === "Session.NotFoundError",
        "session-history.detailed.move-missing-error-tag",
        JSON.stringify(r),
      )
      if (r.dirSlotBefore !== null && r.dirSlotAfter !== null) {
        assert(
          r.dirSlotBefore === r.dirSlotAfter,
          "session-history.detailed.move-missing-no-mutation",
          JSON.stringify(r),
        )
      }
      emit("move-missing", { alias: r.alias, errorTag: r.errorTag })
      return
    }

    if (r.op === "move") {
      if (r.ok) {
        assert(r.oldDirHungFibers === 0, "session-history.detailed.move-settles-old-location-fibers", JSON.stringify(r))
        assert(
          r.oldDirRemainingPerms === 0 && r.oldDirRemainingForms === 0,
          "session-history.detailed.move-clears-old-location-interactions",
          JSON.stringify(r),
        )
        assert(
          r.msgCountAfter >= r.msgCountBefore,
          "session-history.detailed.move-preserves-messages",
          JSON.stringify(r),
        )
        const s = snap.sessions[r.alias]
        if (state.live[r.alias] && s?.storePresent && s.storeDirSlot) {
          state.live[r.alias]!.dirSlot = s.storeDirSlot
        }
      }
      emit("move", { alias: r.alias, targetDir: r.targetDir, ok: r.ok })
      return
    }

    if (r.op === "compact") {
      state.compactCounter += 1
      if (r.ok) {
        if (r.afterUserCount >= 1) {
          assert(
            r.completedCompactionsAfter >= 1,
            "session-history.detailed.compact-persists-completed-record",
            JSON.stringify(r),
          )
        }
        assert(r.contextReadable, "session-history.detailed.compact-context-readable", JSON.stringify(r))
        const s = snap.sessions[r.alias]
        if (state.live[r.alias] && s?.storePresent) {
          state.live[r.alias]!.compacted = true
          state.live[r.alias]!.hasStagedRevert = s.storeRevertMsgId !== null
        }
      }
      emit("compact", { alias: r.alias, ok: r.ok, errorTag: r.errorTag })
      return
    }

    // remove
    if (r.ok) {
      assert(r.hungFibers === 0, "session-history.detailed.remove-settles-interaction-fibers", JSON.stringify(r))
      assert(
        r.remainingPerms === 0 && r.remainingForms === 0,
        "session-history.detailed.remove-clears-pending-interactions",
        JSON.stringify(r),
      )
      delete state.live[r.alias]
      if (!state.removedAliases.includes(r.alias)) {
        state.removedAliases.push(r.alias)
      }
    }
    emit("remove", { alias: r.alias, ok: r.ok })
  },
  observe: (app) => {
    const tracker = getShTracker(app)
    return app.runSessionHistory(
      Effect.gen(function* () {
        const store = yield* SessionStore.Service
        const sessionsSvc = yield* Session.Service
        const map = yield* LocationServiceMap.Service
        const { db } = yield* Database.Service

        const dirContexts: Partial<Record<ShDirSlot, { perm: Permission.Interface; forms: Form.Interface }>> = {}
        for (const dirSlot of SH_DIRS) {
          const ctxOpt = yield* map.contextEffectOption(app.shRef(dirSlot)).pipe(Effect.scoped)
          if (Option.isSome(ctxOpt)) {
            dirContexts[dirSlot] = {
              perm: Context.get(ctxOpt.value, Permission.Service),
              forms: Context.get(ctxOpt.value, Form.Service),
            }
          }
        }

        const aliases: Array<{ alias: string; id: SessionSchema.ID }> = []
        for (const slot of SH_BASE_SLOTS) {
          const id = shBaseSessionId(slot)
          aliases.push({ alias: id, id })
        }
        for (const [alias, id] of tracker.forkAliasToId.entries()) {
          aliases.push({ alias, id })
        }

        const sessions: Record<string, DetailedSessionSnap> = {}
        for (const { alias, id } of aliases) {
          const info = yield* store.get(id)
          const tableRows = yield* db
            .select({
              id: SessionTable.id,
              title: SessionTable.title,
              directory: SessionTable.directory,
            })
            .from(SessionTable)
            .where(eq(SessionTable.id, id))
            .all()
            .pipe(Effect.orDie)
          const msgRows = yield* db
            .select({ seq: SessionMessageTable.seq })
            .from(SessionMessageTable)
            .where(eq(SessionMessageTable.session_id, id))
            .orderBy(asc(SessionMessageTable.seq))
            .all()
            .pipe(Effect.orDie)
          const partRows = yield* db
            .select({ ordinal: SessionPartTable.ordinal })
            .from(SessionPartTable)
            .where(eq(SessionPartTable.session_id, id))
            .all()
            .pipe(Effect.orDie)
          const inboxRows = yield* db
            .select({ id: SessionInboxTable.id })
            .from(SessionInboxTable)
            .where(eq(SessionInboxTable.session_id, id))
            .all()
            .pipe(Effect.orDie)
          const eventRows = yield* db
            .select({ seq: EventTable.seq })
            .from(EventTable)
            .where(eq(EventTable.aggregate_id, id))
            .orderBy(asc(EventTable.seq))
            .all()
            .pipe(Effect.orDie)

          const messages = info ? yield* store.messages({ sessionID: id, order: "asc" }) : []
          const userTexts = messages.filter((m): m is SessionMessage.User => m.type === "user").map((m) => m.text)
          const completedCompactions = messages.filter(
            (m) => m.type === "compaction" && m.status === "completed",
          ).length
          const contextReadable = info ? (yield* Effect.result(sessionsSvc.context(id)))._tag === "Success" : true

          const pendingPermsByDir: Record<ShDirSlot, number> = { "sh-dir-0": 0, "sh-dir-1": 0 }
          const pendingFormsByDir: Record<ShDirSlot, number> = { "sh-dir-0": 0, "sh-dir-1": 0 }
          for (const dirSlot of SH_DIRS) {
            const ctx = dirContexts[dirSlot]
            if (!ctx) continue
            pendingPermsByDir[dirSlot] = (yield* ctx.perm.forSession(id)).filter((p) =>
              p.id.startsWith(SH_PERM_PREFIX),
            ).length
            pendingFormsByDir[dirSlot] = (yield* ctx.forms.list({ sessionID: id })).filter((f) =>
              f.id.startsWith(SH_FORM_PREFIX),
            ).length
          }

          const forkParentId = info?.fork?.sessionID
          const storeForkParentAlias = forkParentId ? (tracker.idToForkAlias.get(forkParentId) ?? forkParentId) : null

          sessions[alias] = {
            alias,
            storePresent: info !== undefined,
            storeTitle: info?.title ?? null,
            storeDirSlot: info ? (app.shDirSlotFor(info.location.directory) ?? null) : null,
            storeArchived: info?.time.archived !== undefined,
            storeRevertMsgId: info?.revert?.messageID ?? null,
            storeForkParentAlias,
            tableRowCount: tableRows.length,
            tableTitle: tableRows[0]?.title ?? null,
            tableDirSlot: tableRows[0] ? (app.shDirSlotFor(tableRows[0].directory) ?? null) : null,
            messageCount: messages.length,
            userTexts,
            messageSeqs: msgRows.map((r) => r.seq),
            completedCompactions,
            contextReadable,
            partRowCount: partRows.length,
            inboxCount: inboxRows.length,
            eventCount: eventRows.length,
            eventSeqs: eventRows.map((r) => r.seq),
            pendingPermsByDir,
            pendingFormsByDir,
          }
        }
        return { sessions }
      }),
    )
  },
  check: ({ state, snap }) => {
    // 1. Verify post-restart persistence checkpoints if we just restarted
    for (const [alias, cp] of Object.entries(state.restartCheckpoints)) {
      const actual = snap.sessions[alias]
      assert(
        actual !== undefined && actual.storePresent,
        "session-history.detailed.restart-preserves-session",
        JSON.stringify({ alias, cp, actual }),
      )
      if (!actual) continue
      assert(
        actual.storeTitle === cp.title,
        "session-history.detailed.restart-preserves-title",
        JSON.stringify({ alias, expected: cp.title, actual: actual.storeTitle }),
      )
      assert(
        actual.storeDirSlot === cp.dirSlot,
        "session-history.detailed.restart-preserves-dir",
        JSON.stringify({ alias, expected: cp.dirSlot, actual: actual.storeDirSlot }),
      )
      assert(
        actual.storeArchived === cp.archived,
        "session-history.detailed.restart-preserves-archive",
        JSON.stringify({ alias, expected: cp.archived, actual: actual.storeArchived }),
      )
      assert(
        (actual.storeRevertMsgId !== null) === cp.hasStagedRevert,
        "session-history.detailed.restart-preserves-revert",
        JSON.stringify({ alias, expected: cp.hasStagedRevert, actual: actual.storeRevertMsgId }),
      )
      assert(
        actual.messageCount === cp.messageCount,
        "session-history.detailed.restart-preserves-messages",
        JSON.stringify({ alias, expected: cp.messageCount, actual: actual.messageCount }),
      )
      assert(
        actual.inboxCount === cp.inboxCount,
        "session-history.detailed.restart-preserves-inbox",
        JSON.stringify({ alias, expected: cp.inboxCount, actual: actual.inboxCount }),
      )
      assert(
        actual.completedCompactions === cp.completedCompactions,
        "session-history.detailed.restart-preserves-compactions",
        JSON.stringify({ alias, expected: cp.completedCompactions, actual: actual.completedCompactions }),
      )
      assert(
        actual.storeForkParentAlias === cp.forkParentAlias,
        "session-history.detailed.restart-preserves-fork-parent",
        JSON.stringify({ alias, expected: cp.forkParentAlias, actual: actual.storeForkParentAlias }),
      )
    }

    // 2. Check every tracked alias
    for (const alias of allTrackedAliases(state)) {
      const expected = state.live[alias]
      const actual = snap.sessions[alias]
      if (!actual) continue

      if (!expected) {
        assert(
          !actual.storePresent,
          "session-history.detailed.removed-absent-from-store",
          JSON.stringify({ alias, actual }),
        )
        assert(
          actual.tableRowCount === 0,
          "session-history.detailed.removed-absent-from-table",
          JSON.stringify({ alias, actual }),
        )
        assert(
          actual.messageSeqs.length === 0,
          "session-history.detailed.removed-no-orphan-messages",
          JSON.stringify({ alias, count: actual.messageSeqs.length }),
        )
        assert(
          actual.partRowCount === 0,
          "session-history.detailed.removed-no-orphan-parts",
          JSON.stringify({ alias, count: actual.partRowCount }),
        )
        assert(
          actual.inboxCount === 0,
          "session-history.detailed.removed-no-orphan-inbox",
          JSON.stringify({ alias, count: actual.inboxCount }),
        )
        assert(
          actual.eventCount === 0,
          "session-history.detailed.removed-no-orphan-events",
          JSON.stringify({ alias, count: actual.eventCount }),
        )
        for (const dirSlot of SH_DIRS) {
          assert(
            actual.pendingPermsByDir[dirSlot] === 0 && actual.pendingFormsByDir[dirSlot] === 0,
            "session-history.detailed.removed-no-dangling-interactions",
            JSON.stringify({
              alias,
              dirSlot,
              perms: actual.pendingPermsByDir[dirSlot],
              forms: actual.pendingFormsByDir[dirSlot],
            }),
          )
        }
        continue
      }

      assert(actual.storePresent, "session-history.detailed.live-present-in-store", JSON.stringify({ alias }))
      assert(
        actual.tableRowCount === 1,
        "session-history.detailed.live-unique-row",
        JSON.stringify({ alias, count: actual.tableRowCount }),
      )
      assert(
        actual.storeTitle === actual.tableTitle,
        "session-history.detailed.store-table-title-consistent",
        JSON.stringify({ alias, store: actual.storeTitle, table: actual.tableTitle }),
      )
      assert(
        actual.storeDirSlot !== null && actual.storeDirSlot === actual.tableDirSlot,
        "session-history.detailed.store-table-dir-consistent",
        JSON.stringify({ alias, store: actual.storeDirSlot, table: actual.tableDirSlot }),
      )
      assert(
        actual.messageCount === actual.messageSeqs.length,
        "session-history.detailed.store-table-message-count-consistent",
        JSON.stringify({ alias, store: actual.messageCount, table: actual.messageSeqs.length }),
      )
      assert(actual.contextReadable, "session-history.detailed.context-readable", JSON.stringify({ alias }))
      assert(
        actual.eventCount >= expected.minEventCount,
        "session-history.detailed.live-durable-events-present",
        JSON.stringify({ alias, min: expected.minEventCount, actual: actual.eventCount }),
      )
      if (expected.isFork) {
        assert(
          actual.storeForkParentAlias === expected.forkParentAlias,
          "session-history.detailed.fork-parent-recorded",
          JSON.stringify({ alias, expected: expected.forkParentAlias, actual: actual.storeForkParentAlias }),
        )
      }
      // Pending interactions must never linger on the NON-current directory after a move
      if (actual.storeDirSlot) {
        const otherDir: ShDirSlot = actual.storeDirSlot === "sh-dir-0" ? "sh-dir-1" : "sh-dir-0"
        assert(
          actual.pendingPermsByDir[otherDir] === 0 && actual.pendingFormsByDir[otherDir] === 0,
          "session-history.detailed.no-stale-interactions-on-other-dir",
          JSON.stringify({
            alias,
            curDir: actual.storeDirSlot,
            otherDir,
            perms: actual.pendingPermsByDir[otherDir],
            forms: actual.pendingFormsByDir[otherDir],
          }),
        )
      }
      for (let i = 1; i < actual.messageSeqs.length; i += 1) {
        assert(
          actual.messageSeqs[i]! > actual.messageSeqs[i - 1]!,
          "session-history.detailed.message-seq-monotonic",
          JSON.stringify({ alias, seqs: actual.messageSeqs }),
        )
      }
      for (let i = 1; i < actual.eventSeqs.length; i += 1) {
        assert(
          actual.eventSeqs[i]! > actual.eventSeqs[i - 1]!,
          "session-history.detailed.event-seq-monotonic",
          JSON.stringify({ alias, seqs: actual.eventSeqs }),
        )
      }
    }
  },
  onRestart: (state) => {
    // Capture expected durable fields for live sessions; actual counts verified on next check
    const next: Record<string, RestartCheckpoint> = {}
    for (const entry of Object.values(state.live)) {
      // Note: onRestart doesn't receive snap, so we only keep what we know deterministically.
      // We verify storePresent, title, dirSlot, archived, hasStagedRevert, forkParentAlias!
      next[entry.alias] = {
        alias: entry.alias,
        title: entry.title,
        dirSlot: entry.dirSlot,
        archived: entry.archived,
        hasStagedRevert: entry.hasStagedRevert,
        messageCount: entry.lastMessageCount,
        inboxCount: entry.lastInboxCount,
        completedCompactions: entry.lastCompletedCompactions,
        forkParentAlias: entry.forkParentAlias,
      }
    }
    state.restartCheckpoints = next
  },
}
