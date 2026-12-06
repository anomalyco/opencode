/* oxlint-disable */
import type { Effect } from "effect"
import { applyEffectWrapper, type QueryEffectHKTBase } from "drizzle-orm/effect-core/query-effect"
import { entityKind } from "drizzle-orm/entity"
import type { RunnableQuery } from "drizzle-orm/runnable-query"
import type { SQLWrapper } from "drizzle-orm/sql/sql"
import {
  SQLiteInsertBase,
  type SQLiteInsertBuilder,
  type SQLiteInsertConfig,
  type SQLiteInsertHKTBase,
} from "drizzle-orm/sqlite-core/query-builders/insert"
import type { PreparedQueryConfig } from "drizzle-orm/sqlite-core/session"
import type { SQLiteTable } from "drizzle-orm/sqlite-core/table"
import type { Assume, DrizzleTypeError } from "drizzle-orm/utils"
import type { SQLiteEffectPreparedQuery, SQLiteEffectSession } from "./session.js"

export interface SQLiteEffectInsertHKT<TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase>
  extends SQLiteInsertHKTBase {
  _type: SQLiteEffectInsertBase<
    Assume<this["table"], SQLiteTable>,
    this["runResult"],
    this["returning"],
    this["dynamic"],
    this["excludedMethods"],
    TEffectHKT
  >
}

export type SQLiteEffectInsertBuilder<
  TTable extends SQLiteTable,
  TRunResult,
  TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
  TColumnList extends string[] | "all" = "all",
> = SQLiteInsertBuilder<TTable, TRunResult, TColumnList, SQLiteEffectInsertHKT<TEffectHKT>>

export type SQLiteEffectInsertExecute<T extends AnySQLiteEffectInsert> = T["_"]["returning"] extends undefined
  ? T["_"]["runResult"]
  : T["_"]["returning"][]

export type SQLiteEffectInsertPrepare<
  T extends AnySQLiteEffectInsert,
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
    execute: SQLiteEffectInsertExecute<T>
  },
  TEffectHKT
>

export type SQLiteEffectInsert<
  TTable extends SQLiteTable = SQLiteTable,
  TRunResult = unknown,
  TReturning = any,
  TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
> = SQLiteEffectInsertBase<TTable, TRunResult, TReturning, true, never, TEffectHKT>

export type AnySQLiteEffectInsert = SQLiteEffectInsertBase<any, any, any, any, any, any>

export interface SQLiteEffectInsertBase<
  in out TTable extends SQLiteTable,
  out TRunResult,
  out TReturning = undefined,
  out TDynamic extends boolean = false,
  _TExcludedMethods extends string = never,
  out TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
> extends SQLiteInsertBase<
      SQLiteEffectInsertHKT<TEffectHKT>,
      TTable,
      TRunResult,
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
    readonly hkt: SQLiteEffectInsertHKT<TEffectHKT>
    readonly table: TTable
    readonly runResult: TRunResult
    readonly returning: TReturning
    readonly dynamic: TDynamic
    readonly excludedMethods: _TExcludedMethods
    readonly result: TReturning extends undefined ? TRunResult : TReturning[]
    readonly effectHKT: TEffectHKT
  }
}

export class SQLiteEffectInsertBase<
    in out TTable extends SQLiteTable,
    out TRunResult,
    out TReturning = undefined,
    out TDynamic extends boolean = false,
    _TExcludedMethods extends string = never,
    out TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
  >
  extends SQLiteInsertBase<
    SQLiteEffectInsertHKT<TEffectHKT>,
    TTable,
    TRunResult,
    TReturning,
    TDynamic,
    _TExcludedMethods
  >
  implements RunnableQuery<TReturning extends undefined ? TRunResult : TReturning[], "sqlite">, SQLWrapper
{
  static override readonly [entityKind]: string = "SQLiteEffectInsert"

  private get effectConfig() {
    return (this as unknown as { config: SQLiteInsertConfig<TTable> }).config
  }

  /** @internal */
  _prepare(): SQLiteEffectInsertPrepare<this, TEffectHKT> {
    const session = this.session as unknown as SQLiteEffectSession<TEffectHKT, TRunResult>
    const returning = this.effectConfig.returning
    return session.prepareQuery(
      this.dialect.sqlToQuery(this.getSQL()),
      returning ? this.dialect.mapperGenerators.rows(returning, undefined) : undefined,
      returning ? "all" : "run",
    ) as SQLiteEffectInsertPrepare<this, TEffectHKT>
  }

  prepare(): SQLiteEffectInsertPrepare<this, TEffectHKT> {
    return this._prepare()
  }

  run(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectInsertPrepare<this, TEffectHKT>["run"]> {
    return this._prepare().run(placeholderValues)
  }

  all(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectInsertPrepare<this, TEffectHKT>["all"]> {
    return this._prepare().all(placeholderValues)
  }

  get(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectInsertPrepare<this, TEffectHKT>["get"]> {
    return this._prepare().get(placeholderValues)
  }

  values(
    placeholderValues?: Record<string, unknown>,
  ): ReturnType<SQLiteEffectInsertPrepare<this, TEffectHKT>["values"]> {
    return this._prepare().values(placeholderValues)
  }

  execute(
    placeholderValues?: Record<string, unknown>,
  ): ReturnType<SQLiteEffectInsertPrepare<this, TEffectHKT>["execute"]> {
    return this._prepare().execute(placeholderValues)
  }
}

applyEffectWrapper(SQLiteEffectInsertBase)
