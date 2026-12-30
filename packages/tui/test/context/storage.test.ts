import { afterEach, expect, spyOn, test } from "bun:test"
import * as fs from "fs"
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "fs"
import { tmpdir } from "os"
import path from "path"
import { createStorage } from "../../src/context/storage"

afterEach(() => {
  spyOn(fs, "watch").mockRestore()
})

test("createStorage degrades gracefully when fs.watch throws (e.g. ENOSPC)", async () => {
  const dir = mkdtempSync(path.join(tmpdir(), "storage-test-"))
  // fs.watch throws synchronously when inotify_add_watch fails (e.g. the watch
  // limit is exhausted). Simulate that scoped to this test only.
  spyOn(fs, "watch").mockImplementation(() => {
    throw Object.assign(new Error("ENOSPC: no space left on device, watch '/some/dir'"), { code: "ENOSPC" })
  })

  try {
    let result: ReturnType<typeof createStorage> | undefined
    expect(() => {
      result = createStorage(dir, "next")
    }).not.toThrow()

    // storage should still be usable even though the live-reload watcher failed to attach
    const [store, update] = result!.storage.store("kv", { initial: { count: 0 } })
    expect(store.count).toBe(0)
    await update((draft) => {
      draft.count = 1
    })
    expect(store.count).toBe(1)
    expect(() => result!.close()).not.toThrow()
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test("createStorage keeps state in memory when its directory cannot be created", async () => {
  const dir = mkdtempSync(path.join(tmpdir(), "storage-test-"))
  // A file where the channel directory belongs makes mkdir fail on every platform.
  writeFileSync(path.join(dir, "next"), "")

  try {
    const result = createStorage(dir, "next")
    const [store, update] = result.storage.store("kv", { initial: { count: 0 } })
    expect(store.count).toBe(0)
    await update((draft) => {
      draft.count += 1
    })
    await update((draft) => {
      draft.count += 1
    })
    expect(store.count).toBe(2)
    await result.storage.flush()
    result.close()
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test.each([true, false])("a failed update can be ignored by its caller (usable directory: %p)", async (usable) => {
  const dir = mkdtempSync(path.join(tmpdir(), "storage-test-"))
  // A directory where the value belongs makes its write fail on every platform.
  if (usable) mkdirSync(path.join(dir, "next", "tui", "kv.json"), { recursive: true })
  if (!usable) writeFileSync(path.join(dir, "next"), "")
  const unhandled: unknown[] = []
  const listener = (error: unknown) => unhandled.push(error)
  process.on("unhandledRejection", listener)

  try {
    const result = createStorage(dir, "next")
    const [, update] = result.storage.store("kv", { initial: { count: 0 } })
    void update((draft) => {
      if (!usable) throw new Error("mutation failed")
      draft.count += 1
    })
    await expect(result.storage.flush()).rejects.toThrow()
    await Bun.sleep(10)
    expect(unhandled).toEqual([])
    result.close()
  } finally {
    process.off("unhandledRejection", listener)
    rmSync(dir, { recursive: true, force: true })
  }
})
