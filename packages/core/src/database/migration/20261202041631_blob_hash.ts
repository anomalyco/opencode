import { createHash } from "node:crypto"
import { createReadStream } from "node:fs"
import { copyFile, link, rename } from "node:fs/promises"
import path from "node:path"
import { sql } from "drizzle-orm"
import { Context, Effect } from "effect"
import { Global } from "@opencode/util/global"
import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Imperative = {
  id: "20261202041631_blob_hash",
  up(tx) {
    return Effect.gen(function* () {
      const directory = path.join((yield* Global.Service).data, "blobs")
      const hash = yield* HashFile
      yield* tx.run(`
        CREATE TABLE \`__new_blob_v2\` (
          \`id\` text PRIMARY KEY,
          \`session_id\` text,
          \`hash\` text NOT NULL,
          \`mime\` text NOT NULL,
          \`bytes\` integer NOT NULL,
          \`name\` text,
          \`width\` integer,
          \`height\` integer,
          \`duration_ms\` integer,
          \`metadata\` text,
          \`time_created\` integer NOT NULL,
          \`time_updated\` integer NOT NULL
        );
      `)
      const rows = yield* tx.all<{ id: string }>(sql`SELECT id FROM blob_v2`)
      const hashed = yield* Effect.forEach(rows, (row) =>
        Effect.tryPromise({
          try: () => hash(path.join(directory, row.id)),
          catch: (error) => error as NodeJS.ErrnoException,
        }).pipe(
          Effect.map((hash) => [{ id: row.id, hash }]),
          // A lock or a full file table clears up on its own, so those fail the migration, which rolls back and runs again
          // next start. Retrying can't fix any other error (a missing or permanently unreadable file), so that row isn't
          // carried over rather than keeping the server from starting.
          Effect.catchIf(
            (error) => !transient.has(error.code ?? ""),
            (error) =>
              Effect.logWarning("dropped a blob whose file could not be read", { id: row.id, error }).pipe(
                Effect.as([]),
              ),
          ),
        ),
      ).pipe(Effect.map((all) => all.flat()))
      yield* Effect.forEach(
        hashed,
        (row) =>
          tx.run(sql`INSERT INTO __new_blob_v2 (id, session_id, hash, mime, bytes, name, width, height, duration_ms, metadata, time_created, time_updated)
            SELECT id, session_id, ${row.hash}, mime, bytes, name, width, height, duration_ms, metadata, time_created, time_updated
            FROM blob_v2 WHERE id = ${row.id}`),
        { discard: true },
      )
      yield* tx.run(`DROP TABLE \`blob_v2\`;`)
      yield* tx.run(`ALTER TABLE \`__new_blob_v2\` RENAME TO \`blob_v2\`;`)
      yield* tx.run(`CREATE INDEX \`blob_v2_hash_idx\` ON \`blob_v2\` (\`hash\`);`)
      yield* tx.run(
        `CREATE INDEX \`blob_v2_session_idx\` ON \`blob_v2\` (\`session_id\`,\`time_created\`) WHERE "blob_v2"."session_id" is not null;`,
      )
      // Linked, not moved, so a rerun after a failed commit still finds every old file; the next migration removes them.
      // Rows with the same bytes end on one file.
      yield* Effect.forEach(
        hashed,
        (row) => Effect.promise(() => linkOnce(path.join(directory, row.id), path.join(directory, row.hash))),
        { discard: true },
      )
    })
  },
}

export default migration

const transient = new Set(["EBUSY", "EAGAIN", "EMFILE", "ENFILE"])

/** How the upgrade hashes a blob's file. A test swaps it to fail a read the way a file another process holds does. */
export const HashFile = Context.Reference<(file: string) => Promise<string>>(
  "@opencode/Database/Migration/BlobHash/HashFile",
  { defaultValue: () => hashFile },
)

async function hashFile(file: string) {
  const hash = createHash("sha256")
  for await (const chunk of createReadStream(file)) hash.update(chunk)
  return hash.digest("hex")
}

/** A file system without hard links gets a copy instead, renamed into place so the hash file only appears whole. */
async function linkOnce(from: string, to: string) {
  await link(from, to).catch(async (error: NodeJS.ErrnoException) => {
    if (error.code === "EEXIST") return
    const part = `${to}.${path.basename(from)}.part`
    await copyFile(from, part)
    await rename(part, to)
  })
}
