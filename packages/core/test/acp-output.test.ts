import { describe, expect, test } from "bun:test"
import type { StreamEvent } from "@opencode/ai/effect"
import { output } from "../src/session/acp/output.js"

describe("ACP output translation", () => {
  test("translates update_steps tool calls into native todowrite events", () => {
    const events: StreamEvent[] = []
    const controller = new AbortController()
    const turn = output(
      (event) => events.push(event),
      async () => false,
      () => {},
      controller.signal,
    )

    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "steps-1",
      title: "Update steps",
      status: "in_progress",
      rawInput: {
        steps: [
          { title: "Persist context limits", status: "done" },
          { title: "Add ACP title generation", status: "in_progress" },
          { title: "Run tests", status: "pending" },
          { title: "Old step", status: "skipped" },
        ],
      },
    })
    turn.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "steps-1",
      status: "completed",
      rawOutput: "OK",
    })

    expect(events).toEqual([
      expect.objectContaining({
        type: "tool-call",
        name: "todowrite",
        providerExecuted: true,
        input: {
          todos: [
            { content: "Persist context limits", status: "completed" },
            { content: "Add ACP title generation", status: "in_progress" },
            { content: "Run tests", status: "pending" },
            { content: "Old step", status: "cancelled" },
          ],
        },
      }),
      expect.objectContaining({
        type: "tool-result",
        name: "todowrite",
        providerExecuted: true,
        result: {
          type: "text",
          value:
            'Todos updated: 1/4 completed, 1 in progress, 1 pending, 1 cancelled. In progress: "Add ACP title generation"',
        },
      }),
    ])
  })

  test("translates ACP plan session updates into native todowrite events", () => {
    const events: StreamEvent[] = []
    const controller = new AbortController()
    const turn = output(
      (event) => events.push(event),
      async () => false,
      () => {},
      controller.signal,
    )

    turn.update({
      sessionUpdate: "plan",
      entries: [
        { content: "Inspect schema", priority: "high", status: "completed" },
        { content: "Map plan updates", priority: "medium", status: "in_progress" },
      ],
    })

    expect(events).toEqual([
      expect.objectContaining({
        type: "tool-call",
        name: "todowrite",
        providerExecuted: true,
        input: {
          todos: [
            { content: "Inspect schema", status: "completed" },
            { content: "Map plan updates", status: "in_progress" },
          ],
        },
      }),
      expect.objectContaining({
        type: "tool-result",
        name: "todowrite",
        providerExecuted: true,
        result: {
          type: "text",
          value: 'Todos updated: 1/2 completed, 1 in progress. In progress: "Map plan updates"',
        },
      }),
    ])
  })

  test("translates ACP diff content into native edit metadata.files", () => {
    const events: StreamEvent[] = []
    const completed: Array<{ id: string; name: string; result: { text: string; metadata?: Record<string, unknown> } }> =
      []
    const controller = new AbortController()
    const turn = output(
      (event) => events.push(event),
      async () => false,
      () => {},
      controller.signal,
      {
        cwd: "/repo",
        complete: (id, name, result) => completed.push({ id, name, result }),
      },
    )

    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "edit-1",
      kind: "edit",
      title: "File src/index.ts",
      locations: [{ path: "/repo/src/index.ts" }],
      status: "in_progress",
    })
    turn.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "edit-1",
      status: "completed",
      rawOutput: {},
      content: [
        {
          type: "diff",
          path: "/repo/src/index.ts",
          oldText: "const a = 1\nconst b = 2\n",
          newText: "const a = 1\nconst b = 3\n",
        },
      ],
    })

    expect(events).toEqual([
      expect.objectContaining({
        type: "tool-call",
        name: "edit",
        providerExecuted: true,
      }),
    ])
    expect(completed).toEqual([
      {
        id: expect.any(String),
        name: "edit",
        result: {
          text: "Edited src/index.ts",
          metadata: {
            files: [
              expect.objectContaining({
                file: "src/index.ts",
                status: "modified",
                additions: 1,
                deletions: 1,
                patch: expect.stringContaining("-const b = 2\n+const b = 3"),
              }),
            ],
          },
        },
      },
    ])
  })

  test("extracts readable text and shell metadata for read and shell tools", () => {
    const completed: Array<{ id: string; name: string; result: { text: string; metadata?: Record<string, unknown> } }> =
      []
    const controller = new AbortController()
    const turn = output(
      () => {},
      async () => false,
      () => {},
      controller.signal,
      {
        complete: (id, name, result) => completed.push({ id, name, result }),
      },
    )

    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "read-1",
      title: "Read README.md",
      kind: "read",
      locations: [{ path: "/repo/README.md" }],
      status: "completed",
      content: [{ type: "content", content: { type: "text", text: "# Hello\nworld" } }],
    })
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "shell-1",
      title: "Run echo ok",
      kind: "execute",
      rawInput: { command: "echo ok" },
      status: "completed",
      rawOutput: { output: "ok", exit_code: 0 },
    })

    expect(completed).toEqual([
      {
        id: expect.any(String),
        name: "read",
        result: { text: "# Hello\nworld" },
      },
      {
        id: expect.any(String),
        name: "shell",
        result: {
          text: "ok",
          metadata: { status: "completed", exit: 0 },
        },
      },
    ])
  })

  test("translates every native-aligned tool type with clean inputs and metadata", () => {
    const events: StreamEvent[] = []
    const completed: Array<{ id: string; name: string; result: { text: string; metadata?: Record<string, unknown> } }> =
      []
    const controller = new AbortController()
    const turn = output(
      (event) => events.push(event),
      async () => false,
      () => {},
      controller.signal,
      {
        cwd: "/repo",
        complete: (id, name, result) => completed.push({ id, name, result }),
      },
    )

    // 1. read (clean input without raw ACP keys)
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "t-read",
      name: "read_file",
      title: "Read src/a.ts",
      rawInput: { Path: "/repo/src/a.ts", StartLine: 10, EndLine: 29 },
      status: "completed",
      content: [{ type: "content", content: { type: "text", text: "line 10\n" } }],
    })
    // 2. write
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "t-write",
      name: "write_file",
      title: "Write src/new.ts",
      rawInput: { Path: "/repo/src/new.ts", Content: "export const x = 1\n" },
      status: "completed",
      content: [{ type: "diff", path: "/repo/src/new.ts", newText: "export const x = 1\n" }],
    })
    // 3. edit without diff content falls back to Target/Replacement diff
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "t-edit",
      name: "edit_file",
      title: "Edit src/a.ts",
      rawInput: { Path: "/repo/src/a.ts", Target: "const a = 1\n", Replacement: "const a = 2\n" },
      status: "completed",
      rawOutput: {},
    })
    // 4. shell with non-zero exit code
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "t-shell",
      name: "run_command",
      title: "Run tests",
      rawInput: { CommandLine: "bun test", toolSummary: "Run tests" },
      status: "completed",
      rawOutput: { output: "1 failed", exit_code: 1 },
    })
    // 5. grep
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "t-grep",
      name: "grep_search",
      title: "Search antigravity",
      rawInput: { Query: "antigravity", SearchPath: "/repo/packages" },
      status: "completed",
      rawOutput: { output: "packages/core/src/flag.ts:1" },
    })
    // 6. glob
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "t-glob",
      name: "find_by_name",
      title: "Find *.ts",
      rawInput: { Pattern: "*.ts", SearchDirectory: "/repo/packages" },
      status: "completed",
      rawOutput: { output: "a.ts\nb.ts" },
    })
    // 7. list (list_dir without pattern)
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "t-list",
      name: "list_dir",
      title: "List packages",
      rawInput: { DirectoryPath: "/repo/packages" },
      status: "completed",
      rawOutput: { output: "core/\nserver/" },
    })
    // 8. webfetch
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "t-fetch",
      name: "read_url_content",
      title: "Fetch docs",
      rawInput: { Url: "https://opencode.ai/docs" },
      status: "completed",
      rawOutput: { output: "# Docs" },
    })
    // 9. websearch
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "t-search",
      name: "search_web",
      title: "Search web",
      rawInput: { query: "opencode acp" },
      status: "completed",
      rawOutput: { output: "https://opencode.ai/docs" },
    })
    // 10. unmapped fallback tool
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "t-custom",
      name: "custom_mcp_tool",
      title: "Custom tool",
      rawInput: { key: "val" },
      status: "completed",
      rawOutput: { output: "done" },
    })

    const calls = events.filter((event) => event.type === "tool-call")
    expect(calls.map((call) => call.name)).toEqual([
      "read",
      "write",
      "edit",
      "shell",
      "grep",
      "glob",
      "list",
      "webfetch",
      "websearch",
      "custom_mcp_tool",
    ])
    // Read input must not carry raw ACP keys that pollute TUI primitiveInputSummary.
    expect(calls[0]?.input).toEqual({ path: "/repo/src/a.ts", offset: 10, limit: 20 })
    expect(calls[1]?.input).toMatchObject({ path: "/repo/src/new.ts", content: "export const x = 1\n" })
    expect(calls[2]?.input).toMatchObject({ path: "/repo/src/a.ts", oldString: "const a = 1\n", newString: "const a = 2\n" })
    expect(calls[3]?.input).toMatchObject({ command: "bun test", description: "Run tests" })
    expect(calls[4]?.input).toMatchObject({ pattern: "antigravity", path: "/repo/packages" })
    expect(calls[5]?.input).toMatchObject({ pattern: "*.ts", path: "/repo/packages" })
    expect(calls[6]?.input).toMatchObject({ path: "/repo/packages" })
    expect(calls[7]?.input).toMatchObject({ url: "https://opencode.ai/docs" })
    expect(calls[8]?.input).toMatchObject({ query: "opencode acp" })
    expect(calls[9]?.input).toEqual({ key: "val", title: "Custom tool" })

    expect(completed[1]?.result).toMatchObject({
      text: "Created file successfully: src/new.ts",
      metadata: { files: [expect.objectContaining({ file: "src/new.ts", status: "added" })] },
    })
    expect(completed[2]?.result).toMatchObject({
      text: "Edited src/a.ts",
      metadata: {
        files: [
          expect.objectContaining({
            file: "src/a.ts",
            status: "modified",
            patch: expect.stringContaining("-const a = 1\n+const a = 2"),
          }),
        ],
      },
    })
    expect(completed[3]?.result).toEqual({
      text: "1 failed\n[exit code: 1]",
      metadata: { status: "completed", exit: 1 },
    })
  })
})
