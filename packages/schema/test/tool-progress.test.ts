import { describe, expect, test } from "bun:test"
import { ToolProgress } from "../src/tool-progress.js"

describe("ToolProgress", () => {
  test("diffs appended calls, status updates, and unchanged files then reconstructs identical metadata", () => {
    const first = {
      background: true,
      toolCalls: [{ tool: "read", status: "running", input: { path: "a.ts" } }],
      files: [{ file: "a.ts", status: "modified", additions: 2, deletions: 1 }],
    }
    const snap1 = ToolProgress.snapshotMetadata(first)
    expect(snap1).toBeDefined()

    const second = {
      background: true,
      toolCalls: [
        { tool: "read", status: "completed", input: { path: "a.ts" } },
        { tool: "edit", status: "running", input: { path: "b.ts" } },
      ],
      files: [{ file: "a.ts", status: "modified", additions: 2, deletions: 1 }],
    }
    const diff = ToolProgress.diffMetadata(snap1!, second)
    expect(diff).toBeDefined()
    expect(diff!.metadata).toEqual({
      background: true,
      filesUnchanged: true,
      toolCallsPatch: {
        base: 1,
        append: [{ tool: "edit", status: "running", input: { path: "b.ts" } }],
        status: { "0": "completed" },
      },
    })

    const reconstructed = ToolProgress.applyMetadata(first, diff!.metadata)
    expect(reconstructed).toEqual(second)
  })

  test("includes files in patch when files changed", () => {
    const first = {
      toolCalls: [{ tool: "edit", status: "running", input: { path: "a.ts" } }],
      files: [{ file: "a.ts", status: "modified", additions: 1, deletions: 0 }],
    }
    const snap1 = ToolProgress.snapshotMetadata(first)!
    const second = {
      toolCalls: [{ tool: "edit", status: "completed", input: { path: "a.ts" } }],
      files: [
        { file: "a.ts", status: "modified", additions: 1, deletions: 0 },
        { file: "b.ts", status: "added", additions: 5, deletions: 0 },
      ],
    }
    const diff = ToolProgress.diffMetadata(snap1, second)!
    expect(diff.metadata.filesUnchanged).toBeUndefined()
    expect(diff.metadata.files).toEqual(second.files)
    expect(ToolProgress.applyMetadata(first, diff.metadata)).toEqual(second)
  })

  test("falls back to full replacement when toolCalls shrank or mutated an existing row input", () => {
    const first = {
      toolCalls: [
        { tool: "read", status: "completed", input: { path: "a.ts" } },
        { tool: "read", status: "running", input: { path: "b.ts" } },
      ],
    }
    const snap1 = ToolProgress.snapshotMetadata(first)!
    expect(ToolProgress.diffMetadata(snap1, { toolCalls: [{ tool: "read", status: "completed", input: { path: "a.ts" } }] })).toBeUndefined()
    expect(
      ToolProgress.diffMetadata(snap1, {
        toolCalls: [
          { tool: "read", status: "completed", input: { path: "changed.ts" } },
          { tool: "read", status: "completed", input: { path: "b.ts" } },
        ],
      }),
    ).toBeUndefined()
  })

  test("passes full metadata through unchanged when no toolCallsPatch is present", () => {
    const full = { toolCalls: [{ tool: "shell", status: "running" }] }
    expect(ToolProgress.applyMetadata({ toolCalls: [] }, full)).toBe(full)
  })

  test("materializer tracks per-call state and clears on terminal events and server.connected", () => {
    const materializer = ToolProgress.createMaterializer()
    const base = { sessionID: "ses_1", assistantMessageID: "msg_1", id: "call_1" }
    const progress = (metadata: Record<string, unknown>) =>
      materializer.apply({ type: "session.tool.progress", data: { ...base, metadata } }).data.metadata

    expect(progress({ toolCalls: [{ tool: "read", status: "running", input: { path: "a.ts" } }] })).toEqual({
      toolCalls: [{ tool: "read", status: "running", input: { path: "a.ts" } }],
    })

    expect(
      progress({
        toolCallsPatch: {
          base: 1,
          status: { "0": "completed" },
          append: [{ tool: "write", status: "running", input: { path: "b.ts" } }],
        },
      }),
    ).toEqual({
      toolCalls: [
        { tool: "read", status: "completed", input: { path: "a.ts" } },
        { tool: "write", status: "running", input: { path: "b.ts" } },
      ],
    })

    // Terminal event clears tracked state for that call.
    materializer.apply({ type: "session.tool.success", data: { ...base, content: [{ type: "text", text: "ok" }] } })
    expect(
      progress({ toolCallsPatch: { base: 0, append: [{ tool: "read", status: "running" }] } }),
    ).toEqual({ toolCalls: [{ tool: "read", status: "running" }] })

    // Reconnect clears all tracked calls.
    materializer.apply({ type: "server.connected", data: {} })
    expect(
      progress({ toolCallsPatch: { base: 0, append: [{ tool: "edit", status: "running" }] } }),
    ).toEqual({ toolCalls: [{ tool: "edit", status: "running" }] })
  })
})
