import { describe, expect, test } from "bun:test"
import { Skill } from "@opencode/schema/skill"
import { typedSkillMentions } from "../src/component/prompt/typed-mentions"

// The composer's chip spans use the editor's width measure; for these ASCII fixtures identity is
// the measure.
const measure = (value: string) => value.length
const skills = (ids: string[]) => ids.map((id) => ({ id: Skill.ID.make(id) }))
const mention = (id: string, start: number, end: number) => ({
  id: Skill.ID.make(id),
  mention: { start, end, text: `@${id}` },
})

describe("typedSkillMentions", () => {
  test("attaches a typed @skill-id that exactly matches a registered skill", () => {
    expect(typedSkillMentions("@triage https://example.com", [], ["triage"], measure)).toEqual([
      mention("triage", 0, 7),
    ])
  })

  test("ignores a token that is only a prefix of a registered skill id", () => {
    expect(typedSkillMentions("@tri https://example.com", [], ["triage"], measure)).toEqual([])
  })

  test("ignores an address-like token and tokens mid-word", () => {
    expect(typedSkillMentions("mail@example.com", [], ["example.com"], measure)).toEqual([])
    expect(typedSkillMentions("see@triage now", [], ["triage"], measure)).toEqual([])
  })

  test("skips ids the prompt already attaches and reports each id once", () => {
    expect(typedSkillMentions("@triage and @triage", skills(["triage"]), ["triage"], measure)).toEqual([])
    expect(typedSkillMentions("@triage and @audit", [], ["triage", "audit"], measure)).toEqual([
      mention("triage", 0, 7),
      mention("audit", 12, 18),
    ])
  })

  test("spans follow the provided measure, not string indices", () => {
    // A wide-character prefix: "你好" is 2 string units but 4 cells.
    const spans = typedSkillMentions("你好 @triage", [], ["triage"], (value) => value.length * 2)
    expect(spans[0]?.mention).toEqual({ start: 6, end: 20, text: "@triage" })
  })

  test("returns nothing without registered skills", () => {
    expect(typedSkillMentions("@triage", [], [], measure)).toEqual([])
  })
})
