import { statfs } from "node:fs/promises"
import { Context, Effect } from "effect"

// Linux statfs magic numbers. Generic FUSE mounts may be local.
const shared = new Set([
  0x6969, // NFS, NFSv4
  0x0bd00bd0, // Lustre
  0x47504653, // GPFS
])

export const wal = {
  disableWAL: false,
  mode: "PRAGMA journal_mode = WAL",
  sync: "PRAGMA synchronous = NORMAL",
}

const rollback = {
  disableWAL: true,
  mode: "PRAGMA journal_mode = DELETE",
  sync: "PRAGMA synchronous = FULL",
}

export const FilesystemType = Context.Reference("@opencode/Database/FilesystemType", {
  defaultValue: () => async (filename: string) =>
    process.platform === "linux" ? (await statfs(filename)).type : undefined,
})

export const fileJournal = Effect.fnUntraced(function* (filename: string) {
  const detect = yield* FilesystemType
  const type = yield* Effect.tryPromise(() => detect(filename)).pipe(
    Effect.catch((cause) =>
      Effect.logWarning("Could not detect database filesystem; retaining WAL", { cause }).pipe(Effect.as(undefined)),
    ),
  )
  return type !== undefined && shared.has(type) ? rollback : wal
})
