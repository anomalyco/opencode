import path from "node:path"
import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { Form } from "@opencode/core/form"
import { LocationServiceMap } from "@opencode/core/location-services"
import { Permission } from "@opencode/core/permission"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionInboxTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { eq } from "drizzle-orm"
import { Context, Deferred, Duration, Effect, Fiber, Option, Scope } from "effect"
import { openCoreApp, type CoreApp } from "./harness"
import { awaitFibers } from "./interactions.simple.tear"
import simple, {
  buildSessionHistoryLayer,
  checkShSessionSnap,
  isSessionHistoryAction,
  observeShSession,
  SH_SLOTS,
  shDirSlot,
  shErrorTag,
  shRef,
  shSessionId,
  sessionHistoryAct,
  sessionHistoryCheck,
  sessionHistoryChoices,
  sessionHistoryObserve,
  sessionHistoryReply,
  sessionHistoryState,
  type SessionHistoryAction,
  type SessionHistoryServices,
  type SessionHistorySnap,
  type SessionHistoryState,
  type ShDirSlot,
  type ShSessionSnap,
  type ShSlot,
} from "./session-history.simple.tear"

const SH_AGENT = Agent.ID.make("sh-agent-detailed")
const SH_RULES: Permission.Ruleset = [{ action: "sh-op", resource: "*", effect: "ask" }]
const SH_MISSING = SessionSchema.ID.make("ses_sh_missing")

const fiberMaps = new WeakMap<LocationServiceMap.Interface, Map<string, Fiber.Fiber<unknown, unknown>[]>>()
const forkSets = new WeakMap<CoreApp<SessionHistoryServices>, Set<SessionSchema.ID>>()
function getFibers(map: LocationServiceMap.Interface) {
  const cur = fiberMaps.get(map)
  if (cur) return cur
  const fresh = new Map<string, Fiber.Fiber<unknown, unknown>[]>()
  fiberMaps.set(map, fresh)
  return fresh
}
function getForks(app: CoreApp<SessionHistoryServices>) {
  const cur = forkSets.get(app)
  if (cur) return cur
  const fresh = new Set<SessionSchema.ID>()
  forkSets.set(app, fresh)
  return fresh
}
const intKey = (dir: string, sessionID: string) => `${dir}:${sessionID}`

type Action =
  | SessionHistoryAction
  | { readonly op: "sh:revert"; readonly slot: ShSlot; readonly mode: "stage" | "clear" | "commit" }
  | { readonly op: "sh:fork"; readonly slot: ShSlot; readonly mode: "latest" | "before" | "empty" }
  | { readonly op: "sh:removeFork"; readonly forkId: SessionSchema.ID }
  | { readonly op: "sh:openInt"; readonly slot: ShSlot; readonly kind: "perm" | "form" }
  | { readonly op: "sh:move"; readonly slot: ShSlot; readonly targetDir: ShDirSlot | "missing" }
  | { readonly op: "sh:compact"; readonly slot: ShSlot }
  | { readonly op: "sh:renameMissing" }

interface State extends SessionHistoryState {
  forkIds: SessionSchema.ID[]
}
interface Snap extends SessionHistorySnap {
  readonly forks: Record<string, ShSessionSnap>
}

function settleSessionInts(
  fibersByKey: Map<string, Fiber.Fiber<unknown, unknown>[]>,
  dir: string,
  sessionID: SessionSchema.ID,
  ctx: Context.Context<Permission.Service | Form.Service>,
) {
  return Effect.gen(function* () {
    const key = intKey(dir, sessionID)
    const fibers = fibersByKey.get(key) ?? []
    fibersByKey.delete(key)
    const hung = yield* awaitFibers(fibers)
    const remPerms = (yield* Context.get(ctx, Permission.Service).forSession(sessionID)).length
    const remForms = (yield* Context.get(ctx, Form.Service).list({ sessionID })).length
    return { hung, remPerms, remForms }
  })
}

const detailedHost = host<CoreApp<SessionHistoryServices>, Action, unknown, Snap>({
  open: (_ctx: HostCtx) => openCoreApp({ prefix: "session-history-det", buildLayer: buildSessionHistoryLayer }),
  close: (app) => app.close(),
  act: async (app, action) => {
    if (action.op === "sh:remove") {
      const sessionID = shSessionId(action.slot)
      const pre = await app.run(
        Effect.gen(function* () {
          const store = yield* SessionStore.Service
          const map = yield* LocationServiceMap.Service
          const info = yield* store.get(sessionID)
          if (!info) return null
          const ctxOpt = yield* map.contextEffectOption(info.location).pipe(Effect.scoped)
          return { dir: info.location.directory, ctxOpt }
        }),
      )
      const baseReply = (await sessionHistoryAct(app, action)) as Record<string, unknown>
      if (baseReply.ok !== true || !pre || Option.isNone(pre.ctxOpt)) return baseReply
      const oldCtx = pre.ctxOpt.value
      const settled = await app.run(
        Effect.gen(function* () {
          const fibersByKey = getFibers(yield* LocationServiceMap.Service)
          return yield* settleSessionInts(fibersByKey, pre.dir, sessionID, oldCtx)
        }),
      )
      return { ...baseReply, ...settled }
    }
    if (isSessionHistoryAction(action)) return sessionHistoryAct(app, action)

    if (action.op === "sh:renameMissing") {
      return app.run(
        Effect.gen(function* () {
          const res = yield* Effect.result((yield* Session.Service).rename({ sessionID: SH_MISSING, title: "nope" }))
          return {
            op: action.op,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
          }
        }),
      )
    }
    if (action.op === "sh:removeFork") {
      return app.run(
        Effect.gen(function* () {
          const res = yield* Effect.result((yield* Session.Service).remove(action.forkId))
          return {
            op: action.op,
            forkId: action.forkId,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
          }
        }),
      )
    }

    const sessionID = shSessionId(action.slot)
    return app.run(
      Effect.gen(function* () {
        const sessions = yield* Session.Service
        const store = yield* SessionStore.Service
        const map = yield* LocationServiceMap.Service

        if (action.op === "sh:revert") {
          const beforeInfo = yield* store.get(sessionID)
          const beforeMsgs = beforeInfo
            ? yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
            : []
          if (action.mode === "stage") {
            const target = beforeMsgs[Math.max(0, beforeMsgs.length - 2)]
            if (!target)
              return { op: action.op, mode: action.mode, ok: false, errorTag: "Session.MessageNotFoundError" }
            const res = yield* Effect.result(sessions.revert.stage({ sessionID, messageID: target.id, files: false }))
            const afterInfo = yield* store.get(sessionID)
            const afterMsgs = afterInfo
              ? yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
              : []
            return {
              op: action.op,
              mode: action.mode,
              ok: res._tag === "Success",
              errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
              beforeCount: beforeMsgs.length,
              afterCount: afterMsgs.length,
              stillExists: afterInfo !== undefined,
              revertSet: afterInfo?.revert?.messageID === target.id,
            }
          }
          const eff = action.mode === "clear" ? sessions.revert.clear(sessionID) : sessions.revert.commit(sessionID)
          const res = yield* Effect.result(eff)
          const afterInfo = yield* store.get(sessionID)
          const afterMsgs = afterInfo
            ? yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
            : []
          return {
            op: action.op,
            mode: action.mode,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
            hadRevert: beforeInfo?.revert !== undefined,
            beforeCount: beforeMsgs.length,
            afterCount: afterMsgs.length,
            revertCleared: afterInfo?.revert === undefined,
          }
        }

        if (action.op === "sh:fork") {
          if (action.mode === "empty") {
            const res = yield* Effect.result(sessions.fork({ sessionID }))
            const afterMsgs = (yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => [])))
              .length
            if (res._tag === "Success") getForks(app).add(res.success.id)
            return {
              op: action.op,
              mode: action.mode,
              ok: res._tag === "Success",
              afterMsgs,
              errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
            }
          }
          const parentMsgs = yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
          const parentTextsBefore = parentMsgs.flatMap((m) => (m.type === "user" ? [m.text] : []))
          const beforeTarget =
            action.mode === "before" && parentMsgs.length >= 2 ? parentMsgs[parentMsgs.length - 1] : undefined
          const expectedSlice = beforeTarget ? parentMsgs.slice(0, parentMsgs.length - 1) : parentMsgs
          const expectedTexts = expectedSlice.flatMap((m) => (m.type === "user" ? [m.text] : []))
          const res = yield* Effect.result(
            sessions.fork({ sessionID, ...(beforeTarget ? { before: beforeTarget.id } : {}) }),
          )
          if (res._tag !== "Success")
            return { op: action.op, mode: action.mode, ok: false, errorTag: shErrorTag(res.failure) }
          const child = res.success
          getForks(app).add(child.id)
          const childMsgs = yield* store
            .messages({ sessionID: child.id, order: "asc" })
            .pipe(Effect.orElseSucceed(() => []))
          const childTexts = childMsgs.flatMap((m) => (m.type === "user" ? [m.text] : []))
          const parentAfter = yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
          const parentTextsAfter = parentAfter.flatMap((m) => (m.type === "user" ? [m.text] : []))
          return {
            op: action.op,
            mode: action.mode,
            ok: true,
            forkId: child.id,
            expectedTexts,
            childTexts,
            parentSame: JSON.stringify(parentTextsBefore) === JSON.stringify(parentTextsAfter),
            childDir: shDirSlot(app, child.location.directory),
          }
        }

        if (action.op === "sh:openInt") {
          const info = yield* store.get(sessionID)
          if (!info) return { op: action.op, ok: false, errorTag: "Session.NotFoundError" }
          const ctx = yield* map.contextEffect(info.location).pipe(Effect.scoped)
          const fibersByKey = getFibers(map)
          const key = intKey(info.location.directory, sessionID)
          const list = fibersByKey.get(key) ?? []
          fibersByKey.set(key, list)
          yield* Effect.gen(function* () {
            const agents = yield* Agent.Service
            if (!(yield* agents.get(SH_AGENT)))
              yield* agents
                .transform((ed) =>
                  ed.update(SH_AGENT, (a) => {
                    a.permissions = [...SH_RULES]
                  }),
                )
                .pipe(Scope.provide(yield* Scope.make()))
            const bus = yield* Bus.Service
            const ready = yield* Deferred.make<void>()
            const itemId = app.nextId(action.kind === "perm" ? "per_sh" : "frm_sh")
            const unsub = yield* bus.listen((ev) =>
              (
                action.kind === "perm"
                  ? ev.type === Permission.Event.Asked.type && (ev.data as { readonly id?: string }).id === itemId
                  : ev.type === Form.Event.Created.type &&
                    (ev.data as { readonly form?: { readonly id?: string } }).form?.id === itemId
              )
                ? Deferred.succeed(ready, undefined).pipe(Effect.asVoid)
                : Effect.void,
            )
            const work: Effect.Effect<unknown, unknown> =
              action.kind === "perm"
                ? (yield* Permission.Service).assert({
                    id: Permission.ID.make(itemId),
                    sessionID,
                    agent: SH_AGENT,
                    action: "sh-op",
                    resources: ["f.txt"],
                  })
                : (yield* Form.Service).ask({
                    id: Form.ID.make(itemId),
                    sessionID,
                    title: `SH ${itemId}`,
                    fields: [{ key: "v", type: "string", required: true }],
                  })
            list.push(yield* work.pipe(Effect.forkDetach({ startImmediately: true })))
            yield* Deferred.await(ready).pipe(Effect.timeoutOption(Duration.seconds(1)), Effect.ensuring(unsub))
          }).pipe(Effect.provide(ctx))
          return { op: action.op, ok: true }
        }

        if (action.op === "sh:move") {
          const before = yield* store.get(sessionID)
          if (!before)
            return { op: action.op, targetDir: action.targetDir, ok: false, errorTag: "Session.NotFoundError" }
          const oldDir = before.location.directory
          if (action.targetDir === "missing") {
            const res = yield* Effect.result(
              sessions.move({ sessionID, directory: AbsolutePath.make(path.join(app.home, "sh-does-not-exist")) }),
            )
            const after = yield* store.get(sessionID)
            return {
              op: action.op,
              targetDir: action.targetDir,
              ok: res._tag === "Success",
              errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
              stayed: after?.location.directory === oldDir,
            }
          }
          const { db } = yield* Database.Service
          const oldCtxOpt = yield* map.contextEffectOption(before.location).pipe(Effect.scoped)
          const msgBefore = (yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => [])))
            .length
          const inboxBefore = (yield* db
            .select({ id: SessionInboxTable.id })
            .from(SessionInboxTable)
            .where(eq(SessionInboxTable.session_id, sessionID))
            .all()
            .pipe(Effect.orDie)).length
          const targetRef = shRef(app, action.targetDir)
          const res = yield* Effect.result(sessions.move({ sessionID, directory: targetRef.directory }))
          const after = yield* store.get(sessionID)
          const msgAfter = after
            ? (yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))).length
            : 0
          const inboxAfter = (yield* db
            .select({ id: SessionInboxTable.id })
            .from(SessionInboxTable)
            .where(eq(SessionInboxTable.session_id, sessionID))
            .all()
            .pipe(Effect.orDie)).length
          const movedDiff = res._tag === "Success" && oldDir !== targetRef.directory && Option.isSome(oldCtxOpt)
          const settled = movedDiff
            ? yield* settleSessionInts(getFibers(map), oldDir, sessionID, oldCtxOpt.value)
            : { hung: 0, remPerms: 0, remForms: 0 }
          return {
            op: action.op,
            targetDir: action.targetDir,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
            dirAfter: after ? shDirSlot(app, after.location.directory) : null,
            msgBefore,
            msgAfter,
            inboxBefore,
            inboxAfter,
            ...settled,
          }
        }

        const compactId = SessionMessage.ID.make(app.nextId(`msg_cmp_${action.slot}`))
        const admitted = yield* Effect.result(sessions.compact({ sessionID, id: compactId }))
        if (admitted._tag !== "Success") return { op: action.op, ok: false, errorTag: shErrorTag(admitted.failure) }
        const waited = yield* Effect.result(sessions.wait(sessionID))
        if (waited._tag !== "Success") return { op: action.op, ok: false, errorTag: shErrorTag(waited.failure) }
        const afterInfo = yield* store.get(sessionID)
        const msgs = afterInfo
          ? yield* store.messages({ sessionID, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
          : []
        const ctxRes = afterInfo ? yield* Effect.result(sessions.context(sessionID)) : undefined
        return {
          op: action.op,
          ok: true,
          errorTag: null,
          stillExists: afterInfo !== undefined,
          hasRevert: afterInfo?.revert !== undefined,
          hasUserMsg: msgs.some((m) => m.type === "user"),
          compactionStatuses: msgs.flatMap((m) => (m.type === "compaction" ? [m.status] : [])),
          contextReadable: ctxRes?._tag === "Success",
        }
      }),
    )
  },
  observe: async (app) => {
    const base = await sessionHistoryObserve(app)
    const forks: Record<string, ShSessionSnap> = {}
    for (const id of getForks(app)) forks[id] = await observeShSession(app, id)
    return { ...base, forks }
  },
})

export default test({
  ...simple,
  id: "session-history-detailed",
  maxSteps: 28,
  concurrency: 2,
  hosts: { app: detailedHost },
  state: (): State => ({ ...sessionHistoryState(), forkIds: [] }),
  choices: (w): Choice<Action>[] => {
    const out: Choice<Action>[] = [
      ...sessionHistoryChoices(w.state, w.snapshots.app, w.step),
      choice({ op: "sh:renameMissing" }, 1),
    ]
    const liveForks = w.state.forkIds.filter((id) => w.snapshots.app.forks[id]?.storePresent)
    for (const forkId of liveForks) out.push(choice({ op: "sh:removeFork", forkId }, 2))
    for (const slot of SH_SLOTS) {
      const s = w.snapshots.app.shSessions[shSessionId(slot)]
      if (!s?.storePresent) continue
      const msgCount = s.messageSeqs.length
      if (msgCount >= 1) out.push(choice({ op: "sh:revert", slot, mode: "stage" }, s.revertMsgId ? 1 : 3))
      if (s.revertMsgId)
        out.push(
          choice({ op: "sh:revert", slot, mode: "clear" }, 3),
          choice({ op: "sh:revert", slot, mode: "commit" }, 3),
        )
      if (msgCount >= 1 && liveForks.length < 2) {
        out.push(choice({ op: "sh:fork", slot, mode: "latest" }, 2))
        if (msgCount >= 2) out.push(choice({ op: "sh:fork", slot, mode: "before" }, 2))
      }
      if (msgCount === 0) out.push(choice({ op: "sh:fork", slot, mode: "empty" }, 2))
      out.push(choice({ op: "sh:openInt", slot, kind: w.step % 2 === 0 ? "perm" : "form" }, 2))
      out.push(choice({ op: "sh:move", slot, targetDir: s.dirSlot === "sh-dir-0" ? "sh-dir-1" : "sh-dir-0" }, 3))
      out.push(choice({ op: "sh:move", slot, targetDir: "missing" }, 1))
      if (s.userTexts.length >= 1 && !s.revertMsgId && s.compactions < 2)
        out.push(choice({ op: "sh:compact", slot }, 2))
    }
    return out
  },
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, sent, raw) => {
    const r = raw as Record<string, unknown>
    if (sent.action.op === "sh:remove") {
      if (r.hung !== undefined)
        assert(r.hung === 0 && r.remPerms === 0 && r.remForms === 0, "sh.remove-settles-ints", JSON.stringify(r))
      sessionHistoryReply(w.state, raw)
      return
    }
    if (isSessionHistoryAction(sent.action)) {
      sessionHistoryReply(w.state, raw)
      return
    }
    if (r.op === "sh:renameMissing") {
      assert(r.ok === false, "sh.rename-missing-fails", JSON.stringify(r))
      return
    }
    if (r.op === "sh:removeFork") {
      assert(r.ok === true || r.errorTag === "Session.NotFoundError", "sh.remove-fork-ok", JSON.stringify(r))
      return
    }
    if (r.op === "sh:revert") {
      if (r.ok !== true) {
        assert(
          r.errorTag === "Session.NotFoundError" ||
            r.errorTag === "Session.MessageNotFoundError" ||
            r.errorTag === "Session.BusyError",
          "sh.revert-expected-error",
          JSON.stringify(r),
        )
        return
      }
      if (r.mode === "stage" && r.stillExists === true) {
        assert(r.revertSet === true, "sh.revert-stage-sets", JSON.stringify(r))
      }
      if (r.mode === "commit") {
        assert(r.revertCleared === true, "sh.revert-commit-clears", JSON.stringify(r))
        if (r.hadRevert === true && r.afterCount !== undefined && r.beforeCount !== undefined) {
          assert((r.afterCount as number) <= (r.beforeCount as number), "sh.revert-commit-drops", JSON.stringify(r))
        }
      }
      return
    }
    if (r.op === "sh:fork") {
      if (r.mode === "empty") {
        assert(
          (r.ok === false && (r.errorTag === "Session.ForkEmptyError" || r.errorTag === "Session.NotFoundError")) ||
            (r.afterMsgs as number) > 0,
          "sh.fork-empty-fails",
          JSON.stringify(r),
        )
        return
      }
      if (r.ok !== true) {
        assert(
          r.errorTag === "Session.NotFoundError" ||
            r.errorTag === "Session.MessageNotFoundError" ||
            r.errorTag === "Session.ForkEmptyError",
          "sh.fork-expected-error",
          JSON.stringify(r),
        )
        return
      }
      const forkId = r.forkId as SessionSchema.ID
      if (!w.state.forkIds.includes(forkId)) w.state.forkIds.push(forkId)
      assert(r.childDir !== null, "sh.fork-valid-dir", JSON.stringify(r))
      if (r.parentSame === true)
        assert(
          JSON.stringify(r.childTexts) === JSON.stringify(r.expectedTexts),
          "sh.fork-copies-prefix",
          JSON.stringify(r),
        )
      return
    }
    if (r.op === "sh:move") {
      if (r.targetDir === "missing") {
        assert(
          r.ok === false &&
            (r.errorTag === "Session.DestinationNotFoundError" ||
              r.errorTag === "Session.FolderNotFoundError" ||
              r.errorTag === "Session.NotFoundError"),
          "sh.move-missing-fails",
          JSON.stringify(r),
        )
        return
      }
      if (r.ok !== true) {
        assert(
          r.errorTag === "Session.NotFoundError" ||
            r.errorTag === "Session.BusyError" ||
            r.errorTag === "Session.DestinationNotFoundError" ||
            r.errorTag === "Session.FolderNotFoundError",
          "sh.move-expected-error",
          JSON.stringify(r),
        )
        return
      }
      assert(r.hung === 0 && r.remPerms === 0 && r.remForms === 0, "sh.move-settles-ints", JSON.stringify(r))
      return
    }
    if (r.op === "sh:compact") {
      if (r.ok !== true) {
        assert(
          r.errorTag === "Session.NotFoundError" ||
            r.errorTag === "Session.CompactionConflictError" ||
            r.errorTag === "Session.BusyError",
          "sh.compact-expected-error",
          JSON.stringify(r),
        )
        return
      }
      if (r.stillExists === true) {
        assert(r.contextReadable === true, "sh.compact-context-readable", JSON.stringify(r))
        if (r.hasRevert !== true) {
          const statuses = r.compactionStatuses as string[]
          assert(
            statuses.length >= 1 && statuses.every((s) => s === "completed" || s === "failed"),
            "sh.compact-terminal",
            JSON.stringify(r),
          )
          if (r.hasUserMsg === true) assert(statuses.includes("completed"), "sh.compact-completes", JSON.stringify(r))
        }
      }
    }
  },
  check: (w) => {
    sessionHistoryCheck(w.state, w.snapshots.app)
    for (const [id, s] of Object.entries(w.snapshots.app.forks)) checkShSessionSnap(id, s)
  },
})
