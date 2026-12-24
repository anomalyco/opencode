import { expect, test } from "bun:test"
import { mkdtempSync, readdirSync, rmSync } from "fs"
import { tmpdir } from "os"
import path from "path"
import { createStorage } from "../src/context/storage"
import { createPluginContext, type Registry, type usePluginHost } from "../src/plugin/api"

type Host = ReturnType<typeof usePluginHost>
type Storage = ReturnType<typeof createStorage>["storage"]

const registry: Registry = { has: () => false, set() {}, remove() {}, active: () => true }

function contextFor(storage: Storage, id: string) {
  const host = {
    storage,
    app: {},
    client: {},
    keymap: {},
    shortcuts: {},
    keymapState: {},
    sessionTabs: {},
    toast: { show() {} },
    route: { data: { type: "home" }, navigate() {} },
    data: { session: { root: () => undefined, get: () => undefined } },
  } as unknown as Host
  return createPluginContext({ host, id, options: undefined, owned: [], registry })
}

function setup() {
  const root = mkdtempSync(path.join(tmpdir(), "plugin-storage-"))
  const created = createStorage(root, "test")
  let closed = false
  const closeStorage = () => {
    if (closed) return
    closed = true
    created.close()
  }
  return {
    root,
    directory: path.join(root, "test", "tui"),
    context: (id: string) => contextFor(created.storage, id),
    closeStorage,
    close() {
      closeStorage()
      rmSync(root, { recursive: true, force: true })
    },
  }
}

test("scoped plugin ids can use durable and memory storage", async () => {
  const harness = setup()
  try {
    const context = harness.context("@acme/tools.tui")
    const [stored, update] = context.storage.store("state", { initial: { count: 0 } })
    expect(stored.count).toBe(0)
    await update((draft) => {
      draft.count = 1
    })
    expect(stored.count).toBe(1)
    expect(readdirSync(harness.directory)).toEqual(["plugin.__0040acme_002ftools.tui.state.json"])

    const [memory, setMemory] = context.storage.memory("state", { initial: { count: 0 } })
    expect(memory.count).toBe(0)
    setMemory((draft) => {
      draft.count = 2
    })
    expect(memory.count).toBe(2)
  } finally {
    harness.close()
  }
})

test("distinct plugin ids keep separate durable and memory storage", async () => {
  const harness = setup()
  try {
    const ids = ["@acme/tools", "acme_tools", "@a/b.tui", "a_b.tui", "café", "cafe", "_a", "@a", "_0040", "__0040"]
    const entries = ids.map((id) => {
      const context = harness.context(id)
      const [stored, update] = context.storage.store("state", { initial: { owner: id } })
      const [memory, setMemory] = context.storage.memory("state", { initial: { owner: id } })
      return { id, stored, update, memory, setMemory }
    })
    await Promise.all(
      entries.map(({ update, setMemory, id }) => {
        setMemory((draft) => {
          draft.owner = `${id}:memory`
        })
        return update((draft) => {
          draft.owner = `${id}:updated`
        })
      }),
    )
    for (const { id, stored, memory } of entries) {
      expect(stored.owner).toBe(`${id}:updated`)
      expect(memory.owner).toBe(`${id}:memory`)
    }
    expect(new Set(readdirSync(harness.directory)).size).toBe(ids.length)
  } finally {
    harness.close()
  }
})

test("scoped plugin id reads its durable value after reopening storage", async () => {
  const harness = setup()
  try {
    const [, update] = harness.context("@acme/tools.tui").storage.store("state", { initial: { count: 0 } })
    await update((draft) => {
      draft.count = 3
    })
    harness.closeStorage()

    const reopened = createStorage(harness.root, "test")
    try {
      const [stored] = contextFor(reopened.storage, "@acme/tools.tui").storage.store("state", {
        initial: { count: 0 },
      })
      expect(stored.count).toBe(3)
    } finally {
      reopened.close()
    }
  } finally {
    harness.close()
  }
})

test("valid plugin ids keep their existing storage file names", async () => {
  const harness = setup()
  try {
    for (const id of ["plain-name", "my_plugin", "my.plugin.v1"]) {
      const context = harness.context(id)
      const [, update] = context.storage.store("state", { initial: { count: 0 } })
      await update((draft) => {
        draft.count = 1
      })
      expect(readdirSync(harness.directory)).toContain(`plugin.${id}.state.json`)
    }
  } finally {
    harness.close()
  }
})

test("invalid keys are still rejected for ordinary and scoped plugin ids", () => {
  const harness = setup()
  try {
    for (const id of ["plain-name", "@acme/tools"]) {
      const context = harness.context(id)
      expect(() => context.storage.store("../escape", { initial: { count: 0 } })).toThrow("Invalid storage segment")
    }
  } finally {
    harness.close()
  }
})
