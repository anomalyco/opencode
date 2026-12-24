import { describe, expect, test } from "bun:test"
import { SessionSkillAdherence as A } from "@opencode/core/session/skill-adherence"

// Why: these cases pin the pure
// contract before the implementation exists. All fixtures are deterministic and need no model call.
const skill = (id: string, size = 400): A.LoadedSkill => ({
  id,
  name: id,
  text: "x".repeat(size),
})

const base = (overrides: Partial<A.Settings> = {}): A.Settings => ({
  mode: "custom",
  followup: true,
  warn: A.DEFAULT_WARN,
  include: ["todo", "coding-best-practice"],
  ...overrides,
})

const primary = { id: "maintainer", mode: "primary" }
const subagent = { id: "general", mode: "subagent" }

describe("config decoding (C1–C8)", () => {
  test("S01/S18: absent or off mode yields the untouched baseline", () => {
    expect(A.decode(undefined).ok).toBe(true)
    expect(A.decode({ mode: "off" })).toEqual({ ok: true, value: base({ mode: "off", include: undefined }) })
    expect(A.decode({ mode: "unknown" })).toEqual({ ok: false, path: ["compaction", "skills", "mode"] })
    expect(A.agentEnabled(base({ mode: "off" }), primary)).toBe(false)
  })

  test("S05/C3: custom requires a non-empty include list", () => {
    expect(A.decode({ mode: "custom" })).toEqual({
      ok: false,
      path: ["compaction", "skills", "custom", "include"],
    })
    expect(A.decode({ mode: "custom", include: [] })).toEqual({
      ok: false,
      path: ["compaction", "skills", "custom", "include"],
    })
    expect(A.decode({ mode: "custom", custom: { include: ["todo"] } }).ok).toBe(true)
  })

  test("S15/C5: warn thresholds must be strictly increasing whole percentages", () => {
    expect(A.decode({ mode: "big", warn: { notice: 30, strong: 25, stop: 50 } })).toEqual({
      ok: false,
      path: ["compaction", "skills", "warn"],
    })
    expect(A.decode({ mode: "big", warn: { notice: 10, strong: 25, stop: 100 } }).ok).toBe(true)
  })

  test("C3: unknown include IDs are reported with the field path", () => {
    expect(A.validateInclude(base({ include: ["todo", "missing"] }), ["todo"])).toEqual({
      ok: false,
      unknown: ["missing"],
      path: ["compaction", "skills", "custom", "include"],
    })
    expect(A.validateInclude(base(), ["todo", "coding-best-practice"]).ok).toBe(true)
  })
})

describe("candidate selection and agent scope", () => {
  test("S02/S03: big selects every loaded skill, including follow-up additions", () => {
    const settings = base({ mode: "big", include: undefined })
    expect(A.candidates(settings, [skill("todo"), skill("new")], new Set()).map((s) => s.id)).toEqual([
      "todo",
      "new",
    ])
    expect(A.omitListB(settings, primary)).toBe(true)
  })

  test("S04: custom selects only include, in configured order", () => {
    const settings = base()
    expect(
      A.candidates(settings, [skill("todo"), skill("coding-best-practice"), skill("todo")], new Set()).map(
        (s) => s.id,
      ),
    ).toEqual(["todo", "coding-best-practice"])
    expect(A.omitListB(settings, primary)).toBe(false)
  })

  test("S10/S11: runtime opt-out removes a skill until it is re-enabled", () => {
    const settings = base({ mode: "big", include: undefined })
    const loaded = [skill("todo"), skill("b"), skill("c")]
    expect(A.candidates(settings, loaded, new Set(["b"])).map((s) => s.id)).toEqual(["todo", "c"])
    expect(A.candidates(settings, loaded, new Set()).map((s) => s.id)).toEqual(["todo", "b", "c"])
  })

  test("S13/S14: subagents are off by default, explicit opt-in wins", () => {
    expect(A.agentEnabled(base({ mode: "big" }), subagent)).toBe(false)
    expect(A.agentEnabled(base({ mode: "big", agents: { general: true } }), subagent)).toBe(true)
    expect(A.agentEnabled(base({ mode: "big", agents: { maintainer: false } }), primary)).toBe(false)
  })
})

describe("measurement and loop ladder", () => {
  test("S06: 10 / 25 / 50 levels use one denominator including skills", () => {
    // WHY: 90k base gives exact integer token counts at 10/25/50% (10k/30k/90k skill tokens).
    // WHY: with wrapper + "\n\n" + text, length = 4*target makes Token.estimate exact.
    const at = (share: number) => {
      const target = Math.floor((90_000 * share) / (100 - share))
      const size = Math.max(0, 4 * target - (A.WRAPPER.length + 2))
      return A.measure([skill("todo", size)], 90_000, 300_000, A.DEFAULT_WARN)
    }
    // WHY: strict `> notice` matches Sebastian's "mehr als 10 Prozent"; 25 and 50 are inclusive.
    expect(at(9).level).toBe("none")
    expect(at(10).level).toBe("none")
    expect(at(11).level).toBe("notice")
    expect(at(24).level).toBe("notice")
    expect(at(25).level).toBe("strong")
    expect(at(49).level).toBe("strong")
    expect(at(50).level).toBe("stop")
    expect(at(50).inject).toBe(false)
    expect(at(25).inject).toBe(true)
  })

  test("K05: custom warn thresholds use the same strict/inclusive comparisons", () => {
    // WHY (K05): own warn values must follow the identical ladder semantics as the defaults —
    // exactly at `notice` stays none, `strong` and `stop` are inclusive.
    const warn: A.Warn = { notice: 20, strong: 40, stop: 60 }
    const at = (share: number) => {
      const target = Math.floor((90_000 * share) / (100 - share))
      const size = Math.max(0, 4 * target - (A.WRAPPER.length + 2))
      return A.measure([skill("todo", size)], 90_000, 300_000, warn)
    }
    expect(at(19).level).toBe("none")
    expect(at(20).level).toBe("none")
    expect(at(21).level).toBe("notice")
    expect(at(39).level).toBe("notice")
    expect(at(40).level).toBe("strong")
    expect(at(59).level).toBe("strong")
    expect(at(60).level).toBe("stop")
    expect(at(60).inject).toBe(false)
    expect(at(40).inject).toBe(true)
    // WHY (K05): the absolute ceiling stop is independent of the (custom) share ladder.
    const capped = A.measure([skill("todo", 4_000)], 199_000, 200_000, warn)
    expect(capped.level).toBe("ceiling")
    expect(capped.inject).toBe(false)
  })

  test("S07: total >= E stops even at a small skill share", () => {
    const m = A.measure([skill("todo", 4_000)], 199_000, 200_000, A.DEFAULT_WARN)
    expect(m.share).toBeLessThan(10)
    expect(m.level).toBe("ceiling")
    expect(m.inject).toBe(false)
  })

  test("notice contains names, total tokens, skill tokens, share and E", () => {
    const m = A.measure([skill("todo", 400)], 1_000, 20_000, A.DEFAULT_WARN)
    const text = A.notice(m, ["todo"])
    expect(text).toContain("todo")
    expect(text).toContain(String(m.total))
    expect(text).toContain(`${Math.round(m.share)}%`)
    expect(text).toContain("20000")
  })
})

describe("halt, wrapper and idempotency", () => {
  test("S08/S09: halt asks when permitted, fail-closed otherwise", () => {
    expect(A.haltOutcome(true)).toBe("question")
    expect(A.haltOutcome(false)).toBe("fail-closed")
  })

  test("S12: injection keys are stable per compaction and skill", () => {
    expect(A.injectionKey(42, "todo")).toBe(A.injectionKey(42, "todo"))
    expect(A.injectionKey(42, "todo")).not.toBe(A.injectionKey(43, "todo"))
    expect(A.injectionKey(42, "todo")).not.toBe(A.injectionKey(42, "other"))
  })

  test("baseline protection wrapper is deterministic and forbids re-triggering", () => {
    const text = A.wrap(skill("todo", 100))
    expect(text).toContain("x".repeat(100))
    expect(text).toContain("already active")
    expect(text).toContain("Do not restart")
  })

  test("wrapper trims only outer whitespace and preserves multiline indentation exactly once", () => {
    // WHY: wrap() applies trim() by contract; inner lines and their indentation must survive
    // unchanged, and the wrapper header must appear exactly once per cycle.
    const body = "\n\n  first line\n    indented second\n\nthird  \n\n"
    const text = A.wrap({ id: "todo", name: "todo", text: body })
    expect(text).toBe(`${A.WRAPPER}\n\nfirst line\n    indented second\n\nthird`)
    expect(text.split(A.WRAPPER)).toHaveLength(2)
  })
})
