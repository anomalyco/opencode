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

// One history for the app: a new session's composer records its first prompt after it unmounts, once the session
// exists, and the session's own composer must recall it.
const histories = new WeakMap<Platform, ReturnType<typeof createComposerHistory>>()

export function useComposerHistory() {
  const platform = usePlatform()
  const existing = histories.get(platform)

  if (existing) return existing

  const history = createRoot((dispose) => createComposerHistory(platform, dispose), null)
  histories.set(platform, history)

  return history
}

function createComposerHistory(platform: Platform, dispose: () => void) {
  // `sync` applies the prompts other windows save, so this window's next save keeps them.
  const [normal, setNormal, normalInit] = persisted(
    { ...Persist.prompt(Persist.global("prompt-history")), sync: true },
    PromptHistoryState,
    { entries: [] },
    platform,
  )

  const [shell, setShell, shellInit] = persisted(
    { ...Persist.prompt(Persist.global("prompt-history-shell")), sync: true },
    PromptHistoryState,
    { entries: [] },
    platform,
  )

  // A history that failed to load takes no prompts, so it never saves over storage. It is released, and the next
  // composer loads it again.
  void Promise.all([normalInit, shellInit]).catch(() => {
    histories.delete(platform)
    dispose()
  })

  const history = createComposerHistoryStore(normal, setNormal, shell, setShell)

  return {
    ...history,
    add(prompt: Prompt, mode: "normal" | "shell", comments: PromptHistoryComment[], sessionID: string) {
      const ready = mode === "shell" ? shellInit : normalInit

      if (!(ready instanceof Promise)) return history.add(prompt, mode, comments, sessionID)
      const saved = clonePrompt(prompt)
      const metadata = clonePromptHistoryComments(comments)
      void ready.then(
        () => history.add(saved, mode, metadata, sessionID),
        () => undefined,
      )
    },
    remove(prompt: Prompt, mode: "normal" | "shell", comments: PromptHistoryComment[], sessionID: string) {
      const ready = mode === "shell" ? shellInit : normalInit

      if (!(ready instanceof Promise)) return history.remove(prompt, mode, comments, sessionID)
      const saved = clonePrompt(prompt)
      const metadata = clonePromptHistoryComments(comments)
      void ready.then(
        () => history.remove(saved, mode, metadata, sessionID),
        () => undefined,
      )
    },
  }
}
