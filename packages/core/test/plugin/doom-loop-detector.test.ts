import { describe, expect, it } from "bun:test"
import { DoomLoopDetector } from "@opencode/core/plugin/doom-loop/detector"

type State = DoomLoopDetector.SessionState

interface Emission {
  readonly before: DoomLoopDetector.Verdict
  readonly warning?: string
}

// One emission replays the plugin's hook pair: the before verdict, then the matching
// after-accounting. Fixtures and expected timings come from the calibrated replays in
// tmp/loop-detection/scratch/ (review-replay*.ts), translated to assertions here.
function emit(
  state: State,
  tool: string,
  input: unknown,
  messageID: string,
  out?: { readonly text?: string; readonly error?: string; readonly unobserved?: boolean },
): Emission {
  const sigHash = DoomLoopDetector.signature(tool, input)
  const before = DoomLoopDetector.beforeCall(state, { tool, sigHash, messageID })
  let warning: string | undefined
  if (out?.error !== undefined) {
    warning = DoomLoopDetector.recordFailed(state, {
      tool,
      sigHash,
      errorText: out.error,
      validation: out.error.startsWith("Invalid arguments for tool"),
    })
  } else if (out?.unobserved) {
    DoomLoopDetector.recordUnobserved(state, sigHash)
  } else {
    warning = DoomLoopDetector.recordCompleted(state, { tool, sigHash, text: out?.text ?? "" })
  }
  return { before, warning }
}

describe("doom loop detector", () => {
  describe("false-positive corpus", () => {
    it("flags nothing for progressive edits on the same file (corpus §1.2)", () => {
      const state = DoomLoopDetector.state()
      const triggers: string[] = []
      for (let i = 1; i <= 8; i++) {
        const r = emit(
          state,
          "edit",
          { filePath: "a.ts", oldString: `fn${i}()`, newString: `/** doc */\nfn${i}()` },
          `msg_12_${i}`,
          { text: "Edited a.ts" },
        )
        if (r.before.kind !== "pass") triggers.push(`before:${r.before.kind}`)
        if (r.warning !== undefined) triggers.push(`warn:${r.warning.slice(0, 40)}`)
      }
      expect(triggers).toEqual([])
      // Every edit is a distinct signature with a one-line receipt: A streaks stay at 1,
      // B skips short outputs, and no failure ever feeds C.
      expect(state.signatures.size).toBe(8)
      for (const entry of state.signatures.values()) expect(entry.streak).toBe(1)
      expect(state.bStreak).toBe(0)
      expect(state.failures.size).toBe(0)
    })

    it("flags nothing for six shell failures with distinct error texts (corpus §1.4)", () => {
      const state = DoomLoopDetector.state()
      const errors = [
        "Error: module 'left-pad' not found in lockfile",
        "Error: Type 'string' is not assignable to 'number' at src/config.ts:12",
        "Error: test suite 'auth' timed out after exhausting retries",
        "Error: EACCES: permission denied, open '/etc/app/config.yml'",
        "Error: command not found: tsc --project tsconfig.build.json",
        "Error: assertion failed: expected 3 elements, rendered 2 in List",
      ]
      const triggers: string[] = []
      for (let i = 1; i <= 6; i++) {
        const r = emit(state, "shell", { command: `npm run build --attempt=${i}` }, `msg_14_${i}`, {
          error: errors[i - 1]!,
        })
        if (r.before.kind !== "pass") triggers.push(`before:${r.before.kind}`)
        if (r.warning !== undefined) triggers.push(`warn:${r.warning.slice(0, 40)}`)
      }
      expect(triggers).toEqual([])
      // Error events feed signal C only — they never enter A or B, so a run of failures
      // with distinct messages cannot masquerade as a run of identical empty outputs.
      expect(state.signatures.size).toBe(0)
      expect(state.bStreak).toBe(0)
      expect(state.lines.order).toEqual([])
      // C saw six different failure identities: the streak never climbs past 1.
      expect([...state.failures.values()].every((entry) => DoomLoopDetector.failureStreak(entry) === 1)).toBe(true)
    })
  })

  describe("signal A", () => {
    it("warns on the 3rd identical output and asks on the 7th emission", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("grep", { pattern: "TODO", path: "src" })
      const output = "src/a.ts:1:TODO\nsrc/b.ts:2:TODO\nsrc/c.ts:3:TODO"
      const warns: number[] = []
      const asks: number[] = []
      for (let i = 1; i <= 8; i++) {
        const before = DoomLoopDetector.beforeCall(state, { tool: "grep", sigHash: sig, messageID: `a_${i}` })
        if (before.kind === "assert") asks.push(i)
        expect(before.kind === "assert" ? before.signal : before.kind).not.toBe("circuit")
        const warning = DoomLoopDetector.recordCompleted(state, { tool: "grep", sigHash: sig, text: output })
        if (warning !== undefined) warns.push(i)
      }
      // A's own warning lands at the 3rd accounting; B's global warnings follow at the 3rd
      // and 5th zero-gain accountings (calls 4 and 6).
      expect(warns).toEqual([3, 4, 6])
      // Block threshold: the call emitted after the 6th accounting (the 7th emission) is
      // challenged in before.
      expect(asks).toEqual([7, 8])
    })

    it("resets the streak to 1 when the output changes", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("shell", { command: "git status" })
      const out1 = "on branch main\nnothing to commit\nworking tree clean"
      const out2 = "on branch dev\nnothing to commit\nworking tree clean"
      for (let i = 1; i <= 3; i++) {
        DoomLoopDetector.beforeCall(state, { tool: "shell", sigHash: sig, messageID: `s_${i}` })
        DoomLoopDetector.recordCompleted(state, { tool: "shell", sigHash: sig, text: out1 })
      }
      expect(state.signatures.get(sig)?.streak).toBe(3)
      DoomLoopDetector.beforeCall(state, { tool: "shell", sigHash: sig, messageID: "s_4" })
      const warning = DoomLoopDetector.recordCompleted(state, { tool: "shell", sigHash: sig, text: out2 })
      expect(state.signatures.get(sig)?.streak).toBe(1)
      // The changed output still repeats two known lines, so B (not A) is what warns here.
      expect(warning).toContain("no new information")
    })

    it("tracks the S/D/T rotation per signature with B blocking first", () => {
      const state = DoomLoopDetector.state()
      const sigs = ["S", "D", "T"].map((c) => DoomLoopDetector.signature("shell", { c }))
      const outs = ["outS\nmoreS\nextraS", "outD\nmoreD\nextraD", "outT\nmoreT\nextraT"]
      let firstBWarn = 0
      let aWarnAt = 0
      let firstBlock = 0
      let firstBlockSignal = ""
      for (let i = 1; i <= 21; i++) {
        const k = (i - 1) % 3
        const before = DoomLoopDetector.beforeCall(state, { tool: "shell", sigHash: sigs[k]!, messageID: `r_${i}` })
        if (before.kind === "assert" && firstBlock === 0) {
          firstBlock = i
          firstBlockSignal = before.signal
        }
        const warning = DoomLoopDetector.recordCompleted(state, { tool: "shell", sigHash: sigs[k]!, text: outs[k]! })
        if (warning !== undefined && warning.includes("no new information") && firstBWarn === 0) firstBWarn = i
        if (warning !== undefined && warning.includes("byte-identical") && aWarnAt === 0) aWarnAt = i
      }
      // B is a global counter, so it warns first at the 3rd zero-gain call; A's per-signature
      // warning lands on S's 3rd occurrence; the first block is B's surgical tier at call 12
      // (bStreak >= 8 with this signature's A streak >= 3), ahead of A's own 6th-identical tier.
      expect(firstBWarn).toBe(6)
      expect(aWarnAt).toBe(7)
      expect(firstBlock).toBe(12)
      expect(firstBlockSignal).toBe("b")
      // Rotation does not reset per-signature counters: every signature reached 7 occurrences.
      for (const sig of sigs) expect(state.signatures.get(sig)?.streak).toBe(7)
    })

    it("keeps warning delivery out of A's output hash", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("grep", { pattern: "TODO" })
      const out = "a.ts:1:TODO\nb.ts:2:TODO\nc.ts:3:TODO"
      for (let i = 1; i <= 3; i++) {
        DoomLoopDetector.beforeCall(state, { tool: "grep", sigHash: sig, messageID: `w_${i}` })
        DoomLoopDetector.recordCompleted(state, { tool: "grep", sigHash: sig, text: out })
      }
      DoomLoopDetector.beforeCall(state, { tool: "grep", sigHash: sig, messageID: "w_4" })
      DoomLoopDetector.recordCompleted(state, { tool: "grep", sigHash: sig, text: out })
      // Synthetic metadata and the delivery channel are not tool output, so the streak remains 4.
      expect(state.signatures.get(sig)?.streak).toBe(4)
    })
  })

  describe("signal B", () => {
    it("warns at the 3rd and 5th zero-gain accounting", () => {
      const state = DoomLoopDetector.state()
      // Seed the line store so the probed signature's outputs are all zero-gain.
      DoomLoopDetector.recordCompleted(state, {
        tool: "read",
        sigHash: DoomLoopDetector.signature("read", { f: "seed" }),
        text: "l1\nl2\nl3\nl4\nl5",
      })
      const sig = DoomLoopDetector.signature("shell", { command: "git status" })
      const warns: number[] = []
      for (let i = 1; i <= 5; i++) {
        DoomLoopDetector.beforeCall(state, { tool: "shell", sigHash: sig, messageID: `b_${i}` })
        const warning = DoomLoopDetector.recordCompleted(state, { tool: "shell", sigHash: sig, text: "l1\nl2\nl3" })
        if (warning !== undefined) warns.push(i)
      }
      expect(warns).toEqual([3, 5])
    })

    it("surgically blocks the 9th zero-gain emission only when A streak >= 3 corroborates", () => {
      const state = DoomLoopDetector.state()
      DoomLoopDetector.recordCompleted(state, {
        tool: "read",
        sigHash: DoomLoopDetector.signature("read", { f: "seed" }),
        text: "alpha\nbravo\ncharlie\ndelta\necho",
      })
      const sigX = DoomLoopDetector.signature("shell", { command: "git status" })
      const out = "alpha\nbravo\ncharlie"
      const other = (i: number) => DoomLoopDetector.signature("shell", { command: `variant ${i}` })
      const results: string[] = []
      let emissions = 0
      const emitSig = (sig: string) => {
        emissions++
        return DoomLoopDetector.beforeCall(state, { tool: "shell", sigHash: sig, messageID: `x_${emissions}` })
      }
      const complete = (sig: string) =>
        DoomLoopDetector.recordCompleted(state, { tool: "shell", sigHash: sig, text: out })
      // X, O1, X, O2, X, O3, X, O4, X — nine zero-gain emissions; X's A streak stays below
      // its own block tier (6) so B's slot is reached.
      for (let i = 1; i <= 4; i++) {
        const vx = emitSig(sigX)
        results.push(vx.kind === "assert" ? `X${i}:${vx.signal}` : `X${i}:${vx.kind}`)
        if (vx.kind === "pass") complete(sigX)
        const vo = emitSig(other(i))
        results.push(vo.kind === "assert" ? `O${i}:${vo.signal}` : `O${i}:${vo.kind}`)
        if (vo.kind === "pass") complete(other(i))
      }
      const v5 = emitSig(sigX)
      results.push(v5.kind === "assert" ? `X5:${v5.signal}` : `X5:${v5.kind}`)
      expect(results).toEqual([
        "X1:pass",
        "O1:pass",
        "X2:pass",
        "O2:pass",
        "X3:pass",
        "O3:pass",
        "X4:pass",
        "O4:pass",
        "X5:b",
      ])
      expect(state.bStreak).toBe(8)
      expect(state.signatures.get(sigX)?.streak).toBe(4)

      const low = DoomLoopDetector.state()
      low.bStreak = 8
      const sigLow = DoomLoopDetector.signature("grep", { pattern: "fresh" })
      low.signatures.set(sigLow, { lastOutputHash: "h", streak: 2 })
      expect(DoomLoopDetector.beforeCall(low, { tool: "grep", sigHash: sigLow, messageID: "m" }).kind).toBe("pass")
      low.signatures.set(sigLow, { lastOutputHash: "h", streak: 3 })
      expect(DoomLoopDetector.beforeCall(low, { tool: "grep", sigHash: sigLow, messageID: "m3" })).toMatchObject({
        kind: "assert",
        signal: "b",
      })
    })

    it.each([
      {
        name: "two distinct novel lines in three",
        seed: "seenA\nseenB\nseenC",
        output: "freshA\nfreshB\nseenA",
        expected: 0,
      },
      {
        name: "a 50% distinct novel-line ratio",
        seed: "seenA\nseenB\nseenC\nseenD",
        output: "freshA\nfreshB\nseenA\nseenB",
        expected: 0,
      },
      {
        name: "one distinct novel line in four",
        seed: "seenA\nseenB\nseenC\nseenD",
        output: "freshA\nseenA\nseenB\nseenC",
        expected: 2,
      },
      {
        name: "one distinct novel line repeated within four lines",
        seed: "seenA\nseenB\nseenC\nseenD",
        output: "freshA\nfreshA\nfreshA\nseenB",
        expected: 2,
      },
    ])("classifies productivity using $name", ({ seed, output, expected }) => {
      const state = DoomLoopDetector.state()
      const seeded = DoomLoopDetector.signature("shell", { seed: true })
      DoomLoopDetector.recordCompleted(state, { tool: "shell", sigHash: seeded, text: seed })
      // Productive cases must clear an existing zero-gain streak, not merely preserve zero.
      state.bStreak = 1
      DoomLoopDetector.recordCompleted(state, {
        tool: "shell",
        sigHash: DoomLoopDetector.signature("shell", { candidate: true }),
        text: output,
      })
      expect(state.bStreak).toBe(expected)
    })

    it("exempts outputs shorter than three lines from B while A still counts them", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("edit", { filePath: "a.ts" })
      const r1 = emit(state, "edit", { filePath: "a.ts" }, "short_1", { text: "Edited a.ts" })
      const r2 = emit(state, "edit", { filePath: "a.ts" }, "short_2", { text: "Edited a.ts" })
      const r3 = emit(state, "edit", { filePath: "a.ts" }, "short_3", { text: "Edited a.ts" })
      expect(r1.warning).toBeUndefined()
      expect(r2.warning).toBeUndefined()
      // A has no length exemption: the third identical one-line receipt warns.
      expect(r3.warning).toContain("byte-identical")
      expect(state.bStreak).toBe(0)
      expect(state.signatures.get(sig)?.streak).toBe(3)
    })

    it("normalizes volatile tokens before novelty counting", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("shell", { command: "build" })
      emit(state, "shell", { command: "build" }, "v_1", { text: "build ok in 0.03s\nline two here\nline three here" })
      const r = emit(state, "shell", { command: "build" }, "v_2", {
        text: "build ok in 0.05s\nline two here\nline three here",
      })
      // "in 0.03s" and "in 0.05s" are the same normalized line, so the second call adds nothing.
      expect(state.bStreak).toBe(1)
      expect(r.warning).toBeUndefined()
      // The raw text differs, so A's byte-identical streak does not accumulate either.
      expect(state.signatures.get(sig)?.streak).toBe(1)
    })

    it("stores fixed 16-char hashes and detects middle-only differences on long lines without false circuit", () => {
      const state = DoomLoopDetector.state()
      const middles = [
        "alpha_change",
        "bravo_change",
        "charlie_change",
        "delta_change",
        "golf_change",
        "hotel_change",
        "india_change",
        "juliet_change",
        "kilo_change",
        "lima_change",
        "mike_change",
        "november_change",
        "oscar_change",
      ]
      // Exact reproduction: 13 distinct 3-line outputs whose lines share identical 1KB head/tail
      // and differ only in non-volatile middle text must never accumulate zero-gain or trigger circuit.
      for (let i = 0; i < 13; i++) {
        const mid = middles[i]!
        const text = [0, 1, 2]
          .map((row) => `${"x".repeat(1024)}_${row}_${mid}_${"z".repeat(800)}_${"y".repeat(1024)}`)
          .join("\n")
        const r = emit(state, "shell", { step: i }, `mid_${i}`, { text })
        expect(r.before.kind).toBe("pass")
        expect(state.bStreak).toBe(0)
        expect(r.warning).toBeUndefined()
      }
      // Next emission must still pass (no circuit breaker).
      expect(
        DoomLoopDetector.beforeCall(state, {
          tool: "shell",
          sigHash: DoomLoopDetector.signature("shell", { step: 13 }),
          messageID: "mid_13",
        }),
      ).toEqual({ kind: "pass" })

      // Same invariant for >64KB lines (regex-free full-line 64-bit raw hash).
      const rawState = DoomLoopDetector.state()
      for (let i = 0; i < 13; i++) {
        const mid = middles[i]!
        const text = [0, 1, 2]
          .map((row) => `${"x".repeat(33_000)}_${row}_${mid}_${"z".repeat(4000)}_${"y".repeat(33_000)}`)
          .join("\n")
        const r = emit(rawState, "shell", { rawStep: i }, `raw_mid_${i}`, { text })
        expect(r.before.kind).toBe("pass")
        expect(rawState.bStreak).toBe(0)
      }
      expect(
        DoomLoopDetector.beforeCall(rawState, {
          tool: "shell",
          sigHash: DoomLoopDetector.signature("shell", { rawStep: 13 }),
          messageID: "raw_mid_13",
        }),
      ).toEqual({ kind: "pass" })

      // Stored entries are always fixed 16-char hashes, and volatile normalization covers the
      // full <=64KB line including middle tokens without dropping any content.
      for (const entry of state.lines.set) expect(entry).toMatch(/^[0-9a-f]{16}$/)
      for (const entry of rawState.lines.set) expect(entry).toMatch(/^[0-9a-f]{16}$/)

      const normState = DoomLoopDetector.state()
      const pad = "padA\npadB"
      emit(normState, "shell", { c: 1 }, "norm_1", {
        text: `t=9ms ${"a".repeat(6000)} mid=12ms ${"b".repeat(6000)}Z end 1s\n${pad}`,
      })
      const sizeAfterSeed = normState.lines.set.size
      emit(normState, "shell", { c: 1 }, "norm_2", {
        text: `t=12345ms ${"a".repeat(6000)} mid=98765ms ${"b".repeat(6000)}Z end 99999s\n${pad}`,
      })
      expect(normState.lines.set.size).toBe(sizeAfterSeed)
      expect(normState.bStreak).toBe(1)
    })

    it("still accumulates zero-gain and trips circuit for genuinely identical long outputs", () => {
      // Normalized long lines (~12KB each, <=64KB cap, with volatile duration noise in middle and tail).
      const normState = DoomLoopDetector.state()
      for (let i = 0; i < 13; i++) {
        const text = [0, 1, 2]
          .map(
            (row) =>
              `${"x".repeat(4096)}_${row}_same ${i + 1}ms ${"z".repeat(4096)}_${"y".repeat(4096)} in ${i + 1}ms`,
          )
          .join("\n")
        const r = emit(normState, "shell", { sameNorm: i }, `same_norm_${i}`, { text })
        expect(r.before.kind).toBe("pass")
      }
      expect(normState.bStreak).toBe(12)
      expect(
        DoomLoopDetector.beforeCall(normState, {
          tool: "shell",
          sigHash: DoomLoopDetector.signature("shell", { sameNorm: 13 }),
          messageID: "same_norm_13",
        }),
      ).toMatchObject({ kind: "circuit", sticky: false, count: 12 })

      // Raw-hashed huge lines (~70KB each, >64KB cap, byte-identical with rotating signatures).
      const rawState = DoomLoopDetector.state()
      const longIdentical = [0, 1, 2]
        .map((row) => `${"x".repeat(33_000)}_${row}_same_${"z".repeat(4000)}_${"y".repeat(33_000)}`)
        .join("\n")
      for (let i = 0; i < 13; i++) {
        const r = emit(rawState, "shell", { sameRaw: i }, `same_raw_${i}`, { text: longIdentical })
        expect(r.before.kind).toBe("pass")
      }
      expect(rawState.bStreak).toBe(12)
      expect(
        DoomLoopDetector.beforeCall(rawState, {
          tool: "shell",
          sigHash: DoomLoopDetector.signature("shell", { sameRaw: 13 }),
          messageID: "same_raw_13",
        }),
      ).toMatchObject({ kind: "circuit", sticky: false, count: 12 })
    })

    it("skips regex normalization above 64KB while preserving exact full-line raw hashing", () => {
      // Deterministic boundary check: >64KB lines skip regex so changing volatile text in a >64KB
      // line hashes as distinct (conservative false-negative direction, never false circuit), while
      // identical >64KB lines still hash identically with fixed 16-char entries.
      const state = DoomLoopDetector.state()
      const makeHuge = (ms: number) =>
        [0, 1, 2]
          .map((row) => `${"x".repeat(33_000)}_${row}_t=${ms}ms_${"y".repeat(33_000)}`)
          .join("\n")
      for (let i = 0; i < 13; i++) {
        const r = emit(state, "shell", { hugeVolatile: i }, `huge_vol_${i}`, { text: makeHuge(i + 1) })
        expect(r.before.kind).toBe("pass")
        expect(state.bStreak).toBe(0)
      }
      for (const entry of state.lines.set) expect(entry).toMatch(/^[0-9a-f]{16}$/)
      expect(
        DoomLoopDetector.beforeCall(state, {
          tool: "shell",
          sigHash: DoomLoopDetector.signature("shell", { hugeVolatile: 13 }),
          messageID: "huge_vol_13",
        }),
      ).toEqual({ kind: "pass" })
    })

    it("bounds the line store at 10k lines with FIFO half-eviction", () => {
      const state = DoomLoopDetector.state()
      const lines = (i: number) => `line${i}a\nline${i}b\nline${i}c`
      for (let i = 0; i < 3333; i++) {
        DoomLoopDetector.recordCompleted(state, {
          tool: "shell",
          sigHash: DoomLoopDetector.signature("shell", { i }),
          text: lines(i),
        })
      }
      expect(state.lines.order).toHaveLength(9999)
      DoomLoopDetector.recordCompleted(state, {
        tool: "shell",
        sigHash: DoomLoopDetector.signature("shell", { i: 3333 }),
        text: lines(3333),
      })
      // Crossing the cap evicts the oldest half in one sweep.
      expect(state.lines.order).toHaveLength(5002)
      expect(state.lines.set.has(DoomLoopDetector.fnv64("line0a"))).toBe(false)
      expect(state.lines.set.has(DoomLoopDetector.fnv64("line3333a"))).toBe(true)
    })

    it("tighten keeps the newest 1000 lines and preserves A and C", () => {
      const state = DoomLoopDetector.state()
      for (let i = 0; i < 667; i++) {
        DoomLoopDetector.recordCompleted(state, {
          tool: "shell",
          sigHash: DoomLoopDetector.signature("shell", { i }),
          text: `tight${i}a\ntight${i}b\ntight${i}c`,
        })
      }
      expect(state.lines.order).toHaveLength(2001)
      state.signatures.set("sig-a", { lastOutputHash: "h", streak: 5 })
      state.failures.set("sig-c", { lastFailureHash: "h", buckets: [{ turn: 0, count: 4 }] })
      DoomLoopDetector.tighten(state)
      expect(state.lines.order).toHaveLength(1000)
      expect(state.lines.set.has(DoomLoopDetector.fnv64("tight0a"))).toBe(false)
      expect(state.lines.set.has(DoomLoopDetector.fnv64("tight666c"))).toBe(true)
      // The execution-end sweep must not delete A/C counters.
      expect(state.signatures.get("sig-a")).toEqual({ lastOutputHash: "h", streak: 5 })
      expect(state.failures.get("sig-c")).toEqual({ lastFailureHash: "h", buckets: [{ turn: 0, count: 4 }] })
    })
  })

  describe("short-output cycle detection", () => {
    const record = (state: State, text: string, index: number) =>
      DoomLoopDetector.recordCompleted(state, {
        tool: "shell",
        sigHash: DoomLoopDetector.signature("shell", { command: `cycle-${index}` }),
        text,
      })

    it("detects three complete periods of 0-2 line outputs through period 16", () => {
      const state = DoomLoopDetector.state()
      const outputs = ["", "beta\nbravo", "", "beta\nbravo", "", "beta\nbravo"]
      expect(outputs.map((output, index) => record(state, output, index))).toEqual([
        undefined,
        undefined,
        undefined,
        undefined,
        undefined,
        DoomLoopDetector.copy.warnCycle,
      ])
      expect(state.bStreak).toBe(0)
      expect(state.failures.size).toBe(0)
      expect(state.circuitBroken).toBe(false)

      const longPeriod = DoomLoopDetector.state()
      const warnings = Array.from({ length: 48 }, (_, index) =>
        record(longPeriod, String.fromCharCode(65 + (index % 16)), index),
      )
      expect(warnings.filter((warning) => warning === DoomLoopDetector.copy.warnCycle)).toHaveLength(1)
      expect(warnings[47]).toBe(DoomLoopDetector.copy.warnCycle)
    })

    it("rejects repeated single outputs and non-periodic short sequences as cycles", () => {
      const repeated = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("edit", { filePath: "a.ts" })
      const repeatedWarnings = Array.from({ length: 8 }, () =>
        DoomLoopDetector.recordCompleted(repeated, { tool: "edit", sigHash: sig, text: "Edited a.ts" }),
      )
      expect(repeatedWarnings.filter((warning) => warning === DoomLoopDetector.copy.warnCycle)).toEqual([])
      expect(repeatedWarnings[2]).toContain("byte-identical output 3 times")
      expect(repeated.bStreak).toBe(0)
      expect(repeated.circuitBroken).toBe(false)

      const nonPeriodic = DoomLoopDetector.state()
      const outputs = ["a", "b", "a", "c", "b", "a", "d", "c"]
      expect(outputs.map((output, index) => record(nonPeriodic, output, index))).toEqual(
        Array.from({ length: outputs.length }, () => undefined),
      )
      expect(nonPeriodic.cycleAlerted).toBe(false)
    })

    it("warns once within a 48-hash window and re-arms after the pattern breaks", () => {
      const state = DoomLoopDetector.state()
      const warnings = Array.from({ length: 60 }, (_, index) => record(state, index % 2 === 0 ? "a" : "b", index))
      expect(warnings.filter((warning) => warning === DoomLoopDetector.copy.warnCycle)).toHaveLength(1)
      expect(warnings[5]).toBe(DoomLoopDetector.copy.warnCycle)
      expect(state.cycleWindow).toHaveLength(48)
      record(state, "break", 60)
      expect(state.cycleAlerted).toBe(false)
      expect(Array.from({ length: 6 }, (_, index) => record(state, index % 2 === 0 ? "a" : "b", index + 61))).toEqual([
        undefined,
        undefined,
        undefined,
        undefined,
        undefined,
        DoomLoopDetector.copy.warnCycle,
      ])
    })

    it("clears cycle state on lifecycle resets and across opaque or observable boundaries", () => {
      const resets = [
        DoomLoopDetector.userMessage,
        DoomLoopDetector.compacted,
        DoomLoopDetector.filesChanged,
      ] as const
      for (const reset of resets) {
        const state = DoomLoopDetector.state()
        for (let index = 0; index < 5; index++) record(state, index % 2 === 0 ? "a" : "b", index)
        reset(state)
        expect(state.cycleWindow).toEqual([])
        expect(state.cycleAlerted).toBe(false)
      }

      const interrupts = [
        (state: State) =>
          DoomLoopDetector.recordFailed(state, {
            tool: "shell",
            sigHash: "failure",
            errorText: "boom",
            validation: false,
          }),
        (state: State) => DoomLoopDetector.recordUnobserved(state, "unobserved"),
        (state: State) => record(state, "one\ntwo\nthree", 99),
      ]
      for (const interrupt of interrupts) {
        const state = DoomLoopDetector.state()
        for (let index = 0; index < 5; index++) record(state, index % 2 === 0 ? "a" : "b", index)
        interrupt(state)
        expect(state.cycleWindow).toEqual([])
        expect(record(state, "b", 100)).toBeUndefined()
      }
    })
  })

  describe("signal C", () => {
    it("warns at the 4th equivalent failure and asks on the 7th failure emission", () => {
      const state = DoomLoopDetector.state()
      let warnAt = 0
      let blockedAt = 0
      let blockedSignal = ""
      const sig = DoomLoopDetector.signature("edit", { filePath: "a.ts", oldString: "x" })
      for (let i = 1; i <= 8; i++) {
        const before = DoomLoopDetector.beforeCall(state, {
          tool: "edit",
          sigHash: sig,
          messageID: `c_${i}`,
        })
        if (before.kind === "assert" && blockedAt === 0) {
          blockedAt = i
          blockedSignal = before.signal
        }
        const warning = DoomLoopDetector.recordFailed(state, {
          tool: "edit",
          sigHash: sig,
          errorText: "String not found in document",
          validation: false,
        })
        if (warning !== undefined) warnAt = i
      }
      expect(warnAt).toBe(4)
      // The 7th failure emission is challenged in before, after six accountings.
      expect(blockedAt).toBe(7)
      expect(blockedSignal).toBe("c")
    })

    it("counts the same failure independently for different inputs to one tool", () => {
      const state = DoomLoopDetector.state()
      const inputs = [
        { filePath: "a.ts", oldString: "x" },
        { filePath: "b.ts", oldString: "x" },
      ]
      const sigs = inputs.map((input) => DoomLoopDetector.signature("edit", input))
      const fail = (sig: string) =>
        DoomLoopDetector.recordFailed(state, {
          tool: "edit",
          sigHash: sig,
          errorText: "String not found in document",
          validation: false,
        })
      for (let i = 1; i <= 3; i++) {
        for (const sig of sigs) expect(fail(sig)).toBeUndefined()
      }
      for (const sig of sigs) expect(fail(sig)).toContain("failed 4 times in a row")
      expect(sigs.map((sig) => DoomLoopDetector.failureStreak(state.failures.get(sig)))).toEqual([4, 4])
    })

    it("treats volatile-token differences as equivalent failures", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("shell", { command: "probe" })
      for (let i = 1; i <= 5; i++) {
        DoomLoopDetector.recordFailed(state, {
          tool: "shell",
          sigHash: sig,
          errorText: `Request failed after ${i}.${i}s: timeout`,
          validation: false,
        })
      }
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(5)
    })

    it("survives interleaved successes of other tools and clears on same-tool success", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("edit", { filePath: "a.ts", oldString: "x" })
      for (let i = 0; i < 3; i++) {
        DoomLoopDetector.beforeCall(state, { tool: "edit", sigHash: sig, messageID: `rc_${i}` })
        DoomLoopDetector.recordFailed(state, { tool: "edit", sigHash: sig, errorText: "String not found", validation: false })
        DoomLoopDetector.recordCompleted(state, {
          tool: "read",
          sigHash: DoomLoopDetector.signature("read", { f: `f${i}` }),
          text: `new ${i}\nlines ${i}\nhere ${i}`,
        })
      }
      // retry-then-read: successful reads of other files must not launder the failing edit.
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(3)
      DoomLoopDetector.recordCompleted(state, { tool: "edit", sigHash: sig, text: "ok" })
      expect(state.failures.has(sig)).toBe(false)
    })

    it("counts identical argument-validation repeats; fixing arguments resets", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("edit", { filePath: "a.ts", oldString: "x" })
      const errorText = 'Invalid arguments for tool "edit":\nmissing oldString'
      const fail = (sigHash: string) =>
        DoomLoopDetector.recordFailed(state, { tool: "edit", sigHash, errorText, validation: true })
      fail(sig)
      fail(sig)
      fail(sig)
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(3)
      // Fixing the arguments changes the signature: the new call starts its own streak at 1.
      const fixed = DoomLoopDetector.signature("edit", { filePath: "a.ts", oldString: "y" })
      fail(fixed)
      expect(DoomLoopDetector.failureStreak(state.failures.get(fixed))).toBe(1)
      // The fourth identical malformed call reaches the C warning.
      expect(fail(sig)).toBeDefined()
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(4)
    })

    it("accumulates identical failures across a user-turn boundary", () => {
      const state = DoomLoopDetector.state()
      const input = { filePath: "a.ts", oldString: "missing" }
      const sig = DoomLoopDetector.signature("edit", input)
      const fail = (id: string) => {
        const verdict = DoomLoopDetector.beforeCall(state, { tool: "edit", sigHash: sig, messageID: id })
        DoomLoopDetector.recordFailed(state, {
          tool: "edit",
          sigHash: sig,
          errorText: "String not found",
          validation: false,
        })
        return verdict
      }
      // Segment 0 precedes user message 1.
      for (let i = 0; i < 5; i++) fail(`window_a_${i}`)
      DoomLoopDetector.userMessage(state)
      expect(state.turnIndex).toBe(1)
      // Segment 1 follows user message 1. Accounting the sixth failure brings the window to six;
      // the next (seventh) emission is challenged through C's existing doom_loop ask.
      expect(fail("window_b_0").kind).toBe("pass")
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(6)
      const challenged = fail("window_b_1")
      expect(challenged.kind).toBe("assert")
      expect(challenged.kind === "assert" && challenged.signal).toBe("c")
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(7)
    })

    it("keeps exactly three segments and evicts segment 0 when user message 3 arrives", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("edit", { filePath: "a.ts", oldString: "missing" })
      const fail = () =>
        DoomLoopDetector.recordFailed(state, {
          tool: "edit",
          sigHash: sig,
          errorText: "String not found",
          validation: false,
        })
      // Segment 0 (before user 1), segment 1 (user 1..2), segment 2 (user 2..3).
      for (let i = 0; i < 3; i++) fail()
      DoomLoopDetector.userMessage(state)
      for (let i = 0; i < 3; i++) fail()
      DoomLoopDetector.userMessage(state)
      for (let i = 0; i < 3; i++) fail()
      expect(state.turnIndex).toBe(2)
      expect(state.failures.get(sig)?.buckets).toEqual([
        { turn: 0, count: 3 },
        { turn: 1, count: 3 },
        { turn: 2, count: 3 },
      ])
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(9)
      // User 3 starts segment 3 and evicts segment 0: the active window is now segments 1..3.
      DoomLoopDetector.userMessage(state)
      expect(state.failures.get(sig)?.buckets.map((bucket) => bucket.turn)).toEqual([1, 2])
      // User 4 starts segment 4 and evicts segment 1: the active window is now segments 2..4.
      DoomLoopDetector.userMessage(state)
      expect(state.failures.get(sig)?.buckets.map((bucket) => bucket.turn)).toEqual([2])
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(3)
    })

    it("same user message ID is idempotent across fold and live delivery", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("edit", { filePath: "a.ts", oldString: "missing" })
      for (let i = 0; i < 3; i++) {
        DoomLoopDetector.recordFailed(state, { tool: "edit", sigHash: sig, errorText: "String not found", validation: false })
      }
      DoomLoopDetector.userMessage(state, "user_1")
      for (let i = 0; i < 3; i++) {
        DoomLoopDetector.recordFailed(state, { tool: "edit", sigHash: sig, errorText: "String not found", validation: false })
      }
      DoomLoopDetector.userMessage(state, "user_2")
      expect(state.turnIndex).toBe(2)
      expect(state.failures.get(sig)?.buckets).toEqual([
        { turn: 0, count: 3 },
        { turn: 1, count: 3 },
      ])
      // A late duplicate delivery never rewinds the window, but still re-arms a stale KV circuit.
      state.circuitBroken = true
      state.bStreak = 7
      state.cycleWindow = ["preserved-cycle"]
      state.cycleAlerted = true
      DoomLoopDetector.userMessage(state, "user_2")
      expect(state.circuitBroken).toBe(false)
      expect(state.bStreak).toBe(7)
      expect(state.cycleWindow).toEqual(["preserved-cycle"])
      expect(state.cycleAlerted).toBe(true)
      expect(state.turnIndex).toBe(2)
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(6)
      DoomLoopDetector.userMessage(state, "user_3")
      expect(state.turnIndex).toBe(3)
      expect(state.failures.get(sig)?.buckets).toEqual([{ turn: 1, count: 3 }])
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(3)
    })

    it("bounds seen user IDs at 1024 and only forgets the oldest dedup entry", () => {
      const state = DoomLoopDetector.state()
      for (let i = 0; i < 1_025; i++) DoomLoopDetector.userMessage(state, `seen_${i}`)
      expect(state.seenUserMessageIDs.size).toBe(1_024)
      expect(state.seenUserMessageIDs.has("seen_0")).toBe(false)
      expect(state.seenUserMessageIDs.has("seen_1")).toBe(true)
      expect(state.seenUserMessageIDs.has("seen_1024")).toBe(true)
      DoomLoopDetector.userMessage(state, "seen_1024")
      expect(state.turnIndex).toBe(1_025)
    })

    it("ignores multiple late historical user IDs without replaying their turns", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("edit", { filePath: "a.ts" })
      DoomLoopDetector.userMessage(state, "u1")
      DoomLoopDetector.recordFailed(state, { tool: "edit", sigHash: sig, errorText: "boom", validation: false })
      DoomLoopDetector.userMessage(state, "u2")
      DoomLoopDetector.recordFailed(state, { tool: "edit", sigHash: sig, errorText: "boom", validation: false })
      expect(state.turnIndex).toBe(2)
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(2)
      DoomLoopDetector.userMessage(state, "u1")
      DoomLoopDetector.userMessage(state, "u2")
      expect(state.turnIndex).toBe(2)
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(2)
    })

    it("restarts a signature's window when its normalized error changes", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("edit", { filePath: "a.ts" })
      const fail = (errorText: string) =>
        DoomLoopDetector.recordFailed(state, { tool: "edit", sigHash: sig, errorText, validation: false })
      fail("missing oldString")
      fail("missing oldString")
      fail("missing oldString")
      DoomLoopDetector.userMessage(state)
      fail("permission denied")
      const entry = state.failures.get(sig)
      expect(entry?.buckets).toEqual([{ turn: 1, count: 1 }])
      expect(DoomLoopDetector.failureStreak(entry)).toBe(1)
      fail("permission denied")
      fail("permission denied")
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(3)
    })
  })

  describe("lifecycle", () => {
    it("compaction zeroes A streaks but keeps hashes, clears B, and keeps C", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("shell", { command: "git status" })
      const out = "on branch main\nnothing to commit\nworking tree clean"
      for (let i = 0; i < 4; i++) {
        DoomLoopDetector.beforeCall(state, { tool: "shell", sigHash: sig, messageID: `co_${i}` })
        DoomLoopDetector.recordCompleted(state, { tool: "shell", sigHash: sig, text: out })
      }
      for (let i = 0; i < 4; i++) {
        DoomLoopDetector.recordFailed(state, { tool: "edit", sigHash: sig, errorText: "String not found", validation: false })
      }
      const hashBefore = state.signatures.get(sig)?.lastOutputHash
      DoomLoopDetector.compacted(state)
      expect(state.signatures.get(sig)?.streak).toBe(0)
      expect(state.signatures.get(sig)?.lastOutputHash).toBe(hashBefore)
      expect(state.lines.order).toEqual([])
      expect(state.bStreak).toBe(0)
      // C intentionally survives compaction: failure equivalence does not depend on context.
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(4)
      // The kept hash makes the first post-compaction repeat a soft boundary (streak 1, not 2).
      DoomLoopDetector.beforeCall(state, { tool: "shell", sigHash: sig, messageID: "co_5" })
      DoomLoopDetector.recordCompleted(state, { tool: "shell", sigHash: sig, text: out })
      expect(state.signatures.get(sig)?.streak).toBe(1)
    })

    it("user messages reset A, B and D, re-arm the breaker, and slide C by one segment", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("grep", { pattern: "TODO" })
      for (let i = 0; i < 5; i++) {
        DoomLoopDetector.beforeCall(state, { tool: "grep", sigHash: sig, messageID: `u_${i}` })
        DoomLoopDetector.recordCompleted(state, { tool: "grep", sigHash: sig, text: "a:1\nb:2\nc:3" })
      }
      DoomLoopDetector.recordFailed(state, { tool: "edit", sigHash: sig, errorText: "boom", validation: false })
      state.bStreak = 7
      state.cycleWindow = ["old-cycle"]
      state.cycleAlerted = true
      state.circuitBroken = true
      state.highTierPrompted = true
      state.emitted = { messageID: "same-message", counts: new Map([[sig, 3]]) }
      DoomLoopDetector.userMessage(state)
      expect(state.signatures.has(sig)).toBe(false)
      expect(DoomLoopDetector.failureStreak(state.failures.get(sig))).toBe(1)
      expect(state.turnIndex).toBe(1)
      expect(state.bStreak).toBe(0)
      expect(state.cycleWindow).toEqual([])
      expect(state.cycleAlerted).toBe(false)
      expect(state.circuitBroken).toBe(false)
      expect(state.highTierPrompted).toBe(true)
      expect(state.emitted).toEqual({ messageID: "same-message", counts: new Map([[sig, 3]]) })
    })

    it("file changes clear bStreak and all C windows but never touch A", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("shell", { command: "git status" })
      for (let i = 0; i < 3; i++) {
        DoomLoopDetector.beforeCall(state, { tool: "shell", sigHash: sig, messageID: `f_${i}` })
        DoomLoopDetector.recordCompleted(state, { tool: "shell", sigHash: sig, text: "l1\nl2\nl3" })
      }
      DoomLoopDetector.recordFailed(state, { tool: "edit", sigHash: sig, errorText: "boom", validation: false })
      expect(state.bStreak).toBe(2)
      DoomLoopDetector.filesChanged(state)
      expect(state.bStreak).toBe(0)
      expect(state.signatures.get(sig)?.streak).toBe(3)
      expect(state.failures.size).toBe(0)
    })
  })

  describe("circuit breaker", () => {
    it("asks before the repeat guard, then stays sticky after denial until the user speaks", () => {
      const state = DoomLoopDetector.state()
      state.bStreak = 12
      const sig = DoomLoopDetector.signature("read", { f: "a" })
      const first = DoomLoopDetector.beforeCall(state, { tool: "read", sigHash: sig, messageID: "ci_1" })
      expect(first.kind).toBe("circuit")
      expect(first.kind === "circuit" && first.message).toContain("Stop making tool calls")
      // First trip is a permission ask (not yet sticky); a denied circuit becomes sticky.
      expect(first.kind === "circuit" && first.sticky).toBe(false)
      // Circuit precedence also suppresses the same-message repeat guard and its one-shot ask.
      for (let i = 2; i <= 6; i++) {
        expect(DoomLoopDetector.beforeCall(state, { tool: "read", sigHash: sig, messageID: "ci_1" }).kind).toBe(
          "circuit",
        )
      }
      state.circuitBroken = true
      const sticky = DoomLoopDetector.beforeCall(state, { tool: "read", sigHash: sig, messageID: "ci_2b" })
      expect(sticky.kind).toBe("circuit")
      expect(sticky.kind === "circuit" && sticky.sticky).toBe(true)
      DoomLoopDetector.userMessage(state)
      expect(DoomLoopDetector.beforeCall(state, { tool: "read", sigHash: sig, messageID: "ci_3" }).kind).toBe("pass")
    })
  })

  describe("same-message repeat guard", () => {
    it("asks exactly once at the 3rd emission of one message and stays silent after", () => {
      const state = DoomLoopDetector.state()
      const ask = (messageID: string) =>
        DoomLoopDetector.beforeCall(state, {
          tool: "read",
          sigHash: DoomLoopDetector.signature("read", { filePath: "x" }),
          messageID,
        })
      expect(ask("msg_1").kind).toBe("pass")
      expect(ask("msg_1").kind).toBe("pass")
      expect(ask("msg_2").kind).toBe("pass")
      expect(ask("msg_2").kind).toBe("pass")
      const third = ask("msg_2")
      expect(third).toMatchObject({ kind: "assert", signal: "guard" })
      if (third.kind === "assert") expect(third.message).toContain("emitted 3 times")
      // One-shot: the 4th and 5th emissions of the same message do not ask again.
      expect(ask("msg_2").kind).toBe("pass")
      expect(ask("msg_2").kind).toBe("pass")
    })

    it("drops the old bucket when the messageID changes", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("read", { filePath: "x" })
      const emit = (messageID: string) => DoomLoopDetector.beforeCall(state, { tool: "read", sigHash: sig, messageID })
      expect(emit("m_a").kind).toBe("pass")
      expect(emit("m_a").kind).toBe("pass")
      // Two emissions in a new message drop the m_a bucket; returning to m_a starts from 1,
      // so its first emission back does not ask (a retained count of 2 would ask).
      expect(emit("m_b").kind).toBe("pass")
      expect(emit("m_a").kind).toBe("pass")
      expect(emit("m_a").kind).toBe("pass")
      // And the fresh m_a bucket still asks exactly once at its own 3rd emission.
      expect(emit("m_a")).toMatchObject({ kind: "assert", signal: "guard" })
      // Switching again drops the m_a bucket, so m_b recounts from 1 as well.
      expect(emit("m_b").kind).toBe("pass")
      expect(emit("m_b").kind).toBe("pass")
      expect(emit("m_b")).toMatchObject({ kind: "assert", signal: "guard" })
    })

    it("merges the A streak into the guard copy when carried across messages", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("grep", { pattern: "TODO" })
      for (let i = 0; i < 3; i++) {
        DoomLoopDetector.beforeCall(state, { tool: "grep", sigHash: sig, messageID: "old_msg" })
        DoomLoopDetector.recordCompleted(state, { tool: "grep", sigHash: sig, text: "a:1\nb:2\nc:3" })
      }
      DoomLoopDetector.beforeCall(state, { tool: "grep", sigHash: sig, messageID: "new_msg" })
      DoomLoopDetector.recordCompleted(state, { tool: "grep", sigHash: sig, text: "a:1\nb:2\nc:3" })
      DoomLoopDetector.beforeCall(state, { tool: "grep", sigHash: sig, messageID: "new_msg" })
      DoomLoopDetector.recordCompleted(state, { tool: "grep", sigHash: sig, text: "a:1\nb:2\nc:3" })
      const v = DoomLoopDetector.beforeCall(state, { tool: "grep", sigHash: sig, messageID: "new_msg" })
      expect(v).toMatchObject({ kind: "assert", signal: "guard" })
      if (v.kind === "assert") expect(v.message).toContain("identical output")
    })
  })

  describe("unobserved layer", () => {
    it("prompts exactly once, at the 7th emission", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("question", {})
      let askedAt = 0
      for (let i = 1; i <= 12; i++) {
        const before = DoomLoopDetector.beforeCall(state, { tool: "question", sigHash: sig, messageID: `q_${i}` })
        if (before.kind === "assert" && askedAt === 0) askedAt = i
        if (before.kind === "pass") DoomLoopDetector.recordUnobserved(state, sig)
      }
      expect(askedAt).toBe(7)
      expect(state.highTierPrompted).toBe(true)
    })
  })

  describe("file content normalization", () => {
    const file = (uri: string, name = "out.png", mime = "image/png") =>
      DoomLoopDetector.outputText([{ type: "file", uri, mime, name }])

    it("uses the full uri and mime for attachment identity while ignoring returned names", () => {
      expect(file("file://same", "a.png")).toBe(file("file://same", "b.png"))
      expect(file("file://same", "a.png", "image/png")).not.toBe(file("file://same", "a.png", "image/jpeg"))
      expect(file(`data:${"a".repeat(1000)}x${"b".repeat(1000)}`)).not.toBe(
        file(`data:${"a".repeat(1000)}y${"b".repeat(1000)}`),
      )

      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("read", { filePath: "assets" })
      const warnings = Array.from({ length: 3 }, (_, index) =>
        DoomLoopDetector.recordCompleted(state, {
          tool: "read",
          sigHash: sig,
          text: file("file://same", `out-${index}.png`),
        }),
      )
      expect(warnings[2]).toContain("byte-identical output 3 times")
      DoomLoopDetector.recordCompleted(state, { tool: "read", sigHash: sig, text: file("file://changed") })
      expect(state.signatures.get(sig)?.streak).toBe(1)
    })

    it("counts changed attachment markers as novel B lines", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("read", { filePath: "assets" })
      const out = (a: string, b: string) =>
        DoomLoopDetector.outputText([
          { type: "file", uri: a, mime: "image/png" },
          { type: "file", uri: b, mime: "image/png" },
          { type: "text", text: "rendered" },
        ])
      DoomLoopDetector.recordCompleted(state, { tool: "read", sigHash: sig, text: out("file://a1", "file://b1") })
      DoomLoopDetector.recordCompleted(state, { tool: "read", sigHash: sig, text: out("file://a1", "file://b1") })
      expect(state.bStreak).toBe(1)
      DoomLoopDetector.recordCompleted(state, { tool: "read", sigHash: sig, text: out("file://a2", "file://b2") })
      expect(state.bStreak).toBe(0)
      // 4 distinct attachment markers + 1 "rendered" text line = 5 hashed entries.
      expect(state.lines.set.size).toBe(5)
      expect(state.lines.set.has(DoomLoopDetector.fnv64("rendered"))).toBe(true)
    })
  })

  describe("warning signal classification", () => {
    it("classifies combined warnings and retains the unknown fallback", () => {
      const a = DoomLoopDetector.copy.warnA("grep", 3)
      expect(DoomLoopDetector.warningSignal("grep", `${a}\n\n${DoomLoopDetector.copy.warnB3}`)).toBe("a+b")
      expect(DoomLoopDetector.warningSignal("grep", DoomLoopDetector.copy.warnCycle)).toBe("d")
      expect(DoomLoopDetector.warningSignal("grep", `${a}\n\n${DoomLoopDetector.copy.warnCycle}`)).toBe("a+d")
      expect(DoomLoopDetector.warningSignal("grep", "unrecognized warning combination")).toBe("a+b")
    })
  })

  describe("hashing and resource strings", () => {
    it("signatures are wildcard-safe 16-char hex of canonical JSON", () => {
      const a = DoomLoopDetector.signature("shell", { command: "ls", flag: true })
      const b = DoomLoopDetector.signature("shell", { flag: true, command: "ls" })
      expect(a).toBe(b)
      expect(a).toMatch(/^[0-9a-f]{16}$/)
      expect(DoomLoopDetector.signature("shell", { command: "ls -la" })).not.toBe(a)
    })

    it("ignores shell description wording without merging different commands", () => {
      const state = DoomLoopDetector.state()
      const first = { command: "git status", description: "Check the working tree" }
      const second = { command: "git status", description: "Inspect repository state" }
      expect(DoomLoopDetector.signature("shell", first)).toBe(DoomLoopDetector.signature("shell", second))
      expect(DoomLoopDetector.signature("shell", first)).not.toBe(
        DoomLoopDetector.signature("shell", { ...second, command: "git diff" }),
      )
      expect(DoomLoopDetector.signature("grep", first)).not.toBe(DoomLoopDetector.signature("grep", second))

      emit(state, "shell", first, "description_1", { text: "clean" })
      emit(state, "shell", second, "description_2", { text: "clean" })
      const third = emit(state, "shell", first, "description_3", { text: "clean" })
      expect(third.warning).toContain("byte-identical output 3 times")
      expect(state.signatures.get(DoomLoopDetector.signature("shell", first))?.streak).toBe(3)
      emit(state, "shell", { ...second, command: "git diff" }, "description_4", { text: "clean" })
      expect(state.signatures.get(DoomLoopDetector.signature("shell", { command: "git diff" }))?.streak).toBe(1)
    })

    it("keeps multiline and cosmetic shell variants distinct to preserve exact-input semantics", () => {
      const multiline = DoomLoopDetector.signature("shell", { command: "git status\ngit diff --stat" })
      const singleLine = DoomLoopDetector.signature("shell", { command: "git status git diff --stat" })
      expect(multiline).not.toBe(singleLine)
      expect(DoomLoopDetector.signature("shell", { command: 'git status "--short"' })).not.toBe(
        DoomLoopDetector.signature("shell", { command: "git status --short" }),
      )
      expect(DoomLoopDetector.signature("shell", { command: "git  status" })).not.toBe(
        DoomLoopDetector.signature("shell", { command: "git status" }),
      )
    })

    it("falls back to stringified output so output-only tools still hash meaningfully", () => {
      const state = DoomLoopDetector.state()
      const sig = DoomLoopDetector.signature("mcp__res", { uri: "x" })
      const text1 = DoomLoopDetector.outputText([], { bytes: 10 })
      const text2 = DoomLoopDetector.outputText([], { bytes: 10 })
      DoomLoopDetector.recordCompleted(state, { tool: "mcp__res", sigHash: sig, text: text1 })
      DoomLoopDetector.recordCompleted(state, { tool: "mcp__res", sigHash: sig, text: text2 })
      expect(state.signatures.get(sig)?.streak).toBe(2)
      expect(
        DoomLoopDetector.outputText([
          { type: "text", text: "a" },
          { type: "text", text: "b" },
        ]),
      ).toBe("a\nb")
      expect(DoomLoopDetector.outputText("plain")).toBe("plain")
    })
  })

  describe("capacity bounds", () => {
    const record = (state: State, sig: string) =>
      DoomLoopDetector.recordCompleted(state, { tool: "grep", sigHash: sig, text: "same output" })

    it("evicts the oldest signature past the cap and restarts a recurred one from streak 1", () => {
      const state = DoomLoopDetector.state()
      record(state, "s_old")
      record(state, "s_old")
      expect(state.signatures.get("s_old")?.streak).toBe(2)
      for (let i = 0; i < 4096; i++) record(state, `s_${i}`)
      expect(state.signatures.size).toBe(4096)
      expect(state.signatures.has("s_old")).toBe(false)
      // A recurred evicted signature restarts at streak 1 — the same as an output change.
      record(state, "s_old")
      expect(state.signatures.get("s_old")?.streak).toBe(1)
    })

    it("keeps re-firing signatures hot: eviction takes the coldest entry", () => {
      const state = DoomLoopDetector.state()
      record(state, "hot_a")
      record(state, "hot_b")
      for (let i = 0; i < 4094; i++) record(state, `cold_${i}`)
      expect(state.signatures.size).toBe(4096)
      // Re-firing moves both to the newest positions, so the next insert evicts cold_0.
      record(state, "hot_a")
      record(state, "hot_b")
      record(state, "cold_new")
      expect(state.signatures.size).toBe(4096)
      expect(state.signatures.get("hot_a")?.streak).toBe(2)
      expect(state.signatures.get("hot_b")?.streak).toBe(2)
      expect(state.signatures.has("cold_0")).toBe(false)
    })

    it("bounds the unobserved map with the same LRU rule", () => {
      const state = DoomLoopDetector.state()
      DoomLoopDetector.recordUnobserved(state, "u_old")
      for (let i = 0; i < 4096; i++) DoomLoopDetector.recordUnobserved(state, `u_${i}`)
      expect(state.unobserved.size).toBe(4096)
      expect(state.unobserved.has("u_old")).toBe(false)
      DoomLoopDetector.recordUnobserved(state, "u_0")
      expect(state.unobserved.get("u_0")).toBe(2)
    })
  })
})
