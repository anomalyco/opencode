import { describe, expect, test } from "bun:test"
import { translate } from "../src/i18n"
import { benchmarksCard, retentionCard } from "../src/share/sections"

describe("plural forms", () => {
  test("a word agrees with its count in the locale's plural rules", () => {
    expect(translate("en", "share.range.pastDays", { count: 1 })).toBe("Past 1 day")
    expect(translate("en", "share.range.pastDays", { count: 55 })).toBe("Past 55 days")
    expect(translate("ru", "share.range.pastDays", { count: 21 })).toBe("Последний 21 день")
    expect(translate("ru", "share.range.pastDays", { count: 3 })).toBe("Последние 3 дня")
    expect(translate("ru", "share.range.pastDays", { count: 55 })).toBe("Последние 55 дней")
    expect(translate("ja", "share.range.pastDays", { count: 55 })).toBe("過去55日間")
  })
})

describe("share cards", () => {
  test("a card is written in the language it's made in", () => {
    const retention = [{ model: "glm-5", name: "GLM-5", rate: 61.2 }] as Parameters<typeof retentionCard>[1]
    const card = retentionCard("de", retention)
    expect(card?.locale).toBe("de")
    expect(card?.title).toBe("Wöchentliche Nutzerbindung")
    expect(card?.headline).toBe("GLM-5 hielt 61.2% seiner OpenCode-Nutzer von einer Woche zur nächsten")
  })
})

describe("benchmark cards", () => {
  test("a card of open-weight models says so, and ranks only them", () => {
    const entry = (name: string, score: number, openWeights: boolean) => ({ name, score, openWeights })
    const series = [
      {
        id: "swe-bench-pro",
        label: "SWE-Bench Pro",
        entries: [entry("Claude Opus 5", 79.2, false), entry("GLM-5.3", 70.1, true), entry("Kimi K3", 68, true)],
      },
    ] as unknown as Parameters<typeof benchmarksCard>[1]
    const card = benchmarksCard("en", series, "swe-bench-pro", "open")
    expect(card?.range).toBe("SWE-Bench Pro · Open weights")
    expect(card?.headline).toBe("GLM-5.3 leads the open-weight models on SWE-Bench Pro at 70.1%")
    expect(card?.chart.kind === "ranked" && card.chart.rows.map((row) => row.label)).toEqual(["GLM-5.3", "Kimi K3"])
    expect(card?.view).toEqual({ period: "weekly", leaderboard: "weekly", benchmark: "swe-bench-pro", weights: "open" })
  })

  test("a highlighted model below the top ten takes the tenth row, with its own rank", () => {
    const entries = Array.from({ length: 14 }, (_, index) => ({
      id: `lab/model-${index + 1}`,
      name: `Model ${index + 1}`,
      score: 90 - index,
      openWeights: true,
    }))
    const series = [{ id: "swe-bench-pro", label: "SWE-Bench Pro", entries }] as unknown as Parameters<
      typeof benchmarksCard
    >[1]
    const card = benchmarksCard("en", series, "swe-bench-pro", "all", "lab/model-14")
    expect(card?.headline).toBe("Model 14 ranks #14 on SWE-Bench Pro at 77.0%")
    expect(card?.view?.model).toBe("lab/model-14")
    if (card?.chart.kind !== "ranked") throw new Error("not a ranked card")
    expect(card.chart.rows.map((row) => row.rank)).toEqual(["01", "02", "03", "04", "05", "06", "07", "08", "09", "14"])
    expect(card.chart.pinned).toBe(9)
  })
})
