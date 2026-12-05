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
          metadata: { status: "exited", exitCode: 0 },
        },
      },
    ])
  })
})
