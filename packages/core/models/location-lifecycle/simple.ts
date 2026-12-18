import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { Agent } from "@opencode/core/agent"
import { Form } from "@opencode/core/form"
import { LocationLifecycle } from "@opencode/core/location-lifecycle"
import { LocationServiceMap } from "@opencode/core/location-services"
import { Permission } from "@opencode/core/permission"
import { SessionSchema } from "@opencode/core/session/schema"
import { Context, Duration, Effect, Exit, Option, Scope } from "effect"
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
import {
  getLifecycleTracker,
  idForLifecycle,
  LOCATION_SLOTS,
  type LocationLifecycleApp,
  type LocationSlot,
} from "./app"

const LOC_SESSION_ID = SessionSchema.ID.make("ses_loc_s_0")
const LOC_AGENT_ID = Agent.ID.make("loc-agent-simple")
const LOC_RULES: Permission.Ruleset = [{ action: "loc-op", resource: "*", effect: "ask" }]
const LOC_PERM_PREFIX = "per_loc_s_"
const LOC_FORM_PREFIX = "frm_loc_s_"

export type LocationLifecycleSimpleAction =
  | { readonly op: "get"; readonly slot: LocationSlot }
  | { readonly op: "retain"; readonly slot: LocationSlot }
  | { readonly op: "releaseRetain"; readonly slot: LocationSlot; readonly retainId: string }
  | { readonly op: "openInteraction"; readonly slot: LocationSlot; readonly kind: "perm" | "form" }
  | { readonly op: "invalidate"; readonly slot: LocationSlot }

interface CachedSlotState {
  readonly lifecycleId: number
  retainIds: string[]
  pendingPerms: string[]
  pendingForms: string[]
}

export interface LocationLifecycleSimpleState {
  cached: Partial<Record<LocationSlot, CachedSlotState>>
  closedLifecycles: Record<string, { readonly slot: LocationSlot }>
}

export interface SlotSimpleSnap {
  readonly has: boolean
  readonly lifecycleId: number | null
  readonly isClosed: boolean | null
  readonly isRetained: boolean | null
  readonly pendingPermIds: string[]
  readonly pendingFormIds: string[]
}

export interface LocationLifecycleSimpleSnap {
  readonly slots: Record<LocationSlot, SlotSimpleSnap>
  readonly closedStates: Record<string, boolean>
}

type SimpleReply =
  | {
      readonly op: "get"
      readonly slot: LocationSlot
      readonly lifecycleId: number
      readonly isClosed: boolean
      readonly isRetained: boolean
    }
  | {
      readonly op: "retain"
      readonly slot: LocationSlot
      readonly retainId: string
      readonly lifecycleId: number
      readonly isRetained: boolean
    }
  | {
      readonly op: "releaseRetain"
      readonly slot: LocationSlot
      readonly retainId: string
      readonly released: boolean
    }
  | {
      readonly op: "openInteraction"
      readonly slot: LocationSlot
      readonly kind: "perm" | "form"
      readonly id: string
      readonly lifecycleId: number
      readonly outcome: string
    }
  | {
      readonly op: "invalidate"
      readonly slot: LocationSlot
      readonly prevLifecycleId: number | null
      readonly prevClosed: boolean | null
      readonly awaitShutdownCompleted: boolean
      readonly hungCount: number
      readonly remainingPerms: number
      readonly remainingForms: number
    }

export const locationLifecycleSimpleSlice: ModelSlice<
  LocationLifecycleApp,
  LocationLifecycleSimpleAction,
  LocationLifecycleSimpleState,
  LocationLifecycleSimpleSnap,
  "simple"
> = {
  name: "location-lifecycle",
  tier: "simple",
  deps: [eventBusSimpleSlice, interactionsSimpleSlice],
  state: () => ({
    cached: {},
    closedLifecycles: {},
  }),
  choices: ({ state }) => {
    const out: Choice<LocationLifecycleSimpleAction>[] = []
    for (const slot of LOCATION_SLOTS) {
      out.push(choice({ op: "get", slot }, 3))
      const entry = state.cached[slot]
      if (!entry || entry.retainIds.length < 2) {
        out.push(choice({ op: "retain", slot }, 2))
      }
      if (entry) {
        for (const retainId of entry.retainIds.slice(0, 2)) {
          out.push(choice({ op: "releaseRetain", slot, retainId }, 3))
        }
        if (entry.pendingPerms.length < 2) {
          out.push(choice({ op: "openInteraction", slot, kind: "perm" }, 2))
        }
        if (entry.pendingForms.length < 2) {
          out.push(choice({ op: "openInteraction", slot, kind: "form" }, 2))
        }
      }
      out.push(choice({ op: "invalidate", slot }, entry ? 3 : 1))
    }
    return out
  },
  act: async (app, action): Promise<SimpleReply> => {
    const tracker = getLifecycleTracker(app)
    const ref = app.locationRef(action.slot)

    if (action.op === "get") {
      return app.runLocationLifecycle(
        Effect.gen(function* () {
          const map = yield* LocationServiceMap.Service
          const context = yield* map.contextEffect(ref).pipe(Effect.scoped)
          const lifecycle = Context.get(context, LocationLifecycle.Service)
          const lifecycleId = idForLifecycle(tracker, lifecycle)
          return {
            op: "get" as const,
            slot: action.slot,
            lifecycleId,
            isClosed: lifecycle.isClosed(),
            isRetained: lifecycle.isRetained(),
          }
        }),
      )
    }

    if (action.op === "retain") {
      return app.runLocationLifecycle(
        Effect.gen(function* () {
          const map = yield* LocationServiceMap.Service
          const context = yield* map.contextEffect(ref).pipe(Effect.scoped)
          const lifecycle = Context.get(context, LocationLifecycle.Service)
          const lifecycleId = idForLifecycle(tracker, lifecycle)
          const scope = yield* Scope.make()
          yield* lifecycle.retain.pipe(Scope.provide(scope))
          const retainId = `loc-ret-s-${tracker.nextRetainId}`
          tracker.nextRetainId += 1
          tracker.retainScopes.set(retainId, { slot: action.slot, lifecycleId, scope })
          return {
            op: "retain" as const,
            slot: action.slot,
            retainId,
            lifecycleId,
            isRetained: lifecycle.isRetained(),
          }
        }),
      )
    }

    if (action.op === "releaseRetain") {
      const held = tracker.retainScopes.get(action.retainId)
      if (!held) {
        return { op: "releaseRetain", slot: action.slot, retainId: action.retainId, released: false }
      }
      tracker.retainScopes.delete(action.retainId)
      await Effect.runPromise(Scope.close(held.scope, Exit.void))
      return { op: "releaseRetain", slot: action.slot, retainId: action.retainId, released: true }
    }

    if (action.op === "openInteraction") {
      return app.runLocationLifecycle(
        Effect.gen(function* () {
          const map = yield* LocationServiceMap.Service
          const context = yield* map.contextEffect(ref).pipe(Effect.scoped)
          const lifecycle = Context.get(context, LocationLifecycle.Service)
          const lifecycleId = idForLifecycle(tracker, lifecycle)

          const seed = ensureInteractionsSeed({
            sessions: [LOC_SESSION_ID],
            agentID: LOC_AGENT_ID,
            rules: LOC_RULES,
          })

          if (action.kind === "perm") {
            const id = Permission.ID.make(`${LOC_PERM_PREFIX}${tracker.nextPermId}`)
            tracker.nextPermId += 1
            const res = yield* Effect.gen(function* () {
              yield* seed
              return yield* startPermissionAssert({
                id,
                session: LOC_SESSION_ID,
                request: {
                  sessionID: LOC_SESSION_ID,
                  agent: LOC_AGENT_ID,
                  action: "loc-op",
                  resources: ["loc-resource"],
                },
              })
            }).pipe(Effect.provideContext(context))
            return {
              op: "openInteraction" as const,
              slot: action.slot,
              kind: "perm" as const,
              id,
              lifecycleId,
              outcome: res.outcome,
            }
          }

          const id = Form.ID.make(`${LOC_FORM_PREFIX}${tracker.nextFormId}`)
          tracker.nextFormId += 1
          const res = yield* Effect.gen(function* () {
            yield* seed
            return yield* startFormAsk({
              id,
              session: LOC_SESSION_ID,
              form: {
                sessionID: LOC_SESSION_ID,
                title: `Location Form ${id}`,
                fields: [{ key: "note", type: "string", required: true }],
              },
            })
          }).pipe(Effect.provideContext(context))
          return {
            op: "openInteraction" as const,
            slot: action.slot,
            kind: "form" as const,
            id,
            lifecycleId,
            outcome: res.outcome,
          }
        }),
      )
    }

    return app.runLocationLifecycle(
      Effect.gen(function* () {
        const map = yield* LocationServiceMap.Service
        const existingOpt = yield* map.contextEffectOption(ref).pipe(Effect.scoped)
        const prevContext = Option.getOrUndefined(existingOpt)
        const prevLifecycle = prevContext ? Context.get(prevContext, LocationLifecycle.Service) : undefined
        const prevLifecycleId = prevLifecycle ? idForLifecycle(tracker, prevLifecycle) : null
        const prevPermission = prevContext ? Context.get(prevContext, Permission.Service) : undefined
        const prevForms = prevContext ? Context.get(prevContext, Form.Service) : undefined
        const intTracker = prevPermission ? getLocationTracker(prevPermission) : undefined

        yield* map.invalidate(ref)

        let awaitShutdownCompleted = true
        if (prevLifecycle) {
          const waited = yield* prevLifecycle.awaitShutdown.pipe(Effect.timeoutOption(Duration.seconds(2)))
          awaitShutdownCompleted = Option.isSome(waited)
        }

        const fibers = intTracker
          ? [
              ...Array.from(intTracker.perms.values())
                .filter((p) => p.id.startsWith(LOC_PERM_PREFIX))
                .map((p) => p.fiber),
              ...Array.from(intTracker.forms.values())
                .filter((f) => f.id.startsWith(LOC_FORM_PREFIX))
                .map((f) => f.fiber),
            ]
          : []
        const hungCount = yield* awaitSettledFibers(fibers)
        const remainingPerms = prevPermission
          ? (yield* prevPermission.list()).filter((r) => r.id.startsWith(LOC_PERM_PREFIX)).length
          : 0
        const remainingForms = prevForms
          ? (yield* prevForms.list()).filter((f) => f.id.startsWith(LOC_FORM_PREFIX)).length
          : 0

        return {
          op: "invalidate" as const,
          slot: action.slot,
          prevLifecycleId,
          prevClosed: prevLifecycle ? prevLifecycle.isClosed() : null,
          awaitShutdownCompleted,
          hungCount,
          remainingPerms,
          remainingForms,
        }
      }),
    )
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as SimpleReply
    if (r.op === "get") {
      assert(
        !r.isClosed,
        "location-lifecycle.get-returns-live",
        JSON.stringify({ slot: r.slot, lifecycleId: r.lifecycleId }),
      )
      assert(
        state.closedLifecycles[String(r.lifecycleId)] === undefined,
        "location-lifecycle.get-after-invalidate-fresh-identity",
        JSON.stringify({ slot: r.slot, lifecycleId: r.lifecycleId }),
      )
      const existing = state.cached[r.slot]
      if (existing) {
        assert(
          r.lifecycleId === existing.lifecycleId,
          "location-lifecycle.get-cached-same-identity",
          JSON.stringify({ slot: r.slot, expected: existing.lifecycleId, actual: r.lifecycleId }),
        )
      } else {
        state.cached[r.slot] = {
          lifecycleId: r.lifecycleId,
          retainIds: [],
          pendingPerms: [],
          pendingForms: [],
        }
      }
      emit("get", { slot: r.slot, cached: Boolean(existing) })
      return
    }

    if (r.op === "retain") {
      assert(
        r.isRetained,
        "location-lifecycle.retain-sets-retained",
        JSON.stringify({ slot: r.slot, retainId: r.retainId }),
      )
      const existing = state.cached[r.slot]
      if (existing) {
        assert(
          r.lifecycleId === existing.lifecycleId,
          "location-lifecycle.retain-same-cached-identity",
          JSON.stringify({ slot: r.slot, expected: existing.lifecycleId, actual: r.lifecycleId }),
        )
        existing.retainIds.push(r.retainId)
      } else {
        state.cached[r.slot] = {
          lifecycleId: r.lifecycleId,
          retainIds: [r.retainId],
          pendingPerms: [],
          pendingForms: [],
        }
      }
      emit("retain", { slot: r.slot, count: state.cached[r.slot]?.retainIds.length ?? 0 })
      return
    }

    if (r.op === "releaseRetain") {
      const existing = state.cached[r.slot]
      if (existing) {
        existing.retainIds = existing.retainIds.filter((id) => id !== r.retainId)
      }
      emit("release-retain", { slot: r.slot, released: r.released })
      return
    }

    if (r.op === "openInteraction") {
      const existing = state.cached[r.slot]
      if (existing) {
        if (r.kind === "perm" && r.outcome === "pending") existing.pendingPerms.push(r.id)
        if (r.kind === "form" && r.outcome === "pending") existing.pendingForms.push(r.id)
      } else {
        state.cached[r.slot] = {
          lifecycleId: r.lifecycleId,
          retainIds: [],
          pendingPerms: r.kind === "perm" && r.outcome === "pending" ? [r.id] : [],
          pendingForms: r.kind === "form" && r.outcome === "pending" ? [r.id] : [],
        }
      }
      emit("open-interaction", { slot: r.slot, kind: r.kind, outcome: r.outcome })
      return
    }

    assert(
      r.awaitShutdownCompleted,
      "location-lifecycle.invalidate-await-shutdown-completes",
      JSON.stringify({
        slot: r.slot,
        prevLifecycleId: r.prevLifecycleId,
      }),
    )
    assert(
      r.hungCount === 0,
      "location-lifecycle.invalidate-settles-interactions",
      JSON.stringify({
        slot: r.slot,
        hungCount: r.hungCount,
      }),
    )
    assert(
      r.remainingPerms === 0 && r.remainingForms === 0,
      "location-lifecycle.invalidate-clears-pending-interactions",
      JSON.stringify({
        slot: r.slot,
        remainingPerms: r.remainingPerms,
        remainingForms: r.remainingForms,
      }),
    )
    if (r.prevLifecycleId !== null) {
      assert(
        r.prevClosed === true,
        "location-lifecycle.invalidate-closes-previous",
        JSON.stringify({
          slot: r.slot,
          prevLifecycleId: r.prevLifecycleId,
          prevClosed: r.prevClosed,
        }),
      )
      state.closedLifecycles[String(r.prevLifecycleId)] = { slot: r.slot }
    }
    const existing = state.cached[r.slot]
    if (existing) {
      state.closedLifecycles[String(existing.lifecycleId)] = { slot: r.slot }
      delete state.cached[r.slot]
    }
    emit("invalidate", { slot: r.slot, hadCached: r.prevLifecycleId !== null })
  },
  observe: (app) => {
    const tracker = getLifecycleTracker(app)
    return app.runLocationLifecycle(
      Effect.gen(function* () {
        const map = yield* LocationServiceMap.Service
        const slots = {} as Record<LocationSlot, SlotSimpleSnap>
        for (const slot of LOCATION_SLOTS) {
          const ref = app.locationRef(slot)
          const has = yield* map.has(ref)
          const ctxOpt = yield* map.contextEffectOption(ref).pipe(Effect.scoped)
          if (Option.isNone(ctxOpt)) {
            slots[slot] = {
              has,
              lifecycleId: null,
              isClosed: null,
              isRetained: null,
              pendingPermIds: [],
              pendingFormIds: [],
            }
            continue
          }
          const ctx = ctxOpt.value
          const lifecycle = Context.get(ctx, LocationLifecycle.Service)
          const permission = Context.get(ctx, Permission.Service)
          const forms = Context.get(ctx, Form.Service)
          const perms = (yield* permission.list())
            .map((r) => r.id)
            .filter((id) => id.startsWith(LOC_PERM_PREFIX))
            .sort()
          const pendingForms = (yield* forms.list())
            .map((f) => f.id)
            .filter((id) => id.startsWith(LOC_FORM_PREFIX))
            .sort()
          slots[slot] = {
            has,
            lifecycleId: idForLifecycle(tracker, lifecycle),
            isClosed: lifecycle.isClosed(),
            isRetained: lifecycle.isRetained(),
            pendingPermIds: perms,
            pendingFormIds: pendingForms,
          }
        }
        const closedStates: Record<string, boolean> = {}
        for (const [id, lc] of tracker.byId.entries()) {
          closedStates[String(id)] = lc.isClosed()
        }
        return { slots, closedStates }
      }),
    )
  },
  check: ({ state, snap }) => {
    for (const [idStr, info] of Object.entries(state.closedLifecycles)) {
      const closed = snap.closedStates[idStr]
      if (closed !== undefined) {
        assert(
          closed === true,
          "location-lifecycle.closed-stays-closed",
          JSON.stringify({
            slot: info.slot,
            lifecycleId: idStr,
            closed,
          }),
        )
      }
    }

    for (const slot of LOCATION_SLOTS) {
      const expected = state.cached[slot]
      const actual = snap.slots[slot]
      if (!expected) {
        assert(!actual.has, "location-lifecycle.evicted-not-cached", JSON.stringify({ slot, actual }))
        continue
      }
      assert(actual.has, "location-lifecycle.cached-present", JSON.stringify({ slot, expected, actual }))
      assert(
        actual.lifecycleId === expected.lifecycleId,
        "location-lifecycle.cached-identity-stable",
        JSON.stringify({
          slot,
          expected: expected.lifecycleId,
          actual: actual.lifecycleId,
        }),
      )
      assert(
        actual.isClosed === false,
        "location-lifecycle.cached-is-live",
        JSON.stringify({
          slot,
          lifecycleId: actual.lifecycleId,
        }),
      )
      const expectRetained = expected.retainIds.length > 0
      assert(
        actual.isRetained === expectRetained,
        "location-lifecycle.retained-until-all-released",
        JSON.stringify({
          slot,
          retainCount: expected.retainIds.length,
          isRetained: actual.isRetained,
        }),
      )
      for (const permId of expected.pendingPerms) {
        assert(
          actual.pendingPermIds.includes(permId),
          "location-lifecycle.pending-perm-visible",
          JSON.stringify({
            slot,
            permId,
            actual: actual.pendingPermIds,
          }),
        )
      }
      for (const formId of expected.pendingForms) {
        assert(
          actual.pendingFormIds.includes(formId),
          "location-lifecycle.pending-form-visible",
          JSON.stringify({
            slot,
            formId,
            actual: actual.pendingFormIds,
          }),
        )
      }
    }
  },
  onRestart: (state) => {
    state.cached = {}
    state.closedLifecycles = {}
  },
}
