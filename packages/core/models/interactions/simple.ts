import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { Agent } from "@opencode/core/agent"
import { Form } from "@opencode/core/form"
import { Permission } from "@opencode/core/permission"
import { InteractionSettlement } from "@opencode/core/session/interaction-settlement"
import { SessionSchema } from "@opencode/core/session/schema"
import { Effect } from "effect"
import type { ModelSlice } from "../compose"
import { eventBusSimpleSlice } from "../event-bus/simple"
import {
  awaitSettledFibers,
  ensureInteractionsSeed,
  getLocationTracker,
  startFormAsk,
  startPermissionAssert,
  type FormFiberOutcome,
  type InteractionsApp,
  type PermFiberOutcome,
} from "./app"

export const SIMPLE_SESSIONS = ["ses_int_0", "ses_int_1"] as const
export type SimpleSession = (typeof SIMPLE_SESSIONS)[number]

export const SIMPLE_RESOURCES = ["int-file-0.txt", "int-file-1.txt"] as const
export type SimpleResource = (typeof SIMPLE_RESOURCES)[number]

const SIMPLE_AGENT_ID = Agent.ID.make("int-agent-simple")
const SIMPLE_RULES: Permission.Ruleset = [{ action: "int-op", resource: "*", effect: "ask" }]
const PERM_PREFIX = "per_int_s_"
const FORM_PREFIX = "frm_int_s_"

export type InteractionsSimpleAction =
  | { readonly op: "permAsk"; readonly session: SimpleSession; readonly resource: SimpleResource }
  | { readonly op: "permReply"; readonly id: string; readonly reply: "once" | "reject" }
  | { readonly op: "formAsk"; readonly session: SimpleSession }
  | { readonly op: "formSettle"; readonly id: string; readonly mode: "reply" | "cancel" }
  | { readonly op: "settleSession"; readonly session: SimpleSession }

interface OpenItem {
  readonly session: SimpleSession
  readonly instanceId: number
  readonly generation: number
}

interface ClosedItem {
  readonly session: SimpleSession
}

export interface InteractionsSimpleState {
  openPerms: Record<string, OpenItem>
  closedPerms: Record<string, ClosedItem>
  openForms: Record<string, OpenItem>
  closedForms: Record<string, ClosedItem>
  settledSessions: Partial<Record<SimpleSession, { readonly instanceId: number; readonly generation: number }>>
}

export interface InteractionsSimpleSnap {
  readonly instanceId: number
  readonly generation: number
  readonly allPendingPermIds: string[]
  readonly permsBySession: Record<SimpleSession, string[]>
  readonly allPendingFormIds: string[]
  readonly formsBySession: Record<SimpleSession, string[]>
  readonly permOutcomes: Record<string, PermFiberOutcome>
  readonly formOutcomes: Record<string, FormFiberOutcome>
}

type SimpleReply =
  | {
      readonly op: "permAsk"
      readonly id: string
      readonly session: SimpleSession
      readonly outcome: PermFiberOutcome
      readonly instanceId: number
      readonly generation: number
    }
  | {
      readonly op: "permReply"
      readonly id: string
      readonly reply: "once" | "reject"
      readonly ok: boolean
      readonly resolvedIds: string[]
      readonly hungCount: number
    }
  | {
      readonly op: "formAsk"
      readonly id: string
      readonly session: SimpleSession
      readonly outcome: FormFiberOutcome
      readonly instanceId: number
      readonly generation: number
    }
  | {
      readonly op: "formSettle"
      readonly id: string
      readonly mode: "reply" | "cancel"
      readonly ok: boolean
      readonly hungCount: number
    }
  | {
      readonly op: "settleSession"
      readonly session: SimpleSession
      readonly settledPermIds: string[]
      readonly settledFormIds: string[]
      readonly hungCount: number
      readonly instanceId: number
      readonly generation: number
    }

const appCounters = new WeakMap<InteractionsApp, { perm: number; form: number }>()

function nextCounter(app: InteractionsApp, kind: "perm" | "form"): number {
  const existing = appCounters.get(app)
  if (existing) {
    existing[kind] += 1
    return existing[kind]
  }
  const fresh = { perm: kind === "perm" ? 1 : 0, form: kind === "form" ? 1 : 0 }
  appCounters.set(app, fresh)
  return 1
}

export const interactionsSimpleSlice: ModelSlice<
  InteractionsApp,
  InteractionsSimpleAction,
  InteractionsSimpleState,
  InteractionsSimpleSnap,
  "simple"
> = {
  name: "interactions",
  tier: "simple",
  deps: [eventBusSimpleSlice],
  state: () => ({
    openPerms: {},
    closedPerms: {},
    openForms: {},
    closedForms: {},
    settledSessions: {},
  }),
  choices: ({ state, snap }) => {
    const out: Choice<InteractionsSimpleAction>[] = []
    for (const session of SIMPLE_SESSIONS) {
      out.push(choice({ op: "permAsk", session, resource: SIMPLE_RESOURCES[0] }, 2))
      out.push(choice({ op: "permAsk", session, resource: SIMPLE_RESOURCES[1] }, 2))
      out.push(choice({ op: "formAsk", session }, 2))
      out.push(choice({ op: "settleSession", session }, 2))
    }
    const openPermIds = Object.keys(state.openPerms).filter(
      (id) =>
        state.openPerms[id].instanceId === snap.instanceId &&
        state.openPerms[id].generation === snap.generation &&
        snap.allPendingPermIds.includes(id),
    )
    for (const id of openPermIds.slice(0, 3)) {
      out.push(choice({ op: "permReply", id, reply: "once" }, 3))
      out.push(choice({ op: "permReply", id, reply: "reject" }, 2))
    }
    const openFormIds = Object.keys(state.openForms).filter(
      (id) =>
        state.openForms[id].instanceId === snap.instanceId &&
        state.openForms[id].generation === snap.generation &&
        snap.allPendingFormIds.includes(id),
    )
    for (const id of openFormIds.slice(0, 3)) {
      out.push(choice({ op: "formSettle", id, mode: "reply" }, 3))
      out.push(choice({ op: "formSettle", id, mode: "cancel" }, 2))
    }
    return out
  },
  act: async (app, action): Promise<SimpleReply> => {
    const sessionIDs = SIMPLE_SESSIONS.map((s) => SessionSchema.ID.make(s))
    const seed = ensureInteractionsSeed({
      sessions: sessionIDs,
      agentID: SIMPLE_AGENT_ID,
      rules: SIMPLE_RULES,
    })

    if (action.op === "permAsk") {
      const id = Permission.ID.make(`${PERM_PREFIX}${nextCounter(app, "perm")}`)
      const generation = app.locationGeneration?.() ?? 0
      const res = await app.runInteractions(
        Effect.gen(function* () {
          yield* seed
          return yield* startPermissionAssert({
            id,
            session: action.session,
            request: {
              sessionID: SessionSchema.ID.make(action.session),
              agent: SIMPLE_AGENT_ID,
              action: "int-op",
              resources: [action.resource],
            },
          })
        }),
      )
      return {
        op: "permAsk",
        id,
        session: action.session,
        outcome: res.outcome,
        instanceId: res.instanceId,
        generation,
      }
    }

    if (action.op === "permReply") {
      return app.runInteractions(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const tracker = getLocationTracker(permission)
          const before = yield* permission.list()
          const result = yield* permission
            .reply({ requestID: Permission.ID.make(action.id), reply: action.reply })
            .pipe(
              Effect.as(true),
              Effect.catchTag("Permission.NotFoundError", () => Effect.succeed(false)),
            )
          const afterSet = new Set((yield* permission.list()).map((r) => r.id))
          const resolvedIds = before.map((r) => r.id).filter((id) => id.startsWith(PERM_PREFIX) && !afterSet.has(id))
          const fibers = resolvedIds
            .map((id) => tracker.perms.get(id)?.fiber)
            .filter((f): f is NonNullable<typeof f> => f !== undefined)
          const hungCount = yield* awaitSettledFibers(fibers)
          return { op: "permReply", id: action.id, reply: action.reply, ok: result, resolvedIds, hungCount }
        }),
      )
    }

    if (action.op === "formAsk") {
      const id = Form.ID.make(`${FORM_PREFIX}${nextCounter(app, "form")}`)
      const generation = app.locationGeneration?.() ?? 0
      const res = await app.runInteractions(
        Effect.gen(function* () {
          yield* seed
          return yield* startFormAsk({
            id,
            session: action.session,
            form: {
              sessionID: SessionSchema.ID.make(action.session),
              title: `Form ${id}`,
              fields: [{ key: "note", type: "string", required: true }],
            },
          })
        }),
      )
      return {
        op: "formAsk",
        id,
        session: action.session,
        outcome: res.outcome,
        instanceId: res.instanceId,
        generation,
      }
    }

    if (action.op === "formSettle") {
      return app.runInteractions(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const form = yield* Form.Service
          const tracker = getLocationTracker(permission)
          const formID = Form.ID.make(action.id)
          const effect =
            action.mode === "reply" ? form.reply({ id: formID, answer: { note: "ok" } }) : form.cancel(formID)
          const ok = yield* effect.pipe(
            Effect.as(true),
            Effect.catchTag(["Form.AlreadySettledError", "Form.NotFoundError", "Form.InvalidAnswerError"], () =>
              Effect.succeed(false),
            ),
          )
          const tracked = tracker.forms.get(action.id)
          const hungCount = tracked && ok ? yield* awaitSettledFibers([tracked.fiber]) : 0
          return { op: "formSettle", id: action.id, mode: action.mode, ok, hungCount }
        }),
      )
    }

    const generation = app.locationGeneration?.() ?? 0
    return app.runInteractions(
      Effect.gen(function* () {
        yield* seed
        const permission = yield* Permission.Service
        const form = yield* Form.Service
        const tracker = getLocationTracker(permission)
        const sessionID = SessionSchema.ID.make(action.session)
        const beforePerms = (yield* permission.forSession(sessionID)).map((r) => r.id)
        const beforeForms = (yield* form.list({ sessionID })).map((f) => f.id)
        yield* InteractionSettlement.settle({ sessionID, forms: form, permission })
        const permFibers = beforePerms
          .filter((id) => id.startsWith(PERM_PREFIX))
          .map((id) => tracker.perms.get(id)?.fiber)
          .filter((f): f is NonNullable<typeof f> => f !== undefined)
        const formFibers = beforeForms
          .filter((id) => id.startsWith(FORM_PREFIX))
          .map((id) => tracker.forms.get(id)?.fiber)
          .filter((f): f is NonNullable<typeof f> => f !== undefined)
        const hungCount = yield* awaitSettledFibers([...permFibers, ...formFibers])
        return {
          op: "settleSession",
          session: action.session,
          settledPermIds: beforePerms.filter((id) => id.startsWith(PERM_PREFIX)),
          settledFormIds: beforeForms.filter((id) => id.startsWith(FORM_PREFIX)),
          hungCount,
          instanceId: tracker.instanceId,
          generation,
        }
      }),
    )
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as SimpleReply
    if (r.op === "permAsk") {
      delete state.settledSessions[r.session]
      if (r.outcome === "pending" && !state.closedPerms[r.id]) {
        state.openPerms[r.id] = { session: r.session, instanceId: r.instanceId, generation: r.generation }
      }
      if (r.outcome !== "pending") {
        delete state.openPerms[r.id]
        state.closedPerms[r.id] = { session: r.session }
      }
      emit("perm-ask", { session: r.session, outcome: r.outcome })
      return
    }
    if (r.op === "permReply") {
      assert(
        r.hungCount === 0,
        "interactions.perm-reply-fiber-settled",
        JSON.stringify({ id: r.id, hungCount: r.hungCount }),
      )
      for (const id of r.resolvedIds) {
        const open = state.openPerms[id]
        if (open) {
          state.closedPerms[id] = { session: open.session }
          delete state.openPerms[id]
        }
      }
      if (r.ok) {
        const open = state.openPerms[r.id]
        if (open) {
          state.closedPerms[r.id] = { session: open.session }
          delete state.openPerms[r.id]
        }
      }
      emit("perm-reply", { reply: r.reply, ok: r.ok })
      return
    }
    if (r.op === "formAsk") {
      delete state.settledSessions[r.session]
      if (r.outcome === "pending" && !state.closedForms[r.id]) {
        state.openForms[r.id] = { session: r.session, instanceId: r.instanceId, generation: r.generation }
      }
      if (r.outcome !== "pending") {
        delete state.openForms[r.id]
        state.closedForms[r.id] = { session: r.session }
      }
      emit("form-ask", { session: r.session, outcome: r.outcome })
      return
    }
    if (r.op === "formSettle") {
      assert(
        r.hungCount === 0,
        "interactions.form-settle-fiber-settled",
        JSON.stringify({ id: r.id, hungCount: r.hungCount }),
      )
      if (r.ok) {
        const open = state.openForms[r.id]
        if (open) {
          state.closedForms[r.id] = { session: open.session }
          delete state.openForms[r.id]
        }
      }
      emit("form-settle", { mode: r.mode, ok: r.ok })
      return
    }
    assert(
      r.hungCount === 0,
      "interactions.settle-no-hanging-fibers",
      JSON.stringify({
        session: r.session,
        hungCount: r.hungCount,
      }),
    )
    for (const id of r.settledPermIds) {
      delete state.openPerms[id]
      state.closedPerms[id] = { session: r.session }
    }
    for (const id of r.settledFormIds) {
      delete state.openForms[id]
      state.closedForms[id] = { session: r.session }
    }
    for (const [id, item] of Object.entries(state.openPerms)) {
      if (item.session === r.session && item.instanceId === r.instanceId && item.generation === r.generation) {
        delete state.openPerms[id]
        state.closedPerms[id] = { session: r.session }
      }
    }
    for (const [id, item] of Object.entries(state.openForms)) {
      if (item.session === r.session && item.instanceId === r.instanceId && item.generation === r.generation) {
        delete state.openForms[id]
        state.closedForms[id] = { session: r.session }
      }
    }
    state.settledSessions[r.session] = { instanceId: r.instanceId, generation: r.generation }
    emit("settle-session", {
      session: r.session,
      perms: r.settledPermIds.length,
      forms: r.settledFormIds.length,
    })
  },
  observe: (app) =>
    app.runInteractions(
      Effect.gen(function* () {
        const permission = yield* Permission.Service
        const form = yield* Form.Service
        const tracker = getLocationTracker(permission)
        const generation = app.locationGeneration?.() ?? 0

        const allPerms = yield* permission.list()
        const allPendingPermIds = allPerms
          .map((r) => r.id)
          .filter((id) => id.startsWith(PERM_PREFIX))
          .sort()

        const permsBySession: Record<SimpleSession, string[]> = {
          ses_int_0: [],
          ses_int_1: [],
        }
        for (const session of SIMPLE_SESSIONS) {
          const list = yield* permission.forSession(SessionSchema.ID.make(session))
          permsBySession[session] = list
            .map((r) => r.id)
            .filter((id) => id.startsWith(PERM_PREFIX))
            .sort()
        }

        const allForms = yield* form.list()
        const allPendingFormIds = allForms
          .map((f) => f.id)
          .filter((id) => id.startsWith(FORM_PREFIX))
          .sort()

        const formsBySession: Record<SimpleSession, string[]> = {
          ses_int_0: [],
          ses_int_1: [],
        }
        for (const session of SIMPLE_SESSIONS) {
          const list = yield* form.list({ sessionID: SessionSchema.ID.make(session) })
          formsBySession[session] = list
            .map((f) => f.id)
            .filter((id) => id.startsWith(FORM_PREFIX))
            .sort()
        }

        const permOutcomes: Record<string, PermFiberOutcome> = {}
        for (const [id, rec] of tracker.perms) {
          if (id.startsWith(PERM_PREFIX)) permOutcomes[id] = rec.outcome
        }

        const formOutcomes: Record<string, FormFiberOutcome> = {}
        for (const [id, rec] of tracker.forms) {
          if (id.startsWith(FORM_PREFIX)) formOutcomes[id] = rec.outcome
        }

        return {
          instanceId: tracker.instanceId,
          generation,
          allPendingPermIds,
          permsBySession,
          allPendingFormIds,
          formsBySession,
          permOutcomes,
          formOutcomes,
        }
      }),
    ),
  check: ({ state, snap }) => {
    // 1. Closed/replied/cancelled/settled permission & form IDs never appear in pending lists.
    for (const [id, closed] of Object.entries(state.closedPerms)) {
      assert(!snap.allPendingPermIds.includes(id), "interactions.closed-perm-not-in-list", JSON.stringify({ id }))
      assert(
        !snap.permsBySession[closed.session].includes(id),
        "interactions.closed-perm-not-in-session",
        JSON.stringify({
          id,
          session: closed.session,
        }),
      )
    }
    for (const [id, closed] of Object.entries(state.closedForms)) {
      assert(!snap.allPendingFormIds.includes(id), "interactions.closed-form-not-in-list", JSON.stringify({ id }))
      assert(
        !snap.formsBySession[closed.session].includes(id),
        "interactions.closed-form-not-in-session",
        JSON.stringify({
          id,
          session: closed.session,
        }),
      )
    }

    // 2. Open permission & form IDs on the same live location appear in pending lists
    // (tolerating external location close, which cancels the tracked fiber).
    for (const [id, open] of Object.entries(state.openPerms)) {
      if (open.instanceId !== snap.instanceId || open.generation !== snap.generation) continue
      if (snap.permOutcomes[id] === "cancelled") continue
      assert(
        snap.allPendingPermIds.includes(id),
        "interactions.open-perm-in-list",
        JSON.stringify({
          id,
          outcome: snap.permOutcomes[id],
          pending: snap.allPendingPermIds,
        }),
      )
      assert(
        snap.permsBySession[open.session].includes(id),
        "interactions.open-perm-in-session",
        JSON.stringify({
          id,
          session: open.session,
          pending: snap.permsBySession[open.session],
        }),
      )
    }
    for (const [id, open] of Object.entries(state.openForms)) {
      if (open.instanceId !== snap.instanceId || open.generation !== snap.generation) continue
      if (snap.formOutcomes[id] === "cancelled") continue
      assert(
        snap.allPendingFormIds.includes(id),
        "interactions.open-form-in-list",
        JSON.stringify({
          id,
          outcome: snap.formOutcomes[id],
          pending: snap.allPendingFormIds,
        }),
      )
      assert(
        snap.formsBySession[open.session].includes(id),
        "interactions.open-form-in-session",
        JSON.stringify({
          id,
          session: open.session,
          pending: snap.formsBySession[open.session],
        }),
      )
    }

    // 3. After InteractionSettlement.settle, session pending lists are empty and no tracked fibers hang.
    for (const session of SIMPLE_SESSIONS) {
      const settled = state.settledSessions[session]
      if (!settled) continue
      if (settled.instanceId !== snap.instanceId || settled.generation !== snap.generation) continue
      assert(
        snap.permsBySession[session].length === 0,
        "interactions.settled-session-perms-empty",
        JSON.stringify({
          session,
          pending: snap.permsBySession[session],
        }),
      )
      assert(
        snap.formsBySession[session].length === 0,
        "interactions.settled-session-forms-empty",
        JSON.stringify({
          session,
          pending: snap.formsBySession[session],
        }),
      )
    }

    // 4. list() and forSession()/list({ sessionID }) agree for our sessions.
    for (const session of SIMPLE_SESSIONS) {
      for (const id of snap.permsBySession[session]) {
        assert(
          snap.allPendingPermIds.includes(id),
          "interactions.perm-session-subset-of-list",
          JSON.stringify({ session, id }),
        )
      }
      for (const id of snap.formsBySession[session]) {
        assert(
          snap.allPendingFormIds.includes(id),
          "interactions.form-session-subset-of-list",
          JSON.stringify({ session, id }),
        )
      }
    }
  },
  onRestart: (state) => {
    state.openPerms = {}
    state.openForms = {}
    state.settledSessions = {}
  },
}
