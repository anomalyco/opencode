import { describe, expect, test } from "bun:test"
import type { Prompt } from "@/composer/state"
import {
  prependHistoryEntry,
  removeHistoryEntry,
  sessionHistoryEntries,
  type PromptHistoryComment,
  type PromptHistoryEntry,
} from "./entry"

const DEFAULT_PROMPT: Prompt = [{ type: "text", content: "", start: 0, end: 0 }]

const text = (value: string): Prompt => [{ type: "text", content: value, start: 0, end: value.length }]

const comment = (id: string, value = "note"): PromptHistoryComment => ({
  id,
  path: "src/a.ts",
  selection: { start: 2, end: 4 },
  comment: value,
  time: 1,
  origin: "review",
  preview: "const a = 1",
})

const attached = (index: number): Prompt => [
  ...text(`shot ${index}`),
  index % 2
    ? { type: "image", id: `img${index}`, filename: "a.png", mime: "image/png", blob: { id: `h${index}`, url: "" } }
    : { type: "path", id: `att${index}`, filename: "a.mp4", mime: "video/mp4", path: `/tmp/${index}.mp4` },
]

const send = (entries: PromptHistoryEntry[], sends: [session: string, prompt: Prompt][]) =>
  sends.reduce((list, [session, prompt]) => prependHistoryEntry(list, prompt, [], session), entries)

const prompts = (entries: PromptHistoryEntry[]) => entries.map((entry) => entry.prompt)

describe("Composer history", () => {
  test("prependHistoryEntry skips empty prompt, and a repeat of the newest entry sent to the same session", () => {
    const first = prependHistoryEntry([], DEFAULT_PROMPT, [], "ses_a")
    expect(first).toEqual([])

    const commentsOnly = prependHistoryEntry([], DEFAULT_PROMPT, [comment("c1")], "ses_a")
    expect(commentsOnly).toHaveLength(1)

    const withOne = prependHistoryEntry([], text("hello"), [], "ses_a")
    expect(withOne).toHaveLength(1)

    const deduped = prependHistoryEntry(withOne, text("hello"), [], "ses_a")
    expect(deduped).toBe(withOne)

    const dedupedComments = prependHistoryEntry(commentsOnly, DEFAULT_PROMPT, [comment("c1")], "ses_a")
    expect(dedupedComments).toBe(commentsOnly)

    expect(prependHistoryEntry(withOne, text("hello"), [], "ses_b")).toHaveLength(2)
  })

  test("a prompt repeated after another session's is recorded again, so recall keeps the order it was sent in", () => {
    const entries = send(
      [],
      [
        ["ses_a", text("continue")],
        ["ses_b", text("fix tests")],
        ["ses_a", text("continue")],
      ],
    )

    expect(prompts(sessionHistoryEntries(entries, undefined))).toEqual([
      text("continue"),
      text("fix tests"),
      text("continue"),
    ])
    expect(prompts(sessionHistoryEntries(entries, "ses_a"))).toEqual([text("continue")])
  })

  test("a prompt sent to two sessions in a row is recalled once across sessions and once in each session", () => {
    const entries = send(
      [],
      [
        ["ses_a", text("hello")],
        ["ses_b", text("hello")],
      ],
    )

    expect(prompts(sessionHistoryEntries(entries, undefined))).toEqual([text("hello")])
    expect(prompts(sessionHistoryEntries(entries, "ses_a"))).toEqual([text("hello")])
    expect(prompts(sessionHistoryEntries(entries, "ses_b"))).toEqual([text("hello")])
  })

  test("the entries recalled for a session are only its own, and without a session every session's", () => {
    const legacy = { prompt: text("sent before entries named their session"), comments: [] }

    const entries = send(
      [legacy],
      [
        ["ses_a", text("a1")],
        ["ses_b", text("b1")],
        ["ses_a", text("a2")],
      ],
    )

    expect(prompts(sessionHistoryEntries(entries, "ses_a"))).toEqual([text("a2"), text("a1")])
    expect(prompts(sessionHistoryEntries(entries, "ses_b"))).toEqual([text("b1")])
    expect(prompts(sessionHistoryEntries(entries, "ses_new"))).toEqual([])
    expect(prompts(sessionHistoryEntries(entries, undefined))).toEqual([
      text("a2"),
      text("b1"),
      text("a1"),
      legacy.prompt,
    ])
  })

  test("removeHistoryEntry drops the entry recorded for a prompt in its session and leaves others alone", () => {
    const image: Prompt = [
      { type: "text", content: "look", start: 0, end: 4 },
      { type: "image", id: "img", filename: "big.png", mime: "image/png", blob: { id: "hash", url: "" } },
    ]

    const earlier = prependHistoryEntry([], text("earlier"), [], "ses_a")
    const entries = prependHistoryEntry(earlier, image, [comment("c1")], "ses_a")
    expect(entries).toHaveLength(2)

    const untouched = removeHistoryEntry(entries, text("never sent"), [], "ses_a")
    expect(untouched).toBe(entries)

    const withoutComments = removeHistoryEntry(entries, image, [], "ses_a")
    expect(withoutComments).toBe(entries)

    expect(removeHistoryEntry(entries, image, [comment("c1")], "ses_b")).toBe(entries)

    const removed = removeHistoryEntry(entries, image, [comment("c1")], "ses_a")
    expect(removed).toEqual(earlier)

    const shared = prependHistoryEntry(earlier, text("earlier"), [], "ses_b")
    expect(removeHistoryEntry(shared, text("earlier"), [], "ses_b")).toEqual(earlier)
  })

  test("prependHistoryEntry keeps 100 recent entries and up to 100 older attachment-free ones", () => {
    const sent = Array.from({ length: 300 }, (_, index) => (index % 3 ? text(`prompt ${index}`) : attached(index)))
    const newest = sent.toReversed()

    // Six sessions of 50 each, so no session reaches its own limit.
    const mixed = send(
      [],
      sent.map((prompt, index): [string, Prompt] => [`ses_${index % 6}`, prompt]),
    )

    expect(prompts(mixed.slice(0, 100))).toEqual(newest.slice(0, 100))
    expect(prompts(mixed.slice(100))).toEqual(
      newest
        .slice(100)
        .filter((prompt) => prompt.length === 1)
        .slice(0, 100),
    )
  })

  test("a busy session keeps its newest 50 entries and pushes out no other session's", () => {
    const legacy = Array.from({ length: 60 }, (_, index) => ({ prompt: text(`legacy ${index}`), comments: [] }))

    const other = send(legacy, [
      ["ses_other", text("other")],
      ["ses_other", attached(1)],
    ])

    const busy = Array.from({ length: 120 }, (_, index) => text(`busy ${index}`))

    const entries = send(
      other,
      busy.map((prompt): [string, Prompt] => ["ses_busy", prompt]),
    )

    expect(prompts(sessionHistoryEntries(entries, "ses_busy"))).toEqual(busy.toReversed().slice(0, 50))
    // Still inside the 100 newest entries, so it keeps its attachment.
    expect(prompts(sessionHistoryEntries(entries, "ses_other"))).toEqual([attached(1), text("other")])
    // Entries that name no session share no session's limit.
    expect(entries.slice(52)).toEqual(legacy)
  })

  test("insertion isolates canonical entries from source mutations", () => {
    const prompt: Prompt = [
      {
        type: "file",
        path: "src/a.ts",
        content: "@src/a.ts",
        start: 0,
        end: 9,
        selection: { startLine: 1, startChar: 0, endLine: 2, endChar: 0 },
      },
    ]

    const comments = [comment("c1")]
    const entries = prependHistoryEntry([], prompt, comments, "ses_a")
    const stored = entries[0]

    if (prompt[0]?.type !== "file" || stored?.prompt[0]?.type !== "file") throw new Error("expected file")
    prompt[0].selection!.startLine = 9
    comments[0].selection.start = 9

    expect(stored.prompt[0].selection?.startLine).toBe(1)
    expect(stored.comments[0]?.selection.start).toBe(2)
  })
})
