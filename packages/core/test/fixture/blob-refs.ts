import { asc, eq } from "drizzle-orm"
import { Effect } from "effect"
import { BlobV2Table } from "@opencode/core/blob-store/sql"
import { Database } from "@opencode/core/database/database"
import { BlobRefTable } from "@opencode/core/session/sql"

/** Each session media ref with its blob row's hash, oldest first. */
export const refRows = Effect.gen(function* () {
  const db = (yield* Database.Service).db
  return yield* db
    .select({
      session: BlobRefTable.session_id,
      message: BlobRefTable.message_id,
      hash: BlobV2Table.hash,
      seq: BlobRefTable.seq,
    })
    .from(BlobRefTable)
    .innerJoin(BlobV2Table, eq(BlobV2Table.id, BlobRefTable.blob_id))
    .orderBy(asc(BlobRefTable.seq))
    .all()
    .pipe(Effect.orDie)
})
