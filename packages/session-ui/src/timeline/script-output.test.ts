import { describe, expect, test } from "bun:test"
import type { SessionMessageInfo } from "@opencode/client/promise"
import { storyTool } from "../storybook/current-session-scenarios"
import { changesAfter, scriptOutputLayout } from "./script-output"
import { TimelineRow } from "./timeline-row"

const messages = new Map<string, SessionMessageInfo>([
  [
    "msg_a",
    {
      id: "msg_a",
      type: "assistant",
      agent: "build",
      model: { id: "model", providerID: "provider" },
      time: { created: 1 },
      content: [storyTool("script", "execute", "completed", { code: "…" }, { output: "ok" })],
    },
  ],
])

// The script's row, then its changes drawn as cards in the row after it, as Detailed places them.
const rows = [
  new TimelineRow.AssistantPart({
    userMessageID: "msg_u",
    group: { key: "part:msg_a:script", type: "part", ref: { messageID: "msg_a", partID: "script" } },
    previousAssistantPart: false,
  }),
  new TimelineRow.AssistantPart({
    userMessageID: "msg_u",
    group: {
      key: "part:msg_a:script:file:0:a.ts",
      type: "file",
      refs: [
        { messageID: "msg_a", partID: "script:file:0:a.ts" },
        { messageID: "msg_a", partID: "script:file:1:b.ts" },
      ],
    },
    previousAssistantPart: true,
    spacing: "tool",
  }),
]

// Changes grouped into a summary row with other edits, as Quiet places them, which the row may draw closed.
const grouped = [
  rows[0]!,
  new TimelineRow.AssistantPart({
    userMessageID: "msg_u",
    group: {
      key: "context:msg_a:script:file:0:a.ts",
      type: "context",
      refs: [
        { messageID: "msg_a", partID: "script:file:0:a.ts" },
        { messageID: "msg_a", partID: "script:file:1:b.ts" },
      ],
    },
    previousAssistantPart: true,
    spacing: "tool",
  }),
]

// The script and its changes as items of one group, as Compact places them.
const together = [
  new TimelineRow.AssistantPart({
    userMessageID: "msg_u",
    group: {
      key: "context:msg_a:script",
      type: "context",
      refs: [
        { messageID: "msg_a", partID: "script" },
        { messageID: "msg_a", partID: "script:file:0:a.ts" },
        { messageID: "msg_a", partID: "script:file:1:b.ts" },
      ],
    },
    previousAssistantPart: false,
  }),
]

const cards = (refs: string[]) =>
  new TimelineRow.AssistantPart({
    userMessageID: "msg_u",
    group: {
      key: `part:msg_a:${refs[0]}`,
      type: "file",
      refs: refs.map((partID) => ({ messageID: "msg_a", partID })),
    },
    previousAssistantPart: true,
    spacing: "tool",
  })

// Shell grouped, edits separate: the script closes an activity group, and its changes are the cards after it.
const inGroup = [
  new TimelineRow.AssistantPart({
    userMessageID: "msg_u",
    group: {
      key: "context:msg_a:shell",
      type: "context",
      refs: [
        { messageID: "msg_a", partID: "shell" },
        { messageID: "msg_a", partID: "script" },
      ],
    },
    previousAssistantPart: false,
  }),
  cards(["script:file:0:a.ts", "script:file:1:b.ts"]),
]

// Shell hidden, edits separate: another row stands right above the changes of a script that is hidden.
const hidden = [
  new TimelineRow.AssistantPart({
    userMessageID: "msg_u",
    group: { key: "part:msg_a:thought", type: "part", ref: { messageID: "msg_a", partID: "thought" } },
    previousAssistantPart: false,
  }),
  cards(["script:file:0:a.ts", "script:file:1:b.ts"]),
]

// A direct patch right after the script joins its changes in one row of cards.
const withPatch = [rows[0]!, cards(["script:file:0:a.ts", "script:file:1:b.ts", "patch"])]

describe("scriptOutputLayout", () => {
  test("moves a script's Output after its last change in the flat layout", () => {
    const layout = scriptOutputLayout(rows, messages, true)

    expect([...layout.afterChanges]).toEqual(["script"])
    expect([...layout.outputAfter.keys()]).toEqual(["msg_a:script:file:1:b.ts"])
  })

  test("keeps a script's Output under its steps when its changes are grouped into a summary row", () => {
    const layout = scriptOutputLayout(grouped, messages, true)

    expect(layout.afterChanges.size).toBe(0)
    expect(layout.outputAfter.size).toBe(0)
    expect(TimelineRow.scriptChanges(grouped[1]!)).toBe(false)
  })

  test("moves a script's Output after its last change when they share its group", () => {
    const layout = scriptOutputLayout(together, messages, true)

    expect([...layout.afterChanges]).toEqual(["script"])
    expect([...layout.outputAfter.keys()]).toEqual(["msg_a:script:file:1:b.ts"])
  })

  test("moves nothing without the flat layout", () => {
    const layout = scriptOutputLayout(rows, messages, false)

    expect(layout.afterChanges.size).toBe(0)
    expect(layout.outputAfter.size).toBe(0)
  })

  test("in the New timeline, keeps the Output of a script inside a group under its steps", () => {
    const layout = scriptOutputLayout(inGroup, messages, true, "next")

    expect(layout.afterChanges.size).toBe(0)
    expect(layout.outputAfter.size).toBe(0)
    expect([...scriptOutputLayout(inGroup, messages, true).afterChanges]).toEqual(["script"])
  })

  test("in the New timeline, moves a script's Output after its changes when a direct patch joins their row", () => {
    const layout = scriptOutputLayout(withPatch, messages, true, "next")

    expect([...layout.afterChanges]).toEqual(["script"])
    expect([...layout.outputAfter.keys()]).toEqual(["msg_a:script:file:1:b.ts"])
    expect(scriptOutputLayout(withPatch, messages, true).afterChanges.size).toBe(0)
  })
})

describe("changesAfter", () => {
  test("reads a script's changes from the row of cards after its own row", () => {
    expect(changesAfter(rows[0]!, rows[1]).map((ref) => ref.partID)).toEqual([
      "script:file:0:a.ts",
      "script:file:1:b.ts",
    ])
    expect(changesAfter(withPatch[0]!, withPatch[1]).map((ref) => ref.partID)).toEqual([
      "script:file:0:a.ts",
      "script:file:1:b.ts",
    ])
  })

  test("reads none for a script inside a group, or for another row above a hidden script's changes", () => {
    expect(changesAfter(inGroup[0]!, inGroup[1])).toEqual([])
    expect(changesAfter(hidden[0]!, hidden[1])).toEqual([])
    expect(changesAfter(rows[1]!, undefined)).toEqual([])
  })
})
