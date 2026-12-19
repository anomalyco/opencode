import { describe, expect, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { curateNotice, draftID, learnedNotice, parseCurate, parseDraft, writeSkill } from "@opencode/core/plugin/skills"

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

  test("ignores a supersedes field a model adds anyway", () => {
    const withField = answer.replace("---\n\n1.", "supersedes: old-flaky\n---\n\n1.")
    expect(parseDraft(withField)).toEqual(parseDraft(answer))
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
      const install = path.join(dir, "retry-a-flaky-test")
      expect(learnedNotice(draft, file, install)).toContain("Learned retry-a-flaky-test")
      const notice = learnedNotice(draft, file, install)
      expect(notice).toContain(`mkdir -p ${path.dirname(install)}`)
      expect(notice).toContain(`mv ${path.dirname(file)} ${install}`)
      await expect(writeSkill(dir, draft)).rejects.toThrow("already exists")
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  })

  test("a pending draft can be written again by a retried run, and nothing else is touched", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "skills-"))
    const library = mkdtempSync(path.join(tmpdir(), "library-"))
    try {
      await writeSkill(library, { name: "installed", description: "keep", body: "keep body" })
      await writeSkill(dir, { name: "draft", description: "first", body: "first body" })
      await expect(writeSkill(dir, { name: "draft", description: "second", body: "second body" })).rejects.toThrow(
        "already exists",
      )
      const file = await writeSkill(dir, { name: "draft", description: "second", body: "second body" }, { overwrite: true })
      expect(await Bun.file(file).text()).toContain("description: second")
      expect(await Bun.file(path.join(library, "installed", "SKILL.md")).exists()).toBe(true)
    } finally {
      rmSync(dir, { recursive: true, force: true })
      rmSync(library, { recursive: true, force: true })
    }
  })

  test("a draft is filed under its own name", () => {
    expect(draftID(parseDraft(answer)!)).toBe("retry-a-flaky-test")
  })
})

describe("parseCurate", () => {
  const answer = `{"duplicates":[{"ids":["a","b"],"keep":"a","why":"same procedure"}],"stale":[],"bloated":[{"id":"c","lines":140,"why":"split it"}]}`

  test("reads the one JSON line, with or without a fence", () => {
    expect(parseCurate(answer)?.duplicates[0]?.keep).toBe("a")
    expect(parseCurate("```json\n" + answer + "\n```")?.bloated[0]?.lines).toBe(140)
  })

  test("returns nothing for prose or a wrong shape", () => {
    expect(parseCurate("Here is the report!")).toBeUndefined()
    expect(parseCurate('{"duplicates":"none"}')).toBeUndefined()
  })

  test("renders the lines a member reads", () => {
    const text = curateNotice(parseCurate(answer)!)
    expect(text).toContain("Curate report: 1 duplicate sets, 0 stale, 1 bloated")
    expect(text).toContain("merge a, b into a: same procedure")
  })
})
