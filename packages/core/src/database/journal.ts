import { statfs } from "node:fs/promises"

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

export function journalMode(type: number) {
  return shared.has(type) ? rollback : wal
}

export async function fileJournal(filename: string) {
  if (process.platform !== "linux") return wal
  return journalMode((await statfs(filename)).type)
}
