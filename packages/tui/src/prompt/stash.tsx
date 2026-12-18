import path from "path"
import { isDeepStrictEqual } from "node:util"
import { Flock } from "@opencode/util/flock"
import { createSignal, onCleanup, onMount, useContext } from "solid-js"
import { unwrap } from "solid-js/store"
import { ClientContext } from "../context/client"
import { createSimpleContext } from "../context/helper"
import { useTuiPaths } from "../context/runtime"
import { safeWatch } from "../util/watch"
import { readText, writeText } from "../util/persistence"
import { parsePromptInfo, persistablePrompt, promptServer, prunePromptMedia, type PromptInfo } from "./history"

export type StashEntry = {
  prompt: PromptInfo
  timestamp: number
}

export const MAX_STASH_ENTRIES = 50

export function parsePromptStash(text: string) {
  return text
    .split("\n")
    .filter(Boolean)
    .map((line) => {
      try {
        const value = JSON.parse(line) as unknown
        if (!value || typeof value !== "object") return
        const entry = value as Record<string, unknown>
        const prompt = parsePromptInfo(entry.prompt)
        if (!prompt || typeof entry.timestamp !== "number") return
        return { prompt, timestamp: entry.timestamp }
      } catch {
        return undefined
      }
    })
    .filter((line): line is StashEntry => line !== undefined)
    .slice(-MAX_STASH_ENTRIES)
}

export const { use: usePromptStash, provider: PromptStashProvider } = createSimpleContext({
  name: "PromptStash",
  init: () => {
    const paths = useTuiPaths()
    const client = useContext(ClientContext)
    const stashPath = path.join(paths.state, "prompt-stash.jsonl")
    const [list, setList] = createSignal<StashEntry[]>([], { equals: isDeepStrictEqual })
    const locks = path.join(paths.state, "locks")
    let pending = Promise.resolve()

    function read() {
      return readText(stashPath).catch((error) => {
        if (error.code === "ENOENT") return ""
        throw error
      })
    }

    // Use the same file key and lock directory as the Rust TUI. Never write a terminal's cached list back.
    function update<T>(edit: (entries: StashEntry[]) => T) {
      const result = pending.then(() =>
        Flock.withLock(
          stashPath,
          async () => {
            const text = await read()
            const entries = parsePromptStash(text)
            const value = edit(entries)
            const kept = entries.slice(-MAX_STASH_ENTRIES)
            const next = kept.map((line) => JSON.stringify(line) + "\n").join("")
            if (next !== text) await writeText(stashPath, next)
            // Compare selections with what JSONL retains, including omitted optional fields.
            setList(parsePromptStash(next))
            return value
          },
          { dir: locks },
        ),
      )
      pending = result.then(
        () => undefined,
        () => undefined,
      )
      return result
    }

    const loaded = update(() => undefined)
      .then(() => prunePromptMedia(paths.state))
      .catch(console.error)
    onMount(() => {
      const watcher = safeWatch(paths.state, (_, file) => {
        if (file && file !== path.basename(stashPath)) return
        pending = pending
          .then(async () => {
            setList(parsePromptStash(await read()))
          })
          .catch(console.error)
      })
      onCleanup(() => watcher?.close())
    })

    return {
      loaded,
      list,
      async push(entry: Omit<StashEntry, "timestamp">) {
        const stash = structuredClone({
          prompt: persistablePrompt(unwrap(entry.prompt), paths.state, promptServer(client?.url)),
          timestamp: Date.now(),
        })
        const trimmed = await update((entries) => entries.push(stash) > MAX_STASH_ENTRIES)
        if (trimmed) await prunePromptMedia(paths.state)
      },
      pop() {
        return update((entries) => entries.pop())
      },
      remove(entry: StashEntry) {
        // Another terminal may have moved or removed this row since the dialog opened.
        return update((entries) => {
          const index = entries.findLastIndex((item) => isDeepStrictEqual(item, entry))
          if (index !== -1) return entries.splice(index, 1)[0]
        })
      },
    }
  },
})
