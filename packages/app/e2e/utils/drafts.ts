import type { Page } from "@playwright/test"
import { Schema } from "effect"

const TextParts = Schema.Array(Schema.Struct({ type: Schema.String, content: Schema.optional(Schema.Unknown) }))

// Reads committed inline prompt text so reload tests do not race the draft writer.
export async function readSessionDraftText(page: Page, sessionID: string) {
  const raw = await readDocument(page, `:session:${sessionID}:prompt`)

  if (raw === null) return ""

  return text(Schema.decodeUnknownSync(Schema.fromJsonString(Schema.Struct({ prompt: TextParts })))(raw).prompt)
}

// Reads the committed prompt history's text, newest first.
export async function readPromptHistory(page: Page) {
  const raw = await readDocument(page, ":prompt-history")

  if (raw === null) return []

  return Schema.decodeUnknownSync(
    Schema.fromJsonString(Schema.Struct({ entries: Schema.Array(Schema.Struct({ prompt: TextParts })) })),
  )(raw).entries.map((entry) => text(entry.prompt))
}

function text(prompt: typeof TextParts.Type) {
  return prompt
    .filter((part) => part.type === "text")
    .map((part) => Schema.decodeUnknownSync(Schema.String)(part.content))
    .join("")
}

// The stored document whose key ends with `suffix`, or null.
function readDocument(page: Page, suffix: string) {
  return page.evaluate(async (suffix) => {
    const db = await new Promise<IDBDatabase>((resolve, reject) => {
      const request = indexedDB.open("opencode-drafts", 1)
      request.onsuccess = () => resolve(request.result)
      request.onerror = () => reject(request.error)
    })

    try {
      const transaction = db.transaction("documents", "readonly")
      const documents = transaction.objectStore("documents")

      const keys = await new Promise<IDBValidKey[]>((resolve, reject) => {
        const request = documents.getAllKeys()
        request.onsuccess = () => resolve(request.result)
        request.onerror = () => reject(request.error)
      })

      const key = keys.find((key) => String(key).endsWith(suffix))

      if (key === undefined) return null

      return await new Promise<unknown>((resolve, reject) => {
        const request = documents.get(key)
        transaction.oncomplete = () => resolve(request.result)
        transaction.onerror = () => reject(transaction.error)
        transaction.onabort = () => reject(transaction.error)
      })
    } finally {
      db.close()
    }
  }, suffix)
}
