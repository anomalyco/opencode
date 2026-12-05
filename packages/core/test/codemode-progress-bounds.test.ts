import { describe, expect, test } from "bun:test"
import { CodeModeDiffs } from "@opencode/core/codemode/diffs"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { Tool } from "@opencode/schema/tool"
import { Effect, Schema } from "effect"
import { it } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { noToolCalls } from "./lib/tool"

describe("CodeModeTool.capInput", () => {
  test("caps long strings, arrays, object keys, and depth within tight budgets", () => {
    const shown = { chars: 0 }
    const big = "x".repeat(5_000)
    const manyKeys = Object.fromEntries(Array.from({ length: 30 }, (_, i) => [`k${i}`, i]))
    const deep = { a: { b: { c: { d: "leaf" } } } }

    const capped = CodeModeTool.capInput(
      {
        path: "src/app.ts",
        content: big,
        items: Array.from({ length: 20 }, (_, i) => `item_${i}`),
        nested: manyKeys,
        deep,
      },
      shown,
    )

    expect(capped).toBeDefined()
    expect(capped!.path).toBe("src/app.ts")
    expect(String(capped!.content)).toContain("more chars]")
    expect(String(capped!.content).length).toBeLessThan(600)
    expect(Array.isArray(capped!.items)).toBe(true)
    expect((capped!.items as unknown[]).length).toBe(9) // 8 items + overflow marker
    expect(Object.keys(capped!.nested as Record<string, unknown>).length).toBe(17) // 16 keys + overflow marker
    expect((capped!.deep as Record<string, Record<string, unknown>>).a.b).toBe("{…}")
  })

  test("degrades to short previews after soft budget and summary-only keys after hard budget", () => {
    const shown = { chars: 0 }
    // Spend past the 32k soft budget
    for (let i = 0; i < 70; i++) {
      CodeModeTool.capInput({ content: "a".repeat(512) }, shown)
    }
    const afterSoft = CodeModeTool.capInput({ path: "src/a.ts", content: "b".repeat(500) }, shown)!
    expect(String(afterSoft.content).length).toBeLessThan(160)
    expect(afterSoft.path).toBe("src/a.ts")

    // Spend past the 64k hard budget
    shown.chars = 70_000
    const afterHard = CodeModeTool.capInput(
      { path: "src/keep.ts", method: "write", content: "secret-bulk-body", extra: "dropped" },
      shown,
    )
    expect(afterHard).toEqual({ path: "src/keep.ts", method: "write" })

    const noSummaryKeys = CodeModeTool.capInput({ body: "bulk", other: 123 }, shown)
    expect(noSummaryKeys).toBeUndefined()
  })
})

describe("CodeModeDiffs.summary", () => {
  test("omits patch text while preserving file metadata and keeping full patches in files()", () => {
    const diffs = CodeModeDiffs.make()
    diffs.record({ file: "src/a.ts", status: "modified", additions: 10, deletions: 2, patch: "@@ -1 +1 @@\n+x" })

    expect(diffs.summary()).toEqual([{ file: "src/a.ts", status: "modified", additions: 10, deletions: 2 }])
    expect(diffs.files()).toEqual([
      { file: "src/a.ts", status: "modified", additions: 10, deletions: 2, patch: "@@ -1 +1 @@\n+x" },
    ])
  })
})

describe("CodeModeTool progress", () => {
  it.live("omits diff patches from live progress while keeping them in the final result", () =>
    Effect.gen(function* () {
      const updates: Array<Tool.Metadata> = []
      const editTool: Tool.Info = {
        name: "edit",
        description: "edit",
        input: Schema.Record(Schema.String, Schema.Unknown),
        execute: () => Effect.succeed({ content: "ok" }),
      }
      const permission = yield* Effect.provide(
        Effect.gen(function* () {
          const { Permission } = yield* Effect.promise(() => import("@opencode/core/permission"))
          return yield* Permission.Service
        }),
        permissionLayer({ assert: () => Effect.void }),
      )
      const tool = CodeModeTool.create(
        { tools: new Map([["edit", editTool]]) },
        CodeModeTool.plain,
        () =>
          Effect.succeed({
            content: "edited",
            metadata: {
              files: [{ file: "src/a.ts", status: "modified", additions: 1, deletions: 1, patch: "@@ -1 +1 @@\n-a\n+b" }],
            },
          }),
        permission,
      )
      const result = yield* tool.execute(
        {
          code: `
            await tools.edit({ path: "src/a.ts", oldString: "a", newString: "b".repeat(4000) });
            await tools.edit({ path: "src/a.ts", oldString: "b", newString: "c" });
            return "ok";
          `,
        },
        {
          sessionID: Session.ID.make("ses_cm_bounds"),
          agent: Agent.ID.make("build"),
          messageID: SessionMessage.ID.create(),
          id: Tool.CallID.make("call_cm_bounds"),
          progress: (meta) =>
            Effect.sync(() => {
              updates.push(meta)
            }),
          tool: noToolCalls,
        },
      )

      for (const update of updates) {
        const files = (update.files ?? []) as Array<Record<string, unknown>>
        for (const file of files) expect(file.patch).toBeUndefined()
      }
      const finalFiles = (result.metadata.files ?? []) as Array<Record<string, unknown>>
      expect(finalFiles.length).toBe(2)
      expect(finalFiles[0]?.patch).toContain("+b")
      const finalCalls = result.metadata.toolCalls as Array<{ input?: { newString?: string } }>
      expect(finalCalls[0]?.input?.newString?.length).toBeLessThan(600)
    }),
  )
})
