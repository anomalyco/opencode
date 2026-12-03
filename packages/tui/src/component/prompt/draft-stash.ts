import { measureEditText, type WidthMethod } from "@opentui/core"
import { appendPrompt, type PromptInfo } from "../../prompt/history"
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
  const composer = composers.get(sessionID)
  if (!composer) {
    const draft = takeDraft(sessionID)?.prompt
    saveDraft(sessionID, { prompt: draft ? appendPrompt(draft, prompt, widthMethod) : prompt, cursor: Infinity })
    return
  }
  composer.setMode("normal")
  composer.set(appendPrompt(composer.current, prompt, widthMethod))
  return composer
}

// Prompts an undo or revert put back in a session's composer while the revert is still staged, with where each one's
// text starts, so a redo can take them out again.
const reverted = new Map<string, { prompt: PromptInfo; start: number }[]>()

/** {@link appendToSessionPrompt} for a prompt whose revert is staged: a later {@link takeBackRevertedPrompts} removes it. */
export function appendRevertedPrompt(sessionID: string, prompt: PromptInfo, widthMethod: WidthMethod) {
  const current = composers.get(sessionID)?.current.text ?? byTab.get(sessionID)?.prompt.text ?? ""
  reverted.set(sessionID, [
    ...(reverted.get(sessionID) ?? []),
    { prompt, start: current ? current.length + 2 : 0 },
  ])
  return appendToSessionPrompt(sessionID, prompt, widthMethod)
}

/** Forgets the prompts a staged revert put back, once that revert is committed. */
export function forgetRevertedPrompts(sessionID: string) {
  reverted.delete(sessionID)
}

/**
 * Removes the prompts a staged revert put back from a session's composer or stashed draft after a redo, keeping
 * whatever was typed around them. A prompt the user has since edited stays.
 */
export function takeBackRevertedPrompts(sessionID: string, widthMethod: WidthMethod) {
  const entries = reverted.get(sessionID)
  reverted.delete(sessionID)
  if (!entries) return
  const composer = composers.get(sessionID)
  const draft = composer ? undefined : byTab.get(sessionID)
  const initial = composer?.current ?? draft?.prompt
  if (!initial) return
  const next = entries.toReversed().reduce((prompt, entry) => removeRevertedPrompt(prompt, entry, widthMethod), initial)
  if (next === initial) return
  if (composer) return composer.set(next)
  saveDraft(sessionID, { prompt: next, cursor: Infinity })
}

function removeRevertedPrompt(
  prompt: PromptInfo,
  entry: { prompt: PromptInfo; start: number },
  widthMethod: WidthMethod,
): PromptInfo {
  const end = entry.start + entry.prompt.text.length
  if (prompt.text.slice(entry.start, end) !== entry.prompt.text) return prompt
  // The separator appendPrompt put before it goes too.
  const start = entry.start === 0 ? 0 : entry.start - 2
  const from = measureEditText(prompt.text.slice(0, start), { widthMethod })
  const to = measureEditText(prompt.text.slice(0, end), { widthMethod })
  const keep = (range: { start: number; end: number }) => range.end <= from || range.start >= to
  const shift = <T extends { start: number; end: number }>(range: T) =>
    range.start >= to ? { ...range, start: range.start - (to - from), end: range.end - (to - from) } : range
  const mentions = <T extends { mention?: { start: number; end: number } }>(items: T[] | undefined) =>
    items
      ?.filter((item) => !item.mention || keep(item.mention))
      .map((item) => ({ ...item, mention: item.mention && shift(item.mention) }))
  return {
    ...prompt,
    text: prompt.text.slice(0, start) + prompt.text.slice(end),
    files: mentions(prompt.files),
    agents: mentions(prompt.agents),
    skills: mentions(prompt.skills),
    pasted: prompt.pasted.filter((part) => keep(part.source)).map((part) => ({ ...part, source: shift(part.source) })),
  }
}
