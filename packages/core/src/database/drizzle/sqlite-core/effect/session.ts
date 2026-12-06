/* oxlint-disable */
import { Cause, Effect } from "effect"
import type { SqlError } from "effect/sql/SqlError"
import { EffectDrizzleQueryError, EffectTransactionRollbackError } from "drizzle-orm/effect-core/errors"
import type { EffectLoggerShape } from "drizzle-orm/effect-core/logger"
import type { QueryEffectHKTBase, QueryEffectKind } from "drizzle-orm/effect-core/query-effect"
import { entityKind, is } from "drizzle-orm/entity"
import type { PreparedQuery } from "drizzle-orm/session"
import { fillPlaceholders, Param, Placeholder, type Query, type SQL } from "drizzle-orm/sql/sql"
import type { SQLiteDialect } from "drizzle-orm/sqlite-core/dialect"
import type { PreparedQueryConfig, SQLiteExecuteMethod, SQLiteTransactionConfig } from "drizzle-orm/sqlite-core/session"
import type { RowsMapper } from "drizzle-orm/utils"
import { SQLiteEffectDatabase } from "./db.js"

function resolveParams(params: unknown[], placeholderValues: Record<string, unknown> | undefined) {
  if (params.length === 0) return params
  const hasPlaceholder = params.some(
    (param) => is(param, Placeholder) || (is(param, Param) && is(param.value, Placeholder)),
  )
  if (!hasPlaceholder) return params
  return fillPlaceholders(params, placeholderValues ?? {})
}

export class SQLiteEffectPreparedQuery<
  T extends PreparedQueryConfig,
  TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
> implements PreparedQuery
{
  static readonly [entityKind]: string = "SQLiteEffectPreparedQuery"

  constructor(
    private executor: (
      params: unknown[],
      executeMethod: SQLiteExecuteMethod,
    ) => Effect.Effect<unknown, unknown, unknown>,
    protected query: Query,
    private logger: EffectLoggerShape,
    private mapper: RowsMapper<unknown[]> | undefined,
    private effectExecuteMethod: SQLiteExecuteMethod,
  ) {}

  run(placeholderValues?: Record<string, unknown>): QueryEffectKind<TEffectHKT, T["run"]>
  run(placeholderValues?: Record<string, unknown>) {
    return this.executeQuery<T["run"]>(placeholderValues, "run")
  }

  all(placeholderValues?: Record<string, unknown>): QueryEffectKind<TEffectHKT, T["all"]>
  all(placeholderValues?: Record<string, unknown>) {
    if (!this.mapper) {
      return this.executeQuery<T["all"]>(placeholderValues, "all")
    }
    const mapper = this.mapper
    return this.executeQuery<unknown[][], T["all"]>(placeholderValues, "values", (rows) => mapper(rows) as T["all"])
  }

  get(placeholderValues?: Record<string, unknown>): QueryEffectKind<TEffectHKT, T["get"]>
  get(placeholderValues?: Record<string, unknown>) {
    if (!this.mapper) {
      return this.executeQuery<T["get"]>(placeholderValues, "get")
    }
    const mapper = this.mapper
    return this.executeQuery<unknown[][], T["get"]>(placeholderValues, "values", (rows) => {
      const row = rows[0]
      if (!row) return undefined as T["get"]
      return mapper([row])[0] as T["get"]
    })
  }

  values(placeholderValues?: Record<string, unknown>): QueryEffectKind<TEffectHKT, T["values"]>
  values(placeholderValues?: Record<string, unknown>) {
    return this.executeQuery<T["values"]>(placeholderValues, "values")
  }

  execute(placeholderValues?: Record<string, unknown>): QueryEffectKind<TEffectHKT, T["execute"]>
  execute(placeholderValues?: Record<string, unknown>) {
    return this[this.effectExecuteMethod](placeholderValues) as QueryEffectKind<TEffectHKT, T["execute"]>
  }

  private executeQuery<A, B = A>(
    placeholderValues: Record<string, unknown> | undefined,
    executeMethod: SQLiteExecuteMethod,
    mapResult?: (result: A) => B,
  ) {
    return Effect.gen({ self: this }, function* () {
      const params = resolveParams(this.query.params, placeholderValues)

      yield* this.logger.logQuery(this.query.sql, params)

      return yield* Effect.suspend(
        () => this.executor(params, executeMethod) as Effect.Effect<A, unknown, unknown>,
      ).pipe(
        Effect.flatMap((result) => this.mapQueryResult(result, mapResult)),
        Effect.mapError(
          (e) =>
            new EffectDrizzleQueryError({
              query: this.query.sql,
              params: params.map(() => "[redacted]"),
              cause: Cause.fail(e),
            }),
        ),
      )
    })
  }

  private mapQueryResult<A, B>(result: A, mapResult: ((result: A) => B) | undefined) {
    if (!mapResult) return Effect.succeed(result as unknown as B)
    return Effect.try({
      try: () => mapResult(result),
      catch: (cause) => cause,
    })
  }

  getQuery(): Query {
    return this.query
  }
}

// Explicit variance prevents comparisons from recursively scanning the full Drizzle query-builder graph.
export abstract class SQLiteEffectSession<
  out TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
  out TRunResult = unknown,
> {
  static readonly [entityKind]: string = "SQLiteEffectSession"

  constructor(readonly dialect: SQLiteDialect) {}

  abstract prepareQuery<T extends PreparedQueryConfig = PreparedQueryConfig>(
    query: Query,
    mapper: RowsMapper<unknown[]> | undefined,
    executeMethod: SQLiteExecuteMethod,
  ): SQLiteEffectPreparedQuery<T, TEffectHKT>

  run(query: SQL): QueryEffectKind<TEffectHKT, TRunResult>
  run(query: SQL) {
    return this.prepareQuery<PreparedQueryConfig & { run: TRunResult; execute: TRunResult }>(
      this.dialect.sqlToQuery(query),
      undefined,
      "run",
    ).run()
  }

  all<T = unknown>(query: SQL): QueryEffectKind<TEffectHKT, T[]>
  all<T = unknown>(query: SQL) {
    return this.prepareQuery<PreparedQueryConfig & { all: T[]; execute: T[] }>(
      this.dialect.sqlToQuery(query),
      undefined,
      "all",
    ).all()
  }

  get<T = unknown>(query: SQL): QueryEffectKind<TEffectHKT, T | undefined>
  get<T = unknown>(query: SQL) {
    return this.prepareQuery<PreparedQueryConfig & { get: T | undefined; execute: T | undefined }>(
      this.dialect.sqlToQuery(query),
      undefined,
      "get",
    ).get()
  }

  values<T extends unknown[] = unknown[]>(query: SQL): QueryEffectKind<TEffectHKT, T[]>
  values<T extends unknown[] = unknown[]>(query: SQL) {
    return this.prepareQuery<PreparedQueryConfig & { values: T[]; execute: T[] }>(
      this.dialect.sqlToQuery(query),
      undefined,
      "values",
    ).values()
  }

  abstract transaction<A, E, R>(
    transaction: (tx: SQLiteEffectTransaction<TEffectHKT, TRunResult>) => Effect.Effect<A, E, R>,
    config?: SQLiteTransactionConfig,
  ): Effect.Effect<A, E | SqlError, R>
}

export abstract class SQLiteEffectTransaction<
  out TEffectHKT extends QueryEffectHKTBase,
  out TRunResult,
> extends SQLiteEffectDatabase<TEffectHKT, TRunResult> {
  static override readonly [entityKind]: string = "SQLiteEffectTransaction"

  rollback() {
    return new EffectTransactionRollbackError()
  }
}
