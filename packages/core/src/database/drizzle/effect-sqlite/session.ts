/* oxlint-disable */
import { Effect, Option } from "effect"
import { WriteFence } from "../../write-fence.js"
import { BeginTransaction, type SqlClient } from "effect/sql/SqlClient"
import type { SqlError } from "effect/sql/SqlError"
import type { EffectDrizzleQueryError } from "drizzle-orm/effect-core/errors"
import type { EffectLoggerShape } from "drizzle-orm/effect-core/logger"
import type { QueryEffectHKTBase } from "drizzle-orm/effect-core/query-effect"
import { entityKind } from "drizzle-orm/entity"
import type { Query } from "drizzle-orm/sql/sql"
import type { SQLiteDialect } from "drizzle-orm/sqlite-core/dialect"
import {
  SQLiteEffectPreparedQuery,
  SQLiteEffectSession,
  SQLiteEffectTransaction,
} from "../sqlite-core/effect/session.js"
import type { SelectedFieldsOrdered } from "drizzle-orm/sqlite-core/query-builders/select.types"
import type { PreparedQueryConfig, SQLiteExecuteMethod, SQLiteTransactionConfig } from "drizzle-orm/sqlite-core/session"

export interface EffectSQLiteQueryEffectHKT extends QueryEffectHKTBase {
  readonly error: EffectDrizzleQueryError
  readonly context: never
}

/**
 * A SqlClient whose runtime rejects SQL transaction statements (BEGIN/COMMIT/SAVEPOINT) and
 * manages transactions natively instead — Cloudflare Durable Object SQLite. Producers set
 * `transactionStatements: false` (see `database/sqlite.workerd.ts`) so callers skip SQLite
 * pragmas and `BeginTransaction` overrides.
 */
export interface NativeTransactionSqlClient extends SqlClient {
  readonly transactionStatements: false
}

export function managesTransactionsNatively(client: SqlClient): client is NativeTransactionSqlClient {
  return (client as SqlClient & { readonly transactionStatements?: boolean }).transactionStatements === false
}

export type EffectSQLiteRunResult = readonly never[]

export interface EffectSQLiteSessionOptions {
  logger: EffectLoggerShape
}

export class EffectSQLiteSession extends SQLiteEffectSession<EffectSQLiteQueryEffectHKT, EffectSQLiteRunResult> {
  static override readonly [entityKind]: string = "EffectSQLiteSession"

  constructor(
    private client: SqlClient,
    dialect: SQLiteDialect,
    private options: EffectSQLiteSessionOptions,
  ) {
    super(dialect)
  }

  override prepareQuery<T extends PreparedQueryConfig = PreparedQueryConfig>(
    query: Query,
    fields: SelectedFieldsOrdered | undefined,
    executeMethod: SQLiteExecuteMethod,
  ): SQLiteEffectPreparedQuery<T, EffectSQLiteQueryEffectHKT> {
    return new SQLiteEffectPreparedQuery<T, EffectSQLiteQueryEffectHKT>(
      (params, method) => this.execute(query, params, method),
      query,
      this.options.logger,
      fields,
      executeMethod,
    )
  }

  private execute(query: Query, params: unknown[], method: SQLiteExecuteMethod | "values") {
    const statement = this.client.unsafe(query.sql, params)
    const read =
      method === "values"
        ? statement.values
        : method === "get"
          ? statement.withoutTransform.pipe(Effect.map((rows) => rows[0]))
          : statement.withoutTransform
    const execute = read.pipe(Effect.withTracerEnabled(false))
    if (/^\s*select\b/i.test(query.sql)) return execute
    return Effect.gen({ self: this }, function* () {
      const fence = yield* WriteFence
      if (!fence) return yield* execute
      const checked = fence(this.client).pipe(Effect.andThen(execute))
      // Under an existing transaction the check and the statement share its connection and snapshot.
      const transaction = yield* Effect.serviceOption(this.client.transactionService)
      return yield* Option.isSome(transaction) ? checked : this.client.withTransaction(checked)
    })
  }

  // The client's own withTransaction serializes sibling savepoints on the transaction's connection, waits for that
  // connection interruptibly, and skips a rollback once SQLite has already rolled the transaction back itself. Its
  // default BEGIN is the client's: BEGIN IMMEDIATE, so a writer never fails with SQLITE_BUSY_SNAPSHOT on upgrade.
  override transaction<A, E, R>(
    transaction: (tx: EffectSQLiteTransaction) => Effect.Effect<A, E, R>,
    config?: SQLiteTransactionConfig,
  ): Effect.Effect<A, E | SqlError, R> {
    const body = Effect.suspend(() => transaction(new EffectSQLiteTransaction(this.dialect, this)))
    if (config?.behavior === undefined || managesTransactionsNatively(this.client)) {
      return this.client.withTransaction(body)
    }
    return this.client
      .withTransaction(Effect.provideService(body, BeginTransaction, undefined))
      .pipe(Effect.provideService(BeginTransaction, `BEGIN ${config.behavior.toUpperCase()}`))
  }
}

export class EffectSQLiteTransaction extends SQLiteEffectTransaction<
  EffectSQLiteQueryEffectHKT,
  EffectSQLiteRunResult
> {
  static override readonly [entityKind]: string = "EffectSQLiteTransaction"
}
