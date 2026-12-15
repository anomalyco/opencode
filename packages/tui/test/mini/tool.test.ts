import { describe, expect, test } from "bun:test"
import type { JsonValue } from "@opencode/client/promise"
import { normalizeTool, toolEntryBody, toolInlineInfo, toolOutputText, toolPath, toolScroll } from "../../src/mini/tool"
import { canonicalToolPart } from "./fixture/tool-part"

describe("Mini tool presentation", () => {
  test("keeps late ACP prompt fields available in normalized tool input", () => {
    const part = canonicalToolPart("invoke_subagent", {
      status: "completed",
      input: { role: "Reviewer" },
      metadata: {
        title: "Launch subagent · Reviewer (research)",
        acpInput: { role: "Changed", type: "research", prompt: "Review the specification" },
      },
      content: [{ type: "text", text: "done" }],
    })
    expect(normalizeTool(part).state.input).toMatchObject({
      role: "Reviewer",
      type: "research",
      prompt: "Review the specification",
    })
    expect(toolInlineInfo(part).title).toBe("Launch subagent · Reviewer (research)")
  })
  test("uses V2 shell output without the model-facing status", () => {
    expect(
      toolOutputText("shell", [
        { type: "text", text: "mini-output\n" },
        { type: "text", text: "Command exited with code 0." },
      ]),
    ).toBe("mini-output\n")

    expect(
      toolOutputText("shell", [
        { type: "text", text: "" },
        { type: "text", text: "Command exited with code 0." },
      ]),
    ).toBe("")
  })

  test("normalizes only persisted tool aliases into current fields", () => {
    expect(
      normalizeTool({
        type: "tool",
        id: "call-patch",
        name: "apply_patch",
        state: {
          status: "completed",
          input: { patchText: "*** Begin Patch\n*** End Patch" },
          metadata: {
            files: [
              {
                type: "update",
                filePath: "/tmp/project/src/a.ts",
                relativePath: "src/a.ts",
                patch: "@@ -1 +1 @@\n-old\n+new",
              },
            ],
          },
          content: [{ type: "text", text: "patched" }],
        },
        time: { created: 1, ran: 1, completed: 2 },
      }),
    ).toMatchObject({
      name: "patch",
      state: {
        metadata: {
          files: [
            {
              status: "modified",
              file: "src/a.ts",
              patch: "@@ -1 +1 @@\n-old\n+new",
            },
          ],
        },
        content: [{ type: "text", text: "patched" }],
      },
    })

    expect(
      normalizeTool({
        type: "tool",
        id: "call-subagent",
        name: "task",
        state: {
          status: "running",
          input: { subagent_type: "explore", description: "Inspect" },
          metadata: {},
        },
        time: { created: 1, ran: 1 },
      }),
    ).toMatchObject({ name: "subagent", state: { input: { agent: "explore" } } })
  })

  test("renders the skill name from tool metadata with the input id as fallback", () => {
    const skill = (metadata: { name?: string }) =>
      canonicalToolPart(
        "skill",
        {
          status: "completed",
          input: { id: "tigerstyle" },
          metadata,
          content: [{ type: "text", text: "" }],
        },
        "call-skill",
      )

    expect(toolInlineInfo(skill({ name: "effect" })).title).toBe('Skill "effect"')
    expect(toolInlineInfo(skill({})).title).toBe('Skill "tigerstyle"')
    expect(
      toolScroll("start", {
        directory: "/work/project",
        raw: "",
        name: "skill",
        input: { id: "tigerstyle" },
        meta: { name: "effect" },
        state: {},
        status: "completed",
        error: "",
        output: "",
        time: {},
      }),
    ).toBe('→ Skill "effect"')
  })

  test("renders compact search metadata", () => {
    expect(
      toolInlineInfo(
        canonicalToolPart("glob", {
          status: "completed",
          input: { pattern: "*.ts" },
          metadata: { count: 3 },
          content: [{ type: "text", text: "" }],
        }),
      ).description,
    ).toBe("3 matches")
    expect(
      toolInlineInfo(
        canonicalToolPart("grep", {
          status: "completed",
          input: { pattern: "needle" },
          metadata: { matches: 1 },
          content: [{ type: "text", text: "" }],
        }),
      ).description,
    ).toBe("1 match")
  })

  test("keeps segment-safe contained tool paths relative", () => {
    expect(toolPath("..cache/result.txt", { directory: "/work/project" })).toBe("..cache/result.txt")
    expect(toolPath("../shared/result.txt", { directory: "/work/project" })).toBe("/work/shared/result.txt")
  })

  test("renders all ACP-translated native tool shapes cleanly", () => {
    const dir = "/repo"
    const part = (
      name: string,
      input: { [key: string]: JsonValue },
      output: string,
      metadata: { [key: string]: JsonValue } = {},
    ) =>
      canonicalToolPart(name, {
        status: "completed",
        input,
        metadata,
        content: [{ type: "text", text: output }],
      })
    const commit = (tool: string, p: ReturnType<typeof part>) => ({
      kind: "tool" as const,
      phase: "final" as const,
      tool,
      part: p,
      directory: dir,
      text: "",
      source: "tool" as const,
    })

    const readPart = part("read", { path: "/repo/src/a.ts", offset: 10, limit: 20 }, "line 10\n")
    expect(toolInlineInfo(readPart, dir)).toEqual({
      icon: "→",
      title: "Read src/a.ts",
      description: "[offset=10, limit=20]",
    })

    const writePart = part("write", { path: "/repo/src/new.ts", content: "export const x = 1\n" }, "Created file")
    expect(toolInlineInfo(writePart, dir)).toMatchObject({ icon: "←", title: "Write src/new.ts", mode: "block" })
    expect(toolEntryBody(commit("write", writePart), "")).toEqual({
      type: "structured",
      snapshot: {
        kind: "code",
        title: "# Wrote src/new.ts",
        content: "export const x = 1\n",
        file: "/repo/src/new.ts",
      },
    })

    const editPart = part(
      "edit",
      { path: "/repo/src/a.ts", oldString: "const a = 1", newString: "const a = 2" },
      "Edited src/a.ts",
      {
        files: [
          {
            file: "src/a.ts",
            status: "modified",
            patch: "--- src/a.ts\n+++ src/a.ts\n@@ -1 +1 @@\n-const a = 1\n+const a = 2",
          },
        ],
      },
    )
    expect(toolInlineInfo(editPart, dir)).toMatchObject({ icon: "←", title: "Edit src/a.ts", mode: "block" })
    expect(toolEntryBody(commit("edit", editPart), "")).toMatchObject({
      type: "structured",
      snapshot: { kind: "diff", items: [expect.objectContaining({ title: "# Edited src/a.ts", file: "src/a.ts" })] },
    })

    const shellPart = part("shell", { command: "bun test", description: "Run tests" }, "1 failed\n[exit code: 1]", {
      status: "completed",
      exit: 1,
    })
    expect(toolInlineInfo(shellPart, dir)).toEqual({
      icon: "$",
      title: "bun test",
      mode: "block",
      body: "1 failed\n[exit code: 1]",
    })
    expect(
      toolScroll("start", {
        directory: dir,
        raw: "",
        name: "shell",
        input: { command: "bun test" },
        meta: {},
        state: {},
        status: "running",
        error: "",
        output: "",
        time: {},
      }),
    ).toBe("$ bun test")
    expect(
      toolScroll("final", {
        directory: dir,
        raw: "",
        name: "shell",
        input: { command: "bun test" },
        meta: { exit: 1 },
        state: {},
        status: "completed",
        error: "",
        output: "",
        time: {},
      }),
    ).toBe("shell completed (exit 1)")

    const grepPart = part("grep", { pattern: "antigravity", path: "/repo/packages" }, "match")
    expect(toolInlineInfo(grepPart, dir)).toEqual({
      icon: "✱",
      title: 'Grep "antigravity"',
      description: "in packages",
    })

    const globPart = part("glob", { pattern: "*.ts", path: "/repo/packages" }, "a.ts")
    expect(toolInlineInfo(globPart, dir)).toEqual({
      icon: "✱",
      title: 'Glob "*.ts"',
      description: "in packages",
    })

    const listPart = part("list", { path: "/repo/packages" }, "core/")
    expect(toolInlineInfo(listPart, dir)).toEqual({
      icon: "→",
      title: "List packages",
    })

    const fetchPart = part("webfetch", { url: "https://opencode.ai/docs" }, "# Docs")
    expect(toolInlineInfo(fetchPart, dir)).toEqual({
      icon: "%",
      title: "WebFetch https://opencode.ai/docs",
    })

    const searchPart = part("websearch", { query: "opencode acp" }, "https://opencode.ai/docs")
    expect(toolInlineInfo(searchPart, dir)).toEqual({
      icon: "◈",
      title: 'Web Search "opencode acp"',
    })

    const todoPart = part(
      "todowrite",
      { todos: [{ content: "Run tests", status: "in_progress" }] },
      'Todos updated: 0/1 completed, 1 in progress. In progress: "Run tests"',
      { todos: [{ content: "Run tests", status: "in_progress" }] },
    )
    expect(toolInlineInfo(todoPart, dir)).toEqual({
      icon: "#",
      title: "Todos",
      mode: "block",
      body: "[•] Run tests",
    })
    expect(toolEntryBody(commit("todowrite", todoPart), "")).toEqual({
      type: "structured",
      snapshot: { kind: "todo", items: [{ content: "Run tests", status: "in_progress" }] },
    })

    const subagentPart = part(
      "invoke_subagent",
      {
        role: "Standards Reviewer",
        type: "research",
        prompt: "Review standards",
        description: "Standards Reviewer (research)",
      },
      'Subagent "Standards Reviewer" started inside Antigravity. ACP v1 does not stream subagent activity.',
      { title: "Launch subagent · Standards Reviewer (research)" },
    )
    expect(toolInlineInfo(subagentPart, dir)).toEqual({
      icon: "⚙",
      title: "Launch subagent · Standards Reviewer (research)",
    })
    expect(
      toolScroll("start", {
        directory: dir,
        raw: "",
        name: "invoke_subagent",
        input: { role: "Standards Reviewer", type: "research" },
        meta: { title: "Launch subagent · Standards Reviewer (research)" },
        state: {},
        status: "running",
        error: "",
        output: "",
        time: {},
      }),
    ).toBe("⚙ Launch subagent · Standards Reviewer (research)")
    expect(
      toolScroll("final", {
        directory: dir,
        raw: "",
        name: "invoke_subagent",
        input: { role: "Standards Reviewer", type: "research" },
        meta: { title: "Launch subagent · Standards Reviewer (research)" },
        state: {},
        status: "completed",
        error: "",
        output: "",
        time: {},
      }),
    ).toBe("Launch subagent · Standards Reviewer (research) completed")

    const customPart = part("custom_tool", { query: "abc" }, "ok", { title: "Custom title" })
    expect(toolInlineInfo(customPart, dir)).toEqual({
      icon: "⚙",
      title: 'custom_tool {"query":"abc"}',
    })
  })
})
