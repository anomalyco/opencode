import { describe, expect, test } from "bun:test"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionContextPrune } from "@opencode/core/session/context-prune"
import { Schema } from "effect"

const decode = (value: Record<string, unknown> & { id: string }) =>
  Schema.decodeUnknownSync(SessionMessage.Info)({
    ...value,
    id: value.id.startsWith("msg_") ? value.id : `msg_${value.id}`,
  })
const time = { created: 1 }
const model = { providerID: "test", id: "m" }
const user = (id: string, text: string) =>
  decode({ id, type: "user", time, text, files: [], agents: [], skills: [] })
const idle = (id: string) => decode({ id, type: "idle", time, outcome: "succeeded" })
const assistant = (id: string, content: unknown[], extra: Record<string, unknown> = {}) =>
  decode({ id, type: "assistant", time: { created: 1, completed: 2 }, agent: "build", model, content, ...extra })

const toolPart = (id: string, name: string) => ({
  type: "tool",
  id,
  name,
  state: {
    status: "completed",
    input: {},
    content: [{ type: "text", text: `${name} output` }],
  },
  time: { created: 1, ran: 1, completed: 2 },
})

const spec = (input: Partial<Parameters<typeof SessionContextPrune.apply>[1]> = {}) => ({
  startID: null,
  endID: null,
  keep: null,
  prune: null,
  ...input,
})

describe("SessionContextPrune", () => {
  test("classifies message and assistant part types", () => {
    expect(SessionContextPrune.messageTags(user("u", "hi"))).toEqual(["user"])
    const assistantMessage = assistant("a", [
      { type: "text", text: "t" },
      { type: "reasoning", text: "r" },
      toolPart("c1", "question"),
      toolPart("c2", "skill"),
    ])
    if (assistantMessage.type !== "assistant") throw new Error("expected assistant")
    expect(assistantMessage.content.map((part) => SessionContextPrune.partTags(part))).toEqual([
      ["assistant", "assistant.text"],
      ["assistant", "assistant.reasoning"],
      ["assistant", "assistant.tool", "assistant.tool:question"],
      ["assistant", "assistant.tool", "assistant.tool:skill"],
    ])
  })

  test("keep/prune null and empty-array semantics differ", () => {
    const messages = [
      user("u1", "hi"),
      assistant("a1", [
        { type: "reasoning", text: "thinking" },
        { type: "text", text: "visible" },
        toolPart("c1", "read"),
      ]),
      idle("i1"),
    ]
    // keep: null / prune: null -> lists inactive, nothing changes.
    expect(SessionContextPrune.apply(messages, spec())).toBe(messages)
    // keep: [] -> keeps nothing in range.
    expect(SessionContextPrune.apply(messages, spec({ keep: [] }))).toEqual([])
    // prune: [] -> active but matches nothing, everything survives.
    expect(SessionContextPrune.apply(messages, spec({ prune: [] }))).toBe(messages)
    // keep only assistant.text + non-assistant types; prune nothing.
    const kept = SessionContextPrune.apply(
      messages,
      spec({ keep: ["user", "idle", "assistant.text"] }),
    )
    expect(kept.map((message) => message.type)).toEqual(["user", "assistant", "idle"])
    const keptAssistant = kept.find((message) => message.type === "assistant")
    expect(keptAssistant?.type === "assistant" && keptAssistant.content.map((part) => part.type)).toEqual(["text"])
    // keep matches but prune also matches -> dropped.
    const pruned = SessionContextPrune.apply(
      messages,
      spec({ keep: ["assistant.text", "assistant.tool:read"], prune: ["assistant.tool"] }),
    )
    const prunedAssistant = pruned.find((message) => message.type === "assistant")
    expect(prunedAssistant?.type === "assistant" && prunedAssistant.content.map((part) => part.type)).toEqual(["text"])
  })

  test("applies only the half-open range and strips step usage inside it", () => {
    const messages = [
      user("u1", "first"),
      assistant("a1", [{ type: "text", text: "one" }], {
        tokens: { input: 10, output: 2, reasoning: 0, cache: { read: 0, write: 0 } },
        cost: 0.5,
      }),
      user("u2", "second"),
      assistant("a2", [{ type: "text", text: "two" }], {
        tokens: { input: 20, output: 3, reasoning: 0, cache: { read: 0, write: 0 } },
      }),
    ]
    const result = SessionContextPrune.apply(
      messages,
      spec({
        startID: SessionMessage.ID.make("msg_u1"),
        endID: SessionMessage.ID.make("msg_u2"),
        keep: ["user", "assistant.text"],
      }),
    )
    const first = result.find((message) => message.id === "msg_a1")
    const second = result.find((message) => message.id === "msg_a2")
    expect(first?.type === "assistant" ? first.tokens : "missing").toBeUndefined()
    expect(first?.type === "assistant" ? first.cost : "missing").toBeUndefined()
    expect(second).toBe(messages[3]!)
    expect(result.map((message) => String(message.id))).toEqual(["msg_u1", "msg_a1", "msg_u2", "msg_a2"])

    // Missing anchors fail safe without changing the input.
    expect(
      SessionContextPrune.apply(messages, spec({ startID: SessionMessage.ID.make("msg_missing"), keep: [] })),
    ).toBe(messages)
    expect(
      SessionContextPrune.apply(messages, spec({ endID: SessionMessage.ID.make("msg_missing"), keep: [] })),
    ).toBe(messages)
  })

  test("keeps question and skill tool calls with the current keep list", () => {
    const messages = [
      assistant("a1", [
        { type: "reasoning", text: "thinking" },
        { type: "text", text: "narrating" },
        toolPart("c1", "read"),
        toolPart("c2", "question"),
        toolPart("c3", "skill"),
      ]),
    ]
    const result = SessionContextPrune.apply(
      messages,
      spec({
        keep: [
          "user",
          "idle",
          "assistant.text",
          "assistant.tool:question",
          "assistant.tool:skill",
        ],
      }),
    )
    const message = result[0]
    expect(message?.type).toBe("assistant")
    if (message?.type === "assistant") {
      expect(message.content.map((part) => (part.type === "tool" ? part.name : part.type))).toEqual([
        "text",
        "question",
        "skill",
      ])
    }
  })
})
