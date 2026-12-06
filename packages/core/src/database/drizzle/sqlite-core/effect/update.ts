/* oxlint-disable */
import type { Effect } from "effect"
import { applyEffectWrapper, type QueryEffectHKTBase } from "drizzle-orm/effect-core/query-effect"
import { entityKind } from "drizzle-orm/entity"
import type { RunnableQuery } from "drizzle-orm/runnable-query"
import type { SQL, SQLWrapper } from "drizzle-orm/sql/sql"
import {
  SQLiteUpdateBase,
  type SQLiteUpdateBuilder,
  type SQLiteUpdateConfig,
  type SQLiteUpdateHKTBase,
} from "drizzle-orm/sqlite-core/query-builders/update"
import type { PreparedQueryConfig } from "drizzle-orm/sqlite-core/session"
import type { SQLiteTable } from "drizzle-orm/sqlite-core/table"
import type { SQLiteViewBase } from "drizzle-orm/sqlite-core/view-base"
import type { Subquery } from "drizzle-orm/subquery"
import type { Assume, DrizzleTypeError } from "drizzle-orm/utils"
import type { SQLiteEffectPreparedQuery, SQLiteEffectSession } from "./session.js"

export interface SQLiteEffectUpdateHKT<TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase>
  extends SQLiteUpdateHKTBase {
  _type: SQLiteEffectUpdateBase<
    Assume<this["table"], SQLiteTable>,
    this["runResult"],
    Assume<this["from"], SQLiteTable | Subquery | SQLiteViewBase | SQL | undefined>,
    this["returning"],
    this["dynamic"],
    this["excludedMethods"],
    TEffectHKT
  >
}

export type SQLiteEffectUpdateBuilder<
  TTable extends SQLiteTable,
  TRunResult,
  TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
> = SQLiteUpdateBuilder<TTable, TRunResult, SQLiteEffectUpdateHKT<TEffectHKT>>

export type SQLiteEffectUpdateExecute<T extends AnySQLiteEffectUpdate> = T["_"]["returning"] extends undefined
  ? T["_"]["runResult"]
  : T["_"]["returning"][]

export type SQLiteEffectUpdatePrepare<
  T extends AnySQLiteEffectUpdate,
  TEffectHKT extends QueryEffectHKTBase = T["_"]["effectHKT"],
> = SQLiteEffectPreparedQuery<
  PreparedQueryConfig & {
    run: T["_"]["runResult"]
    all: T["_"]["returning"] extends undefined
      ? DrizzleTypeError<".all() cannot be used without .returning()">
      : T["_"]["returning"][]
    get: T["_"]["returning"] extends undefined
      ? DrizzleTypeError<".get() cannot be used without .returning()">
      : T["_"]["returning"]
    values: T["_"]["returning"] extends undefined
      ? DrizzleTypeError<".values() cannot be used without .returning()">
      : unknown[][]
    execute: SQLiteEffectUpdateExecute<T>
  },
  TEffectHKT
>

export type SQLiteEffectUpdate<
  TTable extends SQLiteTable = SQLiteTable,
  TRunResult = unknown,
  TFrom extends SQLiteTable | Subquery | SQLiteViewBase | SQL | undefined = undefined,
  TReturning extends Record<string, unknown> | undefined = Record<string, unknown> | undefined,
  TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
> = SQLiteEffectUpdateBase<TTable, TRunResult, TFrom, TReturning, true, never, TEffectHKT>

export type AnySQLiteEffectUpdate = SQLiteEffectUpdateBase<any, any, any, any, any, any, any>

export interface SQLiteEffectUpdateBase<
  out TTable extends SQLiteTable = SQLiteTable,
  out TRunResult = unknown,
  out TFrom extends SQLiteTable | Subquery | SQLiteViewBase | SQL | undefined = undefined,
  out TReturning = undefined,
  out TDynamic extends boolean = false,
  _TExcludedMethods extends string = never,
  out TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
> extends SQLiteUpdateBase<
      SQLiteEffectUpdateHKT<TEffectHKT>,
      TTable,
      TRunResult,
      TFrom,
      TReturning,
      TDynamic,
      _TExcludedMethods
    >,
    SQLWrapper,
    RunnableQuery<TReturning extends undefined ? TRunResult : TReturning[], "sqlite">,
    Effect.Effect<
      TReturning extends undefined ? TRunResult : TReturning[],
      TEffectHKT["error"],
      TEffectHKT["context"]
    > {
  readonly _: {
    readonly dialect: "sqlite"
    readonly hkt: SQLiteEffectUpdateHKT<TEffectHKT>
    readonly table: TTable
    readonly runResult: TRunResult
    readonly from: TFrom
    readonly returning: TReturning
    readonly dynamic: TDynamic
    readonly excludedMethods: _TExcludedMethods
    readonly result: TReturning extends undefined ? TRunResult : TReturning[]
    readonly effectHKT: TEffectHKT
  }
}

export class SQLiteEffectUpdateBase<
    out TTable extends SQLiteTable = SQLiteTable,
    out TRunResult = unknown,
    out TFrom extends SQLiteTable | Subquery | SQLiteViewBase | SQL | undefined = undefined,
    out TReturning = undefined,
    out TDynamic extends boolean = false,
    _TExcludedMethods extends string = never,
    out TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
  >
  extends SQLiteUpdateBase<
    SQLiteEffectUpdateHKT<TEffectHKT>,
    TTable,
    TRunResult,
    TFrom,
    TReturning,
    TDynamic,
    _TExcludedMethods
  >
  implements RunnableQuery<TReturning extends undefined ? TRunResult : TReturning[], "sqlite">, SQLWrapper
{
  static override readonly [entityKind]: string = "SQLiteEffectUpdate"

  private get effectConfig() {
    return (this as unknown as { config: SQLiteUpdateConfig }).config
  }

  /** @internal */
  _prepare(): SQLiteEffectUpdatePrepare<this, TEffectHKT> {
    const session = this.session as unknown as SQLiteEffectSession<TEffectHKT, TRunResult>
    const returning = this.effectConfig.returning
    return session.prepareQuery(
      this.dialect.sqlToQuery(this.getSQL()),
      returning ? this.dialect.mapperGenerators.rows(returning, undefined) : undefined,
      returning ? "all" : "run",
    ) as SQLiteEffectUpdatePrepare<this, TEffectHKT>
  }

  prepare(): SQLiteEffectUpdatePrepare<this, TEffectHKT> {
    return this._prepare()
  }

  run(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectUpdatePrepare<this, TEffectHKT>["run"]> {
    return this._prepare().run(placeholderValues)
  }

  all(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectUpdatePrepare<this, TEffectHKT>["all"]> {
    return this._prepare().all(placeholderValues)
  }

  get(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectUpdatePrepare<this, TEffectHKT>["get"]> {
    return this._prepare().get(placeholderValues)
  }

  values(
    placeholderValues?: Record<string, unknown>,
  ): ReturnType<SQLiteEffectUpdatePrepare<this, TEffectHKT>["values"]> {
    return this._prepare().values(placeholderValues)
  }

  execute(
    placeholderValues?: Record<string, unknown>,
  ): ReturnType<SQLiteEffectUpdatePrepare<this, TEffectHKT>["execute"]> {
    return this._prepare().execute(placeholderValues)
  }
}

applyEffectWrapper(SQLiteEffectUpdateBase)
