import { describe, expect, test } from "bun:test"
import { DateTime } from "effect"
import { Agent } from "@opencode/schema/agent"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
import { Skill } from "@opencode/schema/skill"
import { SessionMessage } from "../src/session/message.js"
import { checkpoint, content, fingerprint, splitInput } from "../src/session/acp/history.js"
import { toLLMMessages } from "../src/session/runner/to-llm-message.js"

const model = Model.Ref.make({ providerID: Provider.ID.antigravity, id: Model.ID.make("gemini-4-neon") })

function userMessage(text: string): SessionMessage.Info {
  return {
    type: "user",
    id: SessionMessage.ID.create(),
    time: { created: DateTime.makeUnsafe(1) },
    text,
  }
}

describe("ACP history handoff", () => {
  test("preserves API message metadata on a model with the Antigravity provider ID", () => {
    const reply = SessionMessage.Assistant.make({
      id: SessionMessage.ID.create(),
      type: "assistant",
      agent: Agent.ID.make("build"),
      model,
      finish: "stop",
      time: { created: DateTime.makeUnsafe(1) },
      content: [SessionMessage.AssistantText.make({ type: "text", text: "answer", native: { signature: "kept" } })],
    })
    expect(toLLMMessages([reply], model)[0]?.content).toEqual([
      { type: "text", text: "answer", native: { antigravity: { signature: "kept" } } },
    ])
  })

  test("restores pre-descriptor Antigravity history without lending its cursor to another backend", () => {
    const prior = [userMessage("remember this")]
    const id = SessionMessage.ID.create()
    const content = [SessionMessage.AssistantText.make({ type: "text", text: "remembered" })]
    const mapping = { sessionId: "same-remote-id", cursor: id }
    const reply = SessionMessage.Assistant.make({
      id,
      type: "assistant",
      agent: Agent.ID.make("build"),
      model,
      finish: "stop",
      time: { created: DateTime.makeUnsafe(1) },
      content,
      native: {
        acp: {
          ...mapping,
          openCodeSessionID: "local",
          cwd: "/repo",
          legacy: true,
          prefix: fingerprint(prior),
          reply: fingerprint(content),
        },
      },
    })
    const history = [...prior, reply]
    expect(checkpoint(history, Provider.ID.antigravity, "/repo", "local", mapping)?.offset).toBe(2)
    expect(checkpoint(history, "fixed-agent", "/repo", "local", mapping)).toBeUndefined()
  })

  test("bounds oversized prior history to the newest entries and keeps the current user request intact", () => {
    const history = [
      userMessage(`oldest-entry ${"a".repeat(2_000)}`),
      userMessage(`middle-entry ${"b".repeat(600)}`),
      userMessage("latest-prior-entry"),
    ]
    const current = [userMessage("current-user-question")]
    const result = content(history, current, model, false, { maxHistoryBytes: 900 })
    const historyBlocks = result.blocks.slice(0, result.currentOffset)
    const currentBlocks = result.blocks.slice(result.currentOffset)

    expect(historyBlocks[0]).toEqual({
      type: "text",
      text: expect.stringContaining("omitted to fit ACP prompt size limit"),
    })
    const payload = historyBlocks[1]
    expect(payload?.type).toBe("text")
    if (payload?.type !== "text") throw new Error("expected text history payload")
    expect(Buffer.byteLength(payload.text, "utf8")).toBeLessThanOrEqual(900)
    expect(payload.text).toContain("latest-prior-entry")
    expect(payload.text).not.toContain("oldest-entry")
    expect(currentBlocks).toEqual([{ type: "text", text: "current-user-question" }])
  })

  test("trims oversized individual parts and enforces the default 32 KB ceiling", () => {
    const history = Array.from({ length: 40 }, (_, index) => userMessage(`turn-${index}: ${"x".repeat(4_000)}`))
    const current = [userMessage("must-survive-after-huge-history")]
    const result = content(history, current, model, false)
    const payload = result.blocks[1]
    expect(payload?.type).toBe("text")
    if (payload?.type !== "text") throw new Error("expected text history payload")
    expect(Buffer.byteLength(payload.text, "utf8")).toBeLessThanOrEqual(32_000)
    expect(payload.text).toContain("turn-39:")
    expect(payload.text).toContain("truncated")
    expect(payload.text).not.toContain("turn-0:")
    expect(result.blocks.slice(result.currentOffset)).toEqual([
      { type: "text", text: "must-survive-after-huge-history" },
    ])
  })

  test("preserves local PDF path notes while still rejecting unlocated inline binaries", () => {
    const localPdf: SessionMessage.Info = {
      type: "user",
      id: SessionMessage.ID.create(),
      time: { created: DateTime.makeUnsafe(1) },
      text: "read this pdf",
      files: [
        {
          name: "spec.pdf",
          mime: "application/pdf",
          data: Buffer.from("%PDF-1.4").toString("base64"),
          source: { type: "uri", uri: "file:///tmp/spec.pdf" },
        },
      ],
    }
    const localResult = content([], [localPdf], model, true)
    expect(localResult.blocks).toEqual([
      { type: "text", text: "read this pdf" },
      { type: "text", text: "Attached file: /tmp/spec.pdf" },
      {
        type: "text",
        text: "(spec.pdf [application/pdf] was not inlined for ACP; inspect the file at the path above if needed.)",
      },
    ])

    const inlinePdf: SessionMessage.Info = {
      type: "user",
      id: SessionMessage.ID.create(),
      time: { created: DateTime.makeUnsafe(1) },
      text: "read inline pdf",
      files: [
        {
          name: "inline.pdf",
          mime: "application/pdf",
          data: Buffer.from("%PDF-1.4").toString("base64"),
          source: { type: "inline" },
        },
      ],
    }
    expect(() => content([], [inlinePdf], model, true)).toThrow("ACP agent cannot accept attachment inline.pdf")

    // Only the request being sent fails: once it is history, the attachment is named, not sent.
    const pasted: SessionMessage.Info = {
      ...inlinePdf,
      text: "what is in this screenshot",
      files: [
        {
          name: "paste.png",
          mime: "image/png",
          data: Buffer.from("png").toString("base64"),
          source: { type: "inline" },
        },
      ],
    }
    expect(() => content([], [pasted], model, false)).toThrow("ACP agent cannot accept attachment paste.png")
    const next = content([pasted, inlinePdf], [userMessage("continue")], model, false)
    expect(next.blocks.slice(0, next.currentOffset)).toContainEqual({
      type: "text",
      text: expect.stringContaining('{"type":"attachment","name":"paste.png","mime":"image/png"}'),
    })
    expect(next.blocks.slice(next.currentOffset)).toEqual([{ type: "text", text: "continue" }])
  })

  test("preserves oversized multi-byte Chinese compaction checkpoints within the UTF-8 byte budget", () => {
    const chineseSummary = "中文摘要内容".repeat(2_000) // 12,000 chars = 36,000 UTF-8 bytes (> 32 KB)
    const checkpointMessage: SessionMessage.Info = {
      type: "compaction",
      id: SessionMessage.ID.create(),
      time: { created: DateTime.makeUnsafe(1) },
      reason: "manual",
      status: "completed",
      summary: chineseSummary,
      model,
    }
    const result = content([checkpointMessage], [userMessage("next question")], model, false)
    const payload = result.blocks[1]
    expect(payload?.type).toBe("text")
    if (payload?.type !== "text") throw new Error("expected text history payload")
    expect(Buffer.byteLength(payload.text, "utf8")).toBeLessThanOrEqual(32_000)
    expect(payload.text).toContain("<conversation-checkpoint>")
    expect(payload.text).toContain("中文摘要内容")
    expect(payload.text).toContain("truncated")
  })

  test("curates OpenCode instructions and skills while passing local binary and text attachments directly", () => {
    const systemMessage: SessionMessage.Info = {
      type: "system",
      id: SessionMessage.ID.create(),
      time: { created: DateTime.makeUnsafe(1) },
      text: "INTERNAL OPENCODE SYSTEM DELTA",
    }
    const priorUser: SessionMessage.Info = {
      type: "user",
      id: SessionMessage.ID.create(),
      time: { created: DateTime.makeUnsafe(2) },
      text: "earlier prompt",
      skills: [{ id: "review" as never, name: "code-review" as never, text: "HUGE OLD SKILL BODY" }],
      files: [
        {
          name: "notes.txt",
          mime: "text/plain",
          data: Buffer.from("SECRET PRIOR TEXT BODY").toString("base64"),
          source: { type: "uri", uri: "file:///tmp/notes.txt" },
        },
      ],
    }
    const currentUser: SessionMessage.Info = {
      type: "user",
      id: SessionMessage.ID.create(),
      time: { created: DateTime.makeUnsafe(3) },
      text: "current prompt",
      skills: [{ id: "pr" as never, name: "pull-request" as never, text: "<skill_content>PR RULES</skill_content>" }],
      files: [
        {
          name: "archive.zip",
          mime: "application/zip",
          data: Buffer.from("PK").toString("base64"),
          source: { type: "uri", uri: "file:///tmp/archive.zip" },
        },
        {
          name: "config.json",
          mime: "application/json",
          data: Buffer.from('{"ok":true}').toString("base64"),
          source: { type: "inline" },
        },
      ],
    }
    const result = content([systemMessage, priorUser], [currentUser], model, false, {
      instructions: "Project AGENTS.md rules",
    })
    const priorText = result.blocks
      .slice(0, result.currentOffset)
      .map((block) => (block.type === "text" ? block.text : ""))
      .join("\n")
    expect(priorText).toContain("Project AGENTS.md rules")
    expect(priorText).not.toContain("INTERNAL OPENCODE SYSTEM DELTA")
    expect(priorText).not.toContain("HUGE OLD SKILL BODY")
    expect(priorText).not.toContain("SECRET PRIOR TEXT BODY")
    expect(priorText).toContain('{"type":"skill","name":"code-review"}')
    expect(priorText).toContain('{"type":"attachment","name":"notes.txt","mime":"text/plain"}')

    const currentBlocks = result.blocks.slice(result.currentOffset)
    expect(currentBlocks).toEqual([
      { type: "text", text: "<skill_content>PR RULES</skill_content>" },
      { type: "text", text: "current prompt" },
      { type: "text", text: "Attached file: /tmp/archive.zip" },
      {
        type: "text",
        text: "(archive.zip [application/zip] was not inlined for ACP; inspect the file at the path above if needed.)",
      },
      { type: "text", text: 'Attached file: config.json\n\n{"ok":true}' },
    ])
  })

  test("sends a skill activated after prompt delivery as current input", () => {
    const user = userMessage("current request")
    const skill = SessionMessage.Skill.make({
      id: SessionMessage.ID.create(),
      type: "skill",
      skill: Skill.ID.make("review"),
      name: Skill.Name.make("review"),
      text: '<skill_content name="review">Review instructions</skill_content>',
      time: { created: DateTime.makeUnsafe(2) },
    })
    const input = splitInput([user, skill], 1)
    if (!input) throw new Error("Expected a delivered user message")
    const prompt = content(input.prior, input.current, model, false)
    expect(prompt.blocks).toEqual([
      { type: "text", text: "current request" },
      { type: "text", text: skill.text },
    ])
    expect(prompt.userMessageIDs).toEqual([user.id])
  })

  test("retains the latest compaction checkpoint when recent messages exceed the remaining budget", () => {
    const summary = `CHECKPOINT_MARKER ${"summary detail ".repeat(900)}` // ~13.5 KB
    const checkpointMessage: SessionMessage.Info = {
      type: "compaction",
      id: SessionMessage.ID.create(),
      time: { created: DateTime.makeUnsafe(1) },
      reason: "manual",
      status: "completed",
      summary,
      model,
    }
    const recent = Array.from({ length: 8 }, (_, index) => userMessage(`recent-${index} ${"x".repeat(2_800)}`))
    const ordinary = userMessage("<conversation-checkpoint>Ordinary user message")
    const result = content([checkpointMessage, ordinary, ...recent], [userMessage("latest")], model, false)
    const payload = result.blocks[1]
    expect(payload?.type).toBe("text")
    if (payload?.type !== "text") throw new Error("expected text history payload")
    expect(Buffer.byteLength(payload.text, "utf8")).toBeLessThanOrEqual(32_000)
    expect(payload.text).toContain("<conversation-checkpoint>")
    expect(payload.text).toContain("CHECKPOINT_MARKER")
    expect(payload.text).toContain("recent-7")
  })

  test("trims the newest reply to fit remaining budget after a large checkpoint instead of dropping it", () => {
    const checkpointMessage: SessionMessage.Info = {
      type: "compaction",
      id: SessionMessage.ID.create(),
      time: { created: DateTime.makeUnsafe(1) },
      reason: "manual",
      status: "completed",
      summary: "综".repeat(8_000),
      model,
    }
    const reply = SessionMessage.Assistant.make({
      id: SessionMessage.ID.create(),
      type: "assistant",
      agent: Agent.ID.make("build"),
      model,
      time: { created: DateTime.makeUnsafe(2) },
      finish: "stop",
      content: [
        SessionMessage.AssistantText.make({ type: "text", text: "甲".repeat(3_000) }),
        SessionMessage.AssistantText.make({ type: "text", text: "乙".repeat(3_000) }),
      ],
    })
    const result = content([checkpointMessage, reply], [userMessage("latest")], model, false)
    const payload = result.blocks[1]
    expect(payload?.type).toBe("text")
    if (payload?.type !== "text") throw new Error("expected text history payload")
    expect(Buffer.byteLength(payload.text, "utf8")).toBeLessThanOrEqual(32_000)
    const parsed = JSON.parse(payload.text) as Array<{ role: string }>
    expect(parsed.map((item) => item.role)).toEqual(["user", "assistant"])
    expect(payload.text).toContain("乙")
  })

  test("preserves ACP tool inputs when handing off to another backend", async () => {
    const { toLLMMessages } = await import("../src/session/runner/to-llm-message.js")
    const acpAssistant: SessionMessage.Info = {
      type: "assistant",
      id: SessionMessage.ID.create(),
      time: { created: DateTime.makeUnsafe(1) },
      model,
      agent: "build" as never,
      finish: "stop",
      native: { acpBackend: "antigravity" },
      content: [
        {
          type: "tool",
          id: "call_1" as never,
          name: "shell",
          executed: true,
          time: { created: DateTime.makeUnsafe(1), completed: DateTime.makeUnsafe(2) },
          state: {
            status: "completed",
            input: { command: "git status" },
            content: [{ type: "text", text: "On branch dev" }],
          },
        },
      ],
    }
    const handedOff = toLLMMessages([acpAssistant], { providerID: "openai" as never, id: "gpt-5" as never }, "openai")
    const serialized = JSON.stringify(handedOff)
    expect(serialized).toContain("git status")
    expect(serialized).toContain("On branch dev")
  })

  test("splitInput includes step-hook synthetics recorded before promoted user input in current", () => {
    const priorHistory = Array.from({ length: 12 }, (_, index) => userMessage(`prior-${index}: ${"x".repeat(3_500)}`))
    const hookSynthetic: SessionMessage.Info = {
      type: "synthetic",
      id: SessionMessage.ID.create(),
      time: { created: DateTime.makeUnsafe(2) },
      text: `step-hook-context: ${"h".repeat(5_000)}`,
    }
    const deliveredUser = userMessage("delivered-user-prompt")
    const batch = splitInput([...priorHistory, hookSynthetic, deliveredUser], 2)
    expect(batch?.prior).toHaveLength(priorHistory.length)
    expect(batch?.current).toEqual([hookSynthetic, deliveredUser])

    const rendered = content(batch!.prior, batch!.current, model, false)
    const currentBlocks = rendered.blocks.slice(rendered.currentOffset)
    expect(currentBlocks).toEqual([
      {
        type: "text",
        text: `OpenCode background context (not a user request):\n${JSON.stringify(hookSynthetic.text)}`,
      },
      { type: "text", text: "delivered-user-prompt" },
    ])
  })
})
