import { describe, expect, test } from "bun:test"
import { Effect, Layer } from "effect"
import { SqlClient } from "effect/sql"
import { SqlError } from "effect/sql/SqlError"
import { EffectDrizzleSqlite } from "@opencode/core/database/drizzle"
import { DatabaseMigration } from "@opencode/core/database/migration"
import { sqliteLayer } from "@opencode/core/database/sqlite.workerd"
import type { DurableObjectStorage } from "@opencode/core/database/sqlite.workerd"
import { makeDurableObjectStorage } from "./fixture/durable-object-storage"
import { tempGlobalLayer } from "./fixture/global"

const run = <A, E>(storage: DurableObjectStorage, effect: Effect.Effect<A, E, SqlClient.SqlClient>) =>
  Effect.runPromise(effect.pipe(Effect.provide(sqliteLayer({ storage })), Effect.scoped))

describe("sqlite.workerd", () => {
  test("executes statements with bindings and maps rows to records", async () => {
    const rows = await run(
      makeDurableObjectStorage(),
      Effect.gen(function* () {
        const sql = yield* SqlClient.SqlClient
        yield* sql`CREATE TABLE item (id INTEGER PRIMARY KEY, name TEXT NOT NULL)`
        yield* sql`INSERT INTO item (id, name) VALUES (${1}, ${"one"}), (${2}, ${"two"})`
        return yield* sql<{ id: number; name: string }>`SELECT id, name FROM item ORDER BY id`
      }),
    )
    expect(rows).toEqual([
      { id: 1, name: "one" },
      { id: 2, name: "two" },
    ])
  })

  test("normalizes ArrayBuffer blob values to Uint8Array", async () => {
    const result = await run(
      makeDurableObjectStorage(),
      Effect.gen(function* () {
        const sql = yield* SqlClient.SqlClient
        yield* sql`CREATE TABLE blob (data BLOB NOT NULL)`
        yield* sql`INSERT INTO blob (data) VALUES (${new Uint8Array([1, 2, 3])})`
        return {
          rows: yield* sql<{ data: Uint8Array }>`SELECT data FROM blob`,
          values: yield* sql`SELECT data FROM blob`.values,
        }
      }),
    )
    expect(result.rows[0].data).toBeInstanceOf(Uint8Array)
    expect(Array.from(result.rows[0].data)).toEqual([1, 2, 3])
    expect(result.values[0][0]).toBeInstanceOf(Uint8Array)
    expect(Array.from(result.values[0][0] as Uint8Array)).toEqual([1, 2, 3])
  })

  test("withTransaction commits on success and rolls back on failure", async () => {
    const storage = makeDurableObjectStorage()
    const count = await run(
      storage,
      Effect.gen(function* () {
        const sql = yield* SqlClient.SqlClient
        yield* sql`CREATE TABLE t (value TEXT NOT NULL)`
        yield* sql.withTransaction(sql`INSERT INTO t (value) VALUES (${"kept"})`)
        yield* sql
          .withTransaction(
            Effect.gen(function* () {
              yield* sql`INSERT INTO t (value) VALUES (${"discarded"})`
              return yield* Effect.fail("rollback")
            }),
          )
          .pipe(Effect.ignore)
        return yield* sql<{ count: number }>`SELECT count(*) AS count FROM t`
      }),
    )
    expect(count[0].count).toBe(1)
  })

  test("nested withTransaction fails with SqlError", async () => {
    const error = await run(
      makeDurableObjectStorage(),
      Effect.gen(function* () {
        const sql = yield* SqlClient.SqlClient
        yield* sql`CREATE TABLE t (value TEXT NOT NULL)`
        return yield* sql
          .withTransaction(sql.withTransaction(sql`INSERT INTO t (value) VALUES (${"nested"})`))
          .pipe(Effect.flip)
      }),
    )
    expect(error).toBeInstanceOf(SqlError)
  })

  test("withTransaction propagates COMMIT errors instead of silently succeeding", async () => {
    const base = makeDurableObjectStorage()
    const storage: DurableObjectStorage = {
      ...base,
      transaction<T>(closure: (txn: { rollback(): void }) => Promise<T>): Promise<T> {
        return closure({ rollback: () => {} }).then(() => {
          throw new Error("commit failed: disk full")
        })
      },
    }
    const error = await run(
      storage,
      Effect.gen(function* () {
        const sql = yield* SqlClient.SqlClient
        yield* sql`CREATE TABLE t (value TEXT NOT NULL)`
        return yield* sql.withTransaction(sql`INSERT INTO t (value) VALUES (${"lost"})`).pipe(Effect.flip)
      }),
    )
    expect(error).toBeInstanceOf(SqlError)
    expect(String(error.reason.cause)).toContain("commit failed: disk full")
  })

  test("withTransaction releases its semaphore when txn.rollback() throws after an inner failure", async () => {
    const base = makeDurableObjectStorage()
    let failRollback = true
    const storage: DurableObjectStorage = {
      ...base,
      transaction<T>(closure: (txn: { rollback(): void }) => Promise<T>): Promise<T> {
        if (!failRollback) return base.transaction(closure)
        return closure({
          rollback: () => {
            throw new Error("rollback threw")
          },
        })
      },
    }
    const result = await run(
      storage,
      Effect.gen(function* () {
        const sql = yield* SqlClient.SqlClient
        yield* sql`CREATE TABLE t (value TEXT NOT NULL)`
        const failed = yield* sql.withTransaction(Effect.fail("inner-boom")).pipe(Effect.flip)
        expect(failed).toBe("inner-boom")
        // A subsequent transaction must still acquire the 1-permit DB semaphore without deadlocking.
        failRollback = false
        yield* sql.withTransaction(sql`INSERT INTO t (value) VALUES (${"recovered"})`)
        return yield* sql<{ value: string }>`SELECT value FROM t`
      }),
    )
    expect(result).toEqual([{ value: "recovered" }])
  })

  test("boots the full database layer with migrations over injected storage", async () => {
    const storage = makeDurableObjectStorage()
    const core = await import("@opencode/core/database/database")
    await Effect.runPromise(
      Effect.scoped(
        Layer.build(
          core.Database.layerFromClient.pipe(Layer.provide(sqliteLayer({ storage })), Layer.provide(tempGlobalLayer)),
        ),
      ),
    )
    const names = storage.sql
      .exec("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
      .toArray()
      .map((row) => row.name)
    expect(names).toContain("migration")
    expect(names).toContain("session_v2")
    expect(() => storage.sql.exec("PRAGMA foreign_keys = OFF")).toThrow("not authorized")

    await run(
      storage,
      Effect.gen(function* () {
        const sql = yield* SqlClient.SqlClient
        yield* sql`CREATE TABLE _parent (id TEXT PRIMARY KEY)`
        yield* sql`CREATE TABLE _child (parent_id TEXT NOT NULL REFERENCES _parent(id) ON DELETE CASCADE)`
        yield* sql`INSERT INTO _parent (id) VALUES (${"p1"})`
        yield* sql`INSERT INTO _child (parent_id) VALUES (${"p1"})`
        yield* sql`DELETE FROM _parent WHERE id = ${"p1"}`
        expect(yield* sql`SELECT * FROM _child`).toEqual([])
      }),
    )
  })

  test("applyOnly defers foreign key enforcement until commit when foreignKeys is false", async () => {
    const result = await Effect.runPromise(
      Effect.gen(function* () {
        const sql = yield* SqlClient.SqlClient
        const db = yield* EffectDrizzleSqlite.makeWithDefaults()
        yield* sql`CREATE TABLE _parent (id TEXT PRIMARY KEY)`
        yield* sql`CREATE TABLE _child (parent_id TEXT NOT NULL REFERENCES _parent(id))`

        yield* DatabaseMigration.applyOnly(db, [
          {
            id: "deferred-ok",
            foreignKeys: false,
            statements: ["INSERT INTO _child (parent_id) VALUES ('p1')", "INSERT INTO _parent (id) VALUES ('p1')"],
          },
        ])

        const children = yield* sql<{ parent_id: string }>`SELECT parent_id FROM _child`
        const applied = yield* sql<{ id: string }>`SELECT id FROM migration`

        const dangling = yield* DatabaseMigration.applyOnly(db, [
          {
            id: "deferred-dangling",
            foreignKeys: false,
            statements: ["INSERT INTO _child (parent_id) VALUES ('missing')"],
          },
        ]).pipe(Effect.flip)

        return { children, applied, dangling }
      }).pipe(
        Effect.provide(sqliteLayer({ storage: makeDurableObjectStorage() })),
        Effect.provide(tempGlobalLayer),
        Effect.scoped,
      ),
    )

    expect(result.dangling).toBeInstanceOf(SqlError)
    if (result.dangling instanceof SqlError) {
      expect(result.dangling.reason.operation).toBe("transaction")
      expect(String(result.dangling.reason.cause)).toContain("FOREIGN KEY constraint failed")
    }
    expect(result.children).toEqual([{ parent_id: "p1" }])
    expect(result.applied).toEqual([{ id: "deferred-ok" }])
  })
})
