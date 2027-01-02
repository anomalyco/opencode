import { describe, expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { Effect } from "effect"
import { tmpdir } from "../fixture/tmpdir"
import { ACPPermission } from "../../src/acp/permission"

describe("acp completed diffs", () => {
  test("leaves a script's changes alone: some have no diff, and a file can change more than once", async () => {
    await using tmp = await tmpdir()
    await Bun.write(`${tmp.path}/a.txt`, "a\nb\nc\n")
    const update = { sessionUpdate: "tool_call_update", toolCallId: "call_1", status: "completed" } as SessionUpdate
    const result = await Effect.runPromise(
      ACPPermission.withCompletedDiffs(
        update,
        {
          toolName: "execute",
          input: { code: "1" },
          metadata: {
            files: [
              { file: "a.txt", status: "modified", additions: 1, deletions: 0, patch: "@@ -1 +1,2 @@\n a\n+b\n" },
              { file: "a.txt", status: "modified", additions: 1, deletions: 0, patch: "@@ -1,2 +1,3 @@\n a\n b\n+c\n" },
            ],
          },
        },
        tmp.path,
      ),
    )
    expect(result).toBe(update)
  })

  test("rebuilds a patch's old text with the file's own context lines", async () => {
    await using tmp = await tmpdir()
    const oldText = "    if a:\n        flag = 1\n        value = 2\n"
    const newText = "    if a:\n        flag = 3\n        extra = 4\n        value = 2\n"
    await Bun.write(`${tmp.path}/a.py`, newText)
    const update = { sessionUpdate: "tool_call_update", toolCallId: "call_1", status: "completed" } as SessionUpdate
    const result = await Effect.runPromise(
      ACPPermission.withCompletedDiffs(
        update,
        {
          toolName: "patch",
          input: {
            patchText:
              "*** Begin Patch\n*** Update File: a.py\n@@\n-        flag = 1\n+        flag = 3\n+        extra = 4\n     value = 2\n*** End Patch",
          },
          metadata: {
            files: [
              {
                file: "a.py",
                status: "modified",
                additions: 2,
                deletions: 1,
                // Core trims the common indentation from the patch tool's diffs.
                patch: "@@ -1,3 +1,4 @@\n if a:\n-    flag = 1\n+    flag = 3\n+    extra = 4\n     value = 2\n",
              },
            ],
          },
        },
        tmp.path,
      ),
    )
    expect(result).toMatchObject({ content: [{ type: "diff", path: `${tmp.path}/a.py`, oldText, newText }] })
  })
})
