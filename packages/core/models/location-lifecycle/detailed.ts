import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { Agent } from "@opencode/core/agent"
import { Form } from "@opencode/core/form"
import { Instance } from "@opencode/core/instance/service"
import { Location } from "@opencode/core/location"
import { LocationLifecycle } from "@opencode/core/location-lifecycle"
import { LocationServiceMap } from "@opencode/core/location-services"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { Project } from "@opencode/core/project"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { SessionSchema } from "@opencode/core/session/schema"
import { Money } from "@opencode/schema/money"
import { Context, DateTime, Deferred, Duration, Effect, Exit, Fiber, Option, Scope } from "effect"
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
  type RefVariant,
} from "./app"

const LOC_SESSION_ID = SessionSchema.ID.make("ses_loc_d_0")
const LOC_AGENT_ID = Agent.ID.make("loc-agent-detailed")
const LOC_RULES: Permission.Ruleset = [{ action: "loc-d-op", resource: "*", effect: "ask" }]
const LOC_PERM_PREFIX = "per_loc_d_"
const LOC_FORM_PREFIX = "frm_loc_d_"

const REF_VARIANTS: readonly RefVariant[] = ["canonical", "trailing-slash", "explicit-undefined", "dot-segment"]

export type LocationLifecycleDetailedAction =
  | { readonly op: "get"; readonly slot: LocationSlot; readonly variant: RefVariant }
  | { readonly op: "retain"; readonly slot: LocationSlot }
  | { readonly op: "releaseRetain"; readonly slot: LocationSlot; readonly retainId: string }
  | { readonly op: "borrow"; readonly slot: LocationSlot; readonly variant: RefVariant }
  | { readonly op: "releaseBorrow"; readonly slot: LocationSlot; readonly borrowId: string }
  | { readonly op: "openInteraction"; readonly slot: LocationSlot; readonly kind: "perm" | "form" }
  | { readonly op: "invalidate"; readonly slot: LocationSlot; readonly variant: RefVariant }
  | {
      readonly op: "inflightRace"
      readonly slot: LocationSlot
      readonly mode: "invalidate-only" | "invalidate-and-replace"
    }
  | {
      readonly op: "failBoot"
      readonly slot: LocationSlot
      readonly mode: "retry" | "invalidate-and-replace"
    }
  | { readonly op: "doubleShutdown"; readonly slot: LocationSlot }
  | { readonly op: "provideSession"; readonly slot: LocationSlot; readonly variant: RefVariant }
  | { readonly op: "idleSweep" }

interface BorrowEntry {
  readonly slot: LocationSlot
  readonly lifecycleId: number
  borrowIds: string[]
}

export interface LocationLifecycleDetailedState {
  retainsByLifecycle: Record<string, string[]>
  retainToLifecycle: Record<string, { readonly slot: LocationSlot; readonly lifecycleId: number }>
  borrowsByBootId: Record<string, BorrowEntry>
  borrowToBootId: Record<string, { readonly slot: LocationSlot; readonly bootId: number }>
  closedLifecycles: Record<string, { readonly slot: LocationSlot }>
}

export interface SlotDetailedSnap {
  readonly has: boolean
  readonly lifecycleId: number | null
  readonly bootId: number | null
  readonly isClosed: boolean | null
  readonly isRetained: boolean | null
  readonly pendingPermIds: string[]
  readonly pendingFormIds: string[]
}

export interface LocationLifecycleDetailedSnap {
  readonly slots: Record<LocationSlot, SlotDetailedSnap>
  readonly closedStates: Record<string, boolean>
  readonly bootFinalized: Record<string, boolean>
}

type DetailedReply =
  | {
      readonly op: "get"
      readonly slot: LocationSlot
      readonly variant: RefVariant
      readonly canonicalMatches: boolean
      readonly lifecycleId: number
      readonly isClosed: boolean
      readonly isRetained: boolean
      readonly matchedPreviousCache: boolean
      readonly racedWithInvalidate: boolean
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
      readonly lifecycleId: number | null
    }
  | {
      readonly op: "borrow"
      readonly slot: LocationSlot
      readonly borrowId: string
      readonly lifecycleId: number
      readonly bootId: number | null
      readonly isClosed: boolean
      readonly racedWithInvalidate: boolean
    }
  | {
      readonly op: "releaseBorrow"
      readonly slot: LocationSlot
      readonly borrowId: string
      readonly released: boolean
      readonly bootId: number | null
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
      readonly variant: RefVariant
      readonly prevLifecycleId: number | null
      readonly prevClosed: boolean | null
      readonly awaitShutdownCompleted: boolean
      readonly hungCount: number
      readonly remainingPerms: number
      readonly remainingForms: number
    }
  | {
      readonly op: "inflightRace"
      readonly slot: LocationSlot
      readonly mode: "invalidate-only" | "invalidate-and-replace"
      readonly skipped: boolean
      readonly detachedLifecycleId: number | null
      readonly detachedClosed: boolean
      readonly detachedAwaitShutdown: boolean
      readonly replacementLifecycleId: number | null
      readonly replacementStillCached: boolean
      readonly replacementStillLive: boolean
      readonly replacementDistinct: boolean
    }
  | {
      readonly op: "failBoot"
      readonly slot: LocationSlot
      readonly mode: "retry" | "invalidate-and-replace"
      readonly skipped: boolean
      readonly firstFailed: boolean
      readonly evictedAfterFail: boolean
      readonly retrySucceeded: boolean
      readonly retryLive: boolean
      readonly replacementPreserved: boolean
      readonly replacementLive: boolean
    }
  | {
      readonly op: "doubleShutdown"
      readonly slot: LocationSlot
      readonly skipped: boolean
      readonly lifecycleId: number | null
      readonly isClosed: boolean
      readonly awaitShutdownCompleted: boolean
      readonly shutdownEventDelta: number
    }
  | {
      readonly op: "provideSession"
      readonly slot: LocationSlot
      readonly variant: RefVariant
      readonly directoryMatches: boolean
      readonly lifecycleId: number
      readonly isClosed: boolean
      readonly sessionLive: boolean
      readonly racedWithInvalidate: boolean
    }
  | {
      readonly op: "idleSweep"
      readonly skipped: boolean
      readonly retainedStillCached: boolean
      readonly retainedStillLive: boolean
      readonly evictedSlots: LocationSlot[]
      readonly evictedLifecycleIds: number[]
      readonly allIdleEvicted: boolean
      readonly allEvictedClosed: boolean
    }

interface ExclusiveWaiter {
  readonly promise: Promise<void>
  readonly resolve: () => void
}

function makeWaiter(): ExclusiveWaiter {
  let resolve!: () => void
  const promise = new Promise<void>((r) => {
    resolve = r
  })
  return { promise, resolve }
}

interface ConcurrencyGuard {
  activeTotal: number
  readonly activeBySlot: Map<LocationSlot, number>
  readonly exclusiveSlots: Map<LocationSlot, ExclusiveWaiter>
  readonly invalidationEpoch: Map<LocationSlot, number>
  exclusiveGlobal: ExclusiveWaiter | undefined
}

const guards = new WeakMap<LocationLifecycleApp, ConcurrencyGuard>()

function getGuard(app: LocationLifecycleApp): ConcurrencyGuard {
  const existing = guards.get(app)
  if (existing) return existing
  const fresh: ConcurrencyGuard = {
    activeTotal: 0,
    activeBySlot: new Map(),
    exclusiveSlots: new Map(),
    invalidationEpoch: new Map(),
    exclusiveGlobal: undefined,
  }
  guards.set(app, fresh)
  return fresh
}

async function enterSlot(guard: ConcurrencyGuard, slot: LocationSlot): Promise<void> {
  while (guard.exclusiveGlobal || guard.exclusiveSlots.has(slot)) {
    const waiter = guard.exclusiveGlobal ?? guard.exclusiveSlots.get(slot)
    if (waiter) await waiter.promise
  }
  guard.activeTotal += 1
  guard.activeBySlot.set(slot, (guard.activeBySlot.get(slot) ?? 0) + 1)
}

function leaveSlot(guard: ConcurrencyGuard, slot: LocationSlot): void {
  guard.activeTotal = Math.max(0, guard.activeTotal - 1)
  const prev = guard.activeBySlot.get(slot) ?? 0
  if (prev <= 1) guard.activeBySlot.delete(slot)
  else guard.activeBySlot.set(slot, prev - 1)
}

function tryEnterExclusiveSlot(guard: ConcurrencyGuard, slot: LocationSlot): boolean {
  if (guard.exclusiveGlobal || guard.exclusiveSlots.has(slot)) return false
  if ((guard.activeBySlot.get(slot) ?? 0) > 0) return false
  guard.exclusiveSlots.set(slot, makeWaiter())
  guard.activeTotal += 1
  return true
}

function leaveExclusiveSlot(guard: ConcurrencyGuard, slot: LocationSlot): void {
  const waiter = guard.exclusiveSlots.get(slot)
  guard.exclusiveSlots.delete(slot)
  guard.activeTotal = Math.max(0, guard.activeTotal - 1)
  waiter?.resolve()
}

function tryEnterExclusiveGlobal(guard: ConcurrencyGuard): boolean {
  if (guard.exclusiveGlobal || guard.activeTotal > 0 || guard.exclusiveSlots.size > 0) return false
  guard.exclusiveGlobal = makeWaiter()
  return true
}

function leaveExclusiveGlobal(guard: ConcurrencyGuard): void {
  const waiter = guard.exclusiveGlobal
  guard.exclusiveGlobal = undefined
  waiter?.resolve()
}

function bumpInvalidationEpoch(guard: ConcurrencyGuard, slot: LocationSlot): void {
  guard.invalidationEpoch.set(slot, (guard.invalidationEpoch.get(slot) ?? 0) + 1)
}

function getInvalidationEpoch(guard: ConcurrencyGuard, slot: LocationSlot): number {
  return guard.invalidationEpoch.get(slot) ?? 0
}

export const locationLifecycleDetailedSlice: ModelSlice<
  LocationLifecycleApp,
  LocationLifecycleDetailedAction,
  LocationLifecycleDetailedState,
  LocationLifecycleDetailedSnap,
  "detailed"
> = {
  name: "location-lifecycle",
  tier: "detailed",
  deps: [eventBusSimpleSlice, interactionsSimpleSlice],
  state: () => ({
    retainsByLifecycle: {},
    retainToLifecycle: {},
    borrowsByBootId: {},
    borrowToBootId: {},
    closedLifecycles: {},
  }),
  choices: ({ state, snap, step }) => {
    const out: Choice<LocationLifecycleDetailedAction>[] = []
    const variant = REF_VARIANTS[step % REF_VARIANTS.length]
    const altVariant = REF_VARIANTS[(step + 1) % REF_VARIANTS.length]

    for (const slot of LOCATION_SLOTS) {
      const slotSnap = snap.slots[slot]
      out.push(choice({ op: "get", slot, variant }, 3))
      out.push(choice({ op: "provideSession", slot, variant: altVariant }, 2))

      const openRetainsForSlot = Object.entries(state.retainToLifecycle)
        .filter(([, info]) => info.slot === slot)
        .map(([id]) => id)
      if (openRetainsForSlot.length < 3) {
        out.push(choice({ op: "retain", slot }, 2))
      }
      for (const retainId of openRetainsForSlot.slice(0, 2)) {
        out.push(choice({ op: "releaseRetain", slot, retainId }, 3))
      }

      const openBorrowsForSlot = Object.entries(state.borrowToBootId)
        .filter(([, info]) => info.slot === slot)
        .map(([id]) => id)
      if (openBorrowsForSlot.length < 2) {
        out.push(choice({ op: "borrow", slot, variant }, 2))
      }
      for (const borrowId of openBorrowsForSlot.slice(0, 2)) {
        out.push(choice({ op: "releaseBorrow", slot, borrowId }, 3))
      }

      if (slotSnap.has) {
        if (slotSnap.pendingPermIds.length < 2) {
          out.push(choice({ op: "openInteraction", slot, kind: "perm" }, 2))
        }
        if (slotSnap.pendingFormIds.length < 2) {
          out.push(choice({ op: "openInteraction", slot, kind: "form" }, 2))
        }
        out.push(choice({ op: "invalidate", slot, variant: altVariant }, 3))
        out.push(choice({ op: "doubleShutdown", slot }, 2))
      } else {
        out.push(choice({ op: "invalidate", slot, variant }, 1))
        out.push(choice({ op: "inflightRace", slot, mode: "invalidate-only" }, 2))
        out.push(choice({ op: "inflightRace", slot, mode: "invalidate-and-replace" }, 2))
        out.push(choice({ op: "failBoot", slot, mode: "retry" }, 2))
        out.push(choice({ op: "failBoot", slot, mode: "invalidate-and-replace" }, 2))
      }
    }

    const anyCached = LOCATION_SLOTS.some((s) => snap.slots[s].has)
    if (anyCached) {
      out.push(choice({ op: "idleSweep" }, 2))
    }

    return out
  },
  act: async (app, action): Promise<DetailedReply> => {
    const tracker = getLifecycleTracker(app)
    const guard = getGuard(app)

    if (action.op === "get") {
      await enterSlot(guard, action.slot)
      const epochBefore = getInvalidationEpoch(guard, action.slot)
      try {
        const ref = app.locationRef(action.slot, action.variant)
        const canonicalDir = LocationServiceMap.canonical(ref).directory
        const canonicalMatches = canonicalDir === app.locationDir(action.slot)
        return await app.runLocationLifecycle(
          Effect.gen(function* () {
            const map = yield* LocationServiceMap.Service
            const beforeOpt = yield* map.contextEffectOption(ref).pipe(Effect.scoped)
            const beforeLc = Option.isSome(beforeOpt)
              ? Context.get(beforeOpt.value, LocationLifecycle.Service)
              : undefined
            const context = yield* map.contextEffect(ref).pipe(Effect.scoped)
            const lifecycle = Context.get(context, LocationLifecycle.Service)
            const lifecycleId = idForLifecycle(tracker, lifecycle)
            const matchedPreviousCache = beforeLc === undefined ? true : beforeLc === lifecycle
            return {
              op: "get" as const,
              slot: action.slot,
              variant: action.variant,
              canonicalMatches,
              lifecycleId,
              isClosed: lifecycle.isClosed(),
              isRetained: lifecycle.isRetained(),
              matchedPreviousCache,
              racedWithInvalidate: getInvalidationEpoch(guard, action.slot) !== epochBefore,
            }
          }),
        )
      } finally {
        leaveSlot(guard, action.slot)
      }
    }

    if (action.op === "retain") {
      await enterSlot(guard, action.slot)
      try {
        const ref = app.locationRef(action.slot)
        return await app.runLocationLifecycle(
          Effect.gen(function* () {
            const map = yield* LocationServiceMap.Service
            const context = yield* map.contextEffect(ref).pipe(Effect.scoped)
            const lifecycle = Context.get(context, LocationLifecycle.Service)
            const lifecycleId = idForLifecycle(tracker, lifecycle)
            const scope = yield* Scope.make()
            yield* lifecycle.retain.pipe(Scope.provide(scope))
            const retainId = `loc-ret-d-${tracker.nextRetainId}`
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
      } finally {
        leaveSlot(guard, action.slot)
      }
    }

    if (action.op === "releaseRetain") {
      await enterSlot(guard, action.slot)
      try {
        const held = tracker.retainScopes.get(action.retainId)
        if (!held) {
          return {
            op: "releaseRetain",
            slot: action.slot,
            retainId: action.retainId,
            released: false,
            lifecycleId: null,
          }
        }
        tracker.retainScopes.delete(action.retainId)
        await Effect.runPromise(Scope.close(held.scope, Exit.void))
        return {
          op: "releaseRetain",
          slot: action.slot,
          retainId: action.retainId,
          released: true,
          lifecycleId: held.lifecycleId,
        }
      } finally {
        leaveSlot(guard, action.slot)
      }
    }

    if (action.op === "borrow") {
      await enterSlot(guard, action.slot)
      const epochBefore = getInvalidationEpoch(guard, action.slot)
      try {
        const ref = app.locationRef(action.slot, action.variant)
        return await app.runLocationLifecycle(
          Effect.gen(function* () {
            const map = yield* LocationServiceMap.Service
            const scope = yield* Scope.make()
            const context = yield* map.contextEffect(ref).pipe(Scope.provide(scope))
            const lifecycle = Context.get(context, LocationLifecycle.Service)
            const lifecycleId = idForLifecycle(tracker, lifecycle)
            const bootId = app.bootIdForLifecycle(lifecycle)
            const borrowId = `loc-bor-d-${tracker.nextBorrowId}`
            tracker.nextBorrowId += 1
            tracker.borrowScopes.set(borrowId, { slot: action.slot, lifecycleId, bootId, scope })
            return {
              op: "borrow" as const,
              slot: action.slot,
              borrowId,
              lifecycleId,
              bootId,
              isClosed: lifecycle.isClosed(),
              racedWithInvalidate: getInvalidationEpoch(guard, action.slot) !== epochBefore,
            }
          }),
        )
      } finally {
        leaveSlot(guard, action.slot)
      }
    }

    if (action.op === "releaseBorrow") {
      await enterSlot(guard, action.slot)
      try {
        const held = tracker.borrowScopes.get(action.borrowId)
        if (!held) {
          return {
            op: "releaseBorrow",
            slot: action.slot,
            borrowId: action.borrowId,
            released: false,
            bootId: null,
          }
        }
        tracker.borrowScopes.delete(action.borrowId)
        await Effect.runPromise(Scope.close(held.scope, Exit.void))
        return {
          op: "releaseBorrow",
          slot: action.slot,
          borrowId: action.borrowId,
          released: true,
          bootId: held.bootId,
        }
      } finally {
        leaveSlot(guard, action.slot)
      }
    }

    if (action.op === "openInteraction") {
      await enterSlot(guard, action.slot)
      try {
        const ref = app.locationRef(action.slot)
        return await app.runLocationLifecycle(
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
                    action: "loc-d-op",
                    resources: ["loc-d-resource"],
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
                  title: `Detailed Location Form ${id}`,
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
      } finally {
        leaveSlot(guard, action.slot)
      }
    }

    if (action.op === "invalidate") {
      await enterSlot(guard, action.slot)
      bumpInvalidationEpoch(guard, action.slot)
      try {
        const ref = app.locationRef(action.slot, action.variant)
        return await app.runLocationLifecycle(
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
              variant: action.variant,
              prevLifecycleId,
              prevClosed: prevLifecycle ? prevLifecycle.isClosed() : null,
              awaitShutdownCompleted,
              hungCount,
              remainingPerms,
              remainingForms,
            }
          }),
        )
      } finally {
        leaveSlot(guard, action.slot)
      }
    }

    if (action.op === "inflightRace") {
      if (!tryEnterExclusiveSlot(guard, action.slot)) {
        return {
          op: "inflightRace",
          slot: action.slot,
          mode: action.mode,
          skipped: true,
          detachedLifecycleId: null,
          detachedClosed: true,
          detachedAwaitShutdown: true,
          replacementLifecycleId: null,
          replacementStillCached: true,
          replacementStillLive: true,
          replacementDistinct: true,
        }
      }
      try {
        const ref = app.locationRef(action.slot)
        return await app.runLocationLifecycle(
          Effect.gen(function* () {
            const map = yield* LocationServiceMap.Service
            if (yield* map.has(ref)) {
              return {
                op: "inflightRace" as const,
                slot: action.slot,
                mode: action.mode,
                skipped: true,
                detachedLifecycleId: null,
                detachedClosed: true,
                detachedAwaitShutdown: true,
                replacementLifecycleId: null,
                replacementStillCached: true,
                replacementStillLive: true,
                replacementDistinct: true,
              }
            }

            const gate = app.armBootGate(action.slot)
            const firstFiber = yield* map
              .contextEffect(ref)
              .pipe(Effect.scoped, Effect.exit, Effect.forkDetach({ startImmediately: true }))

            const entered = yield* Deferred.await(gate.entered).pipe(Effect.timeoutOption(Duration.seconds(3)))
            if (Option.isNone(entered)) {
              app.clearBootGate(action.slot)
              yield* Fiber.interrupt(firstFiber)
              return {
                op: "inflightRace" as const,
                slot: action.slot,
                mode: action.mode,
                skipped: true,
                detachedLifecycleId: null,
                detachedClosed: true,
                detachedAwaitShutdown: true,
                replacementLifecycleId: null,
                replacementStillCached: true,
                replacementStillLive: true,
                replacementDistinct: true,
              }
            }

            // Invalidate while the first boot is still paused in-flight.
            bumpInvalidationEpoch(guard, action.slot)
            yield* map.invalidate(ref)

            let replacementLc: LocationLifecycle.Service["Service"] | undefined
            let replacementLifecycleId: number | null = null
            if (action.mode === "invalidate-and-replace") {
              const replacementCtx = yield* map.contextEffect(ref).pipe(Effect.scoped)
              replacementLc = Context.get(replacementCtx, LocationLifecycle.Service)
              replacementLifecycleId = idForLifecycle(tracker, replacementLc)
            }

            // Release the detached in-flight boot and let it finish and clean up.
            yield* Deferred.succeed(gate.release, undefined).pipe(Effect.ignore)
            const firstExit = yield* Fiber.join(firstFiber)

            let detachedLifecycleId: number | null = null
            let detachedClosed = true
            let detachedAwaitShutdown = true
            if (Exit.isSuccess(firstExit)) {
              const detachedLc = Context.get(firstExit.value, LocationLifecycle.Service)
              detachedLifecycleId = idForLifecycle(tracker, detachedLc)
              const waited = yield* detachedLc.awaitShutdown.pipe(Effect.timeoutOption(Duration.seconds(2)))
              detachedAwaitShutdown = Option.isSome(waited)
              detachedClosed = detachedLc.isClosed()
            }

            let replacementStillCached = true
            let replacementStillLive = true
            let replacementDistinct = true
            if (replacementLc) {
              const currentOpt = yield* map.contextEffectOption(ref).pipe(Effect.scoped)
              replacementStillCached =
                Option.isSome(currentOpt) && Context.get(currentOpt.value, LocationLifecycle.Service) === replacementLc
              replacementStillLive = !replacementLc.isClosed()
              replacementDistinct = detachedLifecycleId === null || detachedLifecycleId !== replacementLifecycleId
            }

            return {
              op: "inflightRace" as const,
              slot: action.slot,
              mode: action.mode,
              skipped: false,
              detachedLifecycleId,
              detachedClosed,
              detachedAwaitShutdown,
              replacementLifecycleId,
              replacementStillCached,
              replacementStillLive,
              replacementDistinct,
            }
          }),
        )
      } finally {
        app.clearBootGate(action.slot)
        leaveExclusiveSlot(guard, action.slot)
      }
    }

    if (action.op === "failBoot") {
      if (!tryEnterExclusiveSlot(guard, action.slot)) {
        return {
          op: "failBoot",
          slot: action.slot,
          mode: action.mode,
          skipped: true,
          firstFailed: true,
          evictedAfterFail: true,
          retrySucceeded: true,
          retryLive: true,
          replacementPreserved: true,
          replacementLive: true,
        }
      }
      try {
        const ref = app.locationRef(action.slot)
        return await app.runLocationLifecycle(
          Effect.gen(function* () {
            const map = yield* LocationServiceMap.Service
            if (yield* map.has(ref)) {
              return {
                op: "failBoot" as const,
                slot: action.slot,
                mode: action.mode,
                skipped: true,
                firstFailed: true,
                evictedAfterFail: true,
                retrySucceeded: true,
                retryLive: true,
                replacementPreserved: true,
                replacementLive: true,
              }
            }

            if (action.mode === "retry") {
              app.armFailNext(action.slot)
              const firstExit = yield* map.contextEffect(ref).pipe(Effect.scoped, Effect.exit)
              const firstFailed = Exit.isFailure(firstExit)
              // Let the forked failure-eviction cleanup settle briefly.
              yield* Effect.sleep("15 millis")
              const evictedAfterFail = !(yield* map.has(ref))
              app.clearFailNext(action.slot)
              const retryExit = yield* map.contextEffect(ref).pipe(Effect.scoped, Effect.exit)
              const retrySucceeded = Exit.isSuccess(retryExit)
              const retryLive =
                Exit.isSuccess(retryExit) && !Context.get(retryExit.value, LocationLifecycle.Service).isClosed()
              return {
                op: "failBoot" as const,
                slot: action.slot,
                mode: action.mode,
                skipped: false,
                firstFailed,
                evictedAfterFail,
                retrySucceeded,
                retryLive,
                replacementPreserved: true,
                replacementLive: true,
              }
            }

            // mode === "invalidate-and-replace": invalidated failing build must not evict replacement.
            const gate = app.armBootGate(action.slot, { failOnRelease: true })
            const failingFiber = yield* map
              .contextEffect(ref)
              .pipe(Effect.scoped, Effect.exit, Effect.forkDetach({ startImmediately: true }))
            const entered = yield* Deferred.await(gate.entered).pipe(Effect.timeoutOption(Duration.seconds(3)))
            if (Option.isNone(entered)) {
              app.clearBootGate(action.slot)
              yield* Fiber.interrupt(failingFiber)
              return {
                op: "failBoot" as const,
                slot: action.slot,
                mode: action.mode,
                skipped: true,
                firstFailed: true,
                evictedAfterFail: true,
                retrySucceeded: true,
                retryLive: true,
                replacementPreserved: true,
                replacementLive: true,
              }
            }

            bumpInvalidationEpoch(guard, action.slot)
            yield* map.invalidate(ref)
            const replacementCtx = yield* map.contextEffect(ref).pipe(Effect.scoped)
            const replacementLc = Context.get(replacementCtx, LocationLifecycle.Service)
            yield* Deferred.succeed(gate.release, undefined).pipe(Effect.ignore)
            const failedExit = yield* Fiber.join(failingFiber)
            yield* Effect.sleep("15 millis")

            const afterOpt = yield* map.contextEffectOption(ref).pipe(Effect.scoped)
            const replacementPreserved =
              Option.isSome(afterOpt) && Context.get(afterOpt.value, LocationLifecycle.Service) === replacementLc
            const replacementLive = !replacementLc.isClosed()

            return {
              op: "failBoot" as const,
              slot: action.slot,
              mode: action.mode,
              skipped: false,
              firstFailed: Exit.isFailure(failedExit),
              evictedAfterFail: true,
              retrySucceeded: true,
              retryLive: true,
              replacementPreserved,
              replacementLive,
            }
          }),
        )
      } finally {
        app.clearFailNext(action.slot)
        app.clearBootGate(action.slot)
        leaveExclusiveSlot(guard, action.slot)
      }
    }

    if (action.op === "doubleShutdown") {
      if (!tryEnterExclusiveSlot(guard, action.slot)) {
        return {
          op: "doubleShutdown",
          slot: action.slot,
          skipped: true,
          lifecycleId: null,
          isClosed: true,
          awaitShutdownCompleted: true,
          shutdownEventDelta: 0,
        }
      }
      try {
        const ref = app.locationRef(action.slot)
        return await app.runLocationLifecycle(
          Effect.gen(function* () {
            const map = yield* LocationServiceMap.Service
            const existingOpt = yield* map.contextEffectOption(ref).pipe(Effect.scoped)
            if (Option.isNone(existingOpt)) {
              return {
                op: "doubleShutdown" as const,
                slot: action.slot,
                skipped: true,
                lifecycleId: null,
                isClosed: true,
                awaitShutdownCompleted: true,
                shutdownEventDelta: 0,
              }
            }
            const lifecycle = Context.get(existingOpt.value, LocationLifecycle.Service)
            const lifecycleId = idForLifecycle(tracker, lifecycle)
            const beforeCount = app.shutdownEventsFor(action.slot)

            bumpInvalidationEpoch(guard, action.slot)
            yield* map.invalidate(ref)
            yield* lifecycle.shutdown
            yield* lifecycle.shutdown
            const waited = yield* lifecycle.awaitShutdown.pipe(Effect.timeoutOption(Duration.seconds(2)))
            const afterCount = app.shutdownEventsFor(action.slot)

            return {
              op: "doubleShutdown" as const,
              slot: action.slot,
              skipped: false,
              lifecycleId,
              isClosed: lifecycle.isClosed(),
              awaitShutdownCompleted: Option.isSome(waited),
              shutdownEventDelta: afterCount - beforeCount,
            }
          }),
        )
      } finally {
        leaveExclusiveSlot(guard, action.slot)
      }
    }

    if (action.op === "provideSession") {
      await enterSlot(guard, action.slot)
      const epochBefore = getInvalidationEpoch(guard, action.slot)
      try {
        const ref = app.locationRef(action.slot, action.variant)
        const session = Session.Info.make({
          id: Session.ID.make(`ses_loc_route_${action.slot.slice(-1)}`),
          projectID: Project.ID.global,
          title: `Route ${action.slot}`,
          model: { id: Model.ID.make("chat"), providerID: Provider.ID.make("test") },
          cost: Money.USD.zero,
          tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
          time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
          location: ref,
        })
        return await app.runLocationLifecycle(
          Effect.gen(function* () {
            const instance = yield* Instance.Service
            const routed = yield* Effect.gen(function* () {
              const loc = yield* Location.Service
              const lc = yield* LocationLifecycle.Service
              return {
                directory: loc.directory,
                lifecycleId: idForLifecycle(tracker, lc),
                isClosed: lc.isClosed(),
              }
            }).pipe(instance.provide(session), Effect.scoped)
            const sessionLive = instance.live ? yield* instance.live(session) : true
            return {
              op: "provideSession" as const,
              slot: action.slot,
              variant: action.variant,
              directoryMatches: routed.directory === app.locationDir(action.slot),
              lifecycleId: routed.lifecycleId,
              isClosed: routed.isClosed,
              sessionLive,
              racedWithInvalidate: getInvalidationEpoch(guard, action.slot) !== epochBefore,
            }
          }),
        )
      } finally {
        leaveSlot(guard, action.slot)
      }
    }

    // op === "idleSweep"
    if (!tryEnterExclusiveGlobal(guard)) {
      return {
        op: "idleSweep",
        skipped: true,
        retainedStillCached: true,
        retainedStillLive: true,
        evictedSlots: [],
        evictedLifecycleIds: [],
        allIdleEvicted: true,
        allEvictedClosed: true,
      }
    }
    try {
      return await app.runLocationLifecycle(
        Effect.gen(function* () {
          const map = yield* LocationServiceMap.Service
          const beforeRetained: { readonly slot: LocationSlot; readonly lc: LocationLifecycle.Service["Service"] }[] =
            []
          const beforeIdle: {
            readonly slot: LocationSlot
            readonly lc: LocationLifecycle.Service["Service"]
            readonly lifecycleId: number
          }[] = []

          for (const slot of LOCATION_SLOTS) {
            const opt = yield* map.contextEffectOption(app.locationRef(slot)).pipe(Effect.scoped)
            if (Option.isNone(opt)) continue
            const lc = Context.get(opt.value, LocationLifecycle.Service)
            if (lc.isRetained()) {
              beforeRetained.push({ slot, lc })
            } else {
              beforeIdle.push({ slot, lc, lifecycleId: idForLifecycle(tracker, lc) })
            }
          }

          // Advance past the 1-hour LocationActivity TTL and let the 20ms sweep loop run.
          for (const slot of LOCATION_SLOTS) bumpInvalidationEpoch(guard, slot)
          app.advanceActivityClock(2 * 60 * 60 * 1000)

          let allIdleEvicted = beforeIdle.length === 0
          for (let attempt = 0; attempt < 20; attempt += 1) {
            yield* Effect.sleep("25 millis")
            let remaining = 0
            for (const item of beforeIdle) {
              if (yield* map.has(app.locationRef(item.slot))) remaining += 1
            }
            if (remaining === 0) {
              allIdleEvicted = true
              break
            }
          }

          let retainedStillCached = true
          let retainedStillLive = true
          for (const item of beforeRetained) {
            if (!(yield* map.has(app.locationRef(item.slot)))) retainedStillCached = false
            if (item.lc.isClosed()) retainedStillLive = false
          }

          const evictedSlots: LocationSlot[] = []
          const evictedLifecycleIds: number[] = []
          let allEvictedClosed = true
          for (const item of beforeIdle) {
            const stillHas = yield* map.has(app.locationRef(item.slot))
            if (!stillHas) {
              evictedSlots.push(item.slot)
              evictedLifecycleIds.push(item.lifecycleId)
              if (!item.lc.isClosed()) allEvictedClosed = false
            }
          }

          return {
            op: "idleSweep" as const,
            skipped: false,
            retainedStillCached,
            retainedStillLive,
            evictedSlots,
            evictedLifecycleIds,
            allIdleEvicted,
            allEvictedClosed,
          }
        }),
      )
    } finally {
      leaveExclusiveGlobal(guard)
    }
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as DetailedReply

    if (r.op === "get") {
      assert(
        r.canonicalMatches,
        "location-lifecycle.canonical-normalizes-variant",
        JSON.stringify({
          slot: r.slot,
          variant: r.variant,
        }),
      )
      if (!r.racedWithInvalidate) {
        assert(
          !r.isClosed,
          "location-lifecycle.get-returns-live",
          JSON.stringify({
            slot: r.slot,
            variant: r.variant,
            lifecycleId: r.lifecycleId,
          }),
        )
      }
      assert(
        state.closedLifecycles[String(r.lifecycleId)] === undefined,
        "location-lifecycle.get-after-invalidate-fresh-identity",
        JSON.stringify({ slot: r.slot, lifecycleId: r.lifecycleId }),
      )
      emit("get", { slot: r.slot, variant: r.variant })
      return
    }

    if (r.op === "retain") {
      assert(
        r.isRetained,
        "location-lifecycle.retain-sets-retained",
        JSON.stringify({
          slot: r.slot,
          retainId: r.retainId,
        }),
      )
      const key = String(r.lifecycleId)
      const list = state.retainsByLifecycle[key] ?? []
      list.push(r.retainId)
      state.retainsByLifecycle[key] = list
      state.retainToLifecycle[r.retainId] = { slot: r.slot, lifecycleId: r.lifecycleId }
      emit("retain", { slot: r.slot, count: list.length })
      return
    }

    if (r.op === "releaseRetain") {
      const info = state.retainToLifecycle[r.retainId]
      delete state.retainToLifecycle[r.retainId]
      if (info) {
        const key = String(info.lifecycleId)
        const list = state.retainsByLifecycle[key]
        if (list) {
          state.retainsByLifecycle[key] = list.filter((id) => id !== r.retainId)
        }
      }
      emit("release-retain", { slot: r.slot, released: r.released })
      return
    }

    if (r.op === "borrow") {
      if (!r.racedWithInvalidate) {
        assert(
          !r.isClosed,
          "location-lifecycle.borrow-returns-live",
          JSON.stringify({
            slot: r.slot,
            borrowId: r.borrowId,
            lifecycleId: r.lifecycleId,
          }),
        )
      }
      if (r.bootId !== null) {
        const key = String(r.bootId)
        const existing = state.borrowsByBootId[key]
        if (existing) {
          existing.borrowIds.push(r.borrowId)
        } else {
          state.borrowsByBootId[key] = {
            slot: r.slot,
            lifecycleId: r.lifecycleId,
            borrowIds: [r.borrowId],
          }
        }
        state.borrowToBootId[r.borrowId] = { slot: r.slot, bootId: r.bootId }
      }
      emit("borrow", { slot: r.slot, bootId: r.bootId })
      return
    }

    if (r.op === "releaseBorrow") {
      const info = state.borrowToBootId[r.borrowId]
      delete state.borrowToBootId[r.borrowId]
      if (info) {
        const entry = state.borrowsByBootId[String(info.bootId)]
        if (entry) {
          entry.borrowIds = entry.borrowIds.filter((id) => id !== r.borrowId)
        }
      }
      emit("release-borrow", { slot: r.slot, released: r.released })
      return
    }

    if (r.op === "openInteraction") {
      emit("open-interaction", { slot: r.slot, kind: r.kind, outcome: r.outcome })
      return
    }

    if (r.op === "invalidate") {
      assert(
        r.awaitShutdownCompleted,
        "location-lifecycle.invalidate-await-shutdown-completes",
        JSON.stringify({
          slot: r.slot,
          variant: r.variant,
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
        JSON.stringify({ slot: r.slot, remainingPerms: r.remainingPerms, remainingForms: r.remainingForms }),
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
      emit("invalidate", { slot: r.slot, variant: r.variant, hadCached: r.prevLifecycleId !== null })
      return
    }

    if (r.op === "inflightRace") {
      if (r.skipped) {
        emit("inflight-race-skipped", { slot: r.slot, mode: r.mode })
        return
      }
      assert(
        r.detachedClosed,
        "location-lifecycle.inflight-detached-shuts-down",
        JSON.stringify({
          slot: r.slot,
          mode: r.mode,
          detachedLifecycleId: r.detachedLifecycleId,
        }),
      )
      assert(
        r.detachedAwaitShutdown,
        "location-lifecycle.inflight-detached-await-shutdown",
        JSON.stringify({
          slot: r.slot,
          mode: r.mode,
        }),
      )
      if (r.detachedLifecycleId !== null) {
        state.closedLifecycles[String(r.detachedLifecycleId)] = { slot: r.slot }
      }
      if (r.mode === "invalidate-and-replace") {
        assert(
          r.replacementStillCached,
          "location-lifecycle.inflight-does-not-evict-replacement",
          JSON.stringify({
            slot: r.slot,
            replacementLifecycleId: r.replacementLifecycleId,
          }),
        )
        assert(
          r.replacementStillLive,
          "location-lifecycle.inflight-replacement-stays-live",
          JSON.stringify({
            slot: r.slot,
            replacementLifecycleId: r.replacementLifecycleId,
          }),
        )
        assert(
          r.replacementDistinct,
          "location-lifecycle.inflight-replacement-distinct",
          JSON.stringify({
            slot: r.slot,
            detachedLifecycleId: r.detachedLifecycleId,
            replacementLifecycleId: r.replacementLifecycleId,
          }),
        )
      }
      emit("inflight-race", { slot: r.slot, mode: r.mode })
      return
    }

    if (r.op === "failBoot") {
      if (r.skipped) {
        emit("fail-boot-skipped", { slot: r.slot, mode: r.mode })
        return
      }
      assert(r.firstFailed, "location-lifecycle.fail-boot-fails", JSON.stringify({ slot: r.slot, mode: r.mode }))
      if (r.mode === "retry") {
        assert(r.evictedAfterFail, "location-lifecycle.fail-boot-evicted", JSON.stringify({ slot: r.slot }))
        assert(
          r.retrySucceeded && r.retryLive,
          "location-lifecycle.fail-boot-retry-succeeds",
          JSON.stringify({
            slot: r.slot,
            retrySucceeded: r.retrySucceeded,
            retryLive: r.retryLive,
          }),
        )
      } else {
        assert(
          r.replacementPreserved,
          "location-lifecycle.invalidated-fail-boot-preserves-replacement",
          JSON.stringify({
            slot: r.slot,
          }),
        )
        assert(
          r.replacementLive,
          "location-lifecycle.invalidated-fail-boot-replacement-live",
          JSON.stringify({
            slot: r.slot,
          }),
        )
      }
      emit("fail-boot", { slot: r.slot, mode: r.mode })
      return
    }

    if (r.op === "doubleShutdown") {
      if (r.skipped) return
      assert(r.isClosed, "location-lifecycle.double-shutdown-closed", JSON.stringify({ slot: r.slot }))
      assert(r.awaitShutdownCompleted, "location-lifecycle.double-shutdown-awaits", JSON.stringify({ slot: r.slot }))
      assert(
        r.shutdownEventDelta === 1,
        "location-lifecycle.shutdown-idempotent-single-event",
        JSON.stringify({
          slot: r.slot,
          delta: r.shutdownEventDelta,
        }),
      )
      if (r.lifecycleId !== null) {
        state.closedLifecycles[String(r.lifecycleId)] = { slot: r.slot }
      }
      emit("double-shutdown", { slot: r.slot })
      return
    }

    if (r.op === "provideSession") {
      assert(
        r.directoryMatches,
        "location-lifecycle.instance-provide-routes-directory",
        JSON.stringify({
          slot: r.slot,
          variant: r.variant,
        }),
      )
      if (!r.racedWithInvalidate) {
        assert(
          !r.isClosed,
          "location-lifecycle.instance-provide-returns-live",
          JSON.stringify({
            slot: r.slot,
            lifecycleId: r.lifecycleId,
          }),
        )
        assert(
          r.sessionLive,
          "location-lifecycle.instance-live-true-after-provide",
          JSON.stringify({
            slot: r.slot,
          }),
        )
      }
      emit("provide-session", { slot: r.slot, variant: r.variant })
      return
    }

    if (r.skipped) {
      emit("idle-sweep-skipped", {})
      return
    }
    assert(
      r.retainedStillCached && r.retainedStillLive,
      "location-lifecycle.activity-keeps-retained",
      JSON.stringify({
        retainedStillCached: r.retainedStillCached,
        retainedStillLive: r.retainedStillLive,
      }),
    )
    assert(
      r.allIdleEvicted,
      "location-lifecycle.activity-evicts-idle",
      JSON.stringify({
        evictedSlots: r.evictedSlots,
      }),
    )
    assert(
      r.allEvictedClosed,
      "location-lifecycle.activity-closes-evicted",
      JSON.stringify({
        evictedSlots: r.evictedSlots,
      }),
    )
    for (let i = 0; i < r.evictedSlots.length; i += 1) {
      state.closedLifecycles[String(r.evictedLifecycleIds[i])] = { slot: r.evictedSlots[i] }
    }
    emit("idle-sweep", { evicted: r.evictedSlots.length })
  },
  observe: (app) => {
    const tracker = getLifecycleTracker(app)
    return app.runLocationLifecycle(
      Effect.gen(function* () {
        const map = yield* LocationServiceMap.Service
        const slots = {} as Record<LocationSlot, SlotDetailedSnap>
        for (const slot of LOCATION_SLOTS) {
          const ref = app.locationRef(slot)
          const has = yield* map.has(ref)
          const ctxOpt = yield* map.contextEffectOption(ref).pipe(Effect.scoped)
          if (Option.isNone(ctxOpt)) {
            slots[slot] = {
              has,
              lifecycleId: null,
              bootId: null,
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
            bootId: app.bootIdForLifecycle(lifecycle),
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
        const bootFinalized: Record<string, boolean> = {}
        for (const entry of tracker.borrowScopes.values()) {
          if (entry.bootId !== null) {
            bootFinalized[String(entry.bootId)] = app.isBootFinalized(entry.bootId)
          }
        }
        for (const lc of tracker.byId.values()) {
          const bootId = app.bootIdForLifecycle(lc)
          if (bootId !== null) {
            bootFinalized[String(bootId)] = app.isBootFinalized(bootId)
          }
        }
        return { slots, closedStates, bootFinalized }
      }),
    )
  },
  check: ({ state, snap }) => {
    // 1. Closed lifecycles stay closed and never reappear as the cached instance.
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
      assert(
        snap.slots[info.slot].lifecycleId !== Number(idStr),
        "location-lifecycle.closed-not-reused-in-cache",
        JSON.stringify({ slot: info.slot, lifecycleId: idStr }),
      )
    }

    // 2. For every currently cached slot, isClosed === false and ref-counted retain matches exactly.
    for (const slot of LOCATION_SLOTS) {
      const actual = snap.slots[slot]
      if (!actual.has || actual.lifecycleId === null) continue
      assert(
        actual.isClosed === false,
        "location-lifecycle.cached-is-live",
        JSON.stringify({
          slot,
          lifecycleId: actual.lifecycleId,
        }),
      )
      const openRetains = state.retainsByLifecycle[String(actual.lifecycleId)] ?? []
      assert(
        actual.isRetained === openRetains.length > 0,
        "location-lifecycle.retained-refcount-exact",
        JSON.stringify({
          slot,
          lifecycleId: actual.lifecycleId,
          retainCount: openRetains.length,
          isRetained: actual.isRetained,
        }),
      )
    }

    // 3. Long-lived borrower scopes keep detached graphs alive until last borrower releases,
    //    and finalize cleanly once all borrowers release.
    for (const [bootIdStr, entry] of Object.entries(state.borrowsByBootId)) {
      const finalized = snap.bootFinalized[bootIdStr]
      if (finalized === undefined) continue
      if (entry.borrowIds.length > 0) {
        assert(
          !finalized,
          "location-lifecycle.borrowed-scope-stays-open",
          JSON.stringify({
            slot: entry.slot,
            bootId: bootIdStr,
            borrowCount: entry.borrowIds.length,
          }),
        )
        continue
      }
      const isClosed = snap.closedStates[String(entry.lifecycleId)] === true
      const isCurrentlyCached = snap.slots[entry.slot].lifecycleId === entry.lifecycleId
      if (isClosed && !isCurrentlyCached) {
        assert(
          finalized,
          "location-lifecycle.detached-scope-finalizes-after-last-release",
          JSON.stringify({
            slot: entry.slot,
            bootId: bootIdStr,
            lifecycleId: entry.lifecycleId,
          }),
        )
      }
    }
  },
  onRestart: (state) => {
    state.retainsByLifecycle = {}
    state.retainToLifecycle = {}
    state.borrowsByBootId = {}
    state.borrowToBootId = {}
    state.closedLifecycles = {}
  },
}
