import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { Database } from "@opencode/core/database/database"
import { KV } from "@opencode/core/kv"
import { LeaderLease } from "@opencode/core/kv/lease"
import { Identity } from "@opencode/core/machine/identity"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { ExecutionProcessTable } from "@opencode/core/session/sql"
import { testEffect } from "./lib/effect"

const it = testEffect(LayerNode.compile(LayerNode.group([KV.node, Database.node])))

describe("KV", () => {
  it.effect("stores, replaces, and removes JSON values", () =>
    Effect.gen(function* () {
      const kv = yield* KV.Service
      expect(yield* kv.get("wellknown:sources")).toBeUndefined()

      yield* kv.set("wellknown:sources", ["https://example.com"])
      expect(yield* kv.get("wellknown:sources")).toEqual(["https://example.com"])

      yield* kv.set("wellknown:sources", ["https://example.com", "https://example.org"])
      expect(yield* kv.get("wellknown:sources")).toEqual(["https://example.com", "https://example.org"])

      yield* kv.remove("wellknown:sources")
      yield* kv.remove("wellknown:sources")
      expect(yield* kv.get("wellknown:sources")).toBeUndefined()
    }),
  )

  it.effect("treats invalid JSON as a miss without replacing a damaged machine key", () =>
    Effect.gen(function* () {
      const kv = yield* KV.Service
      const database = yield* Database.Service
      yield* database.db.run(`INSERT INTO kv VALUES ('machine.home-key', '{', 0, 0)`)

      expect(yield* kv.get("machine.home-key")).toBeUndefined()
      const identity = yield* Identity.Service
      expect(yield* identity.seed().pipe(Effect.flip)).toBeInstanceOf(Identity.InvalidKey)
      expect(yield* database.db.all(`SELECT value FROM kv WHERE key = 'machine.home-key'`)).toEqual([{ value: "{" }])
    }).pipe(Effect.provide(Identity.kvLayer)),
  )

  it.effect("advances past a page of invalid JSON", () =>
    Effect.gen(function* () {
      const kv = yield* KV.Service
      const database = yield* Database.Service
      yield* database.db.run(`INSERT INTO kv VALUES ('bad:a', '{', 0, 0)`)
      yield* kv.set("bad:b", false)

      const page = yield* kv.scan({ prefix: "bad:", limit: 1 })
      expect(page).toEqual({ entries: [], next: "bad:a" })
      expect(yield* kv.scan({ prefix: "bad:", after: page.next })).toEqual({
        entries: [{ key: "bad:b", value: false }],
      })
    }),
  )

  it.effect("scans prefixes in deterministic pages", () =>
    Effect.gen(function* () {
      const kv = yield* KV.Service
      const prefix = "scan:%_:/雪/"
      yield* Effect.forEach(
        [
          [`${prefix}beta`, { order: 2 }],
          [`${prefix}alpha`, { order: 1 }],
          [`${prefix}éclair`, { order: 3 }],
          ["scan:other", { order: 0 }],
        ] as const,
        ([key, value]) => kv.set(key, value),
        { discard: true },
      )

      const first = yield* kv.scan({ prefix, limit: 2 })
      expect(first).toEqual({
        entries: [
          { key: `${prefix}alpha`, value: { order: 1 } },
          { key: `${prefix}beta`, value: { order: 2 } },
        ],
        next: `${prefix}beta`,
      })
      expect(yield* kv.scan({ prefix, after: first.next, limit: 2 })).toEqual({
        entries: [{ key: `${prefix}éclair`, value: { order: 3 } }],
      })
      expect(yield* kv.scan({ prefix: `${prefix}%_` })).toEqual({ entries: [] })
    }),
  )

  it.effect("scans every entry under a prefix across pages", () =>
    Effect.gen(function* () {
      const kv = yield* KV.Service
      const prefix = "scan:all/"
      yield* Effect.forEach(["delta", "alpha", "charlie", "bravo"], (key) => kv.set(prefix + key, { key }), {
        discard: true,
      })
      yield* kv.set("scan:elsewhere", { key: "elsewhere" })

      expect(yield* KV.scanAll(kv, prefix, 2)).toEqual([
        { key: `${prefix}alpha`, value: { key: "alpha" } },
        { key: `${prefix}bravo`, value: { key: "bravo" } },
        { key: `${prefix}charlie`, value: { key: "charlie" } },
        { key: `${prefix}delta`, value: { key: "delta" } },
      ])
      expect(yield* KV.scanAll(kv, "scan:none/")).toEqual([])

      // An empty key is a valid cursor: the page after it still comes back.
      yield* kv.set("", { key: "root" })
      expect(yield* KV.scanAll(kv, "", 1)).toEqual([
        { key: "", value: { key: "root" } },
        { key: "scan:all/alpha", value: { key: "alpha" } },
        { key: "scan:all/bravo", value: { key: "bravo" } },
        { key: "scan:all/charlie", value: { key: "charlie" } },
        { key: "scan:all/delta", value: { key: "delta" } },
        { key: "scan:elsewhere", value: { key: "elsewhere" } },
      ])
    }),
  )

  it.effect("rejects legacy settlement when the owner renews before its CAS read", () =>
    Effect.gen(function* () {
      const kv = yield* KV.Service
      const database = yield* Database.Service
      const ownerID = "legacy-renewing-owner"
      yield* database.db
        .insert(ExecutionProcessTable)
        .values({ id: ownerID, generation: 3, managed: false, heartbeat_expires_at: 0 })
        .run()
        .pipe(Effect.orDie)
      // Expire, then renew before compareAndSet reads the owner row.
      yield* database.db
        .update(ExecutionProcessTable)
        .set({ heartbeat_expires_at: Date.now() + 30_000 })
        .run()
        .pipe(Effect.orDie)
      const settle = (key: string, ownerGeneration?: number) => {
        const expected = { status: "active", reason: "Preserve legacy", rounds: 4, stalls: 2 }
        return kv.set(key, expected).pipe(
          Effect.andThen(
            kv.compareAndSet(key, expected, { ...expected, status: "paused" }, { ownerID, ownerGeneration }),
          ),
          Effect.andThen((applied) => kv.get(key).pipe(Effect.map((current) => ({ applied, current })))),
        )
      }

      expect(yield* settle("goal:legacy", undefined)).toEqual({
        applied: false,
        current: { status: "active", reason: "Preserve legacy", rounds: 4, stalls: 2 },
      })
      expect(yield* settle("goal:explicit-current", 3)).toEqual({
        applied: false,
        current: { status: "active", reason: "Preserve legacy", rounds: 4, stalls: 2 },
      })
      expect(yield* settle("goal:explicit-previous", 2)).toEqual({
        applied: true,
        current: { status: "paused", reason: "Preserve legacy", rounds: 4, stalls: 2 },
      })
    }),
  )

  it.effect("gives a lease up only while it is ours", () =>
    Effect.gen(function* () {
      const lease = (owner: string) => LeaderLease.make({ key: "test:lease", owner, ttl: 60_000 })
      const a = yield* lease("a")
      const b = yield* lease("b")

      expect(yield* a.claim(1_000)).toBe(true)
      expect(yield* a.claim(2_000)).toBe(true)
      expect(yield* b.claim(2_000)).toBe(false)
      expect(yield* b.claim(62_001)).toBe(true)
      yield* a.release
      expect(yield* b.claim(62_002)).toBe(true)
      yield* b.release
      expect(yield* a.claim(62_003)).toBe(true)
    }),
  )

  it.effect("defaults, normalizes, and caps scan limits", () =>
    Effect.gen(function* () {
      const kv = yield* KV.Service
      const prefix = "scan:limits/"
      yield* Effect.forEach(
        Array.from({ length: 1001 }, (_, index) => `${prefix}${index.toString().padStart(4, "0")}`),
        (key) => kv.set(key, key),
        { discard: true },
      )

      const defaultPage = yield* kv.scan({ prefix })
      expect(defaultPage.entries).toHaveLength(100)
      expect(defaultPage.next).toBe(`${prefix}0099`)

      const cappedPage = yield* kv.scan({ prefix, limit: 10_000 })
      expect(cappedPage.entries).toHaveLength(1000)
      expect(cappedPage.next).toBe(`${prefix}0999`)

      expect((yield* kv.scan({ prefix, limit: 2.9 })).entries).toHaveLength(2)
      expect((yield* kv.scan({ prefix, limit: 0 })).entries).toHaveLength(1)
      expect((yield* kv.scan({ prefix, limit: -10 })).entries).toHaveLength(1)
      expect((yield* kv.scan({ prefix, limit: Number.NaN })).entries).toHaveLength(100)
    }),
  )
})
