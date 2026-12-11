import { unlink } from "node:fs/promises"
import path from "node:path"
import { sql } from "drizzle-orm"
import { Effect } from "effect"
import { Global } from "@opencode/util/global"
import type { DatabaseMigration } from "../migration.js"

/** Removes the files `20261202041631_blob_hash` linked to their hash, once that has committed. Safe to rerun. */
const migration: DatabaseMigration.Imperative = {
  id: "20261202051500_blob_hash_cleanup",
  up(tx) {
    return Effect.gen(function* () {
      const directory = path.join((yield* Global.Service).data, "blobs")
      const rows = yield* tx.all<{ id: string }>(sql`SELECT id FROM blob_v2`)
      yield* Effect.forEach(
        rows,
        (row) =>
          Effect.promise(() =>
            unlink(path.join(directory, row.id)).catch((error: NodeJS.ErrnoException) => {
              if (error.code !== "ENOENT") throw error
            }),
          ),
        { discard: true },
      )
    })
  },
}

export default migration
