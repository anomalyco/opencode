import { describe, expect, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { draftID, learnedNotice, parseDraft, writeSkill } from "@opencode/core/plugin/skills"

const answer = `---
name: retry-a-flaky-test
description: Use when a test fails once and passes on the second run.
---

1. Run the test alone.
2. Check for shared state.
3. Fix the state, not the test.
`

describe("parseDraft", () => {
  test("reads a plain SKILL.md answer", () => {
    expect(parseDraft(answer)).toEqual({
      name: "retry-a-flaky-test",
      description: "Use when a test fails once and passes on the second run.",
      body: "1. Run the test alone.\n2. Check for shared state.\n3. Fix the state, not the test.",
    })
  })

  test("strips a code fence the model added anyway", () => {
    expect(parseDraft("```markdown\n" + answer + "```")?.name).toBe("retry-a-flaky-test")
  })

  test("keeps a supersedes id and drops an unsafe one", () => {
    const keeps = answer.replace("description:", "supersedes: old-flaky\n---\ndescription:")
    expect(parseDraft(keeps)?.supersedes).toBeUndefined()
    const replaced = answer.replace("---\n\n1.", "supersedes: old-flaky\n---\n\n1.")
    expect(parseDraft(replaced)?.supersedes).toBe("old-flaky")
  })

  test("refuses an answer that is not one skill", () => {
    expect(parseDraft("Here is a skill for you!")).toBeUndefined()
    expect(parseDraft("---\nname: Not A Slug\ndescription: x\n---\nbody")).toBeUndefined()
    expect(parseDraft("---\nname: no-body\ndescription: x\n---\n\n")).toBeUndefined()
  })
})

describe("writeSkill", () => {
  test("writes the frontmatter the loader reads, and refuses to overwrite", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "skills-"))
    try {
      const draft = parseDraft(answer)!
      const file = await writeSkill(dir, draft)
      expect(file).toBe(path.join(dir, "retry-a-flaky-test", "SKILL.md"))
      const text = await Bun.file(file).text()
      expect(text.startsWith("---\nname: retry-a-flaky-test\ndescription: Use when")).toBe(true)
      expect(text).toContain("1. Run the test alone.")
      expect(learnedNotice(draft, file)).toContain("Learned retry-a-flaky-test")
      await expect(writeSkill(dir, draft)).rejects.toThrow("already exists")
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  })

  test("a draft is filed under its own name", () => {
    expect(draftID(parseDraft(answer)!)).toBe("retry-a-flaky-test")
  })
})
