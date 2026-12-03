import type { WidthMethod } from "@opentui/core"
import { appendPrompt, removePrompt, type PromptInfo } from "../../prompt/history"
import type { PromptRef } from "./index"

// Holds one in-progress draft per tab across Prompt remounts. A draft is
// consumed on take: restoring it moves it out of the stash, so a stale copy
// never shadows newer input.
export type DraftEntry = { prompt: PromptInfo; cursor: number }

const byTab = new Map<string | undefined, DraftEntry>()

export function takeDraft(sessionID: string | undefined) {
  const entry = byTab.get(sessionID)
  byTab.delete(sessionID)
  return entry
}

export function saveDraft(sessionID: string | undefined, entry: DraftEntry) {
  byTab.set(sessionID, entry)
}

// Prompts an undo or revert appended, oldest first, so redo can take them back while keeping
// whatever was typed after them.
const restored = new Map<string, { prompt: PromptInfo; at: number }[]>()

const composers = new Map<string | undefined, PromptRef>()

/** Marks a tab's mounted composer as the one {@link appendToSessionPrompt} writes to; returns its unregister. */
export function registerComposer(sessionID: string | undefined, composer: PromptRef) {
  composers.set(sessionID, composer)
  return () => {
    if (composers.get(sessionID) === composer) composers.delete(sessionID)
  }
}

/**
 * Appends a prompt that comes back after an await (an undo or revert) to a session's composer if one is mounted, else
 * to its stashed draft, after anything already typed there. A session view remounts with its tab, so the composer it
 * started with may be gone by then. Returns the composer it wrote to.
 */
export function appendToSessionPrompt(sessionID: string, prompt: PromptInfo, widthMethod: WidthMethod) {
  const entries = restored.get(sessionID) ?? []
  restored.set(sessionID, entries)
  const composer = composers.get(sessionID)
  if (!composer) {
    const draft = takeDraft(sessionID)?.prompt
    const at = draft?.text.length ? draft.text.length + 2 : 0
    saveDraft(sessionID, { prompt: draft ? appendPrompt(draft, prompt, widthMethod) : prompt, cursor: Infinity })
    entries.push({ prompt, at })
    return
  }
  composer.setMode("normal")
  const before = composer.current
  // The store write merges into the object this proxy reads, so measure before it changes.
  const at = before.text.length ? before.text.length + 2 : 0
  composer.set(appendPrompt(before, prompt, widthMethod))
  entries.push({ prompt, at })
  return composer
}

/** Takes back the prompts a redo restored, leaving text typed after them. A remounted view reads its stashed draft. */
export function clearRestoredSessionPrompt(sessionID: string, widthMethod: WidthMethod) {
  const entries = restored.get(sessionID)
  if (!entries) return
  restored.delete(sessionID)
  const clear = (current: PromptInfo) =>
    entries.reduceRight((prompt, entry) => removePrompt(prompt, entry.prompt, entry.at, widthMethod), current)
  const composer = composers.get(sessionID)
  if (composer) {
    const next = clear(composer.current)
    if (next !== composer.current) composer.set(next)
    return
  }
  const draft = takeDraft(sessionID)
  if (!draft) return
  saveDraft(sessionID, { prompt: clear(draft.prompt), cursor: draft.cursor })
}
