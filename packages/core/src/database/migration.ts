export * as DatabaseMigration from "./migration.js"

import { type SQL, sql } from "drizzle-orm"
import type { EffectDrizzleQueryError } from "drizzle-orm/effect-core/errors"
import { Cause, Effect } from "effect"
import type { SqlClient } from "effect/sql"
import { isSqlError } from "effect/sql/SqlError"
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

// Not serialized here: the Database layer holds a lock scoped to the database
// it is bootstrapping, since two instances over one file must not race.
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
    yield* db.transaction((tx) =>
      Effect.gen(function* () {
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
      }),
    )
    yield* Effect.logInfo("database schema bootstrap completed", {
      migrations: migrations.length,
      durationMs: Date.now() - started,
    })
  })
}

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

    const pending = input.filter((migration) => !completed.has(migration.id))
    if (pending.length === 0) return

    let hasSearchLinks = (yield* searchLinks(db)).length > 0

    for (const migration of pending) {
      const started = Date.now()
      yield* Effect.logInfo("database migration started", { migration: migration.id })
      const nativeTransactions = db.$client !== undefined && EffectDrizzleSqlite.managesTransactionsNatively(db.$client)
      const apply = db.transaction((tx) =>
        Effect.gen(function* () {
          // Durable Object SQLite rejects the foreign_keys toggle and commits any implicit turn transaction when
          // opening storage.transaction(...), so defer_foreign_keys must be enabled inside the transaction itself.
          // Note that defer_foreign_keys does not suppress ON DELETE CASCADE or SET NULL, so foreignKeys: false must
          // not be used to DROP TABLE a parent referenced by cascading foreign keys.
          if (migration.foreignKeys === false && nativeTransactions) {
            yield* tx.run(sql`PRAGMA defer_foreign_keys = ON`)
          }
          const detached = yield* executeWithSearchGuard(migration, tx, hasSearchLinks)
          yield* tx.run(
            sql`INSERT INTO ${sql.identifier("migration")} (id, time_completed) VALUES (${migration.id}, ${Date.now()})`,
          )
          return detached
        }),
      )
      const run =
        migration.foreignKeys !== false || nativeTransactions
          ? apply
          : Effect.gen(function* () {
              yield* db.run(sql`PRAGMA foreign_keys = OFF`)
              return yield* apply.pipe(
                Effect.ensuring(Effect.asVoid(db.run(sql`PRAGMA foreign_keys = ON`)).pipe(Effect.orDie)),
              )
            })
      const detached = yield* run.pipe(
        Effect.tapError((error) =>
          Effect.logError("database migration failed", {
            migration: migration.id,
            durationMs: Date.now() - started,
            error,
          }),
        ),
      )
      if (detached) {
        hasSearchLinks = false
        yield* Effect.logInfo("detached session search index for migration", { migration: migration.id })
      }
      yield* Effect.logInfo("database migration completed", {
        migration: migration.id,
        durationMs: Date.now() - started,
      })
    }
  })
}

type SearchLink = {
  readonly type: "view" | "trigger"
  readonly name: string
  readonly sql: string | null
}

const searchIdent = (pattern: string) =>
  `(?:\`(?:${pattern})\`|"(?:${pattern})"|\\[(?:${pattern})\\]|\\b(?:${pattern})\\b)`
const searchSource = `(?:${searchIdent("[a-zA-Z_]\\w*")}\\s*\\.\\s*)?${searchIdent("session_v2|session_message|session_part")}`
const searchTableRebuild = new RegExp(
  `\\b(?:drop\\s+table\\s+(?:if\\s+exists\\s+)?${searchSource}|alter\\s+table\\s+${searchSource}\\s+rename\\s+to\\b)`,
  "i",
)

const searchLinks = (db: Database | Transaction) =>
  db.all<SearchLink>(
    sql`SELECT type, name, sql FROM sqlite_master WHERE name GLOB 'session_search*' AND type IN ('view', 'trigger') ORDER BY type, name`,
  )

const sameSearchLinks = (a: ReadonlyArray<SearchLink>, b: ReadonlyArray<SearchLink>) =>
  a.length === b.length &&
  a.every((row, index) => row.type === b[index].type && row.name === b[index].name && row.sql === b[index].sql)

const unlinkSearch = (tx: Transaction) =>
  Effect.gen(function* () {
    const links = yield* searchLinks(tx)
    for (const link of links) {
      yield* tx.run(
        link.type === "trigger"
          ? sql`DROP TRIGGER IF EXISTS ${sql.identifier(link.name)}`
          : sql`DROP VIEW IF EXISTS ${sql.identifier(link.name)}`,
      )
    }
  })

const isSearchLinkError = (error: EffectDrizzleQueryError) => {
  const inner = Cause.isCause(error.cause) ? Cause.squash(error.cause) : error.cause
  if (!isSqlError(inner)) return false
  const message = inner.reason.cause instanceof Error ? inner.reason.cause.message : String(inner.reason.cause)
  return /\berror in (?:view|trigger) session_search/i.test(message)
}

// `session_search_source` and `session_search*` triggers are created at runtime outside migrations and reference
// `session_v2`, `session_message`, and `session_part`. Under `legacy_alter_table = OFF` (Linux/Windows), rebuilding
// a source table fails against those references; under `ON` (macOS), dropping a table silently orphans the remaining
// triggers. Detach only the view and triggers inside the migration transaction when a migration rebuilds, renames, or
// invalidates them, so unrelated and data-only migrations keep the index live without forcing a full rebuild, and
// `SessionSearchIndex.ensure` resets and rebuilds cleanly on next startup (without touching the FTS5 virtual table on
// SQLite builds that lack FTS5).
function executeWithSearchGuard(migration: Migration, tx: Transaction, hasSearchLinks: boolean) {
  if (!hasSearchLinks) return execute(migration, tx).pipe(Effect.as(false))
  return Effect.gen(function* () {
    const before = yield* searchLinks(tx)
    if (before.length === 0) {
      yield* execute(migration, tx)
      return false
    }
    let detached = false
    const detach = () =>
      detached
        ? Effect.void
        : unlinkSearch(tx).pipe(
            Effect.tap(() =>
              Effect.sync(() => {
                detached = true
              }),
            ),
          )
    const runRaw = tx.session.run.bind(tx.session)
    const session = Object.create(tx.session) as typeof tx.session
    session.run = (query: SQL) =>
      Effect.gen(function* () {
        if (!detached && searchTableRebuild.test(tx.dialect.sqlToQuery(query).sql)) yield* detach()
        return yield* runRaw(query).pipe(
          Effect.catch((error) => {
            if (detached || !isSearchLinkError(error)) return Effect.fail(error)
            return detach().pipe(Effect.andThen(runRaw(query)))
          }),
        )
      })
    yield* execute(migration, new EffectDrizzleSqlite.EffectSQLiteTransaction(tx.dialect, session))
    if (detached) return true
    if (sameSearchLinks(before, yield* searchLinks(tx))) return false
    yield* unlinkSearch(tx)
    return true
  })
}
