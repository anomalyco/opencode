export * as DatabaseMigration from "./migration.js"

import { sql } from "drizzle-orm"
import { Effect } from "effect"
import type { SqlClient } from "effect/sql"
import { EffectDrizzleSqlite } from "./drizzle.js"
import { migrations } from "./migration.gen.js"
import legacyCredentials from "./migration/20260805200742_import_legacy_credentials.js"
import schema from "./schema.gen.js"
import { Global } from "@opencode/util/global"

type Database = EffectDrizzleSqlite.EffectSQLiteDatabase & { readonly $client?: SqlClient.SqlClient }
type Transaction = Parameters<Parameters<Database["transaction"]>[0]>[0]

type Declarative = {
  id: string
  foreignKeys?: boolean
  statements: ReadonlyArray<string>
}

export type Imperative = {
  id: string
  foreignKeys?: boolean
  up: (tx: Transaction) => Effect.Effect<void, unknown, Global.Service>
}

export type Migration = Declarative | Imperative

// Pure SQL migrations run their statements in order; imperative ones own their
// Effect. Both share the same transaction and foreign-key handling below.
export function execute(migration: Migration, tx: Transaction) {
  if ("statements" in migration)
    return Effect.gen(function* () {
      for (const statement of migration.statements) yield* tx.run(statement)
    })
  return migration.up(tx)
}

// The Database layer's semaphore covers one process. Recheck under SQLite's
// write lock when another server may have initialized the same file.
export function apply(db: Database, options = { legacyCredentials: true }) {
  return Effect.gen(function* () {
    // OpenCode owns the unprefixed table namespace. Embedders sharing this
    // database may own underscore-prefixed tables, which bootstrap ignores.
    const tables = yield* db.all<{ name: string }>(
      sql`SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND substr(name, 1, 1) <> '_'`,
    )
    if (tables.some((table) => table.name === "session" || table.name === "session_v2"))
      return yield* applyOnly(db, migrations)
    if (tables.length > 0) return yield* Effect.die(new Error("Database is not empty and has no session table"))
    const started = Date.now()
    yield* Effect.logInfo("database schema bootstrap started", { migrations: migrations.length })
    const created = yield* db.transaction((tx) =>
      Effect.gen(function* () {
        if (yield* tx.get(sql`SELECT 1 FROM sqlite_master WHERE type = 'table' AND name IN ('session', 'session_v2')`))
          return false
        yield* schema.up(tx)
        if (options.legacyCredentials) yield* execute(legacyCredentials, tx)
        yield* tx.run(
          sql`CREATE TABLE ${sql.identifier("migration")} (id TEXT PRIMARY KEY, time_completed INTEGER NOT NULL)`,
        )
        yield* Effect.forEach(migrations, (migration) =>
          tx.run(
            sql`INSERT INTO ${sql.identifier("migration")} (id, time_completed) VALUES (${migration.id}, ${Date.now()})`,
          ),
        )
        return true
      }),
    )
    if (!created) return yield* applyOnly(db, migrations)
    yield* Effect.logInfo("database schema bootstrap completed", {
      migrations: migrations.length,
      durationMs: Date.now() - started,
    })
  })
}

// SessionSearchIndex creates runtime session_search* triggers and the
// session_search_source view outside migrations on session_v2, session_message,
// and session_part. Any migration that rebuilds or renames those tables, or
// drops/renames an indexed column, must drop all session_search* triggers and
// views first (otherwise Linux/Windows fail with legacy_alter_table = OFF, and
// macOS silently orphans the remaining triggers with legacy_alter_table = ON).
// SessionSearchIndex.ensure detects the missing objects and recreates/rebuilds
// the index on next startup.
export function applyOnly(db: Database, input: Migration[]) {
  return Effect.gen(function* () {
    yield* db.run(
      sql`CREATE TABLE IF NOT EXISTS ${sql.identifier("migration")} (id TEXT PRIMARY KEY, time_completed INTEGER NOT NULL)`,
    )
    let completed = new Set(
      (yield* db.all<{ id: string }>(sql`SELECT id FROM ${sql.identifier("migration")}`)).map((row) => row.id),
    )
    if (completed.size === 0) {
      // Existing installs used Drizzle's migration journal. Seed the new
      // journal once so TypeScript migrations don't replay old SQL.
      if (
        yield* db.get(sql`SELECT name FROM sqlite_master WHERE type = 'table' AND name = ${"__drizzle_migrations"}`)
      ) {
        const named = (yield* db.all<{ name: string }>(
          sql`SELECT name FROM pragma_table_info('__drizzle_migrations')`,
        )).some((column) => column.name === "name")

        if (named) {
          yield* db.run(sql`
            INSERT OR IGNORE INTO ${sql.identifier("migration")} (id, time_completed)
            SELECT name, ${Date.now()}
            FROM ${sql.identifier("__drizzle_migrations")}
            WHERE name IS NOT NULL
          `)
        }

        if (!named) {
          const entries = yield* db.all<{ created_at: number; prefix: string | null }>(sql`
            SELECT created_at, strftime('%Y%m%d%H%M%S', created_at / 1000, 'unixepoch') AS prefix
            FROM ${sql.identifier("__drizzle_migrations")}
            WHERE created_at IS NOT NULL
          `)

          for (const entry of entries) {
            const migration = input.find((item) => item.id.startsWith(`${entry.prefix}_`))
            if (!migration) {
              return yield* Effect.die(
                new Error(`Legacy migration timestamp ${entry.created_at} does not match any known migration`),
              )
            }
            yield* db.run(sql`
              INSERT OR IGNORE INTO ${sql.identifier("migration")} (id, time_completed)
              VALUES (${migration.id}, ${Date.now()})
            `)
          }
        }
        completed = new Set(
          (yield* db.all<{ id: string }>(sql`SELECT id FROM ${sql.identifier("migration")}`)).map((row) => row.id),
        )
      }
    }

    for (const migration of input) {
      if (completed.has(migration.id)) continue
      const started = Date.now()
      yield* Effect.logInfo("database migration started", { migration: migration.id })
      const nativeTransactions = db.$client !== undefined && EffectDrizzleSqlite.managesTransactionsNatively(db.$client)
      const apply = db.transaction((tx) =>
        Effect.gen(function* () {
          // The journal snapshot above can predate a peer's commit.
          if (yield* tx.get(sql`SELECT 1 FROM migration WHERE id = ${migration.id}`)) return
          // Durable Object SQLite rejects the foreign_keys toggle and commits any implicit turn transaction when
          // opening storage.transaction(...), so defer_foreign_keys must be enabled inside the transaction itself.
          // Note that defer_foreign_keys does not suppress ON DELETE CASCADE or SET NULL, so foreignKeys: false must
          // not be used to DROP TABLE a parent referenced by cascading foreign keys.
          if (migration.foreignKeys === false && nativeTransactions) {
            yield* tx.run(sql`PRAGMA defer_foreign_keys = ON`)
          }
          yield* execute(migration, tx)
          yield* tx.run(
            sql`INSERT INTO ${sql.identifier("migration")} (id, time_completed) VALUES (${migration.id}, ${Date.now()})`,
          )
        }),
      )
      const run =
        migration.foreignKeys !== false || nativeTransactions
          ? apply
          : Effect.gen(function* () {
              yield* db.run(sql`PRAGMA foreign_keys = OFF`)
              yield* apply.pipe(
                Effect.ensuring(Effect.asVoid(db.run(sql`PRAGMA foreign_keys = ON`)).pipe(Effect.orDie)),
              )
            })
      yield* run.pipe(
        Effect.tapError((error) =>
          Effect.logError("database migration failed", {
            migration: migration.id,
            durationMs: Date.now() - started,
            error,
          }),
        ),
      )
      yield* Effect.logInfo("database migration completed", {
        migration: migration.id,
        durationMs: Date.now() - started,
      })
    }
  })
}
