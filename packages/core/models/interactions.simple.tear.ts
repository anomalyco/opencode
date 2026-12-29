import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { Agent } from "@opencode/core/agent"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Form } from "@opencode/core/form"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { PermissionSaved } from "@opencode/core/permission/saved"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Rpc } from "@opencode/core/rpc"
import { AbsolutePath } from "@opencode/core/schema"
import { InteractionSettlement } from "@opencode/core/session/interaction-settlement"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Cause, Deferred, Duration, Effect, Exit, Fiber, Layer, Scope } from "effect"
import eventBusSimple, {
  eventBusAct,
  eventBusCheck,
  eventBusChoices,
  eventBusObserve,
  eventBusReply,
  eventBusState,
  isEventBusAction,
  type EventBusAction,
  type EventBusServices,
  type EventBusSnap,
  type EventBusState,
} from "./event-bus.simple.tear"
import { baseReplacements, openCoreApp, type CoreApp, type CoreAppCtx } from "./harness"

export type InteractionsServices =
  | EventBusServices
  | BlobStore.Service
  | Location.Service
  | Agent.Service
  | SessionStore.Service
  | PermissionSaved.Service
  | Permission.Service
  | Form.Service
  | Rpc.Service
export type InteractionsRunner = <A, E>(effect: Effect.Effect<A, E, InteractionsServices>) => Promise<A>
export const INT_SESSIONS = ["ses_int_0", "ses_int_1"] as const
export type IntSession = (typeof INT_SESSIONS)[number]
export const INT_RESOURCES = ["int-file-0.txt", "int-file-1.txt"] as const
export type IntResource = (typeof INT_RESOURCES)[number]
export type PermOutcome = "pending" | "allowed" | "blocked" | "declined" | "corrected" | "cancelled" | "error"
export type FormOutcome = "pending" | "answered" | "cancelled" | "error"
export interface TrackedFiber<O extends string> {
  readonly id: string
  readonly session: string
  fiber: Fiber.Fiber<unknown, unknown>
  outcome: O
}
export interface IntTracker {
  readonly instanceId: number
  readonly scope: Scope.Closeable
  readonly perms: Map<string, TrackedFiber<PermOutcome>>
  readonly forms: Map<string, TrackedFiber<FormOutcome>>
}

const SIMPLE_AGENT = Agent.ID.make("int-agent-simple")
const SIMPLE_RULES: Permission.Ruleset = [{ action: "int-op", resource: "*", effect: "ask" }]
const PERM_PREFIX = "per_int_s_"
const FORM_PREFIX = "frm_int_s_"
let nextInstanceId = 1
const trackers = new WeakMap<Permission.Interface, IntTracker>()

export function getIntTracker(permission: Permission.Interface): IntTracker {
  const existing = trackers.get(permission)
  if (existing) return existing
  const fresh: IntTracker = {
    instanceId: nextInstanceId++,
    scope: Effect.runSync(Scope.make()),
    perms: new Map(),
    forms: new Map(),
  }
  trackers.set(permission, fresh)
  return fresh
}

export function classifyPermExit(exit: Exit.Exit<void, unknown>): Exclude<PermOutcome, "pending"> {
  if (Exit.isSuccess(exit)) return "allowed"
  const err = Cause.squash(exit.cause)
  const tag =
    typeof err === "object" && err !== null && "_tag" in err ? (err as { readonly _tag: unknown })._tag : undefined
  if (tag === "Permission.BlockedError") return "blocked"
  if (tag === "Permission.DeclinedError") return "declined"
  if (tag === "Permission.CancelledError") return "cancelled"
  if (tag === "Permission.CorrectedError") return "corrected"
  return "error"
}

export function ensureInteractionsSeed(agentID: Agent.ID, rules: Permission.Ruleset) {
  return Effect.gen(function* () {
    const { db } = yield* Database.Service
    const loc = yield* Location.Service
    const agents = yield* Agent.Service
    const tracker = getIntTracker(yield* Permission.Service)
    yield* db
      .insert(ProjectTable)
      .values({ id: loc.project.id, worktree: loc.project.directory, sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    for (const s of INT_SESSIONS) {
      yield* db
        .insert(SessionTable)
        .values({
          id: SessionSchema.ID.make(s),
          project_id: loc.project.id,
          slug: `int-${s}`,
          directory: loc.directory,
          title: `Int ${s}`,
          version: "test",
          agent: agentID,
        })
        .onConflictDoNothing()
        .run()
        .pipe(Effect.orDie)
    }
    if (!(yield* agents.get(agentID))) {
      yield* agents
        .transform((ed) =>
          ed.update(agentID, (a) => {
            a.permissions = [...rules]
          }),
        )
        .pipe(Scope.provide(tracker.scope))
    }
  })
}

function startTracked<A, O extends string>(
  id: string,
  session: string,
  map: Map<string, TrackedFiber<O>>,
  instanceId: number,
  isReady: (ev: { readonly type: string; readonly data: unknown }) => boolean,
  effect: Effect.Effect<A, unknown>,
  classify: (exit: Exit.Exit<A, unknown>) => O,
) {
  return Effect.gen(function* () {
    const bus = yield* Bus.Service
    const ready = yield* Deferred.make<void>()
    const settled = yield* Deferred.make<O>()
    const unsub = yield* bus.listen((ev) =>
      isReady(ev) ? Deferred.succeed(ready, undefined).pipe(Effect.asVoid) : Effect.void,
    )
    const rec: TrackedFiber<O> = {
      id,
      session,
      fiber: undefined as unknown as Fiber.Fiber<unknown, unknown>,
      outcome: "pending" as O,
    }
    rec.fiber = yield* effect.pipe(
      Effect.onExit((exit) => {
        rec.outcome = classify(exit)
        return Deferred.succeed(settled, rec.outcome).pipe(Effect.ignore)
      }),
      Effect.forkDetach({ startImmediately: true }),
    )
    map.set(id, rec)
    const got = yield* Effect.raceFirst(
      Deferred.await(ready).pipe(Effect.as("pending" as O)),
      Deferred.await(settled),
    ).pipe(Effect.timeoutOption(Duration.seconds(2)), Effect.ensuring(unsub))
    return { outcome: got._tag === "Some" ? got.value : rec.outcome, instanceId }
  })
}

export function startPermAssert(id: Permission.ID, session: string, request: Permission.AssertInput) {
  return Effect.gen(function* () {
    const permission = yield* Permission.Service
    const tracker = getIntTracker(permission)
    return yield* startTracked(
      id,
      session,
      tracker.perms,
      tracker.instanceId,
      (ev) => ev.type === Permission.Event.Asked.type && (ev.data as { readonly id?: string }).id === id,
      permission.assert({ ...request, id }),
      classifyPermExit,
    )
  })
}

export function awaitFibers(fibers: readonly Fiber.Fiber<unknown, unknown>[]): Effect.Effect<number> {
  if (fibers.length === 0) return Effect.succeed(0)
  return Effect.forEach(fibers, (f) =>
    Fiber.await(f).pipe(
      Effect.timeoutOption(Duration.seconds(1)),
      Effect.map((o) => (o._tag === "Some" ? 0 : 1)),
    ),
  ).pipe(Effect.map((ns) => ns.reduce<number>((a, b) => a + b, 0)))
}

export function buildInteractionsLayer(ctx: CoreAppCtx): Layer.Layer<InteractionsServices> {
  const dir = AbsolutePath.make(ctx.dir("int-default"))
  const location = Location.Service.of({
    directory: dir,
    workspaceID: undefined,
    project: { id: Project.ID.global, directory: dir, canonical: dir },
    vcs: undefined,
  })
  return AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      BlobStore.node,
      FSUtil.node,
      Location.node,
      SessionStore.node,
      PermissionSaved.node,
      Agent.node,
      PluginHooks.node,
      Permission.node,
      Form.node,
      Rpc.node,
    ]),
    [
      ...baseReplacements(ctx),
      Location.node.replace(Layer.succeed(Location.Service, location)),
      Config.node.replace(Config.testLayer()),
    ],
  ) as Layer.Layer<InteractionsServices>
}

export type InteractionsAction =
  | EventBusAction
  | { readonly op: "int:permAsk"; readonly session: IntSession; readonly resource: IntResource }
  | { readonly op: "int:permReply"; readonly id: string; readonly reply: "once" | "reject" }
  | { readonly op: "int:formAsk"; readonly session: IntSession }
  | { readonly op: "int:formSettle"; readonly id: string; readonly mode: "reply" | "cancel" }
  | { readonly op: "int:settle"; readonly session: IntSession }

const INT_OPS = new Set(["int:permAsk", "int:permReply", "int:formAsk", "int:formSettle", "int:settle"])
export function isInteractionsAction(action: { readonly op: string }): action is InteractionsAction {
  return isEventBusAction(action) || INT_OPS.has(action.op)
}

export interface InteractionsState extends EventBusState {
  intOpen: Record<
    string,
    { readonly kind: "perm" | "form"; readonly session: IntSession; readonly instanceId: number; readonly gen: number }
  >
  intClosed: Record<string, { readonly kind: "perm" | "form"; readonly session: IntSession }>
}

export interface InteractionsSnap extends EventBusSnap {
  readonly intInstanceId: number
  readonly intPendingPerms: string[]
  readonly intPermsBySession: Record<IntSession, string[]>
  readonly intPendingForms: string[]
  readonly intFormsBySession: Record<IntSession, string[]>
  readonly intPermOutcomes: Record<string, PermOutcome>
  readonly intFormOutcomes: Record<string, FormOutcome>
}

export function interactionsState(): InteractionsState {
  return { ...eventBusState(), intOpen: {}, intClosed: {} }
}

export async function interactionsAct(
  app: CoreApp<InteractionsServices>,
  action: InteractionsAction,
  run: InteractionsRunner = (e) => app.run(e),
): Promise<unknown> {
  if (isEventBusAction(action)) return eventBusAct(app, action)
  const seed = ensureInteractionsSeed(SIMPLE_AGENT, SIMPLE_RULES)
  if (action.op === "int:permAsk") {
    const id = Permission.ID.make(app.nextId("per_int_s"))
    const res = await run(
      Effect.gen(function* () {
        yield* seed
        return yield* startPermAssert(id, action.session, {
          sessionID: SessionSchema.ID.make(action.session),
          agent: SIMPLE_AGENT,
          action: "int-op",
          resources: [action.resource],
        })
      }),
    )
    return {
      op: action.op,
      id,
      session: action.session,
      outcome: res.outcome,
      instanceId: res.instanceId,
      gen: app.generation,
    }
  }
  if (action.op === "int:permReply") {
    return run(
      Effect.gen(function* () {
        const permission = yield* Permission.Service
        const tracker = getIntTracker(permission)
        const before = (yield* permission.list()).map((r) => r.id).filter((i) => i.startsWith(PERM_PREFIX))
        const ok = yield* permission.reply({ requestID: Permission.ID.make(action.id), reply: action.reply }).pipe(
          Effect.as(true),
          Effect.catchTag("Permission.NotFoundError", () => Effect.succeed(false)),
        )
        const after = new Set((yield* permission.list()).map((r) => r.id))
        const resolvedIds = before.filter((i) => !after.has(i))
        const fibers = resolvedIds
          .map((i) => tracker.perms.get(i)?.fiber)
          .filter((f): f is Fiber.Fiber<unknown, unknown> => f !== undefined)
        return { op: action.op, id: action.id, ok, resolvedIds, hungCount: yield* awaitFibers(fibers) }
      }),
    )
  }
  if (action.op === "int:formAsk") {
    const id = Form.ID.make(app.nextId("frm_int_s"))
    const res = await run(
      Effect.gen(function* () {
        yield* seed
        const tracker = getIntTracker(yield* Permission.Service)
        const form = yield* Form.Service
        return yield* startTracked(
          id,
          action.session,
          tracker.forms,
          tracker.instanceId,
          (ev) =>
            ev.type === Form.Event.Created.type &&
            (ev.data as { readonly form?: { readonly id?: string } }).form?.id === id,
          form.ask({
            id,
            sessionID: SessionSchema.ID.make(action.session),
            title: `Form ${id}`,
            fields: [{ key: "note", type: "string", required: true }],
          }),
          (exit) => (Exit.isSuccess(exit) ? (exit.value.status === "answered" ? "answered" : "cancelled") : "error"),
        )
      }),
    )
    return {
      op: action.op,
      id,
      session: action.session,
      outcome: res.outcome,
      instanceId: res.instanceId,
      gen: app.generation,
    }
  }
  if (action.op === "int:formSettle") {
    return run(
      Effect.gen(function* () {
        const tracker = getIntTracker(yield* Permission.Service)
        const form = yield* Form.Service
        const fid = Form.ID.make(action.id)
        const ok = yield* (
          action.mode === "reply" ? form.reply({ id: fid, answer: { note: "ok" } }) : form.cancel(fid)
        ).pipe(
          Effect.as(true),
          Effect.catchTag(["Form.AlreadySettledError", "Form.NotFoundError", "Form.InvalidAnswerError"], () =>
            Effect.succeed(false),
          ),
        )
        const f = tracker.forms.get(action.id)?.fiber
        return { op: action.op, id: action.id, ok, hungCount: ok && f ? yield* awaitFibers([f]) : 0 }
      }),
    )
  }
  return run(
    Effect.gen(function* () {
      yield* seed
      const permission = yield* Permission.Service
      const form = yield* Form.Service
      const tracker = getIntTracker(permission)
      const sid = SessionSchema.ID.make(action.session)
      const beforePerms = (yield* permission.forSession(sid)).map((r) => r.id).filter((i) => i.startsWith(PERM_PREFIX))
      const beforeForms = (yield* form.list({ sessionID: sid }))
        .map((f) => f.id)
        .filter((i) => i.startsWith(FORM_PREFIX))
      yield* InteractionSettlement.settle({ sessionID: sid, forms: form, permission })
      const fibers = [
        ...beforePerms.map((i) => tracker.perms.get(i)?.fiber),
        ...beforeForms.map((i) => tracker.forms.get(i)?.fiber),
      ].filter((f): f is Fiber.Fiber<unknown, unknown> => f !== undefined)
      return {
        op: action.op,
        session: action.session,
        settledPermIds: beforePerms,
        settledFormIds: beforeForms,
        hungCount: yield* awaitFibers(fibers),
      }
    }),
  )
}

export async function interactionsObserve(
  app: CoreApp<InteractionsServices>,
  run: InteractionsRunner = (e) => app.run(e),
): Promise<InteractionsSnap> {
  const base = await eventBusObserve(app)
  const extra = await run(
    Effect.gen(function* () {
      const permission = yield* Permission.Service
      const form = yield* Form.Service
      const tracker = getIntTracker(permission)
      const intPendingPerms = (yield* permission.list())
        .map((r) => r.id)
        .filter((i) => i.startsWith(PERM_PREFIX))
        .sort()
      const intPendingForms = (yield* form.list())
        .map((f) => f.id)
        .filter((i) => i.startsWith(FORM_PREFIX))
        .sort()
      const intPermsBySession: Record<IntSession, string[]> = { ses_int_0: [], ses_int_1: [] }
      const intFormsBySession: Record<IntSession, string[]> = { ses_int_0: [], ses_int_1: [] }
      for (const s of INT_SESSIONS) {
        const sid = SessionSchema.ID.make(s)
        intPermsBySession[s] = (yield* permission.forSession(sid))
          .map((r) => r.id)
          .filter((i) => i.startsWith(PERM_PREFIX))
          .sort()
        intFormsBySession[s] = (yield* form.list({ sessionID: sid }))
          .map((f) => f.id)
          .filter((i) => i.startsWith(FORM_PREFIX))
          .sort()
      }
      const intPermOutcomes = Object.fromEntries(
        [...tracker.perms].filter(([id]) => id.startsWith(PERM_PREFIX)).map(([id, r]) => [id, r.outcome]),
      ) as Record<string, PermOutcome>
      const intFormOutcomes = Object.fromEntries(
        [...tracker.forms].filter(([id]) => id.startsWith(FORM_PREFIX)).map(([id, r]) => [id, r.outcome]),
      ) as Record<string, FormOutcome>
      return {
        intInstanceId: tracker.instanceId,
        intPendingPerms,
        intPermsBySession,
        intPendingForms,
        intFormsBySession,
        intPermOutcomes,
        intFormOutcomes,
      }
    }),
  )
  return { ...base, ...extra }
}

export function interactionsChoices(
  state: InteractionsState,
  snap: InteractionsSnap,
  step: number,
): Choice<InteractionsAction>[] {
  const out: Choice<InteractionsAction>[] = [...eventBusChoices(state, snap, step)]
  for (const session of INT_SESSIONS)
    out.push(
      choice({ op: "int:permAsk", session, resource: INT_RESOURCES[step % 2] }, 2),
      choice({ op: "int:formAsk", session }, 2),
      choice({ op: "int:settle", session }, 2),
    )
  for (const id of snap.intPendingPerms.slice(0, 3))
    out.push(
      choice({ op: "int:permReply", id, reply: "once" }, 3),
      choice({ op: "int:permReply", id, reply: "reject" }, 2),
    )
  for (const id of snap.intPendingForms.slice(0, 3))
    out.push(
      choice({ op: "int:formSettle", id, mode: "reply" }, 3),
      choice({ op: "int:formSettle", id, mode: "cancel" }, 2),
    )
  return out
}

export function interactionsReply(state: InteractionsState, raw: unknown) {
  const r = raw as Record<string, unknown>
  const op = String(r.op)
  if (op === "core:restart") {
    eventBusReply(state, raw)
    state.intOpen = {}
    return
  }
  if (!INT_OPS.has(op)) {
    eventBusReply(state, raw)
    return
  }
  if (op === "int:permAsk" || op === "int:formAsk") {
    const [id, session, kind] = [
      String(r.id),
      r.session as IntSession,
      op === "int:permAsk" ? ("perm" as const) : ("form" as const),
    ]
    if (r.outcome === "pending" && !state.intClosed[id]) {
      state.intOpen[id] = { kind, session, instanceId: r.instanceId as number, gen: r.gen as number }
      return
    }
    delete state.intOpen[id]
    state.intClosed[id] = { kind, session }
    return
  }
  assert(r.hungCount === 0, "int.no-hang", JSON.stringify(r))
  if (op === "int:permReply" || op === "int:formSettle") {
    const ids =
      op === "int:permReply"
        ? [...(r.resolvedIds as string[]), ...(r.ok ? [String(r.id)] : [])]
        : r.ok
          ? [String(r.id)]
          : []
    for (const id of ids) {
      if (state.intOpen[id]) state.intClosed[id] = { kind: state.intOpen[id].kind, session: state.intOpen[id].session }
      delete state.intOpen[id]
    }
    return
  }
  const session = r.session as IntSession
  for (const id of r.settledPermIds as string[]) {
    delete state.intOpen[id]
    state.intClosed[id] = { kind: "perm", session }
  }
  for (const id of r.settledFormIds as string[]) {
    delete state.intOpen[id]
    state.intClosed[id] = { kind: "form", session }
  }
}

export function interactionsCheck(state: InteractionsState, snap: InteractionsSnap) {
  eventBusCheck(state, snap)
  for (const [id, c] of Object.entries(state.intClosed)) {
    const [all, byS, out] =
      c.kind === "perm"
        ? [snap.intPendingPerms, snap.intPermsBySession[c.session], snap.intPermOutcomes[id]]
        : [snap.intPendingForms, snap.intFormsBySession[c.session], snap.intFormOutcomes[id]]
    assert(!all.includes(id) && !byS.includes(id) && out !== "pending", `int.closed-${c.kind}`, `${c.session}:${id}`)
  }
  for (const [id, o] of Object.entries(state.intOpen)) {
    if (o.instanceId !== snap.intInstanceId || o.gen !== snap.gen) continue
    const [all, byS, out] =
      o.kind === "perm"
        ? [snap.intPendingPerms, snap.intPermsBySession[o.session], snap.intPermOutcomes[id]]
        : [snap.intPendingForms, snap.intFormsBySession[o.session], snap.intFormOutcomes[id]]
    if (out === "pending") assert(all.includes(id) && byS.includes(id), `int.open-${o.kind}`, `${o.session}:${id}`)
  }
  for (const s of INT_SESSIONS) {
    for (const id of snap.intPermsBySession[s])
      assert(snap.intPendingPerms.includes(id), "int.perm-subset", `${s}:${id}`)
    for (const id of snap.intFormsBySession[s])
      assert(snap.intPendingForms.includes(id), "int.form-subset", `${s}:${id}`)
  }
}

export const interactionsHost = host<CoreApp<InteractionsServices>, InteractionsAction, unknown, InteractionsSnap>({
  open: (_ctx: HostCtx) => openCoreApp({ prefix: "interactions", buildLayer: buildInteractionsLayer }),
  close: (app) => app.close(),
  act: (app, action) => interactionsAct(app, action),
  observe: (app) => interactionsObserve(app),
})

export default test({
  ...eventBusSimple,
  id: "interactions-simple",
  maxSteps: 16,
  hosts: { app: interactionsHost },
  state: interactionsState,
  choices: (w) => interactionsChoices(w.state, w.snapshots.app, w.step),
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, _sent, r) => interactionsReply(w.state, r),
  check: (w) => interactionsCheck(w.state, w.snapshots.app),
})
