import { describe, expect, test } from "bun:test"
import { useI18n } from "@opencode/ui/context/i18n"
import { Predicate } from "effect"
import type { SessionMessageInfo } from "@opencode/client/promise"
import { currentToolImages, currentToolMetadata } from "../message/current-tool-state"
import { labTool } from "../lab/current-session-scenarios"
import { timelinePresets } from "../timeline/detail"
import {
  CODEMODE_LLM_TOOL,
  CODEMODE_SEARCH_TOOL,
  collapseExecuteCalls,
  executeFlattenedSignature,
  findSourceExecute,
  flattenExecuteParts,
  resolveExecutePart,
  splitToolNamespace,
} from "./codemode"
import { createNextTimelineProjection, resolveContent } from "./projection"
import { contextGroupLabel } from "../tools/context-group-label"
import { activityLabel, activityText } from "./tools/activity-label"

const i18n = useI18n()

const preset = (id: (typeof timelinePresets)[number]["id"]) => timelinePresets.find((item) => item.id === id)!.value

function project(
  messages: SessionMessageInfo[],
  detail = preset("everything"),
  scriptDiffs = true,
  flattenCodeMode = false,
) {
  return createNextTimelineProjection({
    sessionMessages: () => messages,
    status: () => ({ type: "idle" }),
    timelineDetail: () => detail,
    scriptDiffs: () => scriptDiffs,
    flattenCodeMode: () => flattenCodeMode,
  })
}

function sessionWith(tool: ReturnType<typeof labTool>): SessionMessageInfo[] {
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
    const polling = labTool(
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

  test("keeps capped scripts as Script rows and preserves exact group counts", () => {
    const calls = Array.from({ length: 128 }, () => ({
      tool: "read",
      status: "completed",
      input: { path: "/repo/data.txt" },
    }))

    const script = labTool("capped", "execute", "completed", { code: "read repeatedly" }, {
      metadata: { toolCalls: calls, toolCallsOmitted: 132 },
    })

    const shell = labTool("ordinary", "shell", "completed", { command: "pwd" })

    expect(flattenExecuteParts(script)).toEqual({ flattened: false, parts: [] })
    expect(executeFlattenedSignature(script)).toBe("script")
    expect(activityText(activityLabel([script], i18n, true))?.text).toBe("Used 260 calls")
    expect(activityText(activityLabel([script, shell], i18n, true))?.text).toBe("Ran 1 command · 260 calls")
    expect(contextGroupLabel([script, shell], i18n, true).count).toBe(261)

    const ordinary = labTool("ordinary-script", "execute", "completed", { code: "read twice" }, {
      metadata: { toolCalls: calls.slice(0, 2), toolCallsOmitted: -1 },
    })

    expect(collapseExecuteCalls(ordinary)[0]?.count).toBe(2)
    expect(flattenExecuteParts(ordinary).flattened).toBe(true)
  })

  test("keeps 0-call pure JS scripts and > 10 distinct fan-out loops as Script rows", () => {
    const pureJs = labTool(
      "exec_js",
      "execute",
      "completed",
      { code: "return 'waiting'" },
      { output: '"waiting"', metadata: { toolCalls: [] } },
    )

    expect(flattenExecuteParts(pureJs).flattened).toBe(false)

    const fanout = labTool(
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

    const atThreshold = labTool(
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
    const exec = labTool(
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
    const exec = labTool(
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
    const mcp = labTool(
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
    const everything = project(messages, preset("everything"), false)
    const everythingParts = everything.rows().filter((row) => Predicate.isTagged(row, "AssistantPart"))
    expect(everythingParts).toHaveLength(3)
    expect(everythingParts.every((row) => row.group.type === "part")).toBe(true)

    // Detailed (tools: grouped) -> 1 context group row containing all 3 MCP calls
    const detailed = project(messages, preset("detailed"), false)
    const detailedParts = detailed.rows().filter((row) => Predicate.isTagged(row, "AssistantPart"))
    expect(detailedParts).toHaveLength(1)
    expect(detailedParts[0]?.group.type).toBe("context")

    // Quiet (tools: hidden) -> 0 assistant part rows
    const quiet = project(messages, preset("quiet"), false)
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

  test("with full_codemode, keeps a failed script one Execute block before its changes", () => {
    const exec = labTool(
      "exec_err_order",
      "execute",
      "completed",
      { code: "await tools.edit(...); throw new Error('post-edit failure')" },
      {
        output: "Error: post-edit failure",
        metadata: {
          error: true,
          toolCalls: [{ tool: "edit", status: "completed", input: { path: "/repo/app.ts" } }],
          files: [{ file: "app.ts", status: "modified", additions: 1, deletions: 1, patch: "@@ -1 +1 @@\n-a\n+b\n" }],
        },
      },
    )

    const rows = project(sessionWith(exec), preset("everything"))
      .rows()
      .filter((row) => Predicate.isTagged(row, "AssistantPart"))

    expect(rows).toHaveLength(2)
    expect(rows[0]?.group.type).toBe("part")
    expect(rows[1]?.group.type).toBe("file")

    if (rows[0]?.group.type === "part") {
      expect(rows[0].group.ref.partID).toBe("exec_err_order")
    }
  })

  test("without full_codemode, flattens a failed script into its call, then its error", () => {
    const exec = labTool(
      "exec_err_order",
      "execute",
      "completed",
      { code: "await tools.edit(...); throw new Error('post-edit failure')" },
      {
        output: "Error: post-edit failure",
        metadata: {
          error: true,
          toolCalls: [{ tool: "edit", status: "completed", input: { path: "/repo/app.ts" } }],
          files: [{ file: "app.ts", status: "modified", additions: 1, deletions: 1, patch: "@@ -1 +1 @@\n-a\n+b\n" }],
        },
      },
    )

    const refs = project(sessionWith(exec), preset("everything"), false)
      .rows()
      .flatMap((row) => {
        if (!Predicate.isTagged(row, "AssistantPart")) return []

        return row.group.type === "part" ? [row.group.ref.partID] : row.group.refs.map((ref) => ref.partID)
      })

    expect(refs).toEqual(["exec_err_order:call:0", "exec_err_order:error"])
  })

  test("with full_codemode, never flattens; without it, flattening is unchanged", () => {
    const exec = labTool(
      "exec_block",
      "execute",
      "completed",
      { code: "await tools.shell({ command: 'ls' }); await tools.shell({ command: 'git status' })" },
      {
        metadata: {
          toolCalls: [
            { tool: "shell", status: "completed", input: { command: "ls" } },
            { tool: "shell", status: "completed", input: { command: "git status" } },
          ],
        },
      },
    )

    expect(flattenExecuteParts(exec, true, true)).toEqual({ flattened: false, parts: [] })
    expect(executeFlattenedSignature(exec, true, true)).toBe("script")
    expect(flattenExecuteParts(exec, false).parts.map((part) => part.partID)).toEqual([
      "exec_block:call:0",
      "exec_block:call:1",
    ])
    expect(flattenExecuteParts(exec, false, false)).toEqual(flattenExecuteParts(exec, false))

    const refs = (scriptDiffs: boolean, flattenCodeMode = false) =>
      project(sessionWith(exec), preset("everything"), scriptDiffs, flattenCodeMode)
        .rows()
        .flatMap((row) =>
          Predicate.isTagged(row, "AssistantPart") && row.group.type === "part" ? [row.group.ref.partID] : [],
        )

    expect(refs(true, false)).toEqual(["exec_block"])
    expect(refs(false, false)).toEqual(["exec_block:call:0", "exec_block:call:1"])
    expect(refs(true, true)).toEqual(["exec_block:call:0", "exec_block:call:1"])
  })

  test("with full_codemode + flattenCodeMode, flattens calls, keeps script file diffs, and orders :error after them", () => {
    const exec = labTool(
      "exec_flat_diffs",
      "execute",
      "completed",
      { code: "await tools.shell({ command: 'ls' }); await tools.edit(...); throw new Error('post-edit failure')" },
      {
        output: "Error: post-edit failure",
        metadata: {
          error: true,
          toolCalls: [
            { tool: "shell", status: "completed", input: { command: "ls" } },
            { tool: "edit", status: "completed", input: { path: "/repo/app.ts" } },
          ],
          files: [{ file: "app.ts", status: "modified", additions: 1, deletions: 1, patch: "@@ -1 +1 @@\n-a\n+b\n" }],
        },
      },
    )

    const rows = project(sessionWith(exec), preset("everything"), true, true)
      .rows()
      .filter((row) => Predicate.isTagged(row, "AssistantPart"))

    expect(rows.map((row) => row.group.type)).toEqual(["part", "file", "part"])
    expect(
      rows.flatMap((row) => (row.group.type === "part" ? [row.group.ref.partID] : row.group.refs.map((r) => r.partID))),
    ).toEqual(["exec_flat_diffs:call:0", "exec_flat_diffs:file:0:app.ts", "exec_flat_diffs:error"])
  })

  test("gives the flattened row of a completed call that call's metadata, such as its MCP App", () => {
    const view = { server: "charts", resourceUri: "ui://charts/view", content: [] }

    const script = labTool(
      "exec_app",
      "execute",
      "running",
      { code: "await tools.charts.chart({}); await tools.charts.chart({ range: 'week' })" },
      {
        metadata: {
          toolCalls: [
            { tool: "charts.chart", status: "completed", metadata: { mcpApp: view, fromExecute: false } },
            { tool: "charts.chart", status: "running", input: { range: "week" }, metadata: { mcpApp: view } },
          ],
        },
      },
    )

    const [done, running] = flattenExecuteParts(script).parts.map((part) => currentToolMetadata(part.content))

    expect(done).toMatchObject({ mcpApp: view, fromExecute: true, sourceCallID: "exec_app" })
    expect(running?.mcpApp).toBeUndefined()
  })

  test("findSourceExecute locates the parent execute tool for flattened calls only", () => {
    const exec = labTool(
      "exec_src",
      "execute",
      "completed",
      { code: "await tools.shell({ command: 'ls' })" },
      { metadata: { toolCalls: [{ tool: "shell", status: "completed", input: { command: "ls" } }] } },
    )

    const direct = labTool("direct_shell", "shell", "completed", { command: "ls" })
    const content = [exec, direct]
    const flattened = resolveExecutePart(content, "exec_src:call:0")

    expect(flattened).toBeDefined()
    expect(findSourceExecute(content, flattened!)).toBe(exec)
    expect(findSourceExecute(content, direct)).toBeUndefined()
  })

  test("emits 'used [ns]' in otherChips when MCP calls accompany higher-priority work", () => {
    const exec = labTool(
      "exec_mixed",
      "execute",
      "completed",
      { code: "..." },
      {
        metadata: {
          toolCalls: [
            { tool: "shell", status: "completed", input: { command: "bun test" } },
            { tool: "figma.get_frame", status: "completed", input: { id: "1:2" } },
          ],
        },
      },
    )

    const messages = sessionWith(exec)

    const parts = [0, 1].flatMap((i) => {
      const part = resolveContent(messages[1], `exec_mixed:call:${i}`)

      return part?.type === "tool" ? [part] : []
    })

    const label = activityLabel(parts, i18n)

    expect(label?.verb).toBe("Ran")
    expect(label?.chips).toEqual([])
    expect(label?.otherChips).toEqual(["figma"])
    expect(label?.otherChipsVerb).toBe("used")
    expect(activityText(label)?.text).toBe("Ran 1 command · used figma")
  })

  test("preserves Code Mode screenshot images with sourceCallID on flattened parts", () => {
    const exec = labTool(
      "exec_img",
      "execute",
      "completed",
      { code: "await tools.read({ path: '/repo/shot.png' })" },
      {
        metadata: {
          toolCalls: [{ tool: "read", status: "completed", input: { path: "/repo/shot.png" } }],
        },
      },
    )

    if (exec.state.status === "completed") {
      exec.state.content = [
        ...(exec.state.content ?? []),
        { type: "file", mime: "image/png", uri: "data:image/png;base64,AAAA", name: "shot.png" },
      ]
    }

    const flat = flattenExecuteParts(exec)

    expect(flat.flattened).toBe(true)
    const images = currentToolImages(flat.parts[0]!.content)

    expect(images).toHaveLength(1)
    expect(images[0]?.callID).toBe("exec_img")
    expect(images[0]?.mime).toBe("image/png")
  })

  test("resolveContent resolves flattened edit calls even when metadata.files is present", () => {
    const exec = labTool(
      "exec_nodiff",
      "execute",
      "completed",
      { code: "await tools.edit(...)" },
      {
        metadata: {
          toolCalls: [{ tool: "edit", status: "completed", input: { path: "/repo/app.ts" } }],
          files: [{ file: "app.ts", status: "modified", additions: 1, deletions: 1, patch: "@@ -1 +1 @@\n-a\n+b\n" }],
        },
      },
    )

    const messages = sessionWith(exec)

    expect(resolveContent(messages[1], "exec_nodiff:call:0")?.type).toBe("tool")
  })

  test("splitToolNamespace splits raw namespace and method cleanly", () => {
    expect(splitToolNamespace("figma.get_frame")).toEqual({ namespace: "figma", method: "get_frame" })
    expect(splitToolNamespace("opencode.session.read")).toEqual({ namespace: "opencode", method: "session.read" })
    expect(splitToolNamespace("read")).toBeUndefined()
    expect(splitToolNamespace(".bad")).toBeUndefined()
    expect(splitToolNamespace("bad.")).toBeUndefined()
  })

  test("preserves failure status when an interrupted duplicate follows", () => {
    const dup = labTool(
      "exec_dup",
      "execute",
      "completed",
      { code: "await Promise.all([tools.read({ path: '/repo/a.ts' }), tools.read({ path: '/repo/a.ts' })])" },
      {
        metadata: {
          error: true,
          toolCalls: [
            { tool: "read", status: "error", input: { path: "/repo/a.ts" } },
            { tool: "read", status: "interrupted", input: { path: "/repo/a.ts" } },
          ],
        },
      },
    )

    expect(collapseExecuteCalls(dup)).toEqual([
      { tool: "read", status: "error", input: { path: "/repo/a.ts" }, count: 2 },
    ])
  })

  test("attributes runtime errors past interrupted siblings and surfaces script crashes separately", () => {
    const batch = labTool(
      "exec_batch",
      "execute",
      "completed",
      { code: "await Promise.all([read1, read2, shell1])" },
      {
        output: "Error: File not found: /repo/tooltip.tsx",
        metadata: {
          error: true,
          toolCalls: [
            { tool: "read", status: "interrupted", input: { path: "/repo/a.tsx" } },
            { tool: "read", status: "error", input: { path: "/repo/tooltip.tsx" } },
            { tool: "shell", status: "interrupted", input: { command: "rg foo" } },
          ],
        },
      },
    )

    const batchFlat = flattenExecuteParts(batch)
    expect(batchFlat.flattened).toBe(true)
    expect(batchFlat.parts.map((part) => part.partID)).toEqual([
      "exec_batch:call:0",
      "exec_batch:call:1",
      "exec_batch:call:2",
    ])
    expect(batchFlat.parts[0]?.content.state).toMatchObject({
      status: "error",
      error: { type: "aborted", message: "Tool execution interrupted" },
    })
    expect(batchFlat.parts[1]?.content.state).toMatchObject({
      status: "error",
      error: { type: "ToolExecutionError", message: "File not found: /repo/tooltip.tsx" },
    })

    const jsCrash = labTool(
      "exec_js_crash",
      "execute",
      "completed",
      { code: "await Promise.all([tools.shell({ command: 'git show' }), new Intl.RelativeTimeFormat('en')])" },
      {
        output: "ReferenceError: Unknown identifier 'Intl'.",
        metadata: {
          error: true,
          toolCalls: [{ tool: "shell", status: "interrupted", input: { command: "git show" } }],
        },
      },
    )

    const crashFlat = flattenExecuteParts(jsCrash)
    expect(crashFlat.flattened).toBe(true)
    expect(crashFlat.parts.map((part) => part.partID)).toEqual(["exec_js_crash:call:0", "exec_js_crash:error"])
    expect(crashFlat.parts[0]?.content.state).toMatchObject({
      status: "error",
      error: { type: "aborted" },
    })
    expect(crashFlat.parts[1]?.content.state).toMatchObject({
      status: "error",
      error: { type: "ToolExecutionError", message: "ReferenceError: Unknown identifier 'Intl'." },
    })
  })
})
