import { describe, expect, test } from "bun:test"
import { Provider } from "@opencode/core/provider"
import { SessionCompaction } from "@opencode/core/session/compaction"

// WHY (pQp): the acceptance matrix fixes the contract. E is the
// effective trigger, B the unchanged calculateCeiling result and T the resolved threshold:
// E = min(B, T), and E = B without T or an unknown window. These cases pin that contract
// before the implementation exists.
// WHY: Model.Info.limit requires `context` and `output`; `input` is optional. An unknown window is
// therefore context 0, not a missing property - the same shape calculateCeiling treats as unknown.
const limit = (context = 0, input?: number) => ({ context, input, output: 32_000 })

describe("triggerCeiling (E = min(B, T))", () => {
  test("T01: without a threshold the ceiling is unchanged", () => {
    expect(SessionCompaction.triggerCeiling(limit(250_000), "20%", undefined)).toBe(200_000)
    expect(SessionCompaction.triggerCeiling(limit(1_000_000), "20%", undefined)).toBe(800_000)
    expect(SessionCompaction.triggerCeiling(limit(4_000_000), "20%", undefined)).toBe(3_200_000)
  })

  test("T03: a threshold above the ceiling never weakens the built-in protection", () => {
    expect(SessionCompaction.triggerCeiling(limit(250_000), "20%", 240_000)).toBe(200_000)
  })

  test("T04: a low input limit stays effective", () => {
    // WHY: 200k input cap with 15% buffer leaves 170k, even though the 4M context could take 400k.
    expect(SessionCompaction.triggerCeiling(limit(4_000_000, 200_000), "15%", 400_000)).toBe(170_000)
  })

  test("T05: a threshold below the ceiling compacts earlier without a second buffer", () => {
    expect(SessionCompaction.triggerCeiling(limit(1_000_000), 50_000, 250_000)).toBe(250_000)
  })

  test("T06: an unknown window keeps the overflow-only behavior", () => {
    // WHY: without limits only a provider rejection can bound the request; a threshold must
    // not invent a window and start triggering on an estimate alone.
    expect(SessionCompaction.triggerCeiling(limit(), "20%", 250_000)).toBe(Number.POSITIVE_INFINITY)
  })

  test("T08: every call recalculates against the model active in this step", () => {
    // WHY: no policy is cached across a model switch; the same T yields the per-window ceiling.
    expect(SessionCompaction.triggerCeiling(limit(250_000), "20%", 400_000)).toBe(200_000)
    expect(SessionCompaction.triggerCeiling(limit(1_000_000), "20%", 400_000)).toBe(400_000)
  })
})

describe("context-size classes (thresholds) and the model share", () => {
  const classes = [
    { context: 250_000, percent: "80%" },
    { context: 500_000, percent: "50%" },
    { context: 1_000_000, percent: "30%" },
    { context: 4_000_000, percent: "12%" },
  ]

  test("C01: the smallest covering class applies, the first below it, the last above it", () => {
    // WHY: 200k is below the first boundary and still uses its share; 300k has outgrown the 250k
    // class and takes 50%; 2M is above the last boundary and keeps the last share.
    expect(SessionCompaction.triggerCeiling(limit(200_000), undefined, undefined, { thresholds: classes })).toBe(160_000)
    expect(SessionCompaction.triggerCeiling(limit(250_000), undefined, undefined, { thresholds: classes })).toBe(200_000)
    expect(SessionCompaction.triggerCeiling(limit(300_000), undefined, undefined, { thresholds: classes })).toBe(150_000)
    expect(SessionCompaction.triggerCeiling(limit(2_000_000), undefined, undefined, { thresholds: classes })).toBe(240_000)
  })

  test("C02: list order never changes the result", () => {
    expect(
      SessionCompaction.triggerCeiling(limit(300_000), undefined, undefined, { thresholds: [...classes].reverse() }),
    ).toBe(150_000)
  })

  test("C03: the model share wins over the classes, the absolute threshold over both", () => {
    expect(
      SessionCompaction.triggerCeiling(limit(300_000), undefined, undefined, { percent: "10%", thresholds: classes }),
    ).toBe(30_000)
    expect(
      SessionCompaction.triggerCeiling(limit(300_000), undefined, 100_000, { percent: "10%", thresholds: classes }),
    ).toBe(100_000)
  })

  test("C04: a class above the buffer ceiling never weakens the built-in protection", () => {
    // WHY: 250k window with the default buffer leaves 212.5k; a 95% class asks for 237.5k and is cut.
    expect(
      SessionCompaction.triggerCeiling(limit(250_000), undefined, undefined, {
        thresholds: [{ context: 250_000, percent: "95%" }],
      }),
    ).toBe(212_500)
  })

  test("C05: an unknown window stays overflow-only with classes and share", () => {
    expect(
      SessionCompaction.triggerCeiling(limit(), undefined, undefined, { percent: "10%", thresholds: classes }),
    ).toBe(Number.POSITIVE_INFINITY)
  })

  test("C06: the default classes cover the real model clusters", () => {
    // WHY: 250/260/264k models share the first group, 500/512/520k the second, ~1M the third and
    // multi-million windows the last; above 5M the last share still applies.
    const at = (context: number) =>
      SessionCompaction.triggerCeiling(limit(context), undefined, undefined, {
        thresholds: SessionCompaction.DEFAULT_THRESHOLDS,
      })
    expect(at(264_000)).toBe(211_200)
    expect(at(300_000)).toBe(240_000)
    expect(at(300_001)).toBe(150_001)
    expect(at(520_000)).toBe(260_000)
    expect(at(1_000_000)).toBe(300_000)
    expect(at(4_000_000)).toBe(480_000)
    expect(at(6_000_000)).toBe(720_000)
  })
})

describe("settings plumbing (A2, A5)", () => {
  test("A2: an explicit model threshold replaces the provider threshold", () => {
    const inherited = Provider.modelSettings({ compactionThreshold: 250_000 })
    expect(Provider.mergeOverlay(inherited, Provider.modelSettings(undefined))?.compactionThreshold).toBe(250_000)
    expect(
      Provider.mergeOverlay(inherited, Provider.modelSettings({ compactionThreshold: 170_000 }))
        ?.compactionThreshold,
    ).toBe(170_000)
  })

  test("A5: the threshold is local control information, never a provider option", () => {
    // WHY: nativeSettings drops every key OpenCode reads itself, so the threshold must not
    // reach the inference provider while genuine provider options still pass through.
    expect(
      Provider.nativeSettings({ compactionThreshold: 250_000, baseURL: "https://example.test" }),
    ).toEqual({ baseURL: "https://example.test" })
    // WHY: the percentage share is the same kind of local control information.
    expect(
      Provider.nativeSettings({ compactionThresholdPercent: "80%", baseURL: "https://example.test" }),
    ).toEqual({ baseURL: "https://example.test" })
    // WHY: the model inherits the threshold and provider options, but not provider-only keys
    // such as a request timeout - fixing the first expectation also proved baseURL is not one.
    expect(
      Provider.modelSettings({ compactionThreshold: 250_000, timeout: 5, baseURL: "https://example.test" }),
    ).toEqual({ compactionThreshold: 250_000, baseURL: "https://example.test" })
    expect(
      Provider.modelSettings({ compactionThresholdPercent: "80%", timeout: 5, baseURL: "https://example.test" }),
    ).toEqual({ compactionThresholdPercent: "80%", baseURL: "https://example.test" })
  })
})
