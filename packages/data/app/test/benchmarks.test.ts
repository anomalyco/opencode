import { describe, expect, test } from "bun:test"
import { buildBenchmarkSeries } from "../src/lib/benchmarks"
import type { ModelCatalog } from "../src/routes/model-catalog"

describe("buildBenchmarkSeries", () => {
  test("locks each series to its benchmark version, dedupes preview duplicates, and excludes low pass@1 outliers", () => {
    const catalog: ModelCatalog = {
      labs: [],
      stealthSpecs: {},
      freeModels: [],
      models: [
        {
          id: "anthropic/claude-fable-5",
          lab: "anthropic",
          slug: "claude-fable-5",
          name: "Claude Fable 5",
          modalities: { input: ["text"], output: ["text"] },
          openWeights: false,
          attachment: false,
          temperature: true,
          weights: [],
          cost: { input: 3, output: 18.5 },
          benchmarks: [
            { name: "SWE-Bench Pro", score: 80.3, metric: "resolve rate" },
            { name: "Terminal-Bench", version: "2.1", score: 88, metric: "success rate" },
            { name: "Terminal-Bench", version: "4.0", score: 55, metric: "score" },
            { name: "DeepSWE", version: "1.1", score: 74.2, metric: "resolve rate" },
            { name: "Humanity's Last Exam", score: 59, metric: "accuracy", variant: "no tools" },
            { name: "Humanity's Last Exam", score: 64.5, metric: "accuracy", variant: "with tools" },
            { name: "GPQA Diamond", score: 94.2, metric: "accuracy" },
            { name: "BrowseComp", score: 85.4, metric: "accuracy" },
          ],
        },
        {
          id: "alibaba/qwen3.8-max-preview",
          lab: "alibaba",
          slug: "qwen3-8-max-preview",
          name: "Qwen3.8 Max Preview",
          modalities: { input: ["text"], output: ["text"] },
          openWeights: false,
          attachment: false,
          temperature: true,
          weights: [],
          benchmarks: [{ name: "SWE-Bench Pro", score: 67.7, metric: "resolve rate" }],
        },
        {
          id: "alibaba/qwen3.8-max",
          lab: "alibaba",
          slug: "qwen3-8-max",
          name: "Qwen3.8 Max",
          modalities: { input: ["text"], output: ["text"] },
          openWeights: false,
          attachment: false,
          temperature: true,
          weights: [],
          benchmarks: [{ name: "SWE-Bench Pro", score: 67.7, metric: "resolved" }],
        },
        {
          id: "reflection/beam-1.0-501b-a23b",
          lab: "reflection",
          slug: "beam-1-0-501b-a23b",
          name: "Beam 1.0 501B",
          modalities: { input: ["text"], output: ["text"] },
          openWeights: true,
          attachment: false,
          temperature: true,
          weights: [],
          benchmarks: [
            { name: "SWE-Bench Pro", version: "1", score: 66.1 },
            { name: "SWE-Bench Pro", version: "2", score: 76.5 },
          ],
        },
        {
          id: "anthropic/claude-opus-4-6",
          lab: "anthropic",
          slug: "claude-opus-4-6",
          name: "Claude Opus 4.6",
          modalities: { input: ["text"], output: ["text"] },
          openWeights: false,
          attachment: false,
          temperature: true,
          weights: [],
          benchmarks: [{ name: "SWE-Bench Pro", score: 11.8, metric: "pass@1" }],
        },
      ],
    }

    const series = buildBenchmarkSeries(catalog)
    expect(series.map((s) => s.id)).toEqual([
      "swe-bench-pro",
      "terminal-bench-2.1",
      "deepswe-1.1",
      "humanitys-last-exam",
      "gpqa-diamond",
      "browsecomp",
    ])

    const swe = series[0]!
    expect(swe.entries.map((e) => [e.name, e.score, e.openWeights])).toEqual([
      ["Claude Fable 5", 80.3, false],
      ["Beam 1.0 501B", 76.5, true],
      ["Qwen3.8 Max", 67.7, false],
    ])

    const tb = series[1]!
    expect(tb.entries.map((e) => [e.name, e.score])).toEqual([["Claude Fable 5", 88]])
  })
})
