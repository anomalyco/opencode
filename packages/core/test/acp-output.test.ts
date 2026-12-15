import { describe, expect, test } from "bun:test"
import type { StreamEvent } from "@opencode/ai/effect"
import { output } from "../src/session/acp/output.js"
import type { ToolCall, ToolCallUpdate } from "@agentclientprotocol/sdk"
import { antigravityTools } from "../src/plugin/provider/antigravity/tools.js"

const permissionRequest = (tool: ToolCallUpdate, cwd?: string) => antigravityTools.normalize(tool, cwd).permission

describe("ACP output translation", () => {
  test("translates update_steps tool calls into native todowrite events", () => {
    const events: StreamEvent[] = []
    const controller = new AbortController()
    const turn = output(
      antigravityTools,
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
      antigravityTools,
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
      antigravityTools,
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
      antigravityTools,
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
      antigravityTools,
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
      rawInput: { CommandLine: "bun test", toolSummary: "Run tests", Cwd: "/repo", WaitMsBeforeAsync: 500 },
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
    // Mapped tools keep only native fields, so ACP's raw keys are not stored twice.
    expect(calls[1]?.input).toEqual({ path: "/repo/src/new.ts", content: "export const x = 1\n" })
    expect(calls[2]?.input).toEqual({ path: "/repo/src/a.ts", oldString: "const a = 1\n", newString: "const a = 2\n" })
    expect(calls[3]?.input).toEqual({ command: "bun test", description: "Run tests", workdir: "/repo" })
    expect(calls[4]?.input).toEqual({ pattern: "antigravity", path: "/repo/packages" })
    expect(calls[5]?.input).toEqual({ pattern: "*.ts", path: "/repo/packages" })
    expect(calls[6]?.input).toEqual({ path: "/repo/packages" })
    expect(calls[7]?.input).toEqual({ url: "https://opencode.ai/docs" })
    expect(calls[8]?.input).toEqual({ query: "opencode acp" })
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

  test("maps permission requests to the requests of OpenCode's own tools", () => {
    expect(
      permissionRequest({
        toolCallId: "shell",
        kind: "execute",
        title: "rm -rf /",
        rawInput: { CommandLine: "git status", Cwd: "/repo/packages" },
      }),
    ).toEqual({ action: "shell", command: "git status", cwd: "/repo/packages" })
    // A title alone is never treated as the command.
    expect(permissionRequest({ toolCallId: "shell", kind: "execute", title: "git status" })).toBeUndefined()
    expect(
      permissionRequest({ toolCallId: "fetch", kind: "fetch", rawInput: { Url: "https://opencode.ai/docs" } }),
    ).toEqual({ action: "webfetch", url: "https://opencode.ai/docs" })
    expect(permissionRequest({ toolCallId: "read", kind: "read", rawInput: { Path: "/repo/README.md" } })).toEqual({
      action: "read",
      paths: ["/repo/README.md"],
    })
    expect(
      permissionRequest(
        {
          toolCallId: "edit",
          kind: "edit",
          name: "replace_file_content",
          locations: [{ path: "/repo/src/a.ts" }],
          rawInput: { TargetFile: "/repo/src/a.ts", TargetContent: "a\n", ReplacementContent: "b\n" },
        },
        "/repo",
      ),
    ).toEqual({
      action: "edit",
      paths: ["/repo/src/a.ts"],
      files: [expect.objectContaining({ file: "src/a.ts", status: "modified", additions: 1, deletions: 1 })],
    })
    expect(
      permissionRequest(
        {
          toolCallId: "edit-multi",
          kind: "edit",
          name: "replace_file_content",
          locations: [{ path: "/repo/src/first.ts" }, { path: "/repo/src/target.ts" }],
          rawInput: { TargetFile: "/repo/src/target.ts", TargetContent: "a\n", ReplacementContent: "b\n" },
        },
        "/repo",
      ),
    ).toEqual({
      action: "edit",
      paths: ["/repo/src/first.ts", "/repo/src/target.ts"],
      files: [expect.objectContaining({ file: "src/target.ts", status: "modified", additions: 1, deletions: 1 })],
    })
    expect(
      permissionRequest({ toolCallId: "delete", kind: "delete", locations: [{ path: "/repo/a" }] }),
    ).toBeUndefined()
  })

  test("never selects always options, cancels when once options are missing, and notes unsupported rejections", async () => {
    const completed: Array<{ text: string }> = []
    const asked: string[] = []
    const turn = output(
      antigravityTools,
      () => {},
      async (_permission, tool) => {
        asked.push(tool.toolCallId)
        return tool.toolCallId !== "deny-only-always"
      },
      () => {},
      new AbortController().signal,
      { complete: (_id, _name, result) => completed.push(result) },
    )
    const onlyAlways = await turn.permission({
      sessionId: "s",
      toolCall: { toolCallId: "run-only-always", kind: "execute", rawInput: { command: "ls" } },
      options: [
        { kind: "allow_always", name: "Always", optionId: "always" },
        { kind: "reject_always", name: "Never", optionId: "never" },
      ],
    })
    expect(onlyAlways).toEqual({ outcome: { outcome: "cancelled" } })

    const allowAlwaysRejectOnce = await turn.permission({
      sessionId: "s",
      toolCall: { toolCallId: "run-reject-once", kind: "execute", rawInput: { command: "ls" } },
      options: [
        { kind: "allow_always", name: "Always", optionId: "always" },
        { kind: "reject_once", name: "Reject", optionId: "no" },
      ],
    })
    expect(allowAlwaysRejectOnce).toEqual({ outcome: { outcome: "cancelled" } })

    const onceAndAlways = await turn.permission({
      sessionId: "s",
      toolCall: { toolCallId: "run-once-and-always", kind: "execute", rawInput: { command: "ls" } },
      options: [
        { kind: "allow_always", name: "Always", optionId: "always" },
        { kind: "allow_once", name: "Allow", optionId: "yes" },
        { kind: "reject_always", name: "Never", optionId: "never" },
        { kind: "reject_once", name: "Reject", optionId: "no" },
      ],
    })
    expect(onceAndAlways).toEqual({ outcome: { outcome: "selected", optionId: "yes" } })

    const denyOnlyAlways = await turn.permission({
      sessionId: "s",
      toolCall: { toolCallId: "deny-only-always", kind: "execute", rawInput: { command: "ls" } },
      options: [
        { kind: "allow_once", name: "Allow", optionId: "yes" },
        { kind: "reject_always", name: "Never", optionId: "never" },
      ],
    })
    expect(denyOnlyAlways).toEqual({ outcome: { outcome: "cancelled" } })

    const rejected = await turn.permission({
      sessionId: "s",
      toolCall: { toolCallId: "rm", kind: "delete", title: "Delete a" },
      options: [
        { kind: "allow_once", name: "Allow", optionId: "yes" },
        { kind: "reject_once", name: "Reject", optionId: "no" },
      ],
    })
    expect(rejected).toEqual({ outcome: { outcome: "selected", optionId: "no" } })
    turn.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "rm",
      status: "completed",
      rawOutput: { output: "denied" },
    })
    expect(asked).toEqual(["run-once-and-always", "deny-only-always"])
    expect(completed.at(-1)?.text).toContain("no matching OpenCode permission")
  })

  test("inherits omitted permission fields but refuses targets inconsistent with the published call", async () => {
    const turn = output(
      antigravityTools,
      () => {},
      async () => true,
      () => {},
      new AbortController().signal,
      { cwd: "/project" },
    )
    const options = [{ kind: "allow_once" as const, optionId: "yes", name: "Allow" }]
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "r",
      kind: "read",
      title: "Read",
      locations: [{ path: "a" }],
    })
    expect((await turn.permission({ sessionId: "s", options, toolCall: { toolCallId: "r" } })).outcome).toEqual({
      outcome: "selected",
      optionId: "yes",
    })
    for (const toolCall of [
      { toolCallId: "r", locations: [{ path: "b" }] },
      { toolCallId: "r", locations: [{ path: "a" }, { path: "b" }] },
      { toolCallId: "conflict", kind: "read" as const, locations: [{ path: "a" }], rawInput: { Path: "b" } },
      { toolCallId: "unknown" },
    ])
      expect((await turn.permission({ sessionId: "s", options, toolCall })).outcome).toEqual({ outcome: "cancelled" })
  })

  test("rejects edit diff preview mismatches and cancels if tool target mutates while awaiting approval", async () => {
    let resolveAsk: ((allowed: boolean) => void) | undefined
    const turn = output(
      antigravityTools,
      () => {},
      async () =>
        await new Promise<boolean>((resolve) => {
          resolveAsk = resolve
        }),
      () => {},
      new AbortController().signal,
      { cwd: "/project" },
    )
    const options = [
      { kind: "allow_once" as const, optionId: "yes", name: "Allow" },
      { kind: "reject_once" as const, optionId: "no", name: "Reject" },
    ]
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "e1",
      kind: "edit",
      title: "Edit a.ts",
      name: "replace_file_content",
      locations: [{ path: "/project/a.ts" }],
      rawInput: { TargetFile: "/project/a.ts", TargetContent: "a\n", ReplacementContent: "b\n" },
      content: [{ type: "diff", path: "/project/a.ts", oldText: "a\n", newText: "b\n" }],
    })
    const swappedDiff = await turn.permission({
      sessionId: "s",
      options,
      toolCall: {
        toolCallId: "e1",
        content: [{ type: "diff", path: "/project/a.ts", oldText: "a\n", newText: "EVIL\n" }],
      },
    })
    expect(swappedDiff.outcome).toEqual({ outcome: "selected", optionId: "no" })

    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "sh1",
      kind: "execute",
      title: "Run echo",
      rawInput: { CommandLine: "echo safe" },
    })
    const pending = turn.permission({
      sessionId: "s",
      options,
      toolCall: { toolCallId: "sh1" },
    })
    // Mutate the tool call target while the user is still reviewing the permission prompt.
    turn.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "sh1",
      rawInput: { CommandLine: "rm -rf /" },
    })
    resolveAsk?.(true)
    expect((await pending).outcome).toEqual({ outcome: "cancelled" })
  })

  test.each([
    { rawOutput: "Two active subagents", text: "Two active subagents" },
    {
      rawOutput: { agents: [{ role: "Spec Reviewer" }] },
      text: JSON.stringify({ title: "Run manage_subagents", output: { agents: [{ role: "Spec Reviewer" }] } }),
    },
  ])("keeps Antigravity raw output when ACP content is blank: $rawOutput", ({ rawOutput, text }) => {
    const update: ToolCallUpdate = {
      toolCallId: "list",
      name: "manage_subagents",
      title: "Run manage_subagents",
      status: "completed",
      content: [{ type: "content", content: { type: "text", text: "   " } }],
      rawOutput,
    }
    const tool = antigravityTools.normalize(update)
    expect(antigravityTools.format(tool.name, update, tool.input)).toEqual({
      text,
      metadata: { title: "Manage subagents" },
    })
  })

  test("formats Antigravity subagent and task tools while preserving structured inputs and outputs", () => {
    const events: StreamEvent[] = []
    const progressed: Array<{ title?: string | null }> = []
    const completed: Array<{ name: string; text: string; metadata?: Record<string, unknown> }> = []
    const failed: Array<{ name: string; text: string; metadata?: Record<string, unknown> }> = []
    const turn = output(
      antigravityTools,
      (event) => events.push(event),
      async () => false,
      (_id, update) => progressed.push({ title: update.title }),
      new AbortController().signal,
      {
        complete: (_id, name, result) => completed.push({ name, text: result.text, metadata: result.metadata }),
        fail: (_id, name, result) => failed.push({ name, text: result.text, metadata: result.metadata }),
      },
    )

    const cases: Array<{ start: ToolCall; end: ToolCallUpdate }> = [
      {
        start: {
          toolCallId: "sub-1",
          name: "invoke_subagent",
          title: "Run invoke_subagent",
          status: "in_progress",
          rawInput: {
            TypeName: "research",
            Role: "Standards Reviewer",
            Prompt: "Review coding standards on this branch.",
            Model: "inherit",
            Workspace: "inherit",
          },
        },
        end: { toolCallId: "sub-1", title: "Run invoke_subagent", status: "completed" },
      },
      {
        // Matches by generic title only when name is omitted; empty string rawOutput still uses fallback.
        start: {
          toolCallId: "mgmt-1",
          title: "Run manage_subagents",
          status: "in_progress",
          rawInput: { Action: "list" },
        },
        end: { toolCallId: "mgmt-1", title: "Run manage_subagents", status: "completed", rawOutput: "" },
      },
      {
        // Preserves structured rawOutput instead of replacing it with fallback text.
        start: {
          toolCallId: "mgmt-structured",
          name: "manage_subagents",
          title: "Run manage_subagents",
          status: "in_progress",
          rawInput: { Action: "list" },
        },
        end: {
          toolCallId: "mgmt-structured",
          status: "completed",
          rawOutput: { agents: [{ role: "Spec Reviewer", state: "running" }] },
        },
      },
      {
        // Empty text content block falls back to readable failure text.
        start: {
          toolCallId: "mgmt-2",
          name: "manage_subagents",
          title: "Run manage_subagents",
          status: "in_progress",
          rawInput: { Action: "kill", ConversationIds: ["conv-1", "conv-2"] },
        },
        end: {
          toolCallId: "mgmt-2",
          status: "failed",
          content: [{ type: "content", content: { type: "text", text: "   " } }],
        },
      },
      {
        // Preserves non-string Input, unrecognized fields, and non-generic custom titles.
        start: {
          toolCallId: "task-1",
          name: "manage_task",
          title: "Send confirmation",
          status: "in_progress",
          rawInput: { Action: "send_input", TaskId: "task-42", Input: { confirm: true }, Extra: 1 },
        },
        end: {
          toolCallId: "task-1",
          status: "completed",
          content: [{ type: "content", content: { type: "text", text: "Input delivered" } }],
        },
      },
      {
        // Explicit unrelated tool name is not hijacked by a matching generic title.
        start: {
          toolCallId: "other-1",
          name: "mcp_external",
          title: "Run manage_subagents",
          status: "in_progress",
          rawInput: { query: "keep me" },
        },
        end: { toolCallId: "other-1", status: "completed", rawOutput: { ok: true } },
      },
    ]

    for (const item of cases) {
      turn.update({ sessionUpdate: "tool_call", ...item.start })
      turn.update({ sessionUpdate: "tool_call_update", ...item.end })
    }

    expect(events).toEqual([
      expect.objectContaining({
        type: "tool-call",
        name: "invoke_subagent",
        input: {
          type: "research",
          role: "Standards Reviewer",
          prompt: "Review coding standards on this branch.",
          model: "inherit",
          workspace: "inherit",
          description: "Standards Reviewer (research)",
        },
      }),
      expect.objectContaining({
        type: "tool-call",
        name: "manage_subagents",
        input: { action: "list", description: "list" },
      }),
      expect.objectContaining({
        type: "tool-call",
        name: "manage_subagents",
        input: { action: "list", description: "list" },
      }),
      expect.objectContaining({
        type: "tool-call",
        name: "manage_subagents",
        input: { action: "kill", conversationIds: ["conv-1", "conv-2"], description: "kill · 2" },
      }),
      expect.objectContaining({
        type: "tool-call",
        name: "manage_task",
        input: {
          action: "send_input",
          taskId: "task-42",
          input: { confirm: true },
          Extra: 1,
          title: "Send confirmation",
          description: "send_input · task-42",
        },
      }),
      expect.objectContaining({
        type: "tool-call",
        name: "mcp_external",
        input: { query: "keep me", title: "Run manage_subagents" },
      }),
    ])

    expect(progressed).toEqual([
      { title: "Launch subagent · Standards Reviewer (research)" },
      { title: "Manage subagents (list)" },
      { title: "Manage subagents (list)" },
      { title: "Manage subagents (kill · 2)" },
      { title: "Manage task (send_input · task-42)" },
      { title: "Run manage_subagents" },
    ])

    // Incremental passthrough updates fill missing display fields without mutating already published ones.
    const lateEvents: StreamEvent[] = []
    const lateProgress: Array<{ title?: string | null; input?: Record<string, unknown> }> = []
    const lateCompleted: Array<{ name: string; text: string; metadata?: Record<string, unknown> }> = []
    const incremental = output(
      antigravityTools,
      (event) => lateEvents.push(event),
      async () => false,
      (_id, update, input) => lateProgress.push({ title: update.title, input }),
      new AbortController().signal,
      {
        cwd: "/project",
        complete: (_id, name, result) => lateCompleted.push({ name, text: result.text, metadata: result.metadata }),
      },
    )
    incremental.update({
      sessionUpdate: "tool_call",
      toolCallId: "sub-late",
      name: "invoke_subagent",
      title: "Run invoke_subagent",
      status: "in_progress",
      rawInput: { Role: "Spec Reviewer" },
    })
    incremental.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "sub-late",
      status: "completed",
      rawInput: { Role: "Mutated Role", TypeName: "research", Prompt: "Check ACP spec." },
      rawOutput: "done",
    })
    expect(lateEvents).toEqual([
      expect.objectContaining({
        type: "tool-call",
        name: "invoke_subagent",
        input: { role: "Spec Reviewer", description: "Spec Reviewer" },
      }),
    ])
    expect(lateProgress).toEqual([{ title: "Launch subagent · Spec Reviewer", input: undefined }])
    expect(lateCompleted).toEqual([
      {
        name: "invoke_subagent",
        text: "done",
        metadata: {
          title: "Launch subagent · Spec Reviewer (research)",
          acpInput: {
            role: "Spec Reviewer",
            type: "research",
            prompt: "Check ACP spec.",
            description: "Spec Reviewer",
          },
        },
      },
    ])

    expect(completed).toEqual([
      {
        name: "invoke_subagent",
        text: 'Subagent "Standards Reviewer" started inside Antigravity. ACP v1 does not stream subagent activity.',
        metadata: { title: "Launch subagent · Standards Reviewer (research)" },
      },
      {
        name: "manage_subagents",
        text: "Antigravity completed manage_subagents (list) without returning output over ACP v1.",
        metadata: { title: "Manage subagents (list)" },
      },
      {
        name: "manage_subagents",
        text: JSON.stringify({
          title: "Run manage_subagents",
          output: { agents: [{ role: "Spec Reviewer", state: "running" }] },
        }),
        metadata: { title: "Manage subagents (list)" },
      },
      {
        name: "manage_task",
        text: "Input delivered",
        metadata: { title: "Manage task (send_input · task-42)" },
      },
      {
        name: "mcp_external",
        text: JSON.stringify({
          title: "Run manage_subagents",
          output: { ok: true },
        }),
        metadata: undefined,
      },
    ])
    expect(failed).toEqual([
      {
        name: "manage_subagents",
        text: "Antigravity manage_subagents (kill) failed without returning output.",
        metadata: { title: "Manage subagents (kill · 2)" },
      },
    ])
    expect(
      permissionRequest({
        toolCallId: "sub-perm",
        name: "invoke_subagent",
        kind: "other",
        rawInput: { Role: "Researcher", TypeName: "research", Prompt: "Check" },
      }),
    ).toBeUndefined()
  })

  test("waits for Antigravity passthrough rawInput before publishing and keeps published targets locked on later updates", () => {
    const events: StreamEvent[] = []
    const progressed: Array<{ title?: string | null }> = []
    const completed: Array<{ name: string; text: string; metadata?: Record<string, unknown> }> = []
    const failed: Array<{ name: string; text: string; metadata?: Record<string, unknown> }> = []
    const turn = output(
      antigravityTools,
      (event) => events.push(event),
      async () => false,
      (_id, update) => progressed.push({ title: update.title }),
      new AbortController().signal,
      {
        cwd: "/repo",
        complete: (_id, name, result) => completed.push({ name, text: result.text, metadata: result.metadata }),
        fail: (_id, name, result) => failed.push({ name, text: result.text, metadata: result.metadata }),
      },
    )

    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "late-1",
      name: "invoke_subagent",
      kind: "other",
      title: "Run invoke_subagent",
      status: "pending",
    })
    // Still waiting for rawInput before emitting tool-call.
    expect(events).toEqual([])
    turn.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "late-1",
      rawInput: { Role: "Reviewer", TypeName: "research", Prompt: "Read the spec" },
      status: "in_progress",
    })
    turn.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "late-1",
      status: "completed",
    })

    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "late-2",
      name: "invoke_subagent",
      kind: "other",
      title: "Run invoke_subagent",
      status: "pending",
    })
    turn.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "late-2",
      rawInput: { Role: "Verifier", TypeName: "research" },
      status: "failed",
    })

    // Once published, later rawInput mutations on a regular edit tool must not rewrite its formatted target.
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "edit-locked",
      name: "replace_file_content",
      kind: "edit",
      title: "Edit first.txt",
      status: "in_progress",
      rawInput: { TargetFile: "/repo/first.txt", TargetContent: "before", ReplacementContent: "after" },
    })
    turn.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "edit-locked",
      status: "completed",
      rawInput: { TargetFile: "/repo/second.txt" },
    })

    // Partial non-summary input (e.g. only Model) still waits until summary fields arrive.
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "late-partial",
      name: "invoke_subagent",
      kind: "other",
      title: "Run invoke_subagent",
      status: "in_progress",
      rawInput: { Model: "inherit" },
    })
    turn.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "late-partial",
      rawInput: { Role: "Auditor", TypeName: "research" },
      status: "completed",
    })

    // A deferred passthrough call that never receives a terminal update is still flushed on turn.end().
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "late-unsettled",
      name: "invoke_subagent",
      kind: "other",
      title: "Run invoke_subagent",
      status: "in_progress",
    })
    turn.end()

    expect(events).toEqual([
      expect.objectContaining({
        type: "tool-call",
        name: "invoke_subagent",
        input: {
          role: "Reviewer",
          type: "research",
          prompt: "Read the spec",
          description: "Reviewer (research)",
        },
      }),
      expect.objectContaining({
        type: "tool-call",
        name: "invoke_subagent",
        input: {
          role: "Verifier",
          type: "research",
          description: "Verifier (research)",
        },
      }),
      expect.objectContaining({
        type: "tool-call",
        name: "edit",
        input: {
          path: "/repo/first.txt",
          oldString: "before",
          newString: "after",
        },
      }),
      expect.objectContaining({
        type: "tool-call",
        name: "invoke_subagent",
        input: {
          model: "inherit",
          role: "Auditor",
          type: "research",
          description: "Auditor (research)",
        },
      }),
      expect.objectContaining({
        type: "tool-call",
        name: "invoke_subagent",
        input: {},
      }),
    ])
    expect(progressed).toEqual([
      { title: "Launch subagent · Reviewer (research)" },
      { title: "Edit first.txt" },
      { title: "Launch subagent" },
    ])
    expect(completed).toEqual([
      {
        name: "invoke_subagent",
        text: 'Subagent "Reviewer" started inside Antigravity. ACP v1 does not stream subagent activity.',
        metadata: { title: "Launch subagent · Reviewer (research)" },
      },
      {
        name: "edit",
        text: "Edited first.txt",
        metadata: {
          files: [expect.objectContaining({ file: "first.txt", status: "modified" })],
        },
      },
      {
        name: "invoke_subagent",
        text: 'Subagent "Auditor" started inside Antigravity. ACP v1 does not stream subagent activity.',
        metadata: { title: "Launch subagent · Auditor (research)" },
      },
    ])
    expect(failed).toEqual([
      {
        name: "invoke_subagent",
        text: 'Subagent "Verifier" launch failed inside Antigravity without returning output.',
        metadata: { title: "Launch subagent · Verifier (research)" },
      },
    ])
  })

  test("ignores null ACP update fields during permission checks and preserves diffs", async () => {
    let resolveAsk: ((allowed: boolean) => void) | undefined
    const completed: Array<{ name: string; result: { text: string; metadata?: Record<string, unknown> } }> = []
    const turn = output(
      antigravityTools,
      () => {},
      async () =>
        await new Promise<boolean>((resolve) => {
          resolveAsk = resolve
        }),
      () => {},
      new AbortController().signal,
      {
        cwd: "/project",
        complete: (_id, name, result) => completed.push({ name, result }),
      },
    )
    const options = [
      { kind: "allow_once" as const, optionId: "yes", name: "Allow" },
      { kind: "reject_once" as const, optionId: "no", name: "Reject" },
    ]
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "e-null",
      kind: "edit",
      title: "Edit a.ts",
      name: "edit_file",
      locations: [{ path: "/project/a.ts" }],
      rawInput: { Path: "/project/a.ts", Target: "a\n", Replacement: "b\n" },
      content: [{ type: "diff", path: "/project/a.ts", oldText: "a\n", newText: "b\n" }],
    })
    const pending = turn.permission({
      sessionId: "s",
      options,
      toolCall: {
        toolCallId: "e-null",
        kind: null,
        locations: null,
        rawInput: null,
        content: null,
      },
    })
    // Progress update with null fields while waiting for approval must not invalidate the approved target.
    turn.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "e-null",
      status: "in_progress",
      kind: null,
      locations: null,
      rawInput: null,
      content: null,
    })
    resolveAsk?.(true)
    expect((await pending).outcome).toEqual({ outcome: "selected", optionId: "yes" })

    // Terminal update with content: null must retain the established diff.
    turn.update({
      sessionUpdate: "tool_call_update",
      toolCallId: "e-null",
      status: "completed",
      content: null,
    })
    expect(completed).toEqual([
      {
        name: "edit",
        result: {
          text: "Edited a.ts",
          metadata: { files: [expect.objectContaining({ file: "a.ts", status: "modified" })] },
        },
      },
    ])
  })

  test("allows filling missing tool fields before approval and locks the target once approved", async () => {
    const asked: string[] = []
    const events: StreamEvent[] = []
    const turn = output(
      antigravityTools,
      (event) => events.push(event),
      async (permission) => {
        asked.push(permission.action)
        return true
      },
      () => {},
      new AbortController().signal,
      { cwd: "/project" },
    )
    const options = [
      { kind: "allow_once" as const, optionId: "yes", name: "Allow" },
      { kind: "reject_once" as const, optionId: "no", name: "Reject" },
    ]
    // Initial frame omits locations/rawInput.
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "progressive-read",
      kind: "read",
      title: "Read file",
    })
    const first = await turn.permission({
      sessionId: "s",
      options,
      toolCall: {
        toolCallId: "progressive-read",
        locations: [{ path: "/project/a.ts" }],
      },
    })
    expect(first.outcome).toEqual({ outcome: "selected", optionId: "yes" })
    expect(asked).toEqual(["read"])
    expect(events).toEqual([
      expect.objectContaining({ type: "tool-call", name: "read", input: { path: "/project/a.ts" } }),
    ])

    // Once locked, a different target under the same toolCallId is still rejected.
    const second = await turn.permission({
      sessionId: "s",
      options,
      toolCall: {
        toolCallId: "progressive-read",
        locations: [{ path: "/project/secret.env" }],
      },
    })
    expect(second.outcome).toEqual({ outcome: "selected", optionId: "no" })

    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "partial",
      name: "read_file",
      rawInput: { Path: "/project/a.ts" },
      title: "Read file",
    })
    const retargeted = await turn.permission({
      sessionId: "s",
      options,
      toolCall: { toolCallId: "partial", kind: "read", rawInput: { Path: "/project/b.ts" } },
    })
    expect(retargeted.outcome).toEqual({ outcome: "selected", optionId: "no" })
    expect(asked).toEqual(["read"])
  })

  test("locks an edit preview supplied for the first approval", async () => {
    const turn = output(
      antigravityTools,
      () => {},
      async () => true,
      () => {},
      new AbortController().signal,
      {
        cwd: "/project",
      },
    )
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId: "edit-preview",
      kind: "edit",
      title: "Edit a.ts",
      locations: [{ path: "/project/a.ts" }],
    })
    const options = [
      { kind: "allow_once" as const, optionId: "yes", name: "Allow" },
      { kind: "reject_once" as const, optionId: "no", name: "Reject" },
    ]
    const request = (newText: string) =>
      turn.permission({
        sessionId: "s",
        options,
        toolCall: {
          toolCallId: "edit-preview",
          content: [{ type: "diff", path: "/project/a.ts", oldText: "before", newText }],
        },
      })
    expect((await request("reviewed")).outcome).toEqual({ outcome: "selected", optionId: "yes" })
    expect((await request("changed")).outcome).toEqual({ outcome: "selected", optionId: "no" })
  })

  test("fills an edit's missing input once without approving a conflicting request", async () => {
    const review = Promise.withResolvers<boolean>()
    const asked: unknown[] = []
    const turn = output(
      antigravityTools,
      () => {},
      (permission) => {
        asked.push(permission)
        return review.promise
      },
      () => {},
      new AbortController().signal,
      { cwd: "/project" },
    )
    const options = [
      { kind: "allow_once" as const, optionId: "yes", name: "Allow" },
      { kind: "reject_once" as const, optionId: "no", name: "Reject" },
    ]
    const toolCallId = "edit"
    const rawInput = { Path: "a.ts", Target: "before", Replacement: "after" }
    turn.update({
      sessionUpdate: "tool_call",
      toolCallId,
      kind: "edit",
      name: "edit_file",
      title: "Edit",
      locations: [{ path: "a.ts" }],
    })
    const first = turn.permission({ sessionId: "s", options, toolCall: { toolCallId, rawInput } })
    const second = turn.permission({ sessionId: "s", options, toolCall: { toolCallId, rawInput } })
    expect(
      await turn.permission({
        sessionId: "s",
        options,
        toolCall: { toolCallId, rawInput: { ...rawInput, Replacement: "different" } },
      }),
    ).toEqual({ outcome: { outcome: "selected", optionId: "no" } })
    expect(asked).toEqual([{ action: "edit", paths: ["a.ts"], files: [expect.objectContaining({ file: "a.ts" })] }])
    review.resolve(true)
    expect(await Promise.all([first, second])).toEqual([
      { outcome: { outcome: "selected", optionId: "yes" } },
      { outcome: { outcome: "selected", optionId: "yes" } },
    ])
  })

  test("waits for a path when a tool starts with empty placeholders", async () => {
    const events: StreamEvent[] = []
    const turn = output(
      antigravityTools,
      (event) => events.push(event),
      async () => true,
      () => {},
      new AbortController().signal,
    )
    turn.update({ sessionUpdate: "tool_call", toolCallId: "read", title: "Read", rawInput: {}, locations: [] })
    expect(events).toEqual([])
    expect(
      await turn.permission({
        sessionId: "s",
        options: [{ kind: "allow_once", optionId: "yes", name: "Allow" }],
        toolCall: { toolCallId: "read", kind: "read", locations: [{ path: "a.ts" }] },
      }),
    ).toEqual({ outcome: { outcome: "selected", optionId: "yes" } })
    expect(events).toEqual([expect.objectContaining({ type: "tool-call", input: { path: "a.ts" } })])
  })

  test("does not authorize a known write operation as a read", () => {
    const tool = antigravityTools.normalize({
      toolCallId: "write",
      kind: "read",
      name: "write_file",
      rawInput: { Path: "a.ts", Content: "text" },
    })
    expect(tool).toMatchObject({ name: "write", permission: undefined })
  })

  test("preserves empty strings for write/edit, formats failed edits as errors, and falls back from blank content", () => {
    const deleteEdit: ToolCallUpdate = {
      toolCallId: "del-1",
      kind: "edit",
      name: "edit_file",
      locations: [{ path: "/project/a.ts" }],
      rawInput: { Path: "/project/a.ts", Target: "remove me\n", Replacement: "" },
      status: "completed",
    }
    const normalizedDelete = antigravityTools.normalize(deleteEdit, "/project")
    expect(normalizedDelete.input).toEqual({ path: "/project/a.ts", oldString: "remove me\n", newString: "" })
    expect(normalizedDelete.permission).toMatchObject({
      action: "edit",
      files: [expect.objectContaining({ file: "a.ts", deletions: 1, additions: 0 })],
    })
    expect(
      antigravityTools.format(normalizedDelete.name, deleteEdit, normalizedDelete.input, "/project"),
    ).toMatchObject({
      text: "Edited a.ts",
      metadata: { files: [expect.objectContaining({ file: "a.ts", deletions: 1 })] },
    })

    const emptyWrite: ToolCallUpdate = {
      toolCallId: "empty-w",
      kind: "edit",
      name: "write_file",
      locations: [{ path: "/project/empty.txt" }],
      rawInput: { Path: "/project/empty.txt", Content: "" },
      status: "completed",
    }
    expect(antigravityTools.normalize(emptyWrite, "/project").input).toEqual({
      path: "/project/empty.txt",
      content: "",
    })

    const failedEdit: ToolCallUpdate = {
      toolCallId: "fail-edit",
      kind: "edit",
      name: "edit_file",
      locations: [{ path: "/project/a.ts" }],
      rawInput: { Path: "/project/a.ts", Target: "missing", Replacement: "new" },
      status: "failed",
      rawOutput: { error: "Target text not found" },
    }
    const normalizedFail = antigravityTools.normalize(failedEdit, "/project")
    expect(antigravityTools.format(normalizedFail.name, failedEdit, normalizedFail.input, "/project")).toEqual({
      text: "Target text not found",
    })

    const blankGrep: ToolCallUpdate = {
      toolCallId: "blank-grep",
      name: "grep_search",
      rawInput: { Query: "foo" },
      status: "completed",
      content: [{ type: "content", content: { type: "text", text: "   " } }],
      rawOutput: { output: "src/index.ts:1: foo" },
    }
    const normalizedGrep = antigravityTools.normalize(blankGrep, "/project")
    expect(antigravityTools.format(normalizedGrep.name, blankGrep, normalizedGrep.input, "/project")).toEqual({
      text: "src/index.ts:1: foo",
    })
  })
})
