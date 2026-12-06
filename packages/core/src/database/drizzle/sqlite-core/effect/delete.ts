/* oxlint-disable */
import type { Effect } from "effect"
import { applyEffectWrapper, type QueryEffectHKTBase } from "drizzle-orm/effect-core/query-effect"
import { entityKind } from "drizzle-orm/entity"
import type { RunnableQuery } from "drizzle-orm/runnable-query"
import type { SQLWrapper } from "drizzle-orm/sql/sql"
import {
  SQLiteDeleteBase,
  type SQLiteDeleteConfig,
  type SQLiteDeleteHKTBase,
} from "drizzle-orm/sqlite-core/query-builders/delete"
import type { PreparedQueryConfig } from "drizzle-orm/sqlite-core/session"
import type { SQLiteTable } from "drizzle-orm/sqlite-core/table"
import type { Assume, DrizzleTypeError } from "drizzle-orm/utils"
import type { SQLiteEffectPreparedQuery, SQLiteEffectSession } from "./session.js"

export interface SQLiteEffectDeleteHKT<TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase>
  extends SQLiteDeleteHKTBase {
  _type: SQLiteEffectDeleteBase<
    Assume<this["table"], SQLiteTable>,
    this["runResult"],
    Assume<this["returning"], Record<string, unknown> | undefined>,
    this["dynamic"],
    this["excludedMethods"],
    TEffectHKT
  >
}

export type SQLiteEffectDeleteExecute<T extends AnySQLiteEffectDelete> = T["_"]["returning"] extends undefined
  ? T["_"]["runResult"]
  : T["_"]["returning"][]

export type SQLiteEffectDeletePrepare<
  T extends AnySQLiteEffectDelete,
  TEffectHKT extends QueryEffectHKTBase = T["_"]["effectHKT"],
> = SQLiteEffectPreparedQuery<
  PreparedQueryConfig & {
    run: T["_"]["runResult"]
    all: T["_"]["returning"] extends undefined
      ? DrizzleTypeError<".all() cannot be used without .returning()">
      : T["_"]["returning"][]
    get: T["_"]["returning"] extends undefined
      ? DrizzleTypeError<".get() cannot be used without .returning()">
      : T["_"]["returning"] | undefined
    values: T["_"]["returning"] extends undefined
      ? DrizzleTypeError<".values() cannot be used without .returning()">
      : unknown[][]
    execute: SQLiteEffectDeleteExecute<T>
  },
  TEffectHKT
>

export type SQLiteEffectDelete<
  TTable extends SQLiteTable = SQLiteTable,
  TRunResult = unknown,
  TReturning extends Record<string, unknown> | undefined = undefined,
  TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
> = SQLiteEffectDeleteBase<TTable, TRunResult, TReturning, true, never, TEffectHKT>

export type AnySQLiteEffectDelete = SQLiteEffectDeleteBase<any, any, any, any, any, any>

export interface SQLiteEffectDeleteBase<
  out TTable extends SQLiteTable,
  out TRunResult,
  out TReturning extends Record<string, unknown> | undefined = undefined,
  out TDynamic extends boolean = false,
  _TExcludedMethods extends string = never,
  out TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
> extends SQLiteDeleteBase<
      SQLiteEffectDeleteHKT<TEffectHKT>,
      TTable,
      TRunResult,
      TReturning,
      TDynamic,
      _TExcludedMethods
    >,
    RunnableQuery<TReturning extends undefined ? TRunResult : TReturning[], "sqlite">,
    SQLWrapper,
    Effect.Effect<
      TReturning extends undefined ? TRunResult : TReturning[],
      TEffectHKT["error"],
      TEffectHKT["context"]
    > {
  readonly _: {
    readonly dialect: "sqlite"
    readonly hkt: SQLiteEffectDeleteHKT<TEffectHKT>
    readonly table: TTable
    readonly runResult: TRunResult
    readonly returning: TReturning
    readonly dynamic: TDynamic
    readonly excludedMethods: _TExcludedMethods
    readonly result: TReturning extends undefined ? TRunResult : TReturning[]
    readonly effectHKT: TEffectHKT
  }
}

export class SQLiteEffectDeleteBase<
    out TTable extends SQLiteTable,
    out TRunResult,
    out TReturning extends Record<string, unknown> | undefined = undefined,
    out TDynamic extends boolean = false,
    _TExcludedMethods extends string = never,
    out TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
  >
  extends SQLiteDeleteBase<
    SQLiteEffectDeleteHKT<TEffectHKT>,
    TTable,
    TRunResult,
    TReturning,
    TDynamic,
    _TExcludedMethods
  >
  implements RunnableQuery<TReturning extends undefined ? TRunResult : TReturning[], "sqlite">, SQLWrapper
{
  static override readonly [entityKind]: string = "SQLiteEffectDelete"

  private get effectConfig() {
    return (this as unknown as { config: SQLiteDeleteConfig }).config
  }

  /** @internal */
  _prepare(): SQLiteEffectDeletePrepare<this, TEffectHKT> {
    const session = this.session as unknown as SQLiteEffectSession<TEffectHKT, TRunResult>
    const returning = this.effectConfig.returning
    return session.prepareQuery(
      this.dialect.sqlToQuery(this.getSQL()),
      returning ? this.dialect.mapperGenerators.rows(returning, undefined) : undefined,
      returning ? "all" : "run",
    ) as SQLiteEffectDeletePrepare<this, TEffectHKT>
  }

  prepare(): SQLiteEffectDeletePrepare<this, TEffectHKT> {
    return this._prepare()
  }

  run(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectDeletePrepare<this, TEffectHKT>["run"]> {
    return this._prepare().run(placeholderValues)
  }

  all(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectDeletePrepare<this, TEffectHKT>["all"]> {
    return this._prepare().all(placeholderValues)
  }

  get(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectDeletePrepare<this, TEffectHKT>["get"]> {
    return this._prepare().get(placeholderValues)
  }

  values(
    placeholderValues?: Record<string, unknown>,
  ): ReturnType<SQLiteEffectDeletePrepare<this, TEffectHKT>["values"]> {
    return this._prepare().values(placeholderValues)
  }

  execute(
    placeholderValues?: Record<string, unknown>,
  ): ReturnType<SQLiteEffectDeletePrepare<this, TEffectHKT>["execute"]> {
    return this._prepare().execute(placeholderValues)
  }
}

applyEffectWrapper(SQLiteEffectDeleteBase)
