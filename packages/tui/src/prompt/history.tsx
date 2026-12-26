import path from "path"
import { existsSync, mkdirSync, renameSync, utimesSync, writeFileSync } from "node:fs"
import { readdir, rm, stat } from "node:fs/promises"
import { pathToFileURL } from "node:url"
import { Flock } from "@opencode/util/flock"
import { measureEditText, type WidthMethod } from "@opentui/core"
import { onMount, useContext } from "solid-js"
import { createStore, produce, unwrap } from "solid-js/store"
import type { PromptInput } from "@opencode/schema"
import type { Types } from "effect"
import { ClientContext } from "../context/client"
import { createSimpleContext } from "../context/helper"
import { useTuiPaths } from "../context/runtime"
import { appendText, readText, writeText } from "../util/persistence"
import { promptOffsetIndex } from "./display"
import { keptVideoExtension } from "../component/prompt/local-attachment"

export type PastedText = {
  text: string
  source: {
    start: number
    end: number
    text: string
  }
}

// `path` is the local file a pasted attachment was read from. `server` is the origin of the server whose machine a
// `file:` uri without a path or an `@` mention names a file on, recorded when history or the stash keeps it, and "" for
// an entry written before that. Both stay in the TUI.
export type PromptFile = Types.DeepMutable<PromptInput.FileAttachment> & { path?: string; server?: string }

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

/** Where history and the stash keep the videos they were given as bytes. */
export function promptMediaDirectory(state: string) {
  return path.join(state, "prompt-media")
}

/** The identity history and the stash record a server's files under: its URL's origin, or "" when it has none. */
export function promptServer(url: string | undefined) {
  return (url && URL.parse(url)?.origin) || ""
}

// History and the stash never keep an image's or a video's bytes. One keeps its local file as a `file://` uri, and one
// without a file gets one under `state` now, so an entry written right after a restore has it too. Sending reads it again. A
// server's own file keeps the server it came from, `server` unless it was recalled from another.
export function persistablePrompt(prompt: PromptInfo, state: string, server: string): PromptInfo {
  return {
    ...prompt,
    files: prompt.files?.map((file) => {
      if (isServerFile(file)) return { ...file, server: file.server ?? server }
      const video = /^data:((?:video|image)\/[^;,]+);base64,/.exec(file.uri)
      if (!video) return file
      // A kept file pruned since the bytes were read back is written again from them.
      const gone = file.path && path.dirname(file.path) === promptMediaDirectory(state) && !existsSync(file.path)
      const local =
        (gone ? undefined : file.path) ??
        writeVideo(promptMediaDirectory(state), file.uri.slice(video[0].length), video[1]!)
      return local ? { ...file, uri: pathToFileURL(local).href, path: local } : file
    }),
  }
}

// A `file:` uri without a local path or an `@` mention: a file the server read from its own machine.
function isServerFile(file: PromptFile) {
  return file.uri.startsWith("file:") && !file.path && !file.mention?.text.startsWith("@")
}

// Named for its content, written once. A file that cannot be written keeps its bytes rather than being dropped.
function writeVideo(directory: string, base64: string, mime: string) {
  const bytes = Buffer.from(base64, "base64")
  const file = path.join(directory, Bun.SHA256.hash(bytes, "hex") + keptVideoExtension(mime))
  const temporary = `${file}.${crypto.randomUUID()}.tmp`
  try {
    if (existsSync(file)) {
      touch(file)
      return file
    }
    mkdirSync(directory, { recursive: true })
    writeFileSync(temporary, bytes)
    renameSync(temporary, file)
    return file
  } catch {
    void rm(temporary, { force: true }).catch(() => {})
    return undefined
  }
}

/**
 * Restarts the grace window of each kept video `prompt` names, for a prompt put back in the composer: the stash entry
 * it came from may have been the last to name them.
 */
export function keepPromptMedia(prompt: PromptInfo, state: string) {
  prompt.files?.forEach((file) => {
    if (file.path && path.dirname(file.path) === promptMediaDirectory(state)) touch(file.path)
  })
}

// Long enough for a draft in another window to reach history or the stash.
const PROMPT_MEDIA_GRACE_MS = 24 * 60 * 60 * 1000

function touch(file: string) {
  const now = new Date()
  try {
    utimesSync(file, now, now)
  } catch {}
}

/**
 * Deletes the kept videos that no history or stash entry names. A file is named for its content, so its name in either
 * file's text is a reference. A file written within the grace window may belong to another window's draft and stays,
 * and nothing is deleted when either file cannot be read.
 */
export async function prunePromptMedia(state: string) {
  const directory = promptMediaDirectory(state)
  const names = await readdir(directory).catch(() => [])
  if (names.length === 0) return
  const [history, stash] = await Promise.all(
    ["prompt-history.jsonl", "prompt-stash.jsonl"].map((name) =>
      readText(path.join(state, name)).catch((error) => (error?.code === "ENOENT" ? "" : undefined)),
    ),
  )
  if (history === undefined || stash === undefined) return
  await Promise.all(
    names
      .filter((name) => !history.includes(name) && !stash.includes(name))
      .map(async (name) => {
        const file = path.join(directory, name)
        const info = await stat(file).catch(() => undefined)
        if (!info?.isFile() || Date.now() - info.mtimeMs < PROMPT_MEDIA_GRACE_MS) return
        await rm(file, { force: true }).catch(() => {})
      }),
  )
}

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
  const prompt = input as PromptInfo
  // Every TUI on this machine shares these files, whatever server it talks to, so a server's file keeps where it came
  // from, unknown for an entry written before that was recorded.
  return {
    ...prompt,
    files: prompt.files?.map((file) => (isServerFile(file) ? { ...file, server: file.server ?? "" } : file)),
  }
}

const { use: useHistoryEntries, provider: PromptHistoryProvider } = createSimpleContext({
  name: "PromptHistory",
  init: () => {
    const paths = useTuiPaths()
    const client = useContext(ClientContext)
    const historyPath = path.join(paths.state, "prompt-history.jsonl")
    const loaded = Promise.withResolvers<void>()
    onMount(async () => {
      const lines = parsePromptHistory(await readText(historyPath).catch(() => ""))
      setStore("history", lines)

      // Rewrite valid retained entries to self-heal corruption and enforce the limit.
      if (lines.length > 0)
        writeText(historyPath, lines.map((line) => JSON.stringify(line)).join("\n") + "\n").catch(() => {})
      await prunePromptMedia(paths.state)
      loaded.resolve()
    })

    const [store, setStore] = createStore({ history: [] as PromptHistoryEntry[] })
    let pending = Promise.resolve()

    // Use the same file key and lock directory as the Rust TUI. Trim what the file holds now, never this terminal's
    // cached list, so a full history keeps what other terminals saved since this one loaded. Returns whether it rewrote.
    function persist(entry: PromptHistoryEntry) {
      const result = pending.then(() =>
        Flock.withLock(
          historyPath,
          async () => {
            const text = await readText(historyPath).catch((error) => {
              if (error?.code === "ENOENT") return ""
              throw error
            })
            const entries = parsePromptHistory(text)
            const kept = trimPromptHistory([...entries, entry])
            if (kept.length > entries.length) {
              await appendText(historyPath, JSON.stringify(entry) + "\n")
              return false
            }
            await writeText(historyPath, kept.map((line) => JSON.stringify(line)).join("\n") + "\n")
            return true
          },
          { dir: path.join(paths.state, "locks") },
        ),
      )
      pending = result.then(
        () => undefined,
        () => undefined,
      )
      return result
    }

    return {
      /** Settles once the entries are read and the kept videos none of them name are pruned. */
      loaded: loaded.promise,
      // Recall skips an entry repeating the one before it, whatever session each was sent to.
      entries(sessionID: string | undefined) {
        const scoped = sessionID ? store.history.filter((entry) => entry.sessionID === sessionID) : store.history
        return scoped.filter(
          (entry, index) =>
            index === 0 ||
            !isDuplicateEntry({ ...scoped[index - 1]!, sessionID: undefined }, { ...entry, sessionID: undefined }),
        )
      },
      /** Returns once the entry is written, and the kept videos it no longer names are pruned. */
      append(sessionID: string | undefined, item: PromptInfo) {
        const entry: PromptHistoryEntry = {
          ...structuredClone(persistablePrompt(unwrap(item), paths.state, promptServer(client?.url))),
          sessionID,
        }
        if (isDuplicateEntry(store.history.at(-1), entry)) return Promise.resolve()
        setStore(
          produce((draft) => {
            draft.history.push(entry)
            const retained = trimPromptHistory(draft.history)
            if (retained.length !== draft.history.length) draft.history = retained
          }),
        )

        return persist(entry)
          .then(async (rewritten) => {
            if (rewritten) await prunePromptMedia(paths.state)
          })
          .catch(() => {})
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
    loaded: history.loaded,
    // A home submit records the prompt under the session it creates.
    append(target: string | undefined, item: PromptInfo) {
      reset()
      return history.append(target, item)
    },
  }
}
