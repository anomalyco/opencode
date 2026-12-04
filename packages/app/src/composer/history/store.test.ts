import { expect, mock, test } from "bun:test"
import { createRoot, getOwner } from "solid-js"
import type { Prompt } from "@/composer/state"
import type { Platform } from "@/runtime/platform/platform"

const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

const text = (value: string): Prompt => [{ type: "text", content: value, start: 0, end: value.length }]

const entry = (value: string, sessionID: string) => ({ prompt: text(value), comments: [], sessionID })

// A window's platform over storage every window shares.
function windowPlatform(documents: Map<string, string>, getItem = async (key: string) => documents.get(key) ?? null) {
  return {
    platform: "web",
    openExternal() {},
    restart: async () => {},
    notify: async () => {},
    draftStore: {
      getItem,
      setItem: async (key, value) => void documents.set(key, value),
      removeItem: async (key) => void documents.delete(key),
      putBlob: () => Promise.reject(new Error("these prompts have no attachments")),
      setDocument: async (key, document) => void documents.set(key, JSON.stringify(document)),
    },
  } satisfies Platform
}

let current: Platform | undefined

// The history reads its platform from context; spreading the real module keeps every other export.
const real = await import("@/runtime/platform/platform")

mock.module("@/runtime/platform/platform", () => ({ ...real, usePlatform: () => current }))

const { useComposerHistory } = await import("./store")

const { flushPersisted } = await import("@/runtime/persistence/persist")

const historyIn = (platform: Platform) => {
  current = platform

  return useComposerHistory()
}

const stored = (documents: Map<string, string>, name = "prompt-history") => {
  const value = [...documents].find(([key]) => key.endsWith(`:${name}`))?.[1]

  return value && JSON.parse(value)
}

const save = async () => {
  await settle()
  flushPersisted()
  await settle()
}

test("a sent prompt is recalled without waiting for storage", async () => {
  const documents = new Map<string, string>()
  const read = Promise.withResolvers<void>()
  let loaded = false

  const history = historyIn(
    windowPlatform(documents, async (key) => {
      if (loaded) await read.promise
      loaded = true

      return documents.get(key) ?? null
    }),
  )

  await settle()
  history.add(text("sent"), "normal", [], "ses_a")
  await settle()

  expect(history.entries("normal", undefined)).toEqual([entry("sent", "ses_a")])
  read.resolve()
})

test.each([
  ["normal", "prompt-history"],
  ["shell", "prompt-history-shell"],
] as const)("a %s prompt another window saved is kept by this window's next save", async (mode, name) => {
  const documents = new Map<string, string>()
  const first = historyIn(windowPlatform(documents))
  const second = historyIn(windowPlatform(documents))
  await settle()

  first.add(text("sent in the first window"), mode, [], "ses_a")
  await save()
  second.add(text("sent in the second window"), mode, [], "ses_b")
  await save()

  expect(stored(documents, name)).toEqual({
    entries: [entry("sent in the second window", "ses_b"), entry("sent in the first window", "ses_a")],
  })
})

test("an image another window sent loads by id, not through that window's object URL", async () => {
  const documents = new Map<string, string>()
  const first = historyIn(windowPlatform(documents))
  const second = historyIn(windowPlatform(documents))
  await settle()

  const image = {
    type: "image" as const,
    id: "shot",
    filename: "shot.png",
    mime: "image/png",
    blob: { id: "sha256:shot", url: "blob:http://localhost/first-window" },
  }

  first.add([...text("look"), image], "normal", [], "ses_a")
  await save()

  expect(second.entries("normal", undefined)[0]?.prompt).toEqual([
    ...text("look"),
    { ...image, blob: { id: "sha256:shot", url: "" } },
  ])
})

test("a history that failed to load leaves storage alone and is released, and the next composer loads it again", async () => {
  const documents = new Map<string, string>()
  let failed = false

  const platform = windowPlatform(documents, async (key) => {
    if (key.endsWith(":prompt-history") && !failed) {
      failed = true
      documents.set(key, JSON.stringify({ entries: [entry("sent earlier", "ses_a")] }))
      throw new Error("storage unavailable")
    }

    return documents.get(key) ?? null
  })

  const unloaded = historyIn(platform)
  unloaded.add(text("sent while loading"), "normal", [], "ses_a")
  await save()
  unloaded.add(text("sent after the load failed"), "normal", [], "ses_a")
  await save()
  expect(stored(documents)).toEqual({ entries: [entry("sent earlier", "ses_a")] })

  const history = historyIn(platform)
  expect(history).not.toBe(unloaded)
  await settle()
  history.add(text("sent"), "normal", [], "ses_a")
  await save()

  expect(stored(documents)).toEqual({ entries: [entry("sent", "ses_a"), entry("sent earlier", "ses_a")] })
  expect(unloaded.entries("normal", undefined)).toEqual([])
})

test("the shared history keeps no reference to the composer that created it", async () => {
  const composer = createRoot((dispose) => {
    historyIn(windowPlatform(new Map()))
    const owner = new WeakRef(getOwner()!)
    dispose()

    return owner
  })

  await settle()
  Bun.gc(true)

  expect(composer.deref()).toBeUndefined()
})
