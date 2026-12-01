import { expect, mock, test } from "bun:test"
import type { Prompt } from "@/composer/state"
import type { Platform } from "@/runtime/platform/platform"

const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

const text = (value: string): Prompt => [{ type: "text", content: value, start: 0, end: value.length }]

test("a prompt sent after the history failed to load once is still saved", async () => {
  const documents = new Map<string, string>()
  let loads = 0

  const platform: Platform = {
    platform: "web",
    openExternal() {},
    restart: async () => {},
    notify: async () => {},
    draftStore: {
      getItem: async (key) => {
        if (key.endsWith(":prompt-history") && loads++ === 0) throw new Error("storage unavailable")

        return documents.get(key) ?? null
      },
      setItem: async (key, value) => void documents.set(key, value),
      removeItem: async (key) => void documents.delete(key),
      putBlob: () => Promise.reject(new Error("these prompts have no attachments")),
      setDocument: async (key, document) => void documents.set(key, JSON.stringify(document)),
    },
  }

  // The history reads its platform from context; spreading the real module keeps every other export.
  const real = await import("@/runtime/platform/platform")

  mock.module("@/runtime/platform/platform", () => ({ ...real, usePlatform: () => platform }))

  const { useComposerHistory } = await import("./store")
  const { flushPersisted } = await import("@/runtime/persistence/persist")

  const history = useComposerHistory()
  await settle()
  history.add(text("sent"), "normal", [], "ses_a")
  await settle()
  flushPersisted()
  await settle()

  const stored = [...documents].find(([key]) => key.endsWith(":prompt-history"))?.[1]
  expect(stored && JSON.parse(stored)).toEqual({
    entries: [{ prompt: text("sent"), comments: [], sessionID: "ses_a" }],
  })
  expect(loads).toBe(2)
})
