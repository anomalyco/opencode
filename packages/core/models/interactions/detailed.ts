import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { Agent } from "@opencode/core/agent"
import { Form } from "@opencode/core/form"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { PermissionSaved } from "@opencode/core/permission/saved"
import { Rpc } from "@opencode/core/rpc"
import { InteractionSettlement } from "@opencode/core/session/interaction-settlement"
import { SessionSchema } from "@opencode/core/session/schema"
import { Cause, Deferred, Duration, Effect, Exit, Fiber, Schema, Scope } from "effect"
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
  type RpcFiberOutcome,
  type TrackedRpcFiber,
} from "./app"

export const DETAILED_SESSIONS = ["ses_int_0", "ses_int_1"] as const
export type DetailedSession = (typeof DETAILED_SESSIONS)[number]

export type DetailedPermKind =
  | "read-docs-a"
  | "read-docs-b"
  | "read-src-x"
  | "write-docs-a"
  | "write-secret"
  | "ping-allow"

const PERM_SPECS: Record<
  DetailedPermKind,
  {
    readonly action: string
    readonly resource: string
    readonly savePattern?: string
    readonly baseEffect: "ask" | "allow" | "deny"
  }
> = {
  "read-docs-a": { action: "int-read", resource: "docs/a.txt", savePattern: "docs/*", baseEffect: "ask" },
  "read-docs-b": { action: "int-read", resource: "docs/b.txt", savePattern: "docs/*", baseEffect: "ask" },
  "read-src-x": { action: "int-read", resource: "src/x.ts", savePattern: "src/*", baseEffect: "ask" },
  "write-docs-a": { action: "int-write", resource: "docs/a.txt", savePattern: "docs/*", baseEffect: "ask" },
  "write-secret": { action: "int-write", resource: "secret/key.txt", savePattern: "secret/*", baseEffect: "deny" },
  "ping-allow": { action: "int-ping", resource: "any", baseEffect: "allow" },
}

const DETAILED_AGENT_ID = Agent.ID.make("int-agent-detailed")
const DETAILED_RULES: Permission.Ruleset = [
  { action: "int-read", resource: "*", effect: "ask" },
  { action: "int-write", resource: "*", effect: "ask" },
  { action: "int-write", resource: "secret/*", effect: "deny" },
  { action: "int-ping", resource: "*", effect: "allow" },
]

const PERM_PREFIX = "per_int_d_"
const FORM_PREFIX = "frm_int_d_"
const RPC_PREFIX = "rpc_int_d_"

const IntRpc = Rpc.define({
  id: "int-rpc",
  methods: {
    echo: {
      input: Schema.Struct({ text: Schema.String }),
      output: Schema.Struct({ echoed: Schema.String }),
    },
    failDeclared: {
      input: Schema.Struct({ code: Schema.Int }),
      output: Schema.String,
      errors: { int_err: Schema.Struct({ code: Schema.Int }) },
    },
    failDefect: {
      input: Schema.Undefined,
      output: Schema.String,
    },
    wait: {
      input: Schema.Struct({ callId: Schema.String }),
      output: Schema.Struct({ value: Schema.String }),
    },
  },
  events: {},
})

interface RpcLocationState {
  registered: boolean
  dispose?: Effect.Effect<void>
  readonly waitStarted: Map<string, Deferred.Deferred<void>>
  readonly waitUnblock: Map<string, Deferred.Deferred<string>>
}

const rpcStateByPermission = new WeakMap<Permission.Interface, RpcLocationState>()

function getRpcLocationState(permission: Permission.Interface): RpcLocationState {
  const existing = rpcStateByPermission.get(permission)
  if (existing) return existing
  const fresh: RpcLocationState = {
    registered: false,
    waitStarted: new Map(),
    waitUnblock: new Map(),
  }
  rpcStateByPermission.set(permission, fresh)
  return fresh
}

export type InteractionsDetailedAction =
  | { readonly op: "permAssert"; readonly session: DetailedSession; readonly kind: DetailedPermKind }
  | {
      readonly op: "permReply"
      readonly id: string
      readonly mode: "once" | "always" | "reject" | "rejectWithFeedback"
    }
  | { readonly op: "permReplyStale"; readonly id: string; readonly reply: "once" | "reject" }
  | { readonly op: "savedRuleRemove"; readonly ruleId: string }
  | { readonly op: "formAsk"; readonly session: DetailedSession }
  | { readonly op: "formSettle"; readonly id: string; readonly mode: "reply" | "cancel" }
  | { readonly op: "formInvalidReply"; readonly id: string }
  | { readonly op: "formSettleStale"; readonly id: string; readonly mode: "reply" | "cancel" }
  | { readonly op: "settleSession"; readonly session: DetailedSession }
  | { readonly op: "rpcRegister" }
  | { readonly op: "rpcUnregister" }
  | { readonly op: "rpcCall"; readonly method: "echo" | "failDeclared" | "failDefect" }
  | { readonly op: "rpcCallBlocking" }
  | { readonly op: "rpcUnblock"; readonly id: string }
  | { readonly op: "closeServices" }

interface OpenPermRecord {
  readonly session: DetailedSession
  readonly kind: DetailedPermKind
  readonly action: string
  readonly resource: string
  readonly savePattern?: string
  readonly instanceId: number
  readonly generation: number
}

interface ClosedPermRecord {
  readonly session: DetailedSession
  readonly expectedTerminal?: PermFiberOutcome
}

interface OpenFormRecord {
  readonly session: DetailedSession
  readonly instanceId: number
  readonly generation: number
}

interface ClosedFormRecord {
  readonly session: DetailedSession
  readonly terminalStatus?: "answered" | "cancelled"
}

export interface InteractionsDetailedState {
  openPerms: Record<string, OpenPermRecord>
  closedPerms: Record<string, ClosedPermRecord>
  /** Saved rules keyed by `${action}::${resource}`. Persists across restarts! */
  savedRules: Record<string, { readonly action: string; readonly resource: string }>
  openForms: Record<string, OpenFormRecord>
  closedForms: Record<string, ClosedFormRecord>
  rpcRegistered: boolean
  openRpcs: string[]
  closedRpcs: string[]
  servicesClosed: boolean
}

export interface SavedRuleSnap {
  readonly id: string
  readonly action: string
  readonly resource: string
}

export interface InteractionsDetailedSnap {
  readonly instanceId: number
  readonly generation: number
  readonly allPendingPermIds: string[]
  readonly permsBySession: Record<DetailedSession, string[]>
  readonly allPendingFormIds: string[]
  readonly formsBySession: Record<DetailedSession, string[]>
  readonly formStates: Record<string, "pending" | "answered" | "cancelled" | "missing">
  readonly permOutcomes: Record<string, PermFiberOutcome>
  readonly formOutcomes: Record<string, FormFiberOutcome>
  readonly rpcOutcomes: Record<string, RpcFiberOutcome>
  readonly rpcRegistered: boolean
  readonly savedRules: SavedRuleSnap[]
}

type DetailedReply =
  | {
      readonly op: "permAssert"
      readonly id: string
      readonly session: DetailedSession
      readonly kind: DetailedPermKind
      readonly outcome: PermFiberOutcome
      readonly instanceId: number
      readonly generation: number
      readonly hadMatchingSavedRule: boolean
      readonly wasClosed: boolean
    }
  | {
      readonly op: "permReply"
      readonly id: string
      readonly mode: "once" | "always" | "reject" | "rejectWithFeedback"
      readonly ok: boolean
      readonly errorTag?: string
      readonly resolvedIds: string[]
      readonly savedAdded?: { readonly action: string; readonly resource: string }
      readonly hungCount: number
    }
  | {
      readonly op: "permReplyStale"
      readonly id: string
      readonly ok: boolean
      readonly errorTag?: string
    }
  | {
      readonly op: "savedRuleRemove"
      readonly ruleId: string
      readonly removed?: { readonly action: string; readonly resource: string }
    }
  | {
      readonly op: "formAsk"
      readonly id: string
      readonly session: DetailedSession
      readonly outcome: FormFiberOutcome
      readonly instanceId: number
      readonly generation: number
    }
  | {
      readonly op: "formSettle"
      readonly id: string
      readonly mode: "reply" | "cancel"
      readonly ok: boolean
      readonly errorTag?: string
      readonly hungCount: number
    }
  | {
      readonly op: "formInvalidReply"
      readonly id: string
      readonly ok: boolean
      readonly errorTag?: string
    }
  | {
      readonly op: "formSettleStale"
      readonly id: string
      readonly mode: "reply" | "cancel"
      readonly ok: boolean
      readonly errorTag?: string
    }
  | {
      readonly op: "settleSession"
      readonly session: DetailedSession
      readonly settledPermIds: string[]
      readonly settledFormIds: string[]
      readonly hungCount: number
      readonly instanceId: number
      readonly generation: number
    }
  | { readonly op: "rpcRegister"; readonly registered: boolean }
  | { readonly op: "rpcUnregister"; readonly unregistered: boolean }
  | {
      readonly op: "rpcCall"
      readonly method: "echo" | "failDeclared" | "failDefect"
      readonly ok: boolean
      readonly value?: string
      readonly errorType?: string
    }
  | {
      readonly op: "rpcCallBlocking"
      readonly id: string
      readonly outcome: RpcFiberOutcome
      readonly errorType?: string
    }
  | { readonly op: "rpcUnblock"; readonly id: string; readonly unblocked: boolean; readonly hungCount: number }
  | {
      readonly op: "closeServices"
      readonly closedPermIds: string[]
      readonly closedFormIds: string[]
      readonly closedRpcIds: string[]
      readonly hungCount: number
    }

const appCounters = new WeakMap<InteractionsApp, { perm: number; form: number; rpc: number }>()

function nextCounter(app: InteractionsApp, kind: "perm" | "form" | "rpc"): number {
  const existing = appCounters.get(app)
  if (existing) {
    existing[kind] += 1
    return existing[kind]
  }
  const fresh = {
    perm: kind === "perm" ? 1 : 0,
    form: kind === "form" ? 1 : 0,
    rpc: kind === "rpc" ? 1 : 0,
  }
  appCounters.set(app, fresh)
  return 1
}

function ruleKey(action: string, resource: string): string {
  return `${action}::${resource}`
}

function classifyRpcFailure(err: unknown): { readonly outcome: RpcFiberOutcome; readonly errorType?: string } {
  if (typeof err === "object" && err !== null && "type" in err) {
    const type = String((err as { readonly type: unknown }).type)
    if (type === "rpc.unavailable") return { outcome: "unavailable", errorType: type }
    return { outcome: "error", errorType: type }
  }
  return { outcome: "error", errorType: "unknown" }
}

export const interactionsDetailedSlice: ModelSlice<
  InteractionsApp,
  InteractionsDetailedAction,
  InteractionsDetailedState,
  InteractionsDetailedSnap,
  "detailed"
> = {
  name: "interactions",
  tier: "detailed",
  deps: [eventBusSimpleSlice],
  state: () => ({
    openPerms: {},
    closedPerms: {},
    savedRules: {},
    openForms: {},
    closedForms: {},
    rpcRegistered: false,
    openRpcs: [],
    closedRpcs: [],
    servicesClosed: false,
  }),
  choices: ({ state, snap }) => {
    const out: Choice<InteractionsDetailedAction>[] = []

    const kinds: DetailedPermKind[] = [
      "read-docs-a",
      "read-docs-b",
      "read-src-x",
      "write-docs-a",
      "write-secret",
      "ping-allow",
    ]
    for (const session of DETAILED_SESSIONS) {
      for (const kind of kinds) {
        out.push(choice({ op: "permAssert", session, kind }, 1))
      }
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
      out.push(choice({ op: "permReply", id, mode: "once" }, 3))
      out.push(choice({ op: "permReply", id, mode: "always" }, 3))
      out.push(choice({ op: "permReply", id, mode: "reject" }, 2))
      out.push(choice({ op: "permReply", id, mode: "rejectWithFeedback" }, 2))
    }

    const closedPermIds = Object.keys(state.closedPerms)
    if (closedPermIds.length > 0) {
      const staleId = closedPermIds[closedPermIds.length - 1]
      out.push(choice({ op: "permReplyStale", id: staleId, reply: "once" }, 2))
      out.push(choice({ op: "permReplyStale", id: staleId, reply: "reject" }, 1))
    }

    for (const rule of snap.savedRules.slice(0, 2)) {
      out.push(choice({ op: "savedRuleRemove", ruleId: rule.id }, 2))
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
      out.push(choice({ op: "formInvalidReply", id }, 2))
    }

    const closedFormIds = Object.keys(state.closedForms)
    if (closedFormIds.length > 0) {
      const staleFormId = closedFormIds[closedFormIds.length - 1]
      out.push(choice({ op: "formSettleStale", id: staleFormId, mode: "reply" }, 2))
      out.push(choice({ op: "formSettleStale", id: staleFormId, mode: "cancel" }, 2))
    }

    if (!snap.rpcRegistered) {
      out.push(choice({ op: "rpcRegister" }, 3))
    }
    if (snap.rpcRegistered) {
      out.push(choice({ op: "rpcUnregister" }, 1))
    }
    out.push(choice({ op: "rpcCall", method: "echo" }, 2))
    out.push(choice({ op: "rpcCall", method: "failDeclared" }, 2))
    out.push(choice({ op: "rpcCall", method: "failDefect" }, 2))
    out.push(choice({ op: "rpcCallBlocking" }, 2))

    for (const id of state.openRpcs.slice(0, 2)) {
      if (snap.rpcOutcomes[id] === "pending") {
        out.push(choice({ op: "rpcUnblock", id }, 3))
      }
    }

    if (!state.servicesClosed) {
      out.push(choice({ op: "closeServices" }, 1))
    }

    return out
  },
  act: async (app, action): Promise<DetailedReply> => {
    const sessionIDs = DETAILED_SESSIONS.map((s) => SessionSchema.ID.make(s))
    const seed = ensureInteractionsSeed({
      sessions: sessionIDs,
      agentID: DETAILED_AGENT_ID,
      rules: DETAILED_RULES,
    })

    if (action.op === "permAssert") {
      const spec = PERM_SPECS[action.kind]
      const id = Permission.ID.make(`${PERM_PREFIX}${nextCounter(app, "perm")}`)
      const generation = app.locationGeneration?.() ?? 0
      const res = await app.runInteractions(
        Effect.gen(function* () {
          yield* seed
          const saved = yield* PermissionSaved.Service
          const location = yield* Location.Service
          const rules = yield* saved.list({ projectID: location.project.id })
          const hadMatchingSavedRule =
            spec.savePattern !== undefined &&
            rules.some((r) => r.action === spec.action && r.resource === spec.savePattern)
          const started = yield* startPermissionAssert({
            id,
            session: action.session,
            request: {
              sessionID: SessionSchema.ID.make(action.session),
              agent: DETAILED_AGENT_ID,
              action: spec.action,
              resources: [spec.resource],
              ...(spec.savePattern ? { save: [spec.savePattern] } : {}),
            },
          })
          return { ...started, hadMatchingSavedRule }
        }),
      )
      return {
        op: "permAssert",
        id,
        session: action.session,
        kind: action.kind,
        outcome: res.outcome,
        instanceId: res.instanceId,
        generation,
        hadMatchingSavedRule: res.hadMatchingSavedRule,
        wasClosed: res.outcome === "cancelled",
      }
    }

    if (action.op === "permReply") {
      return app.runInteractions(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const tracker = getLocationTracker(permission)
          const before = yield* permission.list()
          const target = before.find((r) => r.id === action.id)
          const replyValue: Permission.Reply =
            action.mode === "once" ? "once" : action.mode === "always" ? "always" : "reject"
          const message = action.mode === "rejectWithFeedback" ? "please adjust" : undefined

          const exit = yield* Effect.exit(
            permission.reply({
              requestID: Permission.ID.make(action.id),
              reply: replyValue,
              ...(message ? { message } : {}),
            }),
          )
          const ok = Exit.isSuccess(exit)
          const errorTag = ok
            ? undefined
            : (() => {
                const err = Cause.squash(exit.cause)
                return typeof err === "object" && err !== null && "_tag" in err
                  ? String((err as { readonly _tag: unknown })._tag)
                  : "unknown"
              })()

          const afterSet = new Set((yield* permission.list()).map((r) => r.id))
          const resolvedIds = before.map((r) => r.id).filter((id) => id.startsWith(PERM_PREFIX) && !afterSet.has(id))
          const fibers = resolvedIds
            .map((id) => tracker.perms.get(id)?.fiber)
            .filter((f): f is NonNullable<typeof f> => f !== undefined)
          const hungCount = yield* awaitSettledFibers(fibers)

          const savedAdded =
            ok && action.mode === "always" && target?.save?.[0]
              ? { action: target.action, resource: target.save[0] }
              : undefined

          return {
            op: "permReply",
            id: action.id,
            mode: action.mode,
            ok,
            errorTag,
            resolvedIds,
            savedAdded,
            hungCount,
          }
        }),
      )
    }

    if (action.op === "permReplyStale") {
      return app.runInteractions(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const exit = yield* Effect.exit(
            permission.reply({
              requestID: Permission.ID.make(action.id),
              reply: action.reply,
            }),
          )
          if (Exit.isSuccess(exit)) return { op: "permReplyStale", id: action.id, ok: true }
          const err = Cause.squash(exit.cause)
          const errorTag =
            typeof err === "object" && err !== null && "_tag" in err
              ? String((err as { readonly _tag: unknown })._tag)
              : "unknown"
          return { op: "permReplyStale", id: action.id, ok: false, errorTag }
        }),
      )
    }

    if (action.op === "savedRuleRemove") {
      return app.runInteractions(
        Effect.gen(function* () {
          const saved = yield* PermissionSaved.Service
          const location = yield* Location.Service
          const existing = (yield* saved.list({ projectID: location.project.id })).find((r) => r.id === action.ruleId)
          yield* saved.remove(PermissionSaved.ID.make(action.ruleId))
          return {
            op: "savedRuleRemove",
            ruleId: action.ruleId,
            removed: existing ? { action: existing.action, resource: existing.resource } : undefined,
          }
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
              title: `Detailed Form ${id}`,
              fields: [
                { key: "confirm", type: "boolean", required: true },
                { key: "reason", type: "string", required: true, when: [{ key: "confirm", op: "eq", value: false }] },
              ],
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
            action.mode === "reply"
              ? form.reply({ id: formID, answer: { confirm: true } })
              : form.cancel(formID, { message: "user cancelled" })
          const exit = yield* Effect.exit(effect)
          const ok = Exit.isSuccess(exit)
          const errorTag = ok
            ? undefined
            : (() => {
                const err = Cause.squash(exit.cause)
                return typeof err === "object" && err !== null && "_tag" in err
                  ? String((err as { readonly _tag: unknown })._tag)
                  : "unknown"
              })()
          const tracked = tracker.forms.get(action.id)
          const hungCount = tracked && ok ? yield* awaitSettledFibers([tracked.fiber]) : 0
          return { op: "formSettle", id: action.id, mode: action.mode, ok, errorTag, hungCount }
        }),
      )
    }

    if (action.op === "formInvalidReply") {
      return app.runInteractions(
        Effect.gen(function* () {
          const form = yield* Form.Service
          // Missing required conditional field `reason` when confirm=false -> InvalidAnswerError
          const exit = yield* Effect.exit(form.reply({ id: Form.ID.make(action.id), answer: { confirm: false } }))
          if (Exit.isSuccess(exit)) return { op: "formInvalidReply", id: action.id, ok: true }
          const err = Cause.squash(exit.cause)
          const errorTag =
            typeof err === "object" && err !== null && "_tag" in err
              ? String((err as { readonly _tag: unknown })._tag)
              : "unknown"
          return { op: "formInvalidReply", id: action.id, ok: false, errorTag }
        }),
      )
    }

    if (action.op === "formSettleStale") {
      return app.runInteractions(
        Effect.gen(function* () {
          const form = yield* Form.Service
          const formID = Form.ID.make(action.id)
          const effect =
            action.mode === "reply" ? form.reply({ id: formID, answer: { confirm: true } }) : form.cancel(formID)
          const exit = yield* Effect.exit(effect)
          if (Exit.isSuccess(exit)) return { op: "formSettleStale", id: action.id, mode: action.mode, ok: true }
          const err = Cause.squash(exit.cause)
          const errorTag =
            typeof err === "object" && err !== null && "_tag" in err
              ? String((err as { readonly _tag: unknown })._tag)
              : "unknown"
          return { op: "formSettleStale", id: action.id, mode: action.mode, ok: false, errorTag }
        }),
      )
    }

    if (action.op === "settleSession") {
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
    }

    if (action.op === "rpcRegister") {
      return app.runInteractions(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const rpc = yield* Rpc.Service
          const tracker = getLocationTracker(permission)
          const rpcState = getRpcLocationState(permission)
          if (rpcState.registered) return { op: "rpcRegister", registered: true }
          const reg = yield* rpc
            .register(IntRpc, {
              echo: (input) => Effect.succeed({ echoed: `ok:${input.text}` }),
              failDeclared: (input, ctx) => Effect.fail(ctx.error("int_err", "declared error", { code: input.code })),
              failDefect: () => Effect.die(new Error("boom")),
              wait: (input) =>
                Effect.gen(function* () {
                  const started = rpcState.waitStarted.get(input.callId)
                  if (started) yield* Deferred.succeed(started, undefined).pipe(Effect.ignore)
                  const unblock = rpcState.waitUnblock.get(input.callId)
                  if (!unblock) return { value: "immediate" }
                  const val = yield* Deferred.await(unblock)
                  return { value: val }
                }),
            })
            .pipe(Scope.provide(tracker.scope))
          rpcState.registered = true
          rpcState.dispose = reg.dispose
          return { op: "rpcRegister", registered: true }
        }),
      )
    }

    if (action.op === "rpcUnregister") {
      return app.runInteractions(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const rpcState = getRpcLocationState(permission)
          if (!rpcState.registered || !rpcState.dispose) return { op: "rpcUnregister", unregistered: false }
          yield* rpcState.dispose
          rpcState.registered = false
          rpcState.dispose = undefined
          return { op: "rpcUnregister", unregistered: true }
        }),
      )
    }

    if (action.op === "rpcCall") {
      return app.runInteractions(
        Effect.gen(function* () {
          const rpc = yield* Rpc.Service
          const payload =
            action.method === "echo" ? { text: "ping" } : action.method === "failDeclared" ? { code: 42 } : undefined
          const exit = yield* Effect.exit(rpc.call("int-rpc", action.method, payload))
          if (Exit.isSuccess(exit)) {
            const val = exit.value as { readonly echoed?: string }
            return { op: "rpcCall", method: action.method, ok: true, value: val?.echoed }
          }
          const classified = classifyRpcFailure(Cause.squash(exit.cause))
          return { op: "rpcCall", method: action.method, ok: false, errorType: classified.errorType }
        }),
      )
    }

    if (action.op === "rpcCallBlocking") {
      const id = `${RPC_PREFIX}${nextCounter(app, "rpc")}`
      return app.runInteractions(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const rpc = yield* Rpc.Service
          const tracker = getLocationTracker(permission)
          const rpcState = getRpcLocationState(permission)

          const started = yield* Deferred.make<void>()
          const unblock = yield* Deferred.make<string>()
          const settled = yield* Deferred.make<RpcFiberOutcome>()
          rpcState.waitStarted.set(id, started)
          rpcState.waitUnblock.set(id, unblock)

          const record: TrackedRpcFiber = {
            id,
            fiber: undefined as unknown as Fiber.Fiber<unknown, unknown>,
            unblock,
            outcome: "pending",
          }

          const fiber = yield* rpc.call("int-rpc", "wait", { callId: id }).pipe(
            Effect.onExit((exit) =>
              Effect.gen(function* () {
                if (Exit.isSuccess(exit)) {
                  record.outcome = "ok"
                  const val = exit.value as { readonly value?: string }
                  record.value = val?.value
                  yield* Deferred.succeed(settled, "ok").pipe(Effect.ignore)
                  return
                }
                const classified = classifyRpcFailure(Cause.squash(exit.cause))
                record.outcome = classified.outcome
                record.errorType = classified.errorType
                yield* Deferred.succeed(settled, classified.outcome).pipe(Effect.ignore)
              }),
            ),
            Effect.forkDetach({ startImmediately: true }),
          )

          const tracked: TrackedRpcFiber = Object.assign(record, { fiber })
          tracker.rpcs.set(id, tracked)

          const immediate = yield* Effect.raceFirst(
            Deferred.await(started).pipe(Effect.as("pending" as const)),
            Deferred.await(settled),
          ).pipe(Effect.timeoutOption(Duration.seconds(2)))

          const outcome = immediate._tag === "Some" ? immediate.value : tracked.outcome
          return { op: "rpcCallBlocking", id, outcome, errorType: tracked.errorType }
        }),
      )
    }

    if (action.op === "rpcUnblock") {
      return app.runInteractions(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const tracker = getLocationTracker(permission)
          const tracked = tracker.rpcs.get(action.id)
          if (!tracked || tracked.outcome !== "pending") {
            return { op: "rpcUnblock", id: action.id, unblocked: false, hungCount: 0 }
          }
          yield* Deferred.succeed(tracked.unblock, "done").pipe(Effect.ignore)
          const hungCount = yield* awaitSettledFibers([tracked.fiber])
          return { op: "rpcUnblock", id: action.id, unblocked: true, hungCount }
        }),
      )
    }

    // closeServices: simulates LocationLifecycle.shutdown closing Permission, Form, and Rpc.
    return app.runInteractions(
      Effect.gen(function* () {
        const permission = yield* Permission.Service
        const form = yield* Form.Service
        const rpc = yield* Rpc.Service
        const tracker = getLocationTracker(permission)

        const beforePerms = (yield* permission.list()).map((r) => r.id).filter((id) => id.startsWith(PERM_PREFIX))
        const beforeForms = (yield* form.list()).map((f) => f.id).filter((id) => id.startsWith(FORM_PREFIX))
        const beforeRpcs = Array.from(tracker.rpcs.values())
          .filter((r) => r.outcome === "pending")
          .map((r) => r.id)

        yield* permission.close
        yield* form.close
        yield* rpc.close

        const fibers: Fiber.Fiber<unknown, unknown>[] = [
          ...beforePerms
            .map((id) => tracker.perms.get(id)?.fiber)
            .filter((f): f is NonNullable<typeof f> => f !== undefined),
          ...beforeForms
            .map((id) => tracker.forms.get(id)?.fiber)
            .filter((f): f is NonNullable<typeof f> => f !== undefined),
          ...beforeRpcs
            .map((id) => tracker.rpcs.get(id)?.fiber)
            .filter((f): f is NonNullable<typeof f> => f !== undefined),
        ]
        const hungCount = yield* awaitSettledFibers(fibers)

        return {
          op: "closeServices",
          closedPermIds: beforePerms,
          closedFormIds: beforeForms,
          closedRpcIds: beforeRpcs,
          hungCount,
        }
      }),
    )
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as DetailedReply

    if (r.op === "permAssert") {
      const spec = PERM_SPECS[r.kind]
      if (spec.baseEffect === "allow") {
        assert(
          r.outcome === "allowed",
          "interactions.allow-rule-auto-approved",
          JSON.stringify({ kind: r.kind, outcome: r.outcome }),
        )
      }
      if (spec.baseEffect === "deny") {
        assert(
          r.outcome === "blocked",
          "interactions.deny-rule-always-blocked",
          JSON.stringify({ kind: r.kind, outcome: r.outcome }),
        )
      }
      if (spec.baseEffect === "ask" && r.hadMatchingSavedRule && !r.wasClosed) {
        assert(
          r.outcome === "allowed",
          "interactions.saved-rule-auto-approved",
          JSON.stringify({
            id: r.id,
            kind: r.kind,
            outcome: r.outcome,
          }),
        )
      }
      if (r.outcome === "pending" && !state.closedPerms[r.id] && !state.servicesClosed) {
        state.openPerms[r.id] = {
          session: r.session,
          kind: r.kind,
          action: spec.action,
          resource: spec.resource,
          savePattern: spec.savePattern,
          instanceId: r.instanceId,
          generation: r.generation,
        }
      }
      if (r.outcome !== "pending") {
        delete state.openPerms[r.id]
        state.closedPerms[r.id] = { session: r.session, expectedTerminal: r.outcome }
      }
      emit("perm-assert", { kind: r.kind, outcome: r.outcome })
      return
    }

    if (r.op === "permReply") {
      assert(
        r.hungCount === 0,
        "interactions.perm-reply-no-hanging-fibers",
        JSON.stringify({ id: r.id, hungCount: r.hungCount }),
      )
      if (!r.ok) {
        assert(
          r.errorTag === "Permission.NotFoundError",
          "interactions.perm-reply-miss-is-not-found",
          JSON.stringify({
            id: r.id,
            errorTag: r.errorTag,
          }),
        )
      }
      if (r.savedAdded) {
        state.savedRules[ruleKey(r.savedAdded.action, r.savedAdded.resource)] = r.savedAdded
      }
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
      emit("perm-reply", { mode: r.mode, ok: r.ok, resolvedCount: r.resolvedIds.length })
      return
    }

    if (r.op === "permReplyStale") {
      assert(!r.ok, "interactions.stale-perm-reply-rejected", JSON.stringify({ id: r.id }))
      assert(
        r.errorTag === "Permission.NotFoundError",
        "interactions.stale-perm-reply-not-found",
        JSON.stringify({
          id: r.id,
          errorTag: r.errorTag,
        }),
      )
      emit("perm-reply-stale", { id: r.id })
      return
    }

    if (r.op === "savedRuleRemove") {
      if (r.removed) {
        delete state.savedRules[ruleKey(r.removed.action, r.removed.resource)]
      }
      emit("saved-rule-remove", { removed: Boolean(r.removed) })
      return
    }

    if (r.op === "formAsk") {
      if (r.outcome === "pending" && !state.closedForms[r.id] && !state.servicesClosed) {
        state.openForms[r.id] = { session: r.session, instanceId: r.instanceId, generation: r.generation }
      }
      if (r.outcome !== "pending") {
        delete state.openForms[r.id]
        state.closedForms[r.id] = {
          session: r.session,
          terminalStatus: r.outcome === "answered" ? "answered" : "cancelled",
        }
      }
      emit("form-ask", { session: r.session, outcome: r.outcome })
      return
    }

    if (r.op === "formSettle") {
      assert(
        r.hungCount === 0,
        "interactions.form-settle-no-hanging-fibers",
        JSON.stringify({ id: r.id, hungCount: r.hungCount }),
      )
      if (!r.ok) {
        assert(
          r.errorTag === "Form.AlreadySettledError" || r.errorTag === "Form.NotFoundError",
          "interactions.form-settle-miss-expected-error",
          JSON.stringify({ id: r.id, errorTag: r.errorTag }),
        )
      }
      if (r.ok) {
        const open = state.openForms[r.id]
        if (open) {
          state.closedForms[r.id] = {
            session: open.session,
            terminalStatus: r.mode === "reply" ? "answered" : "cancelled",
          }
          delete state.openForms[r.id]
        }
      }
      emit("form-settle", { mode: r.mode, ok: r.ok })
      return
    }

    if (r.op === "formInvalidReply") {
      assert(!r.ok, "interactions.invalid-form-reply-rejected", JSON.stringify({ id: r.id }))
      assert(
        r.errorTag === "Form.InvalidAnswerError" ||
          r.errorTag === "Form.AlreadySettledError" ||
          r.errorTag === "Form.NotFoundError",
        "interactions.invalid-form-reply-expected-error",
        JSON.stringify({ id: r.id, errorTag: r.errorTag }),
      )
      emit("form-invalid-reply", { errorTag: r.errorTag })
      return
    }

    if (r.op === "formSettleStale") {
      assert(!r.ok, "interactions.stale-form-settle-rejected", JSON.stringify({ id: r.id, mode: r.mode }))
      assert(
        r.errorTag === "Form.AlreadySettledError" || r.errorTag === "Form.NotFoundError",
        "interactions.stale-form-settle-expected-error",
        JSON.stringify({ id: r.id, errorTag: r.errorTag }),
      )
      emit("form-settle-stale", { mode: r.mode, errorTag: r.errorTag })
      return
    }

    if (r.op === "settleSession") {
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
        state.closedForms[id] = { session: r.session, terminalStatus: "cancelled" }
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
          state.closedForms[id] = { session: r.session, terminalStatus: "cancelled" }
        }
      }
      emit("settle-session", {
        session: r.session,
        perms: r.settledPermIds.length,
        forms: r.settledFormIds.length,
      })
      return
    }

    if (r.op === "rpcRegister") {
      state.rpcRegistered = r.registered
      emit("rpc-register")
      return
    }

    if (r.op === "rpcUnregister") {
      state.rpcRegistered = false
      emit("rpc-unregister")
      return
    }

    if (r.op === "rpcCall") {
      if (r.method === "echo") {
        if (r.ok) {
          assert(r.value === "ok:ping", "interactions.rpc-echo-value", JSON.stringify({ value: r.value }))
        }
        if (!r.ok) {
          assert(
            r.errorType === "rpc.unavailable",
            "interactions.rpc-echo-fail-is-unavailable",
            JSON.stringify({
              errorType: r.errorType,
            }),
          )
        }
      }
      if (r.method === "failDeclared") {
        assert(!r.ok, "interactions.rpc-declared-error-fails")
        assert(
          r.errorType === "int_err" || r.errorType === "rpc.unavailable",
          "interactions.rpc-declared-error-type",
          JSON.stringify({ errorType: r.errorType }),
        )
      }
      if (r.method === "failDefect") {
        assert(!r.ok, "interactions.rpc-defect-fails")
        assert(
          r.errorType === "rpc.internal" || r.errorType === "rpc.unavailable",
          "interactions.rpc-defect-normalized",
          JSON.stringify({ errorType: r.errorType }),
        )
      }
      emit("rpc-call", { method: r.method, ok: r.ok, errorType: r.errorType })
      return
    }

    if (r.op === "rpcCallBlocking") {
      if (r.outcome === "pending" && !state.servicesClosed && !state.closedRpcs.includes(r.id)) {
        state.openRpcs.push(r.id)
      }
      if (r.outcome !== "pending") {
        state.openRpcs = state.openRpcs.filter((x) => x !== r.id)
        if (!state.closedRpcs.includes(r.id)) state.closedRpcs.push(r.id)
      }
      emit("rpc-call-blocking", { outcome: r.outcome })
      return
    }

    if (r.op === "rpcUnblock") {
      assert(
        r.hungCount === 0,
        "interactions.rpc-unblock-no-hanging-fiber",
        JSON.stringify({ id: r.id, hungCount: r.hungCount }),
      )
      state.openRpcs = state.openRpcs.filter((x) => x !== r.id)
      if (!state.closedRpcs.includes(r.id)) state.closedRpcs.push(r.id)
      emit("rpc-unblock", { unblocked: r.unblocked })
      return
    }

    // closeServices
    assert(
      r.hungCount === 0,
      "interactions.close-services-no-hanging-fibers",
      JSON.stringify({ hungCount: r.hungCount }),
    )
    state.servicesClosed = true
    for (const [id, item] of Object.entries(state.openPerms)) {
      state.closedPerms[id] = { session: item.session, expectedTerminal: "cancelled" }
      delete state.openPerms[id]
    }
    for (const [id, item] of Object.entries(state.openForms)) {
      state.closedForms[id] = { session: item.session, terminalStatus: "cancelled" }
      delete state.openForms[id]
    }
    for (const id of r.closedPermIds) {
      delete state.openPerms[id]
      if (!state.closedPerms[id]) state.closedPerms[id] = { session: "ses_int_0", expectedTerminal: "cancelled" }
    }
    for (const id of r.closedFormIds) {
      delete state.openForms[id]
      if (!state.closedForms[id]) state.closedForms[id] = { session: "ses_int_0", terminalStatus: "cancelled" }
    }
    for (const id of [...state.openRpcs, ...r.closedRpcIds]) {
      if (!state.closedRpcs.includes(id)) state.closedRpcs.push(id)
    }
    state.openRpcs = []
    emit("close-services", {
      perms: r.closedPermIds.length,
      forms: r.closedFormIds.length,
      rpcs: r.closedRpcIds.length,
    })
  },
  observe: (app) =>
    app.runInteractions(
      Effect.gen(function* () {
        const permission = yield* Permission.Service
        const form = yield* Form.Service
        const saved = yield* PermissionSaved.Service
        const location = yield* Location.Service
        const tracker = getLocationTracker(permission)
        const rpcState = getRpcLocationState(permission)
        const generation = app.locationGeneration?.() ?? 0

        const allPerms = yield* permission.list()
        const allPendingPermIds = allPerms
          .map((r) => r.id)
          .filter((id) => id.startsWith(PERM_PREFIX))
          .sort()

        const permsBySession: Record<DetailedSession, string[]> = {
          ses_int_0: [],
          ses_int_1: [],
        }
        for (const session of DETAILED_SESSIONS) {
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

        const formsBySession: Record<DetailedSession, string[]> = {
          ses_int_0: [],
          ses_int_1: [],
        }
        for (const session of DETAILED_SESSIONS) {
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
        const formStates: Record<string, "pending" | "answered" | "cancelled" | "missing"> = {}
        for (const [id, rec] of tracker.forms) {
          if (!id.startsWith(FORM_PREFIX)) continue
          formOutcomes[id] = rec.outcome
          const st = yield* form.state(Form.ID.make(id)).pipe(
            Effect.map((s) => s.status),
            Effect.catchTag("Form.NotFoundError", () => Effect.succeed("missing" as const)),
          )
          formStates[id] = st
        }

        const rpcOutcomes: Record<string, RpcFiberOutcome> = {}
        for (const [id, rec] of tracker.rpcs) {
          if (id.startsWith(RPC_PREFIX)) rpcOutcomes[id] = rec.outcome
        }

        const savedRows = yield* saved.list({ projectID: location.project.id })
        const savedRules: SavedRuleSnap[] = savedRows
          .filter((r) => r.action.startsWith("int-"))
          .map((r) => ({ id: r.id, action: r.action, resource: r.resource }))
          .sort((a, b) => ruleKey(a.action, a.resource).localeCompare(ruleKey(b.action, b.resource)))

        return {
          instanceId: tracker.instanceId,
          generation,
          allPendingPermIds,
          permsBySession,
          allPendingFormIds,
          formsBySession,
          formStates,
          permOutcomes,
          formOutcomes,
          rpcOutcomes,
          rpcRegistered: rpcState.registered,
          savedRules,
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
      const liveOutcome = snap.permOutcomes[id]
      if (liveOutcome !== undefined) {
        assert(liveOutcome !== "pending", "interactions.closed-perm-fiber-settled", JSON.stringify({ id, liveOutcome }))
      }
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
      const liveOutcome = snap.formOutcomes[id]
      if (liveOutcome !== undefined) {
        assert(liveOutcome !== "pending", "interactions.closed-form-fiber-settled", JSON.stringify({ id, liveOutcome }))
      }
      const liveState = snap.formStates[id]
      if (liveState !== undefined && liveState !== "missing" && closed.terminalStatus !== undefined) {
        assert(
          liveState === closed.terminalStatus,
          "interactions.closed-form-terminal-state-stable",
          JSON.stringify({
            id,
            expected: closed.terminalStatus,
            observed: liveState,
          }),
        )
      }
    }

    // 2. Open items on the active unclosed location appear in pending lists.
    if (!state.servicesClosed) {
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
          }),
        )
      }
    }

    // 3. When services are closed, ALL pending permissions, forms, and blocking RPCs are empty/settled.
    if (state.servicesClosed) {
      assert(
        snap.allPendingPermIds.length === 0,
        "interactions.closed-location-perms-empty",
        JSON.stringify({
          pending: snap.allPendingPermIds,
        }),
      )
      assert(
        snap.allPendingFormIds.length === 0,
        "interactions.closed-location-forms-empty",
        JSON.stringify({
          pending: snap.allPendingFormIds,
        }),
      )
      for (const [id, outcome] of Object.entries(snap.rpcOutcomes)) {
        assert(outcome !== "pending", "interactions.closed-location-rpcs-settled", JSON.stringify({ id, outcome }))
      }
    }

    // 4. Saved permission rules in SQLite have no duplicates and survive restarts.
    const seenKeys = new Set<string>()
    for (const rule of snap.savedRules) {
      const k = ruleKey(rule.action, rule.resource)
      assert(!seenKeys.has(k), "interactions.saved-rules-unique", JSON.stringify({ rule }))
      seenKeys.add(k)
    }
    for (const [k, expected] of Object.entries(state.savedRules)) {
      assert(
        seenKeys.has(k),
        "interactions.saved-rule-persisted",
        JSON.stringify({ expected, observed: snap.savedRules }),
      )
    }

    // 5. No pending permission ask should remain if a matching saved rule already exists!
    // (When `always` is replied, sibling matching pending asks must also be auto-resolved.)
    for (const [id, open] of Object.entries(state.openPerms)) {
      if (open.instanceId !== snap.instanceId || open.generation !== snap.generation) continue
      if (!open.savePattern) continue
      const k = ruleKey(open.action, open.savePattern)
      if (seenKeys.has(k)) {
        assert(
          !snap.allPendingPermIds.includes(id),
          "interactions.saved-rule-resolved-sibling-pending",
          JSON.stringify({
            id,
            rule: k,
          }),
        )
      }
    }

    // 6. Closed RPC fibers are never pending.
    for (const id of state.closedRpcs) {
      const outcome = snap.rpcOutcomes[id]
      if (outcome !== undefined) {
        assert(outcome !== "pending", "interactions.closed-rpc-fiber-settled", JSON.stringify({ id, outcome }))
      }
    }
  },
  onRestart: (state) => {
    // Ephemeral in-memory state resets across restarts; `savedRules` in SQLite persists!
    state.openPerms = {}
    state.openForms = {}
    state.rpcRegistered = false
    state.openRpcs = []
    state.servicesClosed = false
  },
}
