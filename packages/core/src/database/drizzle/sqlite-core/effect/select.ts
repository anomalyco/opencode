/* oxlint-disable */
import type { Effect } from "effect"
import { Column, getColumnTable } from "drizzle-orm/column"
import { applyEffectWrapper, type QueryEffectHKTBase } from "drizzle-orm/effect-core/query-effect"
import { entityKind, is } from "drizzle-orm/entity"
import type {
  BuildSubquerySelection,
  GetSelectTableName,
  GetSelectTableSelection,
  JoinNullability,
  SelectMode,
  SelectResult,
} from "drizzle-orm/query-builders/select.types"
import { SQL } from "drizzle-orm/sql/sql"
import type { ColumnsSelection, SQLWrapper } from "drizzle-orm/sql/sql"
import type { SQLiteDialect } from "drizzle-orm/sqlite-core/dialect"
import { SQLiteSelectBase } from "drizzle-orm/sqlite-core/query-builders/select"
import type {
  CreateSQLiteSelectFromBuilderMode,
  SelectedFields,
  SelectedFieldsOrdered,
  SQLiteSelectConfig,
  SQLiteSelectHKTBase,
} from "drizzle-orm/sqlite-core/query-builders/select.types"
import type { SQLiteTable } from "drizzle-orm/sqlite-core/table"
import { SQLiteViewBase } from "drizzle-orm/sqlite-core/view-base"
import { Subquery } from "drizzle-orm/subquery"
import { getTableName } from "drizzle-orm/table"
import { type Assume, getTableColumns, getViewSelectedFields } from "drizzle-orm/utils"
import type { SQLiteEffectPreparedQuery, SQLiteEffectSession } from "./session.js"

function resolveNullableObjectPaths(
  columns: SelectedFieldsOrdered,
  joinsNotNullableMap: Record<string, boolean> | undefined,
): string[] | undefined {
  if (!joinsNotNullableMap) return undefined
  const tableOf = new Map<string, string | false>()
  const seen = new Set<string>()
  const order: string[] = []
  for (const column of columns) {
    if (column.path.length < 2) continue
    const key = column.path[0]
    if (!key) continue
    if (!seen.has(key)) {
      seen.add(key)
      order.push(key)
    }
    if (!is(column.field, Column)) continue
    const tableName = getTableName(getColumnTable(column.field))
    const current = tableOf.get(key)
    if (current === undefined) {
      tableOf.set(key, tableName)
      continue
    }
    if (current !== false && current !== tableName) {
      tableOf.set(key, false)
    }
  }
  return order.filter((key) => {
    const table = tableOf.get(key)
    return typeof table === "string" && !joinsNotNullableMap[table]
  })
}

export type SQLiteEffectSelectPrepare<
  T extends AnySQLiteEffectSelect,
  TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
> = SQLiteEffectPreparedQuery<
  {
    type: "async"
    run: T["_"]["runResult"]
    all: T["_"]["result"]
    get: T["_"]["result"][number] | undefined
    values: unknown[][]
    execute: T["_"]["result"]
  },
  TEffectHKT
>

// Explicit variance prevents comparisons from recursively scanning Drizzle's conditional select types.
export class SQLiteEffectSelectBuilder<
  out TSelection extends SelectedFields | undefined,
  out TRunResult,
  out TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
  out TBuilderMode extends "db" | "qb" = "db",
> {
  static readonly [entityKind]: string = "SQLiteEffectSelectBuilder"

  private fields: TSelection
  private session: SQLiteEffectSession<TEffectHKT, TRunResult> | undefined
  private dialect: SQLiteDialect
  private distinct: boolean | undefined

  constructor(config: {
    fields: TSelection
    session: SQLiteEffectSession<TEffectHKT, TRunResult> | undefined
    dialect: SQLiteDialect
    distinct?: boolean
  }) {
    this.fields = config.fields
    this.session = config.session
    this.dialect = config.dialect
    this.distinct = config.distinct
  }

  from<TFrom extends SQLiteTable | Subquery | SQLiteViewBase | SQL>(
    source: TFrom,
  ): TBuilderMode extends "db"
    ? SQLiteEffectSelectBase<
        GetSelectTableName<TFrom>,
        TRunResult,
        TSelection extends undefined ? GetSelectTableSelection<TFrom> : TSelection,
        TSelection extends undefined ? "single" : "partial",
        GetSelectTableName<TFrom> extends string ? Record<GetSelectTableName<TFrom>, "not-null"> : {},
        false,
        never,
        SelectResult<
          TSelection extends undefined ? GetSelectTableSelection<TFrom> : TSelection,
          TSelection extends undefined ? "single" : "partial",
          GetSelectTableName<TFrom> extends string ? Record<GetSelectTableName<TFrom>, "not-null"> : {}
        >[],
        BuildSubquerySelection<
          TSelection extends undefined ? GetSelectTableSelection<TFrom> : TSelection,
          GetSelectTableName<TFrom> extends string ? Record<GetSelectTableName<TFrom>, "not-null"> : {}
        >,
        TEffectHKT
      >
    : CreateSQLiteSelectFromBuilderMode<
        TBuilderMode,
        SQLiteEffectSelectHKT<TEffectHKT>,
        GetSelectTableName<TFrom>,
        TRunResult,
        TSelection extends undefined ? GetSelectTableSelection<TFrom> : TSelection,
        TSelection extends undefined ? "single" : "partial"
      > {
    const isPartialSelect = !!this.fields

    const fields: SelectedFields = this.fields
      ? this.fields
      : is(source, Subquery)
        ? Object.fromEntries(
            Object.keys(source._.selectedFields).map((key) => [
              key,
              source[key as unknown as keyof typeof source] as unknown as SelectedFields[string],
            ]),
          )
        : is(source, SQLiteViewBase)
          ? (getViewSelectedFields(source) as SelectedFields)
          : is(source, SQL)
            ? {}
            : getTableColumns<SQLiteTable>(source)

    return new SQLiteEffectSelectBase({
      table: source,
      fields,
      isPartialSelect,
      session: this.session as any,
      dialect: this.dialect,
      withList: undefined,
      distinct: this.distinct,
    }) as any
  }
}

export interface SQLiteEffectSelectHKT<TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase>
  extends SQLiteSelectHKTBase {
  _type: SQLiteEffectSelectBase<
    this["tableName"],
    this["runResult"],
    Assume<this["selection"], ColumnsSelection>,
    this["selectMode"],
    Assume<this["nullabilityMap"], Record<string, JoinNullability>>,
    this["dynamic"],
    this["excludedMethods"],
    Assume<this["result"], any[]>,
    Assume<this["selectedFields"], ColumnsSelection>,
    TEffectHKT
  >
}

export interface SQLiteEffectSelectBase<
  out TTableName extends string | undefined,
  out TRunResult,
  out TSelection extends ColumnsSelection,
  out TSelectMode extends SelectMode = "single",
  out TNullabilityMap extends Record<string, JoinNullability> = TTableName extends string
    ? Record<TTableName, "not-null">
    : {},
  out TDynamic extends boolean = false,
  TExcludedMethods extends string = never,
  out TResult extends any[] = SelectResult<TSelection, TSelectMode, TNullabilityMap>[],
  out TSelectedFields extends ColumnsSelection = BuildSubquerySelection<TSelection, TNullabilityMap>,
  out TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
> extends SQLiteSelectBase<
      SQLiteEffectSelectHKT<TEffectHKT>,
      TTableName,
      TRunResult,
      TSelection,
      TSelectMode,
      TNullabilityMap,
      TDynamic,
      TExcludedMethods,
      TResult,
      TSelectedFields
    >,
    Effect.Effect<TResult, TEffectHKT["error"], TEffectHKT["context"]> {}

export class SQLiteEffectSelectBase<
    out TTableName extends string | undefined,
    out TRunResult,
    out TSelection extends ColumnsSelection,
    out TSelectMode extends SelectMode = "single",
    out TNullabilityMap extends Record<string, JoinNullability> = TTableName extends string
      ? Record<TTableName, "not-null">
      : {},
    out TDynamic extends boolean = false,
    TExcludedMethods extends string = never,
    out TResult extends any[] = SelectResult<TSelection, TSelectMode, TNullabilityMap>[],
    out TSelectedFields extends ColumnsSelection = BuildSubquerySelection<TSelection, TNullabilityMap>,
    out TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase,
  >
  extends SQLiteSelectBase<
    SQLiteEffectSelectHKT<TEffectHKT>,
    TTableName,
    TRunResult,
    TSelection,
    TSelectMode,
    TNullabilityMap,
    TDynamic,
    TExcludedMethods,
    TResult,
    TSelectedFields
  >
  implements SQLWrapper
{
  static override readonly [entityKind]: string = "SQLiteEffectSelect"

  private get effectConfig() {
    return (this as unknown as { config: SQLiteSelectConfig }).config
  }

  /** @internal */
  _prepare(): SQLiteEffectSelectPrepare<this, TEffectHKT> {
    if (!this.session) {
      throw new Error("Cannot execute a query on a query builder. Please use a database instance instead.")
    }
    const session = this.session as unknown as SQLiteEffectSession<TEffectHKT, TRunResult>
    // Call getSQL() before reading fieldsFlat — SQLiteSelectBase.getSQL() populates it.
    const query = this.dialect.sqlToQuery(this.getSQL())
    const fieldsList = this.effectConfig.fieldsFlat!
    const mapper = this.dialect.mapperGenerators.rows(
      fieldsList,
      resolveNullableObjectPaths(fieldsList, this.joinsNotNullableMap),
    )
    return session.prepareQuery(query, mapper, "all") as ReturnType<this["prepare"]>
  }

  prepare(): SQLiteEffectSelectPrepare<this, TEffectHKT> {
    return this._prepare()
  }

  run(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectSelectPrepare<this, TEffectHKT>["run"]> {
    return this._prepare().run(placeholderValues)
  }

  all(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectSelectPrepare<this, TEffectHKT>["all"]> {
    return this._prepare().all(placeholderValues)
  }

  get(placeholderValues?: Record<string, unknown>): ReturnType<SQLiteEffectSelectPrepare<this, TEffectHKT>["get"]> {
    return this._prepare().get(placeholderValues)
  }

  values(
    placeholderValues?: Record<string, unknown>,
  ): ReturnType<SQLiteEffectSelectPrepare<this, TEffectHKT>["values"]> {
    return this._prepare().values(placeholderValues)
  }

  execute(
    placeholderValues?: Record<string, unknown>,
  ): ReturnType<SQLiteEffectSelectPrepare<this, TEffectHKT>["execute"]> {
    return this._prepare().execute(placeholderValues)
  }
}

applyEffectWrapper(SQLiteEffectSelectBase)

export type AnySQLiteEffectSelect = SQLiteEffectSelectBase<any, any, any, any, any, any, any, any, any, any>
