import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { Agent } from "@opencode/core/agent"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Form } from "@opencode/core/form"
import { Instance } from "@opencode/core/instance/service"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { LocationActivity } from "@opencode/core/location-activity"
import { LocationLifecycle } from "@opencode/core/location-lifecycle"
import { LocationServiceMap } from "@opencode/core/location-services"
import { Permission } from "@opencode/core/permission"
import { PermissionSaved } from "@opencode/core/permission/saved"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Context, Deferred, Duration, Effect, Exit, Fiber, Layer, Option, Scope } from "effect"
import { offlineModels } from "../test/fixture/models"
import type { EventBusServices } from "./event-bus.simple.tear"
import { baseReplacements, openCoreApp, type CoreApp, type CoreAppCtx } from "./harness"
import interactionsSimple, {
  awaitFibers,
  interactionsAct,
  interactionsCheck,
  interactionsChoices,
  interactionsObserve,
  interactionsReply,
  interactionsState,
  isInteractionsAction,
  type InteractionsAction,
  type InteractionsServices,
  type InteractionsSnap,
  type InteractionsState,
} from "./interactions.simple.tear"

export const LOCATION_SLOTS = ["loc-0", "loc-1", "loc-2"] as const
export type LocationSlot = (typeof LOCATION_SLOTS)[number]
export type RefVariant = "canonical" | "trailing-slash" | "explicit-undefined" | "dot-segment"
export type LocationLifecycleServices =
  | EventBusServices
  | BlobStore.Service
  | LocationServiceMap.Service
  | Instance.Service
  | SessionStore.Service
  | PermissionSaved.Service
  | Job.Service
  | SessionExecution.Service
  | LocationActivity.Service
export interface LocTracker {
  nextId: number
  readonly lifecycles: WeakMap<object, number>
  readonly byId: Map<number, LocationLifecycle.Service["Service"]>
  readonly retains: Map<
    string,
    { readonly slot: LocationSlot; readonly lifecycleId: number; readonly scope: Scope.Closeable }
  >
  readonly fibers: Map<number, Fiber.Fiber<unknown, unknown>[]>
  readonly epochs: Record<LocationSlot, number>
}

const LOC_SESSION = SessionSchema.ID.make("ses_loc_s_0")
const LOC_AGENT = Agent.ID.make("loc-agent-simple")
const LOC_RULES: Permission.Ruleset = [{ action: "loc-op", resource: "*", effect: "ask" }]
const trackers = new WeakMap<LocationServiceMap.Interface, LocTracker>()

export function getLocTracker(map: LocationServiceMap.Interface): LocTracker {
  const existing = trackers.get(map)
  if (existing) return existing
  const fresh: LocTracker = {
    nextId: 1,
    lifecycles: new WeakMap(),
    byId: new Map(),
    retains: new Map(),
    fibers: new Map(),
    epochs: { "loc-0": 0, "loc-1": 0, "loc-2": 0 },
  }
  trackers.set(map, fresh)
  return fresh
}
export function lifecycleIdOf(tracker: LocTracker, lc: LocationLifecycle.Service["Service"]): number {
  const existing = tracker.lifecycles.get(lc)
  if (existing !== undefined) return existing
  const id = tracker.nextId++
  tracker.lifecycles.set(lc, id)
  tracker.byId.set(id, lc)
  return id
}
export function locationRef(
  app: { readonly dir: (name: string) => string },
  slot: LocationSlot,
  variant: RefVariant = "canonical",
): Location.Ref {
  const dir = app.dir(slot)
  if (variant === "trailing-slash") return Location.Ref.make({ directory: AbsolutePath.make(`${dir}/`) })
  if (variant === "explicit-undefined")
    return Location.Ref.make({ directory: AbsolutePath.make(dir), workspaceID: undefined })
  if (variant === "dot-segment") return Location.Ref.make({ directory: AbsolutePath.make(`${dir}/./sub/..`) })
  return Location.Ref.make({ directory: AbsolutePath.make(dir) })
}
export function asInteractionsApp(app: CoreApp<LocationLifecycleServices>): CoreApp<InteractionsServices> {
  return {
    get home() {
      return app.home
    },
    get dataDir() {
      return app.dataDir
    },
    get generation() {
      return app.generation
    },
    dir: app.dir,
    nextId: app.nextId,
    restart: app.restart,
    close: app.close,
    run: <A, E>(effect: Effect.Effect<A, E, InteractionsServices>) =>
      app.run(
        Effect.flatMap(LocationServiceMap.Service, (map) =>
          effect.pipe(
            Effect.provide(map.get(Location.Ref.make({ directory: AbsolutePath.make(app.dir("int-default")) }))),
          ),
        ),
      ) as Promise<A>,
  }
}
export function buildLocationLayer(
  ctx: CoreAppCtx,
  extraReplacements: LayerNode.Replacements = [],
): Layer.Layer<LocationLifecycleServices> {
  return AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      BlobStore.node,
      LocationServiceMap.node,
      Instance.node,
      SessionStore.node,
      PermissionSaved.node,
      Job.node,
      SessionExecution.node,
      LocationActivity.node,
    ]),
    [
      ...baseReplacements(ctx),
      offlineModels,
      Config.node.replace(Config.testLayer()),
      InstructionDiscovery.node.replace(InstructionDiscovery.configured({ project: false, global: false })),
      PluginSupervisor.node.replace(Layer.empty),
      ...extraReplacements,
    ],
  ) as Layer.Layer<LocationLifecycleServices>
}

export type LocationLifecycleAction =
  | InteractionsAction
  | { readonly op: "loc:get"; readonly slot: LocationSlot }
  | { readonly op: "loc:retain"; readonly slot: LocationSlot }
  | { readonly op: "loc:releaseRetain"; readonly slot: LocationSlot; readonly retainId: string }
  | { readonly op: "loc:openInt"; readonly slot: LocationSlot; readonly kind: "perm" | "form" }
  | { readonly op: "loc:invalidate"; readonly slot: LocationSlot }

const LOC_OPS = new Set(["loc:get", "loc:retain", "loc:releaseRetain", "loc:openInt", "loc:invalidate"])
export function isLocationLifecycleAction(action: { readonly op: string }): action is LocationLifecycleAction {
  return isInteractionsAction(action) || LOC_OPS.has(action.op)
}
export interface LocationLifecycleState extends InteractionsState {
  locCached: Partial<Record<LocationSlot, { readonly id: number; readonly epoch: number; retains: readonly string[] }>>
  locClosed: Record<string, LocationSlot>
}
export interface SlotSnap {
  readonly has: boolean
  readonly lifecycleId: number | null
  readonly isClosed: boolean | null
  readonly isRetained: boolean | null
}
export interface LocationLifecycleSnap extends InteractionsSnap {
  readonly locSlots: Record<LocationSlot, SlotSnap>
  readonly locClosedStates: Record<string, boolean>
}
export function locationLifecycleState(): LocationLifecycleState {
  return { ...interactionsState(), locCached: {}, locClosed: {} }
}

export async function locationLifecycleAct(
  app: CoreApp<LocationLifecycleServices>,
  action: LocationLifecycleAction,
): Promise<unknown> {
  if (isInteractionsAction(action)) return interactionsAct(asInteractionsApp(app), action)
  const ref = locationRef(app, action.slot)
  return app.run(
    Effect.gen(function* () {
      const map = yield* LocationServiceMap.Service
      const tracker = getLocTracker(map)
      if (action.op === "loc:get") {
        const epochBefore = tracker.epochs[action.slot]
        const lc = Context.get(yield* map.contextEffect(ref).pipe(Effect.scoped), LocationLifecycle.Service)
        return {
          op: action.op,
          slot: action.slot,
          id: lifecycleIdOf(tracker, lc),
          closed: lc.isClosed(),
          epochBefore,
          epochAfter: tracker.epochs[action.slot],
        }
      }
      if (action.op === "loc:retain") {
        const retainId = app.nextId("ret_s")
        const lc = Context.get(yield* map.contextEffect(ref).pipe(Effect.scoped), LocationLifecycle.Service)
        const id = lifecycleIdOf(tracker, lc)
        const scope = yield* Scope.make()
        yield* lc.retain.pipe(Scope.provide(scope))
        tracker.retains.set(retainId, { slot: action.slot, lifecycleId: id, scope })
        return {
          op: action.op,
          slot: action.slot,
          retainId,
          id,
          isRetained: lc.isRetained(),
          epoch: tracker.epochs[action.slot],
        }
      }
      if (action.op === "loc:releaseRetain") {
        const entry = tracker.retains.get(action.retainId)
        if (!entry) return { op: action.op, slot: action.slot, retainId: action.retainId, released: false }
        tracker.retains.delete(action.retainId)
        yield* Scope.close(entry.scope, Exit.void)
        return { op: action.op, slot: action.slot, retainId: action.retainId, released: true }
      }
      if (action.op === "loc:openInt") {
        const ctx = yield* map.contextEffect(ref).pipe(Effect.scoped)
        const id = lifecycleIdOf(tracker, Context.get(ctx, LocationLifecycle.Service))
        const fibers = tracker.fibers.get(id) ?? []
        tracker.fibers.set(id, fibers)
        yield* Effect.gen(function* () {
          const { db } = yield* Database.Service
          const loc = yield* Location.Service
          const agents = yield* Agent.Service
          yield* db
            .insert(ProjectTable)
            .values({ id: loc.project.id, worktree: loc.project.directory, sandboxes: [] })
            .onConflictDoNothing()
            .run()
            .pipe(Effect.orDie)
          yield* db
            .insert(SessionTable)
            .values({
              id: LOC_SESSION,
              project_id: loc.project.id,
              slug: "loc-s",
              directory: loc.directory,
              title: "Loc",
              version: "test",
              agent: LOC_AGENT,
            })
            .onConflictDoNothing()
            .run()
            .pipe(Effect.orDie)
          if (!(yield* agents.get(LOC_AGENT)))
            yield* agents
              .transform((ed) =>
                ed.update(LOC_AGENT, (a) => {
                  a.permissions = [...LOC_RULES]
                }),
              )
              .pipe(Scope.provide(yield* Scope.make()))
          const bus = yield* Bus.Service
          const ready = yield* Deferred.make<void>()
          const itemId = app.nextId(action.kind === "perm" ? "per_loc" : "frm_loc")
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
          const perm = yield* Permission.Service
          const form = yield* Form.Service
          const work: Effect.Effect<unknown, unknown> =
            action.kind === "perm"
              ? perm.assert({
                  id: Permission.ID.make(itemId),
                  sessionID: LOC_SESSION,
                  agent: LOC_AGENT,
                  action: "loc-op",
                  resources: ["f.txt"],
                })
              : form.ask({
                  id: Form.ID.make(itemId),
                  sessionID: LOC_SESSION,
                  title: `Form ${itemId}`,
                  fields: [{ key: "v", type: "string", required: true }],
                })
          fibers.push(yield* work.pipe(Effect.forkDetach({ startImmediately: true })))
          yield* Deferred.await(ready).pipe(Effect.timeoutOption(Duration.seconds(1)), Effect.ensuring(unsub))
        }).pipe(Effect.provide(ctx))
        return { op: action.op, slot: action.slot, kind: action.kind, id }
      }
      const prev = yield* map
        .contextEffectOption(ref)
        .pipe(
          Effect.map(
            Option.map((c) => ({
              lc: Context.get(c, LocationLifecycle.Service),
              perm: Context.get(c, Permission.Service),
              form: Context.get(c, Form.Service),
            })),
          ),
          Effect.scoped,
        )
      tracker.epochs[action.slot] += 1
      yield* map.invalidate(ref)
      if (Option.isNone(prev))
        return {
          op: action.op,
          slot: action.slot,
          prevId: null,
          prevClosed: null,
          awaitOk: true,
          hung: 0,
          remPerms: 0,
          remForms: 0,
        }
      const prevId = lifecycleIdOf(tracker, prev.value.lc)
      const awaitOk = Option.isSome(yield* prev.value.lc.awaitShutdown.pipe(Effect.timeoutOption(Duration.seconds(1))))
      const hung = yield* awaitFibers(tracker.fibers.get(prevId) ?? [])
      tracker.fibers.delete(prevId)
      return {
        op: action.op,
        slot: action.slot,
        prevId,
        prevClosed: prev.value.lc.isClosed(),
        awaitOk,
        hung,
        remPerms: (yield* prev.value.perm.list()).length,
        remForms: (yield* prev.value.form.list()).length,
      }
    }),
  )
}

export async function locationLifecycleObserve(
  app: CoreApp<LocationLifecycleServices>,
): Promise<LocationLifecycleSnap> {
  const base = await interactionsObserve(asInteractionsApp(app))
  const extra = await app.run(
    Effect.gen(function* () {
      const map = yield* LocationServiceMap.Service
      const tracker = getLocTracker(map)
      const locSlots = {} as Record<LocationSlot, SlotSnap>
      const empty = { lifecycleId: null, isClosed: null, isRetained: null }
      for (const slot of LOCATION_SLOTS) {
        const ref = locationRef(app, slot)
        const has = yield* map.has(ref)
        const info = yield* map.contextEffectOption(ref).pipe(
          Effect.map(
            Option.match({
              onNone: () => empty,
              onSome: (c) => {
                const lc = Context.get(c, LocationLifecycle.Service)
                return { lifecycleId: lifecycleIdOf(tracker, lc), isClosed: lc.isClosed(), isRetained: lc.isRetained() }
              },
            }),
          ),
          Effect.scoped,
          Effect.catchCause(() => Effect.succeed(empty)),
        )
        locSlots[slot] = { has, ...info }
      }
      return {
        locSlots,
        locClosedStates: Object.fromEntries([...tracker.byId].map(([id, lc]) => [String(id), lc.isClosed()])),
      }
    }),
  )
  return { ...base, ...extra }
}

export function locationLifecycleChoices(
  state: LocationLifecycleState,
  snap: LocationLifecycleSnap,
  step: number,
): Choice<LocationLifecycleAction>[] {
  const out: Choice<LocationLifecycleAction>[] = [...interactionsChoices(state, snap, step)]
  for (const slot of LOCATION_SLOTS) {
    const entry = state.locCached[slot]
    out.push(choice({ op: "loc:get", slot }, 3))
    if (!entry || entry.retains.length < 2) out.push(choice({ op: "loc:retain", slot }, 2))
    if (entry) {
      for (const retainId of entry.retains.slice(0, 2)) out.push(choice({ op: "loc:releaseRetain", slot, retainId }, 3))
      out.push(choice({ op: "loc:openInt", slot, kind: step % 2 === 0 ? "perm" : "form" }, 2))
    }
    out.push(choice({ op: "loc:invalidate", slot }, entry ? 3 : 1))
  }
  return out
}

export function locationLifecycleReply(state: LocationLifecycleState, raw: unknown) {
  const r = raw as Record<string, unknown>
  const op = String(r.op)
  if (op === "core:restart") {
    interactionsReply(state, raw)
    state.locCached = {}
    state.locClosed = {}
    return
  }
  if (!LOC_OPS.has(op)) {
    interactionsReply(state, raw)
    return
  }
  const slot = r.slot as LocationSlot
  if (op === "loc:get") {
    if (r.epochBefore !== r.epochAfter) return
    assert(r.closed === false, "loc.get-live", JSON.stringify(r))
    const prev = state.locCached[slot]
    if (prev && prev.epoch === r.epochBefore) {
      assert(prev.id === r.id, "loc.get-cached-identity", JSON.stringify({ prev, r }))
      return
    }
    state.locCached[slot] = { id: r.id as number, epoch: r.epochBefore as number, retains: [] }
    return
  }
  if (op === "loc:retain") {
    assert(r.isRetained === true, "loc.retain-active", JSON.stringify(r))
    const cur = state.locCached[slot]
    if (!cur || cur.id !== r.id) {
      state.locCached[slot] = { id: r.id as number, epoch: r.epoch as number, retains: [String(r.retainId)] }
      return
    }
    cur.retains = [...cur.retains, String(r.retainId)]
    return
  }
  if (op === "loc:releaseRetain") {
    const cur = state.locCached[slot]
    if (cur) cur.retains = cur.retains.filter((x) => x !== String(r.retainId))
    return
  }
  if (op === "loc:invalidate") {
    assert(
      r.awaitOk === true && r.hung === 0 && r.remPerms === 0 && r.remForms === 0,
      "loc.invalidate-settles",
      JSON.stringify(r),
    )
    if (r.prevId !== null) {
      assert(r.prevClosed === true, "loc.invalidate-closes", JSON.stringify(r))
      state.locClosed[String(r.prevId)] = slot
    }
    const cur = state.locCached[slot]
    if (cur && (r.prevId === null || cur.id === r.prevId)) delete state.locCached[slot]
  }
}

export function locationLifecycleCheck(state: LocationLifecycleState, snap: LocationLifecycleSnap) {
  interactionsCheck(state, snap)
  for (const [id, slot] of Object.entries(state.locClosed)) {
    const closed = snap.locClosedStates[id]
    if (closed !== undefined) assert(closed === true, "loc.closed-stays-closed", `${slot}:${id}`)
    assert(snap.locSlots[slot].lifecycleId !== Number(id), "loc.closed-not-cached", `${slot}:${id}`)
  }
  for (const slot of LOCATION_SLOTS) {
    const s = snap.locSlots[slot]
    if (s.lifecycleId !== null) assert(s.isClosed === false, "loc.cached-is-live", `${slot}:${s.lifecycleId}`)
  }
}
export const locationLifecycleHost = host<
  CoreApp<LocationLifecycleServices>,
  LocationLifecycleAction,
  unknown,
  LocationLifecycleSnap
>({
  open: (_ctx: HostCtx) => openCoreApp({ prefix: "loc-lifecycle", buildLayer: buildLocationLayer }),
  close: (app) => app.close(),
  act: (app, action) => locationLifecycleAct(app, action),
  observe: (app) => locationLifecycleObserve(app),
})
export default test({
  ...interactionsSimple,
  id: "location-lifecycle-simple",
  maxSteps: 16,
  hosts: { app: locationLifecycleHost },
  state: locationLifecycleState,
  choices: (w) => locationLifecycleChoices(w.state, w.snapshots.app, w.step),
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, _sent, r) => locationLifecycleReply(w.state, r),
  check: (w) => locationLifecycleCheck(w.state, w.snapshots.app),
})
