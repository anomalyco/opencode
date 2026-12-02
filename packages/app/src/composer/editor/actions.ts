import { batch, untrack, type Accessor } from "solid-js"
import type { SetStoreFunction, Store } from "solid-js/store"
import type {
  ComposerAgentPart,
  ComposerAttachmentMentionPart,
  ComposerFilePart,
  ComposerSkillPart,
  ComposerSessionPart,
  ComposerPersistedState,
  ComposerPrompt,
} from "../types"
import { isAttachment, promptLength } from "../prompt-parts"

type ComposerStateStore = [
  Store<ComposerPersistedState> | Accessor<Store<ComposerPersistedState>>,
  SetStoreFunction<ComposerPersistedState>,
]

export type ComposerStateStoreInput = ComposerStateStore | Accessor<ComposerStateStore>

export function createComposerEditorActions(input: ComposerStateStoreInput) {
  // oxlint-disable-next-line anti-slop/no-runtime-typeof -- this typed union explicitly accepts either a store tuple or an accessor
  const tuple = () => (typeof input === "function" ? input() : input)

  const store = () => {
    const value = tuple()[0]

    // oxlint-disable-next-line anti-slop/no-runtime-typeof -- resolve the accessor branch of the typed store union
    return typeof value === "function" ? value() : value
  }

  const setStore = () => tuple()[1]

  return {
    get state() {
      return store()
    },
    setPrompt(prompt: ComposerPrompt, cursor?: number) {
      // Persisted setters encode on every call, even inside a reactive batch, so prompt and cursor go in one write.
      batch(() => setStore()(cursor === undefined ? { prompt } : { prompt, cursor }))
    },
    setCursor(cursor: number) {
      if (untrack(() => store().cursor) === cursor) return
      setStore()("cursor", cursor)
    },
    setMode(mode: "normal" | "shell") {
      if (untrack(() => (store().mode ?? "normal") === mode)) return
      setStore()("mode", mode)
    },
    setText(content: string) {
      batch(() =>
        setStore()((state) => ({
          prompt: [{ type: "text", content, start: 0, end: content.length }, ...state.prompt.filter(isAttachment)],
          cursor: content.length,
        })),
      )
    },
    addText(content: string) {
      const cursor = store().cursor ?? promptLength(store().prompt)
      batch(() =>
        setStore()((state) => ({
          prompt: insertText(state.prompt, cursor, content),
          cursor: cursor + content.length,
        })),
      )
    },
    // Removes `content` from just before the cursor, when it is there, leaving every other part as it was.
    removeTextBefore(content: string) {
      const cursor = store().cursor ?? promptLength(store().prompt)
      const prompt = removeTextBefore(store().prompt, cursor, content)

      if (!prompt) return
      batch(() => setStore()({ prompt, cursor: cursor - content.length }))
    },
    removeContext(key: string) {
      setStore()("context", "items", (items) => items.filter((item) => item.key !== key))
    },
    addMention(
      mention:
        | ComposerFilePart
        | ComposerAgentPart
        | ComposerSkillPart
        | ComposerSessionPart
        | ComposerAttachmentMentionPart,
      range?: { start: number; end: number },
    ) {
      const prompt = withOffsets(store().prompt)
      const length = promptLength(prompt)
      const end = range?.end ?? Math.min(store().cursor ?? length, length)

      const part = prompt.find(
        (item): item is Extract<ComposerPrompt[number], { type: "text" }> =>
          item.type === "text" && end >= item.start && end <= item.end,
      )

      const index = part ? part.content.slice(0, end - part.start).lastIndexOf("@") : -1
      const start = range?.start ?? (part && index >= 0 ? part.start + index : end)
      setStore()("prompt", insertMention(prompt, start, end, mention))
      setStore()("cursor", start + mention.content.length + 1)
    },
    removeAttachment(id: string) {
      setStore()("prompt", (parts) => {
        const remaining = parts.filter((part) => !isAttachment(part) || part.id !== id)

        if (!remaining.some((part) => part.type === "attachment" && part.attachmentID === id)) return remaining

        return withOffsets(
          mergeAdjacentText(
            remaining.map((part) =>
              part.type === "attachment" && part.attachmentID === id
                ? { type: "text" as const, content: part.content, start: 0, end: 0 }
                : part,
            ),
          ),
        )
      })
    },
  }
}

function insertText(prompt: ComposerPrompt, cursor: number, content: string): ComposerPrompt {
  let position = 0
  let inserted = false

  const parts = prompt.flatMap<ComposerPrompt[number]>((part) => {
    if (isAttachment(part)) return [part]
    const start = position
    position += part.content.length

    if (inserted) return [part]

    if (part.type === "text" && cursor >= start && cursor <= position) {
      inserted = true
      const offset = cursor - start

      return [{ ...part, content: part.content.slice(0, offset) + content + part.content.slice(offset) }]
    }

    if (cursor > start) return [part]
    inserted = true

    return [{ type: "text", content, start: 0, end: 0 }, part]
  })

  if (!inserted) parts.push({ type: "text", content, start: 0, end: 0 })

  return withOffsets(parts)
}

function removeTextBefore(prompt: ComposerPrompt, cursor: number, content: string): ComposerPrompt | undefined {
  const parts = withOffsets(prompt)
  const index = parts.findIndex((item) => item.type === "text" && cursor > item.start && cursor <= item.end)
  const part = parts[index]

  if (!part || isAttachment(part) || !part.content.slice(0, cursor - part.start).endsWith(content)) return
  const offset = cursor - part.start
  const next = { ...part, content: part.content.slice(0, offset - content.length) + part.content.slice(offset) }

  return withOffsets(parts.map((item, position) => (position === index ? next : item)))
}

function insertMention(
  prompt: ComposerPrompt,
  start: number,
  end: number,
  mention:
    | ComposerFilePart
    | ComposerAgentPart
    | ComposerSkillPart
    | ComposerSessionPart
    | ComposerAttachmentMentionPart,
): ComposerPrompt {
  let position = 0
  let inserted = false

  const parts = prompt.flatMap<ComposerPrompt[number]>((part) => {
    if (isAttachment(part)) return [part]
    const partStart = position
    position += part.content.length

    if (inserted) return [part]

    if (part.type === "text" && start >= partStart && end <= position) {
      inserted = true
      const before = part.content.slice(0, start - partStart)
      const after = part.content.slice(end - partStart)

      return [
        ...(before ? [{ type: "text" as const, content: before, start: 0, end: 0 }] : []),
        mention,
        { type: "text" as const, content: ` ${after}`, start: 0, end: 0 },
      ]
    }

    if (start !== end || start > partStart) return [part]
    inserted = true

    return [mention, { type: "text", content: " ", start: 0, end: 0 }, part]
  })

  if (!inserted && start === end) parts.push(mention, { type: "text", content: " ", start: 0, end: 0 })

  return withOffsets(parts)
}

function mergeAdjacentText(prompt: ComposerPrompt): ComposerPrompt {
  return prompt.reduce<ComposerPrompt>((merged, part) => {
    const previous = merged.at(-1)

    if (part.type === "text" && previous?.type === "text") {
      merged[merged.length - 1] = { ...previous, content: previous.content + part.content }

      return merged
    }

    merged.push(part)

    return merged
  }, [])
}

function withOffsets(prompt: ComposerPrompt): ComposerPrompt {
  let offset = 0

  return prompt.map((part) => {
    if (isAttachment(part)) return part
    const next = { ...part, start: offset, end: offset + part.content.length }
    offset = next.end

    return next
  })
}
