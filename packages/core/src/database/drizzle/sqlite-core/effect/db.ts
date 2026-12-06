/* oxlint-disable */
import type { Effect } from "effect"
import type { SqlError } from "effect/sql/SqlError"
import type { QueryEffectHKTBase } from "drizzle-orm/effect-core/query-effect"
import { entityKind } from "drizzle-orm/entity"
import { sql, type SQLWrapper } from "drizzle-orm/sql/sql"
import type { SQLiteDialect } from "drizzle-orm/sqlite-core/dialect"
import { SQLiteInsertBuilder } from "drizzle-orm/sqlite-core/query-builders/insert"
import type { SelectedFields } from "drizzle-orm/sqlite-core/query-builders/select.types"
import { SQLiteUpdateBuilder } from "drizzle-orm/sqlite-core/query-builders/update"
import type {
  PreparedQueryConfig,
  SQLiteExecuteMethod,
  SQLiteSession,
  SQLiteTransactionConfig,
} from "drizzle-orm/sqlite-core/session"
import type { SQLiteTable } from "drizzle-orm/sqlite-core/table"
import { SQLiteEffectDeleteBase } from "./delete.js"
import { SQLiteEffectInsertBase, type SQLiteEffectInsertBuilder } from "./insert.js"
import { SQLiteEffectRaw } from "./raw.js"
import { SQLiteEffectSelectBuilder } from "./select.js"
import type { SQLiteEffectSession, SQLiteEffectTransaction } from "./session.js"
import { SQLiteEffectUpdateBase, type SQLiteEffectUpdateBuilder } from "./update.js"

export class SQLiteEffectDatabase<TEffectHKT extends QueryEffectHKTBase, TRunResult> {
  static readonly [entityKind]: string = "SQLiteEffectDatabase"

  declare readonly _: {
    readonly session: SQLiteEffectSession<TEffectHKT, TRunResult>
  }

  constructor(
    /** @internal */
    readonly dialect: SQLiteDialect,
    /** @internal */
    readonly session: SQLiteEffectSession<TEffectHKT, TRunResult>,
  ) {
    this._ = {
      session,
    }
  }

  select(): SQLiteEffectSelectBuilder<undefined, TRunResult, TEffectHKT>
  select<TSelection extends SelectedFields>(
    fields: TSelection,
  ): SQLiteEffectSelectBuilder<TSelection, TRunResult, TEffectHKT>
  select(fields?: SelectedFields): SQLiteEffectSelectBuilder<SelectedFields | undefined, TRunResult, TEffectHKT> {
    return new SQLiteEffectSelectBuilder({ fields: fields ?? undefined, session: this.session, dialect: this.dialect })
  }

  selectDistinct(): SQLiteEffectSelectBuilder<undefined, TRunResult, TEffectHKT>
  selectDistinct<TSelection extends SelectedFields>(
    fields: TSelection,
  ): SQLiteEffectSelectBuilder<TSelection, TRunResult, TEffectHKT>
  selectDistinct(
    fields?: SelectedFields,
  ): SQLiteEffectSelectBuilder<SelectedFields | undefined, TRunResult, TEffectHKT> {
    return new SQLiteEffectSelectBuilder({
      fields: fields ?? undefined,
      session: this.session,
      dialect: this.dialect,
      distinct: true,
    })
  }

  update<TTable extends SQLiteTable>(table: TTable): SQLiteEffectUpdateBuilder<TTable, TRunResult, TEffectHKT> {
    return new SQLiteUpdateBuilder(
      table,
      this.session as unknown as SQLiteSession<TRunResult>,
      this.dialect,
      undefined,
      SQLiteEffectUpdateBase,
    )
  }

  insert<TTable extends SQLiteTable>(into: TTable): SQLiteEffectInsertBuilder<TTable, TRunResult, TEffectHKT> {
    return new SQLiteInsertBuilder(
      into,
      this.session as unknown as SQLiteSession<TRunResult>,
      this.dialect,
      undefined,
      undefined,
      SQLiteEffectInsertBase,
    )
  }

  delete<TTable extends SQLiteTable>(
    from: TTable,
  ): SQLiteEffectDeleteBase<TTable, TRunResult, undefined, false, never, TEffectHKT> {
    return new SQLiteEffectDeleteBase(from, this.session as unknown as SQLiteSession<TRunResult>, this.dialect)
  }

  private raw<TResult>(query: SQLWrapper | string, action: SQLiteExecuteMethod): SQLiteEffectRaw<TResult, TEffectHKT> {
    const sequel = typeof query === "string" ? sql.raw(query) : query.getSQL()
    const built = this.dialect.sqlToQuery(sequel)
    return new SQLiteEffectRaw(
      this.session.prepareQuery<PreparedQueryConfig & { execute: TResult }>(built, undefined, action),
      sequel,
      built,
    )
  }

  run(query: SQLWrapper | string): SQLiteEffectRaw<TRunResult, TEffectHKT> {
    return this.raw(query, "run")
  }

  all<T = unknown>(query: SQLWrapper | string): SQLiteEffectRaw<T[], TEffectHKT> {
    return this.raw(query, "all")
  }

  get<T = unknown>(query: SQLWrapper | string): SQLiteEffectRaw<T | undefined, TEffectHKT> {
    return this.raw(query, "get")
  }

  values<T extends unknown[] = unknown[]>(query: SQLWrapper | string): SQLiteEffectRaw<T[], TEffectHKT> {
    return this.raw(query, "values")
  }

  transaction: <A, E, R>(
    transaction: (tx: SQLiteEffectTransaction<TEffectHKT, TRunResult>) => Effect.Effect<A, E, R>,
    config?: SQLiteTransactionConfig,
  ) => Effect.Effect<A, E | SqlError, R> = (tx, config) => this.session.transaction(tx, config)
}
