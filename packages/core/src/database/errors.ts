export * as DatabaseErrors from "./errors.js"

import type { EffectDrizzleQueryError } from "drizzle-orm/effect-core/errors"
import { Cause } from "effect"
import { isSqlError } from "effect/sql/SqlError"

/**
 * Whether a query failed on a unique index. Durable Object SQLite throws a plain Error without SQLite codes, so its
 * unique violation is only in the message.
 */
export const isUniqueViolation = (error: EffectDrizzleQueryError) => {
  const sql = Cause.isCause(error.cause) ? Cause.squash(error.cause) : error.cause
  if (!isSqlError(sql)) return false
  return (
    sql.reason._tag === "UniqueViolation" ||
    (sql.reason.cause instanceof Error &&
      (sql.reason.cause.message.includes("SQLITE_CONSTRAINT_UNIQUE") ||
        sql.reason.cause.message.includes("UNIQUE constraint failed")))
  )
}
