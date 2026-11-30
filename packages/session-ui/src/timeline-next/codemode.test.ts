import { describe, expect, test } from "bun:test"
import { useI18n } from "@opencode/ui/context/i18n"
import { Predicate } from "effect"
import type { SessionMessageInfo } from "@opencode/client/promise"
import { storyTool } from "../storybook/current-session-scenarios"
import { timelinePresets } from "../timeline/detail"
import {
  CODEMODE_LLM_TOOL,
  CODEMODE_SEARCH_TOOL,
  collapseExecuteCalls,
  executeFlattenedSignature,
  flattenExecuteParts,
  resolveExecutePart,
  splitToolNamespace,
} from "./codemode"
import { createNextTimelineProjection, resolveContent } from "./projection"
import { activityLabel, activityText } from "./tools/activity-label"

const i18n = useI18n()

const preset = (id: (typeof timelinePresets)[number]["id"]) =>
  timelinePresets.find((item) => item.id === id)!.value

function project(messages: SessionMessageInfo[], detail = preset("everything"), scriptDiffs = true) {
  return createNextTimelineProjection({
    sessionMessages: () => messages,
    status: () => ({ type: "idle" }),
    timelineDetail: () => detail,
    scriptDiffs: () => scriptDiffs,
  })
}

function sessionWith(tool: ReturnType<typeof storyTool>): SessionMessageInfo[] {
  return [
    { id: "msg_u", type: "user", text: "go", time: { created: 1 } },
    {
      id: "msg_a",
      type: "assistant",
      agent: "build",
      model: { id: "m", providerID: "p" },
      time: { created: 2, completed: 3 },
      content: [tool],
    },
  ]
}

describe("Code Mode flattening in New timeline", () => {
  test("collapses consecutive identical calls with ×N count and flattens polling loops", () => {
    const polling = storyTool(
      "exec_poll",
      "execute",
      "completed",
      { code: "for (...) await tools.shell({ command: 'curl health' })" },
      {
        metadata: {
          toolCalls: Array.from({ length: 100 }, () => ({
            tool: "shell",
            status: "completed",
            input: { command: "curl health" },
          })),
        },
      },
    )

    const collapsed = collapseExecuteCalls(polling)
    expect(collapsed).toHaveLength(1)
    expect(collapsed[0]?.tool).toBe("shell")
    expect(collapsed[0]?.count).toBe(100)

    const flat = flattenExecuteParts(polling)
    expect(flat.flattened).toBe(true)
    expect(flat.parts).toHaveLength(1)
    expect(flat.parts[0]?.content.name).toBe("shell")
    expect(flat.parts[0]?.content.state.status).toBe("completed")
    if (flat.parts[0]?.content.state.status === "completed") {
      expect(flat.parts[0].content.state.metadata?.repeatCount).toBe(100)
    }
  })

  test("keeps 0-call pure JS scripts and > 10 distinct fan-out loops as Script rows", () => {
    const pureJs = storyTool(
      "exec_js",
      "execute",
      "completed",
      { code: "return 'waiting'" },
      { output: '"waiting"', metadata: { toolCalls: [] } },
    )
    expect(flattenExecuteParts(pureJs).flattened).toBe(false)

    const fanout = storyTool(
      "exec_fanout",
      "execute",
      "completed",
      { code: "for (const f of files) await tools.read({ path: f })" },
      {
        metadata: {
          toolCalls: Array.from({ length: 11 }, (_, i) => ({
            tool: "read",
            status: "completed",
            input: { path: `/repo/file-${i}.ts` },
          })),
        },
      },
    )
    expect(flattenExecuteParts(fanout).flattened).toBe(false)
    expect(executeFlattenedSignature(fanout)).toBe("script")

    const atThreshold = storyTool(
      "exec_ten",
      "execute",
      "completed",
      { code: "..." },
      {
        metadata: {
          toolCalls: Array.from({ length: 10 }, (_, i) => ({
            tool: "read",
            status: "completed",
            input: { path: `/repo/file-${i}.ts` },
          })),
        },
      },
    )
    expect(flattenExecuteParts(atThreshold).flattened).toBe(true)
    expect(flattenExecuteParts(atThreshold).parts).toHaveLength(10)
  })

  test("normalizes fetch, search, agent, llm, and legacy Bun calls", () => {
    const exec = storyTool(
      "exec_norm",
      "execute",
      "completed",
      { code: "..." },
      {
        metadata: {
          toolCalls: [
            { tool: "fetch", status: "completed", input: { method: "GET", url: "https://example.com" } },
            { tool: "search", status: "completed", input: { namespace: "figma" } },
            { tool: "agent", status: "completed", input: { agent: "explore", label: "Find files", prompt: "Find" } },
            { tool: "llm", status: "completed", input: { label: "Summarize", prompt: "..." } },
            { tool: "Bun", status: "completed", input: { method: "file", path: "/repo/a.ts" } },
            { tool: "Bun", status: "completed", input: { method: "Glob", pattern: "*.ts" } },
          ],
        },
      },
    )

    const flat = flattenExecuteParts(exec)
    expect(flat.flattened).toBe(true)
    expect(flat.parts.map((p) => p.content.name)).toEqual([
      "webfetch",
      CODEMODE_SEARCH_TOOL,
      "subagent",
      CODEMODE_LLM_TOOL,
      "read",
      "glob",
    ])
    expect(resolveExecutePart([exec], "exec_norm:call:2")?.name).toBe("subagent")
  })

  test("surfaces script-level runtime errors outside any call alongside file diffs", () => {
    const exec = storyTool(
      "exec_err",
      "execute",
      "completed",
      { code: "try { read() } catch {} edit(); throw new Error('boom')" },
      {
        output: "Error: boom",
        metadata: {
          error: true,
          toolCalls: [
            { tool: "read", status: "error", input: { path: "/repo/missing.txt" } },
            { tool: "edit", status: "completed", input: { path: "/repo/app.ts" } },
          ],
          files: [{ file: "app.ts", status: "modified", additions: 1, deletions: 1, patch: "@@ -1 +1 @@\n-a\n+b\n" }],
        },
      },
    )

    const flat = flattenExecuteParts(exec, true)
    expect(flat.flattened).toBe(true)
    // edit is deduplicated against metadata.files; caught read error + unhandled script error remain
    expect(flat.parts.map((p) => p.partID)).toEqual(["exec_err:call:0", "exec_err:error"])
    expect(flat.parts[1]?.content.state.status).toBe("error")
  })

  test("respects TimelineDetail for MCP tools: grouped in Compact/Detailed, separate in Everything, hidden in Quiet", () => {
    const mcp = storyTool(
      "exec_mcp",
      "execute",
      "completed",
      { code: "..." },
      {
        metadata: {
          toolCalls: [
            { tool: "figma.get_frame", status: "completed", input: { id: "1:2" } },
            { tool: "agent-canvas.add_images", status: "completed", input: { fileId: "f1" } },
            { tool: "browser.evaluate", status: "completed", input: { expression: "1+1" } },
          ],
        },
      },
    )

    const messages = sessionWith(mcp)

    // Everything (tools: separate) -> 3 separate part rows
    const everything = project(messages, preset("everything"))
    const everythingParts = everything.rows().filter((row) => Predicate.isTagged(row, "AssistantPart"))
    expect(everythingParts).toHaveLength(3)
    expect(everythingParts.every((row) => row.group.type === "part")).toBe(true)

    // Detailed (tools: grouped) -> 1 context group row containing all 3 MCP calls
    const detailed = project(messages, preset("detailed"))
    const detailedParts = detailed.rows().filter((row) => Predicate.isTagged(row, "AssistantPart"))
    expect(detailedParts).toHaveLength(1)
    expect(detailedParts[0]?.group.type).toBe("context")

    // Quiet (tools: hidden) -> 0 assistant part rows
    const quiet = project(messages, preset("quiet"))
    const quietParts = quiet.rows().filter((row) => Predicate.isTagged(row, "AssistantPart"))
    expect(quietParts).toHaveLength(0)

    // Activity label emits raw namespace chips without English humanization
    const resolved = [0, 1, 2].map((i) => resolveContent(messages[1], `exec_mcp:call:${i}`)!)
    const tools = resolved.filter((part) => part.type === "tool")
    const label = activityLabel(tools, i18n)
    expect(label?.verb).toBe("Used")
    expect(label?.chips).toEqual(["figma", "agent-canvas", "browser"])
    expect(activityText(label)?.text).toBe("Used figma agent-canvas browser")
  })

  test("splitToolNamespace splits raw namespace and method cleanly", () => {
    expect(splitToolNamespace("figma.get_frame")).toEqual({ namespace: "figma", method: "get_frame" })
    expect(splitToolNamespace("opencode.session.read")).toEqual({ namespace: "opencode", method: "session.read" })
    expect(splitToolNamespace("read")).toBeUndefined()
    expect(splitToolNamespace(".bad")).toBeUndefined()
    expect(splitToolNamespace("bad.")).toBeUndefined()
  })
})
