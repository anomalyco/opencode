import { expect, test } from "bun:test"
import { existsSync } from "node:fs"
import { statfs } from "node:fs/promises"
import path from "node:path"
import { Effect, Layer, Logger } from "effect"
import { Database } from "@opencode/core/database/database"
import { FilesystemType } from "@opencode/core/database/journal"
import { Global } from "@opencode/util/global"
import { tmpdir } from "./fixture/tmpdir"

// Supply just the filesystem probe. The driver, pragmas and migrations all run through Database.layer.
const open = (dir: string, detect?: (filename: string) => Promise<number | undefined>) => {
  const layer = Database.layer({ path: "journal.db" }).pipe(
    Layer.provide(Layer.succeed(Global.Service, Global.make({ data: dir }))),
  )
  return detect ? Layer.provide(layer, Layer.succeed(FilesystemType, detect)) : layer
}

const checkJournal = (mode: "wal" | "delete") =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    expect(yield* db.get("PRAGMA journal_mode")).toEqual({ journal_mode: mode })
    expect(yield* db.get("PRAGMA synchronous")).toEqual({ synchronous: mode === "wal" ? 1 : 2 })
    return db
  })

const write = (mode: "wal" | "delete") =>
  Effect.gen(function* () {
    const db = yield* checkJournal(mode)
    yield* db.run("INSERT INTO machine (id, time_created) VALUES ('probe', 0)")
  })

const read = (mode: "wal" | "delete") =>
  Effect.gen(function* () {
    const db = yield* checkJournal(mode)
    expect(yield* db.get("SELECT id FROM machine WHERE id = 'probe'")).toEqual({ id: "probe" })
    expect(yield* db.get("PRAGMA integrity_check")).toEqual({ integrity_check: "ok" })
  })

const shared = [
  { name: "NFS", type: 0x6969 },
  { name: "Lustre", type: 0x0bd00bd0 },
  { name: "GPFS", type: 0x47504653 },
]

// Set TMPDIR to exercise a real mount without touching the user's database.
test("selects the journal on the actual mount and reopens the database", async () => {
  await using tmp = await tmpdir()
  const type = process.platform === "linux" ? (await statfs(tmp.path)).type : undefined
  const mode = shared.some((fs) => fs.type === type) ? "delete" : "wal"
  await Effect.runPromise(write(mode).pipe(Effect.provide(open(tmp.path))))
  await Effect.runPromise(read(mode).pipe(Effect.provide(open(tmp.path))))
})

test.each(shared)("opens a new database without WAL on Linux $name", async ({ type }) => {
  await using tmp = await tmpdir()
  const filename = path.join(tmp.path, "journal.db")
  const files: string[] = []
  const layer = open(tmp.path, async (file) => {
    files.push(file)
    return type
  })
  await Effect.runPromise(
    Effect.gen(function* () {
      const db = yield* checkJournal("delete")
      expect(files).toEqual([filename])
      expect(db.$client).toMatchObject({ config: { disableWAL: true } })
      expect(existsSync(filename + "-wal")).toBe(false)
      expect(existsSync(filename + "-shm")).toBe(false)
    }).pipe(Effect.provide(layer)),
  )
})

test.each(shared)("preserves data when reopening a WAL database on $name", async ({ type }) => {
  await using tmp = await tmpdir()
  await Effect.runPromise(write("wal").pipe(Effect.provide(open(tmp.path, async () => 0xef53))))
  await Effect.runPromise(read("delete").pipe(Effect.provide(open(tmp.path, async () => type))))
})

test.each([
  { name: "XFS", type: 0x58465342 },
  { name: "generic FUSE", type: 0x65735546 },
  { name: "an unknown filesystem", type: 0 },
  { name: "a non-Linux platform", type: undefined },
])("keeps WAL on $name", async ({ type }) => {
  await using tmp = await tmpdir()
  await Effect.runPromise(checkJournal("wal").pipe(Effect.provide(open(tmp.path, async () => type))))
})

test("warns and keeps WAL when filesystem detection fails", async () => {
  await using tmp = await tmpdir()
  const warnings: unknown[] = []
  const logger = Logger.make(({ logLevel, message }) => {
    if (logLevel === "Warn") warnings.push(message)
  })
  const layer = open(tmp.path, () => Promise.reject(new Error("statfs failed")))
  await Effect.runPromise(checkJournal("wal").pipe(Effect.provide(layer), Effect.provide(Logger.layer([logger]))))
  expect(warnings.flat()).toContain("Could not detect database filesystem; retaining WAL")
})
