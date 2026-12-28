/* oxlint-disable */
import * as Effect from "effect/Effect"
import { SqlClient } from "effect/sql/SqlClient"
import { EffectLogger } from "drizzle-orm/effect-core"
import { entityKind } from "drizzle-orm/entity"
import { SQLiteDialect } from "drizzle-orm/sqlite-core/dialect"
import { SQLiteEffectDatabase } from "../sqlite-core/effect/db.js"
import {
  type EffectSQLiteQueryEffectHKT,
  type EffectSQLiteRunResult,
  EffectSQLiteSession,
  type EffectSQLiteSessionOptions,
} from "./session.js"

export class EffectSQLiteDatabase extends SQLiteEffectDatabase<EffectSQLiteQueryEffectHKT, EffectSQLiteRunResult> {
  static override readonly [entityKind]: string = "EffectSQLiteDatabase"
}

export const DefaultServices = EffectLogger.Default

/**
 * Creates an EffectSQLiteDatabase instance.
 *
 * Requires a generic Effect `SqlClient` and the `EffectLogger` service to be provided.
 * Drizzle only depends on the generic `SqlClient`; install and provide a compatible SQLite provider such as
 * `@effect/sql-sqlite-node`, `@effect/sql-sqlite-bun`, or another package that exposes `SqlClient`.
 *
 * @example
 * ```ts
 * import { SqliteClient } from "@effect/sql-sqlite-node"
 * import { EffectDrizzleSqlite } from "@opencode/core/database/drizzle"
 * import { Effect } from "effect"
 *
 * const db = yield* EffectDrizzleSqlite.make().pipe(
 *   Effect.provide(EffectDrizzleSqlite.DefaultServices),
 *   Effect.provide(SqliteClient.layer({ filename: "sqlite.db" })),
 * )
 * ```
 */
export const make = Effect.fn("SQLiteDrizzle.make")(function* (options?: Pick<EffectSQLiteSessionOptions, "retry">) {
  const client = yield* SqlClient
  const logger = yield* EffectLogger

  const dialect = new SQLiteDialect()
  const session = new EffectSQLiteSession(client, dialect, { logger, retry: options?.retry })
  const db = new EffectSQLiteDatabase(dialect, session) as EffectSQLiteDatabase & {
    $client: SqlClient
  }
  db.$client = client

  return db
})

/**
 * Convenience function that creates an EffectSQLiteDatabase with `DefaultServices` already provided.
 */
export const makeWithDefaults = (options?: Pick<EffectSQLiteSessionOptions, "retry">) =>
  make(options).pipe(Effect.provide(DefaultServices))
