import { createHash } from "node:crypto"
import { mkdir, open, rename, rm, stat } from "node:fs/promises"
import path from "node:path"
import { sql } from "drizzle-orm"
import { Effect } from "effect"
import { BlobStore } from "@opencode/schema/blob-store"
import { Global } from "@opencode/util/global"
import type { DatabaseMigration } from "../migration.js"

/**
 * Session media move from the `blob` table, bytes inside SQLite, into the blob store: each image becomes a file
 * under its hash and one `blob_v2` row per session that uses it, linked from `blob_ref_v2`. The old `blob` and
 * `blob_ref` tables stay, because older builds opened on this database still release refs from them; what moved
 * leaves them, and an image that couldn't be written stays there rather than being lost. Files are only ever written,
 * never removed, so a rerun after a failed commit finds everything it needs.
 */
const migration: DatabaseMigration.Imperative = {
  id: "20261204144604_session_media_blobs",
  up(tx) {
    return Effect.gen(function* () {
      const directory = path.join((yield* Global.Service).data, "blobs")
      yield* tx.run(`
        CREATE TABLE \`blob_ref_v2\` (
          \`session_id\` text NOT NULL,
          \`message_id\` text NOT NULL,
          \`blob_id\` text NOT NULL,
          \`seq\` integer NOT NULL,
          CONSTRAINT \`blob_ref_v2_pk\` PRIMARY KEY(\`session_id\`, \`message_id\`, \`blob_id\`),
          CONSTRAINT \`fk_blob_ref_v2_session_id_session_v2_id_fk\` FOREIGN KEY (\`session_id\`) REFERENCES \`session_v2\`(\`id\`) ON DELETE CASCADE,
          CONSTRAINT \`fk_blob_ref_v2_blob_id_blob_v2_id_fk\` FOREIGN KEY (\`blob_id\`) REFERENCES \`blob_v2\`(\`id\`) ON DELETE CASCADE
        );
      `)
      yield* tx.run(`CREATE INDEX \`blob_ref_v2_blob_idx\` ON \`blob_ref_v2\` (\`blob_id\`);`)
      yield* tx.run(`CREATE INDEX \`blob_ref_v2_session_seq_idx\` ON \`blob_ref_v2\` (\`session_id\`,\`seq\`);`)
      yield* tx.run(`CREATE INDEX \`blob_v2_session_hash_idx\` ON \`blob_v2\` (\`session_id\`,\`hash\`);`)
      const hashes = yield* tx.all<{ hash: string }>(
        sql`SELECT DISTINCT r.hash AS hash FROM blob_ref r JOIN blob b ON b.hash = r.hash`,
      )
      // One image at a time, so the upgrade never holds more than one in memory.
      yield* Effect.forEach(
        hashes,
        ({ hash }) =>
          Effect.gen(function* () {
            const blob = yield* tx.get<{
              mime: string
              bytes: number
              width: number | null
              height: number | null
              data: Uint8Array
              time_created: number
            }>(sql`SELECT mime, bytes, width, height, data, time_created FROM blob WHERE hash = ${hash}`)
            if (!blob) return
            const stored = yield* Effect.tryPromise(() => storeFile(directory, hash, blob.data)).pipe(
              Effect.as(true),
              // Without room or a local disk, as on a Durable Object, the image stays in the old tables.
              Effect.catchCause((cause) =>
                Effect.logWarning("kept session media in the old table: it could not be written to the blob store", {
                  hash,
                  cause,
                }).pipe(Effect.as(false)),
              ),
            )
            if (!stored) return
            const sessions = yield* tx.all<{ session_id: string }>(
              sql`SELECT DISTINCT session_id FROM blob_ref WHERE hash = ${hash}`,
            )
            yield* Effect.forEach(
              sessions,
              ({ session_id }) =>
                Effect.gen(function* () {
                  const id = BlobStore.ID.create()
                  yield* tx.run(
                    sql`INSERT INTO blob_v2 (id, session_id, hash, mime, bytes, width, height, time_created, time_updated)
                      VALUES (${id}, ${session_id}, ${hash}, ${blob.mime}, ${blob.bytes}, ${blob.width}, ${blob.height}, ${blob.time_created}, ${blob.time_created})`,
                  )
                  yield* tx.run(
                    sql`INSERT INTO blob_ref_v2 (session_id, message_id, blob_id, seq)
                      SELECT session_id, message_id, ${id}, seq FROM blob_ref WHERE session_id = ${session_id} AND hash = ${hash}`,
                  )
                }),
              { discard: true },
            )
            yield* tx.run(sql`DELETE FROM blob_ref WHERE hash = ${hash}`)
          }),
        { discard: true },
      )
      // What moved, and bytes no ref uses.
      yield* tx.run(`DELETE FROM \`blob\` WHERE \`hash\` NOT IN (SELECT \`hash\` FROM \`blob_ref\`);`)
    })
  },
}

export default migration

/** Writes the bytes under their hash unless a file is already there, whole or not at all. */
async function storeFile(directory: string, hash: string, data: Uint8Array) {
  const target = path.join(directory, hash)
  if (
    await stat(target).then(
      () => true,
      () => false,
    )
  )
    return
  if (createHash("sha256").update(data).digest("hex") !== hash) throw new Error(`bytes don't match their hash ${hash}`)
  await mkdir(directory, { recursive: true })
  const part = `${target}.migration.part`
  // Read-only like every stored file, since a session may hand its path to the agent. A part left by a run that
  // died is read-only too, so it goes first.
  await rm(part, { force: true })
  // Synced before the rename, since the bytes leave the database in the same commit.
  const handle = await open(part, "w", 0o400)
  await handle.writeFile(data)
  await handle.sync()
  await handle.close()
  await rename(part, target)
}
