import { createRoot } from "solid-js"
import { type SetStoreFunction, type Store } from "solid-js/store"
import type { Prompt } from "@/composer/state"
import { usePlatform, type Platform } from "@/runtime/platform/platform"
import { Persist, persisted } from "@/runtime/persistence/storage"
import {
  clonePromptHistoryComments,
  prependHistoryEntry,
  removeHistoryEntry,
  sessionHistoryEntries,
  type PromptHistoryComment,
  type PromptHistoryStoredEntry,
} from "./entry"
import { clonePrompt } from "../prompt-parts"
import { PromptHistoryState } from "../schema"

export type ComposerHistoryStore = {
  entries: (mode: "normal" | "shell", sessionID: string | undefined) => PromptHistoryStoredEntry[]
  add: (prompt: Prompt, mode: "normal" | "shell", comments: PromptHistoryComment[], sessionID: string) => void
  remove: (prompt: Prompt, mode: "normal" | "shell", comments: PromptHistoryComment[], sessionID: string) => void
}

type PromptHistoryState = typeof PromptHistoryState.Type

function createComposerHistoryStore(
  normal: Store<PromptHistoryState>,
  setNormal: SetStoreFunction<PromptHistoryState>,
  shell: Store<PromptHistoryState>,
  setShell: SetStoreFunction<PromptHistoryState>,
): ComposerHistoryStore {
  return {
    entries: (mode, sessionID) => sessionHistoryEntries(mode === "shell" ? shell.entries : normal.entries, sessionID),
    add(prompt, mode, comments, sessionID) {
      const current = mode === "shell" ? shell : normal
      const setCurrent = mode === "shell" ? setShell : setNormal
      const next = prependHistoryEntry(current.entries, prompt, comments, sessionID)

      if (next === current.entries) return
      setCurrent("entries", next)
    },
    remove(prompt, mode, comments, sessionID) {
      const current = mode === "shell" ? shell : normal
      const setCurrent = mode === "shell" ? setShell : setNormal
      const next = removeHistoryEntry(current.entries, prompt, comments, sessionID)

      if (next === current.entries) return
      setCurrent("entries", next)
    },
  }
}

// One history for the app, never disposed: a new session's composer records its first prompt after it unmounts, once
// the session exists, and the session's own composer must recall it. Other windows write the same documents, so every
// later composer mount reads them again.
const histories = new WeakMap<Platform, ReturnType<typeof createComposerHistory>>()

export function useComposerHistory() {
  const platform = usePlatform()
  const existing = histories.get(platform)

  if (existing) {
    existing.reload()

    return existing
  }

  const history = createRoot(() => createComposerHistory(platform))
  histories.set(platform, history)

  return history
}

function createComposerHistory(platform: Platform) {
  const [normal, setNormal, normalInit, , reloadNormal] = persisted(
    Persist.prompt(Persist.global("prompt-history")),
    PromptHistoryState,
    { entries: [] },
    platform,
  )

  const [shell, setShell, shellInit, , reloadShell] = persisted(
    Persist.prompt(Persist.global("prompt-history-shell")),
    PromptHistoryState,
    { entries: [] },
    platform,
  )

  const history = createComposerHistoryStore(normal, setNormal, shell, setShell)
  const queues = { normal: changeQueue(normalInit, reloadNormal), shell: changeQueue(shellInit, reloadShell) }

  return {
    ...history,
    reload() {
      queues.normal()
      queues.shell()
    },
    add(prompt: Prompt, mode: "normal" | "shell", comments: PromptHistoryComment[], sessionID: string) {
      const saved = clonePrompt(prompt)
      const metadata = clonePromptHistoryComments(comments)
      queues[mode](() => history.add(saved, mode, metadata, sessionID))
    },
    remove(prompt: Prompt, mode: "normal" | "shell", comments: PromptHistoryComment[], sessionID: string) {
      const saved = clonePrompt(prompt)
      const metadata = clonePromptHistoryComments(comments)
      queues[mode](() => history.remove(saved, mode, metadata, sessionID))
    },
  }
}

// Each change applies to a fresh read of storage. Reads and changes share one queue: a read started before an earlier
// change applies would make that change's read stale, and the change would overwrite another window's entries.
function changeQueue(init: Promise<string | null> | string | null, reload: () => Promise<void>) {
  let last: Promise<unknown> = Promise.resolve(init).catch(() => undefined)

  return (change?: () => void) => {
    last = last.then(reload).then(change)
  }
}
