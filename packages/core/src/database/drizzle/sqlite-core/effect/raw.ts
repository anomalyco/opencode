/* oxlint-disable */
import { applyEffectWrapper, type QueryEffectHKTBase, type QueryEffectKind } from "drizzle-orm/effect-core/query-effect"
import { entityKind } from "drizzle-orm/entity"
import type { RunnableQuery } from "drizzle-orm/runnable-query"
import type { Query, SQL, SQLWrapper } from "drizzle-orm/sql/sql"
import { SQLiteRaw } from "drizzle-orm/sqlite-core/query-builders/raw"
import type { PreparedQueryConfig, SQLitePreparedQuery } from "drizzle-orm/sqlite-core/session"
import type { SQLiteEffectPreparedQuery } from "./session.js"

export interface SQLiteEffectRaw<TResult, TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase>
  extends SQLiteRaw<TResult>,
    QueryEffectKind<TEffectHKT, TResult>,
    RunnableQuery<TResult, "sqlite">,
    SQLWrapper {}

export class SQLiteEffectRaw<TResult, TEffectHKT extends QueryEffectHKTBase = QueryEffectHKTBase>
  extends SQLiteRaw<TResult>
  implements RunnableQuery<TResult, "sqlite">, SQLWrapper
{
  static override readonly [entityKind]: string = "SQLiteEffectRaw"

  constructor(
    prepared: SQLiteEffectPreparedQuery<PreparedQueryConfig & { execute: TResult }, TEffectHKT>,
    sql: SQL,
    query: Query,
  ) {
    super(prepared as unknown as SQLitePreparedQuery, sql, query)
  }

  execute(placeholderValues?: Record<string, unknown>): QueryEffectKind<TEffectHKT, TResult> {
    return (
      this.prepared as unknown as SQLiteEffectPreparedQuery<PreparedQueryConfig & { execute: TResult }, TEffectHKT>
    ).execute(placeholderValues)
  }
}

applyEffectWrapper(SQLiteEffectRaw)
