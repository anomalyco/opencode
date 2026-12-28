import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { Agent } from "@opencode/core/agent"
import { Form } from "@opencode/core/form"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { PermissionSaved } from "@opencode/core/permission/saved"
import { Rpc } from "@opencode/core/rpc"
import { SessionSchema } from "@opencode/core/session/schema"
import { Cause, Deferred, Duration, Effect, Exit, Fiber, Schema, Scope } from "effect"
import { openCoreApp, type CoreApp } from "./harness"
import simple, {
  INT_SESSIONS,
  awaitFibers,
  buildInteractionsLayer,
  ensureInteractionsSeed,
  getIntTracker,
  interactionsAct,
  interactionsCheck,
  interactionsChoices,
  interactionsObserve,
  interactionsReply,
  interactionsState,
  isInteractionsAction,
  startPermAssert,
  type IntSession,
  type InteractionsAction,
  type InteractionsServices,
  type InteractionsSnap,
  type InteractionsState,
  type PermOutcome,
} from "./interactions.simple.tear"

const DET_AGENT = Agent.ID.make("int-agent-det")
const DET_RULES: Permission.Ruleset = [
  { action: "int-read", resource: "*", effect: "ask" },
  { action: "int-write", resource: "*", effect: "ask" },
  { action: "int-write", resource: "secret/*", effect: "deny" },
  { action: "int-ping", resource: "*", effect: "allow" },
]
const DET_PERM_PREFIX = "per_int_d_"

type DetPermKind = "read-a" | "read-b" | "write-secret" | "ping-allow"
const PERM_SPECS: Record<
  DetPermKind,
  {
    readonly action: string
    readonly resource: string
    readonly save?: string
    readonly base: "ask" | "allow" | "deny"
  }
> = {
  "read-a": { action: "int-read", resource: "docs/a.txt", save: "docs/*", base: "ask" },
  "read-b": { action: "int-read", resource: "docs/b.txt", save: "docs/*", base: "ask" },
  "write-secret": { action: "int-write", resource: "secret/key.txt", base: "deny" },
  "ping-allow": { action: "int-ping", resource: "any", base: "allow" },
}

const IntRpc = Rpc.define({
  id: "int-rpc",
  methods: {
    echo: { input: Schema.Struct({ text: Schema.String }), output: Schema.Struct({ echoed: Schema.String }) },
    failDeclared: {
      input: Schema.Struct({ code: Schema.Int }),
      output: Schema.String,
      errors: { int_err: Schema.Struct({ code: Schema.Int }) },
    },
    failDefect: { input: Schema.Undefined, output: Schema.String },
    wait: { input: Schema.Struct({ id: Schema.String }), output: Schema.Struct({ value: Schema.String }) },
  },
  events: {},
})

type RpcOutcome = "pending" | "ok" | "unavailable" | "error"
interface RpcTracker {
  registered: boolean
  dispose?: Effect.Effect<void>
  readonly started: Map<string, Deferred.Deferred<void>>
  readonly unblock: Map<string, Deferred.Deferred<string>>
  readonly calls: Map<string, { fiber: Fiber.Fiber<unknown, unknown>; outcome: RpcOutcome }>
}

const rpcTrackers = new WeakMap<Permission.Interface, RpcTracker>()
function getRpcTracker(permission: Permission.Interface): RpcTracker {
  const existing = rpcTrackers.get(permission)
  if (existing) return existing
  const fresh: RpcTracker = { registered: false, started: new Map(), unblock: new Map(), calls: new Map() }
  rpcTrackers.set(permission, fresh)
  return fresh
}

function errorTag(exit: Exit.Exit<unknown, unknown>): string {
  if (!Exit.isFailure(exit)) return ""
  const err = Cause.squash(exit.cause)
  if (typeof err === "object" && err !== null && "_tag" in err) return String((err as { readonly _tag: unknown })._tag)
  return "unknown"
}

function rpcErrorType(exit: Exit.Exit<unknown, unknown>): string {
  if (!Exit.isFailure(exit)) return ""
  const err = Cause.squash(exit.cause)
  if (typeof err === "object" && err !== null && "type" in err) return String((err as { readonly type: unknown }).type)
  return "unknown"
}

type Action =
  | InteractionsAction
  | { readonly op: "int:detPermAsk"; readonly session: IntSession; readonly kind: DetPermKind }
  | { readonly op: "int:detPermReply"; readonly id: string; readonly mode: "always" | "rejectWithFeedback" }
  | { readonly op: "int:savedRemove"; readonly ruleId: string }
  | { readonly op: "int:permReplyStale"; readonly id: string }
  | { readonly op: "int:formInvalidReply"; readonly id: string }
  | { readonly op: "int:formSettleStale"; readonly id: string; readonly mode: "reply" | "cancel" }
  | { readonly op: "int:rpcRegister" }
  | { readonly op: "int:rpcUnregister" }
  | { readonly op: "int:rpcCall"; readonly method: "echo" | "failDeclared" | "failDefect" }
  | { readonly op: "int:rpcWait" }
  | { readonly op: "int:rpcUnblock"; readonly id: string }
  | { readonly op: "int:closeServices" }

interface State extends InteractionsState {
  detClosedPerms: Record<string, PermOutcome | undefined>
  detSavedRules: Record<string, boolean>
  detOpenRpcs: string[]
  detServicesClosed: boolean
}

interface Snap extends InteractionsSnap {
  readonly detPendingPerms: string[]
  readonly detPermOutcomes: Record<string, PermOutcome>
  readonly detSavedRules: readonly { readonly id: string; readonly action: string; readonly resource: string }[]
  readonly detRpcRegistered: boolean
  readonly detRpcOutcomes: Record<string, RpcOutcome>
}

const detailedHost = host<CoreApp<InteractionsServices>, Action, unknown, Snap>({
  open: (_ctx: HostCtx) => openCoreApp({ prefix: "interactions-det", buildLayer: buildInteractionsLayer }),
  close: (app) => app.close(),
  act: async (app, action) => {
    if (isInteractionsAction(action)) return interactionsAct(app, action)
    const seed = ensureInteractionsSeed(DET_AGENT, DET_RULES)

    if (action.op === "int:detPermAsk") {
      const id = Permission.ID.make(app.nextId("per_int_d"))
      const spec = PERM_SPECS[action.kind]
      return app.run(
        Effect.gen(function* () {
          yield* seed
          const saved = yield* PermissionSaved.Service
          const loc = yield* Location.Service
          const rules = yield* saved.list({ projectID: loc.project.id })
          const hadSaved =
            spec.save !== undefined && rules.some((r) => r.action === spec.action && r.resource === spec.save)
          const res = yield* startPermAssert(id, action.session, {
            sessionID: SessionSchema.ID.make(action.session),
            agent: DET_AGENT,
            action: spec.action,
            resources: [spec.resource],
            save: spec.save ? [spec.save] : undefined,
          })
          const rulesAfter = hadSaved ? yield* saved.list({ projectID: loc.project.id }) : []
          const stillSaved =
            spec.save !== undefined && rulesAfter.some((r) => r.action === spec.action && r.resource === spec.save)
          return { op: action.op, id, kind: action.kind, outcome: res.outcome, hadSaved, stillSaved }
        }),
      )
    }

    if (action.op === "int:detPermReply") {
      return app.run(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const tracker = getIntTracker(permission)
          const before = yield* permission.list()
          const target = before.find((r) => r.id === action.id)
          const replyInput =
            action.mode === "always"
              ? { requestID: Permission.ID.make(action.id), reply: "always" as const }
              : { requestID: Permission.ID.make(action.id), reply: "reject" as const, message: "needs fix" }
          const exit = yield* Effect.exit(permission.reply(replyInput))
          const afterSet = new Set((yield* permission.list()).map((r) => r.id))
          const resolvedIds = before.map((r) => r.id).filter((i) => i.startsWith(DET_PERM_PREFIX) && !afterSet.has(i))
          const hungCount = yield* awaitFibers(
            resolvedIds
              .map((i) => tracker.perms.get(i)?.fiber)
              .filter((f): f is Fiber.Fiber<unknown, unknown> => f !== undefined),
          )
          const outcome = tracker.perms.get(action.id)?.outcome
          const savedKey =
            Exit.isSuccess(exit) && action.mode === "always" && target?.save?.[0]
              ? `${target.action}::${target.save[0]}`
              : undefined
          return {
            op: action.op,
            id: action.id,
            mode: action.mode,
            ok: Exit.isSuccess(exit),
            tag: errorTag(exit),
            resolvedIds,
            hungCount,
            outcome,
            savedKey,
          }
        }),
      )
    }

    if (action.op === "int:savedRemove") {
      return app.run(
        Effect.gen(function* () {
          const saved = yield* PermissionSaved.Service
          const loc = yield* Location.Service
          const rule = (yield* saved.list({ projectID: loc.project.id })).find((r) => r.id === action.ruleId)
          yield* saved.remove(PermissionSaved.ID.make(action.ruleId))
          return { op: action.op, key: rule ? `${rule.action}::${rule.resource}` : undefined }
        }),
      )
    }

    if (action.op === "int:permReplyStale") {
      return app.run(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const exit = yield* Effect.exit(permission.reply({ requestID: Permission.ID.make(action.id), reply: "once" }))
          return { op: action.op, id: action.id, ok: Exit.isSuccess(exit), tag: errorTag(exit) }
        }),
      )
    }

    if (action.op === "int:formInvalidReply") {
      return app.run(
        Effect.gen(function* () {
          const form = yield* Form.Service
          const exit = yield* Effect.exit(form.reply({ id: Form.ID.make(action.id), answer: {} }))
          return { op: action.op, id: action.id, ok: Exit.isSuccess(exit), tag: errorTag(exit) }
        }),
      )
    }

    if (action.op === "int:formSettleStale") {
      return app.run(
        Effect.gen(function* () {
          const form = yield* Form.Service
          const fid = Form.ID.make(action.id)
          const eff = action.mode === "reply" ? form.reply({ id: fid, answer: { note: "dup" } }) : form.cancel(fid)
          const exit = yield* Effect.exit(eff)
          return { op: action.op, id: action.id, ok: Exit.isSuccess(exit), tag: errorTag(exit) }
        }),
      )
    }

    if (action.op === "int:rpcRegister") {
      return app.run(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const rpc = yield* Rpc.Service
          const tracker = getIntTracker(permission)
          const rt = getRpcTracker(permission)
          if (rt.registered) return { op: action.op, registered: true }
          const reg = yield* rpc
            .register(IntRpc, {
              echo: (i) => Effect.succeed({ echoed: `ok:${i.text}` }),
              failDeclared: (i, ctx) => Effect.fail(ctx.error("int_err", "declared", { code: i.code })),
              failDefect: () => Effect.die(new Error("boom")),
              wait: (i) =>
                Effect.gen(function* () {
                  const s = rt.started.get(i.id)
                  if (s) yield* Deferred.succeed(s, undefined).pipe(Effect.ignore)
                  const u = rt.unblock.get(i.id)
                  return { value: u ? yield* Deferred.await(u) : "fast" }
                }),
            })
            .pipe(Scope.provide(tracker.scope))
          rt.registered = true
          rt.dispose = reg.dispose
          return { op: action.op, registered: true }
        }),
      )
    }

    if (action.op === "int:rpcUnregister") {
      return app.run(
        Effect.gen(function* () {
          const rt = getRpcTracker(yield* Permission.Service)
          if (!rt.registered || !rt.dispose) return { op: action.op, unregistered: false }
          yield* rt.dispose
          rt.registered = false
          rt.dispose = undefined
          return { op: action.op, unregistered: true }
        }),
      )
    }

    if (action.op === "int:rpcCall") {
      return app.run(
        Effect.gen(function* () {
          const rpc = yield* Rpc.Service
          const payload =
            action.method === "echo" ? { text: "hi" } : action.method === "failDeclared" ? { code: 7 } : undefined
          const exit = yield* Effect.exit(rpc.call("int-rpc", action.method, payload))
          if (Exit.isSuccess(exit))
            return {
              op: action.op,
              method: action.method,
              ok: true,
              value: (exit.value as { readonly echoed?: string })?.echoed,
            }
          return { op: action.op, method: action.method, ok: false, errType: rpcErrorType(exit) }
        }),
      )
    }

    if (action.op === "int:rpcWait") {
      const id = app.nextId("rpc_int_d")
      return app.run(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const rpc = yield* Rpc.Service
          const rt = getRpcTracker(permission)
          const started = yield* Deferred.make<void>()
          const unblock = yield* Deferred.make<string>()
          const settled = yield* Deferred.make<RpcOutcome>()
          rt.started.set(id, started)
          rt.unblock.set(id, unblock)
          const rec: { fiber: Fiber.Fiber<unknown, unknown>; outcome: RpcOutcome } = {
            fiber: undefined as unknown as Fiber.Fiber<unknown, unknown>,
            outcome: "pending",
          }
          rec.fiber = yield* rpc.call("int-rpc", "wait", { id }).pipe(
            Effect.onExit((exit) => {
              rec.outcome = Exit.isSuccess(exit)
                ? "ok"
                : rpcErrorType(exit) === "rpc.unavailable"
                  ? "unavailable"
                  : "error"
              return Deferred.succeed(settled, rec.outcome).pipe(Effect.ignore)
            }),
            Effect.forkDetach({ startImmediately: true }),
          )
          rt.calls.set(id, rec)
          const got = yield* Effect.raceFirst(
            Deferred.await(started).pipe(Effect.as("pending" as const)),
            Deferred.await(settled),
          ).pipe(Effect.timeoutOption(Duration.seconds(2)))
          return { op: action.op, id, outcome: got._tag === "Some" ? got.value : rec.outcome }
        }),
      )
    }

    if (action.op === "int:rpcUnblock") {
      return app.run(
        Effect.gen(function* () {
          const rt = getRpcTracker(yield* Permission.Service)
          const u = rt.unblock.get(action.id)
          const rec = rt.calls.get(action.id)
          if (!u || !rec) return { op: action.op, id: action.id, hungCount: 0 }
          yield* Deferred.succeed(u, "done").pipe(Effect.ignore)
          return { op: action.op, id: action.id, hungCount: yield* awaitFibers([rec.fiber]) }
        }),
      )
    }

    return app.run(
      Effect.gen(function* () {
        const permission = yield* Permission.Service
        const form = yield* Form.Service
        const rpc = yield* Rpc.Service
        const tracker = getIntTracker(permission)
        const rt = getRpcTracker(permission)
        const fibers = [
          ...[...tracker.perms.values()].filter((p) => p.outcome === "pending").map((p) => p.fiber),
          ...[...tracker.forms.values()].filter((f) => f.outcome === "pending").map((f) => f.fiber),
          ...[...rt.calls.values()].filter((c) => c.outcome === "pending").map((c) => c.fiber),
        ]
        yield* permission.close
        yield* form.close
        yield* rpc.close
        const hungCount = yield* awaitFibers(fibers)
        const remainingPerms = (yield* permission.list()).length
        const remainingForms = (yield* form.list()).length
        return { op: action.op, hungCount, remainingPerms, remainingForms }
      }),
    )
  },
  observe: async (app) => {
    const base = await interactionsObserve(app)
    const extra = await app.run(
      Effect.gen(function* () {
        const permission = yield* Permission.Service
        const saved = yield* PermissionSaved.Service
        const loc = yield* Location.Service
        const tracker = getIntTracker(permission)
        const rt = getRpcTracker(permission)
        const detPendingPerms = (yield* permission.list())
          .map((r) => r.id)
          .filter((i) => i.startsWith(DET_PERM_PREFIX))
          .sort()
        const detPermOutcomes: Record<string, PermOutcome> = {}
        for (const [id, rec] of tracker.perms) if (id.startsWith(DET_PERM_PREFIX)) detPermOutcomes[id] = rec.outcome
        const detSavedRules = (yield* saved.list({ projectID: loc.project.id })).map((r) => ({
          id: r.id,
          action: r.action,
          resource: r.resource,
        }))
        const detRpcOutcomes: Record<string, RpcOutcome> = {}
        for (const [id, rec] of rt.calls) detRpcOutcomes[id] = rec.outcome
        return { detPendingPerms, detPermOutcomes, detSavedRules, detRpcRegistered: rt.registered, detRpcOutcomes }
      }),
    )
    return { ...base, ...extra }
  },
})

export default test({
  ...simple,
  id: "interactions-detailed",
  maxSteps: 28,
  concurrency: 2,
  hosts: { app: detailedHost },
  state: (): State => ({
    ...interactionsState(),
    detClosedPerms: {},
    detSavedRules: {},
    detOpenRpcs: [],
    detServicesClosed: false,
  }),
  choices: (w): Choice<Action>[] => {
    const out: Choice<Action>[] = [...interactionsChoices(w.state, w.snapshots.app, w.step)]
    const snap = w.snapshots.app
    const kinds: DetPermKind[] = ["read-a", "read-b", "write-secret", "ping-allow"]
    const session = INT_SESSIONS[w.step % 2]
    for (const kind of kinds) out.push(choice({ op: "int:detPermAsk", session, kind }, 2))
    for (const id of snap.detPendingPerms.slice(0, 2)) {
      out.push(
        choice({ op: "int:detPermReply", id, mode: "always" }, 3),
        choice({ op: "int:detPermReply", id, mode: "rejectWithFeedback" }, 2),
      )
    }
    if (snap.detSavedRules.length > 0) out.push(choice({ op: "int:savedRemove", ruleId: snap.detSavedRules[0].id }, 1))
    const closedPerm =
      Object.entries(w.state.intClosed).find(([, c]) => c.kind === "perm")?.[0] ??
      Object.keys(w.state.detClosedPerms)[0]
    if (closedPerm) out.push(choice({ op: "int:permReplyStale", id: closedPerm }, 2))
    if (snap.intPendingForms.length > 0)
      out.push(choice({ op: "int:formInvalidReply", id: snap.intPendingForms[0] }, 2))
    const closedForm = Object.entries(w.state.intClosed).find(([, c]) => c.kind === "form")?.[0]
    if (closedForm)
      out.push(choice({ op: "int:formSettleStale", id: closedForm, mode: w.step % 2 === 0 ? "reply" : "cancel" }, 2))
    out.push(
      choice(snap.detRpcRegistered ? { op: "int:rpcUnregister" } : { op: "int:rpcRegister" }, 2),
      choice({ op: "int:rpcCall", method: "echo" }, 2),
      choice({ op: "int:rpcCall", method: "failDeclared" }, 1),
      choice({ op: "int:rpcCall", method: "failDefect" }, 1),
      choice({ op: "int:rpcWait" }, 2),
    )
    const pendingRpc = w.state.detOpenRpcs.find((id) => snap.detRpcOutcomes[id] === "pending")
    if (pendingRpc) out.push(choice({ op: "int:rpcUnblock", id: pendingRpc }, 3))
    if (w.step > 1 && !w.state.detServicesClosed) out.push(choice({ op: "int:closeServices" }, 1))
    return out
  },
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, sent, raw) => {
    if (sent.action.op === "core:restart") {
      interactionsReply(w.state, raw)
      w.state.detOpenRpcs = []
      w.state.detServicesClosed = false
      return
    }
    if (isInteractionsAction(sent.action)) {
      interactionsReply(w.state, raw)
      return
    }
    const r = raw as Record<string, unknown>
    if (r.op === "int:detPermAsk") {
      const kind = r.kind as DetPermKind
      const outcome = r.outcome as PermOutcome
      if (kind === "write-secret")
        assert(outcome === "blocked" || outcome === "cancelled", "int.deny-blocked", JSON.stringify(r))
      if (kind === "ping-allow")
        assert(outcome === "allowed" || outcome === "cancelled", "int.allow-immediate", JSON.stringify(r))
      if (r.hadSaved === true && r.stillSaved === true)
        assert(outcome === "allowed" || outcome === "cancelled", "int.saved-rule-valid", JSON.stringify(r))
      if (outcome !== "pending") w.state.detClosedPerms[String(r.id)] = outcome
      return
    }
    if (r.op === "int:detPermReply") {
      assert(r.hungCount === 0, "int.det-perm-reply-no-hang", JSON.stringify(r))
      for (const id of r.resolvedIds as string[]) w.state.detClosedPerms[id] = undefined
      if (!r.ok) {
        assert(r.tag === "Permission.NotFoundError", "int.det-perm-reply-err", JSON.stringify(r))
        return
      }
      w.state.detClosedPerms[String(r.id)] = r.outcome as PermOutcome | undefined
      if (r.mode === "rejectWithFeedback")
        assert(
          r.outcome === "corrected" || r.outcome === "cancelled" || r.outcome === "declined",
          "int.feedback-corrected",
          JSON.stringify(r),
        )
      if (typeof r.savedKey === "string") w.state.detSavedRules[r.savedKey] = true
      return
    }
    if (r.op === "int:savedRemove") {
      if (typeof r.key === "string") delete w.state.detSavedRules[r.key]
      return
    }
    if (r.op === "int:permReplyStale") {
      assert(r.ok === false && r.tag === "Permission.NotFoundError", "int.stale-perm-rejected", JSON.stringify(r))
      return
    }
    if (r.op === "int:formInvalidReply") {
      assert(
        r.ok === false &&
          ["Form.InvalidAnswerError", "Form.AlreadySettledError", "Form.NotFoundError"].includes(String(r.tag)),
        "int.invalid-form-rejected",
        JSON.stringify(r),
      )
      return
    }
    if (r.op === "int:formSettleStale") {
      assert(
        r.ok === false && ["Form.AlreadySettledError", "Form.NotFoundError"].includes(String(r.tag)),
        "int.stale-form-rejected",
        JSON.stringify(r),
      )
      return
    }
    if (r.op === "int:rpcCall") {
      if (r.method === "echo")
        assert(
          (r.ok === true && r.value === "ok:hi") || (r.ok === false && r.errType === "rpc.unavailable"),
          "int.rpc-echo",
          JSON.stringify(r),
        )
      if (r.method === "failDeclared")
        assert(
          r.ok === false && (r.errType === "int_err" || r.errType === "rpc.unavailable"),
          "int.rpc-declared-err",
          JSON.stringify(r),
        )
      if (r.method === "failDefect") assert(r.ok === false, "int.rpc-defect-err", JSON.stringify(r))
      return
    }
    if (r.op === "int:rpcWait") {
      if (r.outcome === "pending") w.state.detOpenRpcs.push(String(r.id))
      return
    }
    if (r.op === "int:rpcUnblock") {
      assert(r.hungCount === 0, "int.rpc-unblock-no-hang", JSON.stringify(r))
      w.state.detOpenRpcs = w.state.detOpenRpcs.filter((i) => i !== String(r.id))
      return
    }
    if (r.op === "int:closeServices") {
      assert(r.hungCount === 0, "int.close-no-hang", JSON.stringify(r))
      assert(r.remainingPerms === 0 && r.remainingForms === 0, "int.close-empties-pending", JSON.stringify(r))
      w.state.detServicesClosed = true
      w.state.intOpen = {}
      w.state.detOpenRpcs = []
    }
  },
  check: (w) => {
    interactionsCheck(w.state, w.snapshots.app)
    const snap = w.snapshots.app
    for (const id of Object.keys(w.state.detClosedPerms)) {
      assert(!snap.detPendingPerms.includes(id), "int.det-closed-perm-absent", id)
      assert(snap.detPermOutcomes[id] !== "pending", "int.det-closed-perm-settled", id)
    }
    const savedKeys = new Set(snap.detSavedRules.map((r) => `${r.action}::${r.resource}`))
    for (const key of Object.keys(w.state.detSavedRules)) {
      assert(savedKeys.has(key), "int.saved-rule-persists", JSON.stringify({ key, got: [...savedKeys] }))
    }
  },
})
