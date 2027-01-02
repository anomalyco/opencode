import { describe, expect, test } from "bun:test"
import { chmod, stat, writeFile } from "node:fs/promises"
import path from "path"
import { Effect } from "effect"
import { Database } from "@opencode/core/database/database"
import { FilesystemType } from "@opencode/core/database/journal"
import { Global } from "@opencode/util/global"
import { tmpdir } from "./fixture/tmpdir"

// A rollback journal only exists during a write. WAL sidecars may disappear on close.
const checkPermissions = (filename: string) =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    const mode = yield* db.get<{ journal_mode: string }>("PRAGMA journal_mode")
    const suffixes = mode?.journal_mode === "delete" ? ["", "-journal"] : ["", "-wal", "-shm"]
    yield* db.transaction((tx) =>
      Effect.gen(function* () {
        yield* tx.run("INSERT INTO machine (id, time_created) VALUES ('probe', 0)")
        for (const suffix of suffixes) {
          const file = yield* Effect.promise(() => stat(filename + suffix))
          expect(file.mode & 0o777).toBe(0o600)
        }
      }),
    )
  }).pipe(
    Effect.provide(Database.layer({ path: filename })),
    Effect.provideService(Global.Service, Global.make({ data: path.dirname(filename) })),
  )

describe.skipIf(process.platform === "win32")("Database file permissions", () => {
  test("creates the database and sidecars readable only by the owner", async () => {
    await using tmp = await tmpdir()
    await Effect.runPromise(checkPermissions(path.join(tmp.path, "opencode.db")))
  })

  test("tightens an existing database and sidecars", async () => {
    await using tmp = await tmpdir()
    const filename = path.join(tmp.path, "opencode.db")
    await Promise.all(
      ["", "-wal", "-shm"].map(async (suffix) => {
        await writeFile(filename + suffix, "")
        await chmod(filename + suffix, 0o644)
      }),
    )

    await Effect.runPromise(checkPermissions(filename))
  })

  test("restricts the rollback journal on shared storage", async () => {
    await using tmp = await tmpdir()
    const filename = path.join(tmp.path, "opencode.db")
    await writeFile(filename + "-journal", "")
    await chmod(filename + "-journal", 0o644)
    await Effect.runPromise(checkPermissions(filename).pipe(Effect.provideService(FilesystemType, async () => 0x6969)))
  })
})
