import path from "path"
import { measureEditText, type WidthMethod } from "@opentui/core"
import { onMount } from "solid-js"
import { createStore, produce, unwrap } from "solid-js/store"
import type { PromptInput } from "@opencode/schema"
import type { Types } from "effect"
import { createSimpleContext } from "../context/helper"
import { useTuiPaths } from "../context/runtime"
import { appendText, readText, writeText } from "../util/persistence"
import { promptOffsetIndex } from "./display"

export type PastedText = {
  text: string
  source: {
    start: number
    end: number
    text: string
  }
}

// `path` is the local file a pasted attachment was read from. It stays in the TUI.
export type PromptFile = Types.DeepMutable<PromptInput.FileAttachment> & { path?: string }

export type PromptInfo = Types.DeepMutable<Pick<PromptInput.Prompt, "text" | "agents" | "skills">> & {
  files?: PromptFile[]
  pasted: PastedText[]
  mode?: "normal" | "shell"
}

export type PromptPartRef = {
  type: "file" | "agent" | "skill" | "pasted"
  index: number
}

// A chip's extmark data. Undo restores it with the mark, so a restored chip keeps its part.
export type ChipData = {
  file?: PromptFile
  agent?: NonNullable<PromptInfo["agents"]>[number]
  skill?: NonNullable<PromptInfo["skills"]>[number]
}

export const emptyPrompt = (): PromptInfo => ({ text: "", files: [], agents: [], skills: [], pasted: [] })

// Part ranges are textarea offsets, so shift by the measured offset rather than string length.
export function appendPrompt(prompt: PromptInfo, following: PromptInfo, widthMethod: WidthMethod): PromptInfo {
  const text = prompt.text ? `${prompt.text}\n\n` : ""
  const offset = measureEditText(text, { widthMethod })
  const shift = <T extends { start: number; end: number }>(range: T, by: number) => ({
    ...range,
    start: range.start + by,
    end: range.end + by,
  })
  const mentions = <T extends { mention?: { start: number; end: number } }>(
    items: T[] | undefined,
    next: T[] | undefined,
  ) => [
    ...(items ?? []).map((item) => ({ ...item, mention: item.mention && shift(item.mention, 0) })),
    ...(next ?? []).map((item) => ({ ...item, mention: item.mention && shift(item.mention, offset) })),
  ]
  return {
    text: text + following.text,
    files: mentions(prompt.files, following.files),
    agents: mentions(prompt.agents, following.agents),
    skills: mentions(prompt.skills, following.skills),
    pasted: [
      ...prompt.pasted.map((part) => ({ ...part, source: shift(part.source, 0) })),
      ...following.pasted.map((part) => ({ ...part, source: shift(part.source, offset) })),
    ],
  }
}

/**
 * Removes a prompt an undo or revert appended, leaving anything typed after it. It only removes the
 * text when it is still where {@link appendPrompt} put it, so edited prompts are left alone.
 * Chips and pasted text inside the removed range go with it, and later ranges shift left.
 */
export function removePrompt(
  prompt: PromptInfo,
  removed: PromptInfo,
  at: number,
  widthMethod: WidthMethod,
): PromptInfo {
  if (!removed.text || prompt.text.slice(at, at + removed.text.length) !== removed.text) return prompt
  const end = at + removed.text.length
  const separator = at >= 2 && prompt.text.slice(at - 2, at) === "\n\n"
  const start = separator ? at - 2 : at
  const prefix = prompt.text.slice(0, start)
  const suffix = prompt.text.slice(end)
  const joiner = prefix && suffix && !prefix.endsWith("\n") && !suffix.startsWith("\n") ? "\n\n" : ""
  const text = prefix + joiner + suffix
  const from = measureEditText(prompt.text.slice(0, start), { widthMethod })
  const to = measureEditText(prompt.text.slice(0, end), { widthMethod })

  // A range that overlaps the removed prompt belongs to it; one after it moves by the same edit.
  const shift = <T extends { start: number; end: number }>(range: T): T | undefined => {
    if (range.start < to && range.end > from) return
    if (range.start < from) return { ...range }
    const move = (offset: number) => {
      const oldIndex = promptOffsetIndex(prompt.text, offset, widthMethod)
      return measureEditText(text.slice(0, start + joiner.length + (oldIndex - end)), { widthMethod })
    }
    return { ...range, start: move(range.start), end: move(range.end) }
  }

  return {
    ...prompt,
    text,
    files: prompt.files?.flatMap((part) => {
      if (!part.mention) return [part]
      const mention = shift(part.mention)
      return mention ? [{ ...part, mention }] : []
    }),
    agents: prompt.agents?.flatMap((part) => {
      if (!part.mention) return [part]
      const mention = shift(part.mention)
      return mention ? [{ ...part, mention }] : []
    }),
    skills: prompt.skills?.flatMap((part) => {
      if (!part.mention) return [part]
      const mention = shift(part.mention)
      return mention ? [{ ...part, mention }] : []
    }),
    pasted: prompt.pasted.flatMap((part) => {
      const source = shift(part.source)
      return source ? [{ ...part, source }] : []
    }),
  }
}

// Home composer drafts and older entries have no `sessionID`.
export type PromptHistoryEntry = PromptInfo & { sessionID?: string }

export const MAX_HISTORY_ENTRIES = 50
export const MAX_STORED_HISTORY_ENTRIES = 200

export function parsePromptHistory(text: string) {
  return trimPromptHistory(
    text
      .split("\n")
      .filter(Boolean)
      .map((line) => {
        try {
          return parsePromptInfo(JSON.parse(line))
        } catch {
          return undefined
        }
      })
      .filter((line): line is PromptHistoryEntry => line !== undefined),
  )
}

// The per-session cap keeps one busy session from filling the whole stored history.
function trimPromptHistory(entries: PromptHistoryEntry[]) {
  const counts = new Map<string | undefined, number>()
  return entries
    .toReversed()
    .filter((entry) => {
      const count = (counts.get(entry.sessionID) ?? 0) + 1
      counts.set(entry.sessionID, count)
      return count <= MAX_HISTORY_ENTRIES
    })
    .slice(0, MAX_STORED_HISTORY_ENTRIES)
    .toReversed()
}

// Stops at the first difference: recall compares every pair of neighbouring entries on each Up/Down.
export function isDuplicateEntry(previous: PromptHistoryEntry | undefined, next: PromptHistoryEntry): boolean {
  if (!previous) return false
  return Bun.deepEquals(previous, next)
}

export function parsePromptInfo(value: unknown): PromptInfo | undefined {
  if (!value || typeof value !== "object") return
  const input = value as Record<string, unknown>
  if (typeof input.text !== "string" || !Array.isArray(input.pasted)) return
  return input as PromptInfo
}

const { use: useHistoryEntries, provider: PromptHistoryProvider } = createSimpleContext({
  name: "PromptHistory",
  init: () => {
    const paths = useTuiPaths()
    const historyPath = path.join(paths.state, "prompt-history.jsonl")
    onMount(async () => {
      const lines = parsePromptHistory(await readText(historyPath).catch(() => ""))
      setStore("history", lines)

      // Rewrite valid retained entries to self-heal corruption and enforce the limit.
      if (lines.length > 0)
        writeText(historyPath, lines.map((line) => JSON.stringify(line)).join("\n") + "\n").catch(() => {})
    })

    const [store, setStore] = createStore({ history: [] as PromptHistoryEntry[] })

    return {
      // Recall skips an entry repeating the one before it, whatever session each was sent to.
      entries(sessionID: string | undefined) {
        const scoped = sessionID ? store.history.filter((entry) => entry.sessionID === sessionID) : store.history
        return scoped.filter(
          (entry, index) =>
            index === 0 ||
            !isDuplicateEntry({ ...scoped[index - 1]!, sessionID: undefined }, { ...entry, sessionID: undefined }),
        )
      },
      append(sessionID: string | undefined, item: PromptInfo) {
        const entry: PromptHistoryEntry = { ...structuredClone(unwrap(item)), sessionID }
        if (isDuplicateEntry(store.history.at(-1), entry)) return
        let trimmed = false
        setStore(
          produce((draft) => {
            draft.history.push(entry)
            const retained = trimPromptHistory(draft.history)
            if (retained.length !== draft.history.length) {
              draft.history = retained
              trimmed = true
            }
          }),
        )

        if (trimmed) {
          writeText(historyPath, store.history.map((line) => JSON.stringify(line)).join("\n") + "\n").catch(() => {})
          return
        }
        appendText(historyPath, JSON.stringify(entry) + "\n").catch(() => {})
      },
    }
  },
})

export { PromptHistoryProvider }

export function usePromptHistory(scope: () => string | undefined, currentDraft = emptyPrompt) {
  const history = useHistoryEntries()
  let index = 0
  let draft: PromptInfo | undefined
  let walked: string | undefined
  function reset() {
    index = 0
    draft = undefined
  }
  return {
    move(direction: 1 | -1, input: string) {
      if (index < 0 && input && history.entries(walked).at(index)?.text !== input) return
      const current = scope()
      // `index` counts back through the scope it walked. Mid-recall in another scope, Up restarts at its newest entry and
      // Down returns to the draft.
      const next = current !== walked && index < 0 ? Math.min(direction, 0) : index + direction
      const entries = history.entries(current)
      if (next < -entries.length || next > 0) return
      if (index === 0) draft = structuredClone({ ...currentDraft(), text: input })
      walked = current
      index = next
      if (next !== 0) {
        const entry = entries.at(next)
        if (!entry) return
        const { sessionID: _, ...prompt } = structuredClone(unwrap(entry))
        return { ...emptyPrompt(), ...prompt }
      }
      const restored = draft
      draft = undefined
      return restored
    },
    reset,
    // A home submit records the prompt under the session it creates.
    append(target: string | undefined, item: PromptInfo) {
      reset()
      history.append(target, item)
    },
  }
}
