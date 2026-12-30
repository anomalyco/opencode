import { describe, expect } from "bun:test"
import { eq } from "drizzle-orm"
import { Effect } from "effect"
import { TestClock } from "effect/testing"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { ProjectTable } from "@opencode/core/project/sql"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { AbsolutePath } from "@opencode/core/schema"
import { Event } from "@opencode/schema/event"
import { Project } from "@opencode/schema/project"
import { Session } from "@opencode/schema/session"
import { SessionEvent } from "@opencode/schema/session-event"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { testEffect } from "./lib/effect"

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, SessionProjector.node, SessionStore.node]), [
    Bus.node.replace(Bus.configured({ persist: true })),
  ]),
)

const owner = (id: string, generation: number, managed: boolean, heartbeatTtlMs = 1_000) => ({
  id,
  generation,
  managed,
  heartbeatTtlMs,
})

function seed(sessionID: string) {
  return Effect.gen(function* () {
    const database = yield* Database.Service
    const bus = yield* Bus.Service
    const directory = AbsolutePath.make("/project")
    yield* database.db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: directory, sandboxes: [] })
      .onConflictDoNothing()
      .run()
    const id = Session.ID.make(sessionID)
    yield* bus.publish(SessionEvent.Created, {
      sessionID: id,
      projectID: Project.ID.global,
      location: { directory },
      slug: "ownership-test",
      version: "test",
    })
    yield* bus.replay({
      id: Event.ID.create(),
      created: 1,
      aggregateID: id,
      seq: 1,
      type: Bus.versionedType(SessionEvent.Renamed.type, 1),
      data: { sessionID: id, title: sessionID },
    })
    return id
  })
}

const claim = (sessionID: Session.ID) =>
  Effect.gen(function* () {
    const database = yield* Database.Service
    return yield* database.db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get().pipe(Effect.orDie)
  })

describe("Session execution ownership", () => {
  it.effect("rejects a live foreign owner without changing the claim", () =>
    Effect.gen(function* () {
      const sessionID = yield* seed("ses_live_foreign")
      const store = yield* SessionStore.Service
      expect(yield* store.claimOwned(sessionID, owner("owner-a", 1, true))).toBe(1)
      const conflict = yield* store.claimOwned(sessionID, owner("owner-b", 1, false)).pipe(Effect.flip)
      expect(conflict._tag).toBe("Session.OwnerUnavailable")
      const row = yield* claim(sessionID)
      expect(row).toMatchObject({ execution_owner: "owner-a", execution_generation: 1 })
    }),
  )

  it.effect("renews one owner and transfers an expired claim atomically", () =>
    Effect.gen(function* () {
      const sessionID = yield* seed("ses_expired_transfer")
      const store = yield* SessionStore.Service
      expect(yield* store.claimOwned(sessionID, owner("owner-a", 1, true, 1))).toBe(1)
      expect(yield* store.claimOwned(sessionID, owner("owner-a", 1, true, 1))).toBe(1)
      yield* TestClock.adjust("2 millis")
      expect(yield* store.claimOwned(sessionID, owner("owner-b", 2, false, 1_000))).toBe(2)
      yield* store.registerOwner(owner("owner-b", 2, false, 1_000))
      expect(yield* store.ownerLive("owner-a", 1)).toBe(false)
      expect(yield* store.ownerLive("owner-b", 2)).toBe(true)
      expect(yield* store.claimOwned(sessionID, owner("owner-b", 2, false, 1_000))).toBe(2)
    }),
  )

  it.effect("does not let a stale generation release its successor", () =>
    Effect.gen(function* () {
      const sessionID = yield* seed("ses_stale_release")
      const store = yield* SessionStore.Service
      yield* store.claimOwned(sessionID, owner("owner-a", 1, true, 1))
      yield* TestClock.adjust("2 millis")
      expect(yield* store.claimOwned(sessionID, owner("owner-b", 2, false))).toBe(2)
      yield* store.releaseOwned(sessionID, owner("owner-a", 1, true))
      expect(yield* claim(sessionID)).toMatchObject({
        execution_owner: "owner-b",
        execution_generation: 2,
        time_suspended: expect.any(Number),
      })
      yield* store.releaseOwned(sessionID, owner("owner-b", 2, false))
      expect(yield* claim(sessionID)).toMatchObject({
        execution_owner: null,
        execution_generation: 2,
        time_suspended: null,
      })
    }),
  )

  it.effect("background ownership survives normal release but rejects successors", () =>
    Effect.gen(function* () {
      const sessionID = yield* seed("ses_background_idle_ownership")
      const store = yield* SessionStore.Service
      const claimant = owner("owner-a", 1, true)
      yield* store.registerOwner(claimant)
      expect(yield* store.claimOwned(sessionID, claimant)).toBe(1)
      yield* store.assertOwnedOrIdle(sessionID, claimant, 1)
      expect(yield* store.releaseOwned(sessionID, claimant, 1)).toBe(true)
      yield* store.assertOwnedOrIdle(sessionID, claimant, 1)

      expect(yield* store.claimOwned(sessionID, claimant)).toBe(2)
      yield* store.registerOwner(owner("owner-b", 2, true))
      expect(yield* store.claimOwned(sessionID, owner("owner-b", 2, true))).toBe(3)
      const conflict = yield* store.assertOwnedOrIdle(sessionID, claimant, 2).pipe(Effect.flip)
      expect(conflict._tag).toBe("Session.OwnerUnavailable")
    }),
  )

  it.effect("rejects stale same-ID generations and out-of-order registration", () =>
    Effect.gen(function* () {
      const sessionID = yield* seed("ses_same_id_generation")
      const store = yield* SessionStore.Service
      yield* store.registerOwner(owner("same-id", 2, true))
      yield* store.registerOwner(owner("same-id", 1, true))
      expect(yield* store.ownerLive("same-id", 2)).toBe(true)
      expect(yield* store.ownerLive("same-id", 1)).toBe(false)
      const conflict = yield* store.claimOwned(sessionID, owner("same-id", 1, true)).pipe(Effect.flip)
      expect(conflict._tag).toBe("Session.OwnerUnavailable")
    }),
  )

  it.effect("does not renew session heartbeats from a stale generation", () =>
    Effect.gen(function* () {
      const sessionID = yield* seed("ses_stale_heartbeat")
      const store = yield* SessionStore.Service
      yield* store.registerOwner(owner("same-id", 1, true, 1))
      yield* store.claimOwned(sessionID, owner("same-id", 1, true, 1))
      yield* store.registerOwner(owner("same-id", 2, true))
      yield* store.heartbeatOwner(owner("same-id", 1, true))
      yield* TestClock.adjust("2 millis")
      const conflict = yield* store.claimOwned(sessionID, owner("same-id", 1, true)).pipe(Effect.flip)
      expect(conflict._tag).toBe("Session.OwnerUnavailable")
    }),
  )

  it.effect("abandons claim and doorbell only for a matching owner generation", () =>
    Effect.gen(function* () {
      const sessionID = yield* seed("ses_abandon_doorbell_guard")
      const store = yield* SessionStore.Service
      yield* store.registerOwner(owner("owner-a", 1, true))
      const generation = yield* store.claimOwned(sessionID, owner("owner-a", 1, true))
      const database = yield* Database.Service
      yield* database.db
        .update(SessionTable)
        .set({ doorbell: true })
        .where(eq(SessionTable.id, sessionID))
        .run()
        .pipe(Effect.orDie)
      expect(yield* store.abandonOwned(sessionID, owner("owner-b", 1, false), generation)).toBe(false)
      expect(yield* claim(sessionID)).toMatchObject({
        doorbell: true,
        execution_owner: "owner-a",
        execution_generation: generation,
      })
      expect(yield* store.abandonOwned(sessionID, owner("owner-a", 1, true), generation)).toBe(true)
      expect(yield* claim(sessionID)).toMatchObject({
        doorbell: false,
        execution_owner: null,
        time_suspended: null,
      })
    }),
  )

  it.effect("cleanup abandons only non-live orphaned child claims", () =>
    Effect.gen(function* () {
      const liveChild = yield* seed("ses_live_aux_child")
      const deadChild = yield* seed("ses_dead_managed_child")
      const store = yield* SessionStore.Service
      const database = yield* Database.Service
      yield* store.registerOwner(owner("auxiliary-live", 7, false))
      yield* store.registerOwner(owner("managed-old", 1, true))
      for (const [sessionID, claimant] of [
        [liveChild, owner("auxiliary-live", 7, false)],
        [deadChild, owner("managed-old", 1, true)],
      ] as const) {
        yield* database.db
          .update(SessionTable)
          .set({ parent_id: Session.ID.make("ses_missing_parent"), doorbell: true })
          .where(eq(SessionTable.id, sessionID))
          .run()
        yield* store.claimOwned(sessionID, claimant)
      }
      yield* store.registerOwner(owner("managed-new", 2, true))
      yield* store.abandonSubtrees({ owner: owner("managed-new", 2, true) })
      expect(yield* claim(liveChild)).toMatchObject({ execution_owner: "auxiliary-live", doorbell: true })
      expect(yield* claim(deadChild)).toMatchObject({ execution_owner: null, time_suspended: null, doorbell: false })
    }),
  )

  it.effect("cleanup preserves an unregistered legacy claim while its heartbeat is live", () =>
    Effect.gen(function* () {
      const sessionID = yield* seed("ses_legacy_orphan_live")
      const store = yield* SessionStore.Service
      const database = yield* Database.Service
      yield* database.db
        .update(SessionTable)
        .set({
          parent_id: Session.ID.make("ses_missing_parent"),
          time_suspended: 1,
          resume_attempts: 4,
          doorbell: true,
          execution_owner: "legacy-unregistered",
          execution_owner_generation: 3,
          execution_generation: 7,
          execution_heartbeat_expires_at: 10_000,
        })
        .where(eq(SessionTable.id, sessionID))
        .run()
      yield* store.registerOwner(owner("managed-new", 2, true))
      yield* store.abandonSubtrees({ owner: owner("managed-new", 2, true) })
      expect(yield* claim(sessionID)).toMatchObject({
        execution_owner: "legacy-unregistered",
        execution_owner_generation: 3,
        execution_generation: 7,
        resume_attempts: 4,
        time_suspended: 1,
        doorbell: true,
      })
    }),
  )

  it.effect("a stale same-owner claim token cannot release a later claim", () =>
    Effect.gen(function* () {
      const sessionID = yield* seed("ses_same_owner_claim_token")
      const store = yield* SessionStore.Service
      const claimant = owner("same-owner", 1, true)
      expect(yield* store.claimOwned(sessionID, claimant)).toBe(1)
      yield* store.releaseOwned(sessionID, claimant, 1)
      expect(yield* store.claimOwned(sessionID, claimant)).toBe(2)
      yield* store.releaseOwned(sessionID, claimant, 1)
      expect(yield* claim(sessionID)).toMatchObject({
        execution_owner: "same-owner",
        execution_owner_generation: 1,
        execution_generation: 2,
        time_suspended: expect.any(Number),
      })
    }),
  )

  it.effect("adopts a legacy ownerless claim once before fencing live contenders", () =>
    Effect.gen(function* () {
      const sessionID = yield* seed("ses_legacy_claim")
      const store = yield* SessionStore.Service
      yield* store.claim(sessionID)
      expect(yield* store.claimOwned(sessionID, owner("owner-b", 1, false))).toBe(1)
      const conflict = yield* store.claimOwned(sessionID, owner("owner-c", 1, false)).pipe(Effect.flip)
      expect(conflict._tag).toBe("Session.OwnerUnavailable")
      expect(yield* claim(sessionID)).toMatchObject({ execution_owner: "owner-b", execution_generation: 1 })
    }),
  )

  it.effect("does not let a retired owner reclaim a live successor's claim", () =>
    Effect.gen(function* () {
      const sessionID = yield* seed("ses_retired_reclaim")
      const store = yield* SessionStore.Service
      yield* store.registerOwner(owner("managed-a", 1, true))
      yield* store.claimOwned(sessionID, owner("managed-a", 1, true))
      yield* store.registerOwner(owner("managed-b", 2, true))
      const conflict = yield* store.claimOwned(sessionID, owner("managed-a", 1, true)).pipe(Effect.flip)
      expect(conflict._tag).toBe("Session.OwnerUnavailable")
      expect(yield* claim(sessionID)).toMatchObject({ execution_owner: "managed-a", execution_generation: 1 })
    }),
  )

  it.effect("managed succession retires only the previous managed owner", () =>
    Effect.gen(function* () {
      const store = yield* SessionStore.Service
      yield* store.registerOwner(owner("managed-a", 1, true))
      yield* store.registerOwner(owner("auxiliary-a", 7, false))
      expect(yield* store.ownerLive("managed-a", 1)).toBe(true)
      expect(yield* store.ownerLive("auxiliary-a", 7)).toBe(true)

      yield* store.registerOwner(owner("managed-b", 2, true))
      expect(yield* store.ownerLive("managed-a", 1)).toBe(false)
      expect(yield* store.ownerLive("managed-b", 2)).toBe(true)
      expect(yield* store.ownerLive("auxiliary-a", 7)).toBe(true)

      yield* store.heartbeatOwner(owner("managed-a", 1, true))
      expect(yield* store.ownerLive("managed-a", 1)).toBe(false)
    }),
  )
})
