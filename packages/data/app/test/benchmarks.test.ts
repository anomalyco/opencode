import { describe, expect, test } from "bun:test"
import { buildBenchmarkSeries } from "../src/lib/benchmarks"
import { buildModelCatalog, type ModelCatalog } from "../src/routes/model-catalog"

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
      "deepswe-1.1",
      "swe-bench-pro",
      "terminal-bench-2.1",
      "humanitys-last-exam",
      "gpqa-diamond",
      "browsecomp",
    ])

    const swe = series[1]!
    expect(swe.entries.map((e) => [e.name, e.score, e.openWeights])).toEqual([
      ["Claude Fable 5", 80.3, false],
      ["Qwen3.8 Max", 67.7, false],
      ["Beam 1.0 501B", 66.1, true],
    ])

    const tb = series[2]!
    expect(tb.entries.map((e) => [e.name, e.score])).toEqual([["Claude Fable 5", 88]])
  })

  test("matches catalog spellings and inline versions without admitting different evaluations", () => {
    const catalog = buildModelCatalog([
      {
        id: "sakana/fugu-ultra",
        name: "Fugu Ultra",
        benchmarks: [
          { name: "SWE Bench Pro", score: 73.7 },
          { name: "SWE-bench Pro", dataset: "private", score: 88 },
          { name: "Terminal Bench 2.1", score: 82.1 },
          { name: "Terminal-Bench 4.0", score: 90 },
          { name: "DeepSWE v1.1", score: 71 },
          { name: "DeepSWE", score: 95 },
          { name: "DeepSWE", version: "1.0", score: 96 },
          { name: "DeepSWE 1.1", version: "1.0", score: 97 },
          { name: "Humanity’s Last Exam", score: 50 },
          { name: "Humanity's Last Exam", dataset: "text-only subset", score: 60 },
          { name: "BrowseComp", dataset: "public subset", score: 90 },
          { name: "GPQA-Diamond", score: 95.5 },
          { name: "GPQA", score: 99 },
        ],
      },
    ])
    expect(buildBenchmarkSeries(catalog).map((s) => [s.id, s.entries[0]?.score])).toEqual([
      ["deepswe-1.1", 71],
      ["swe-bench-pro", 73.7],
      ["terminal-bench-2.1", 82.1],
      ["humanitys-last-exam", 50],
      ["gpqa-diamond", 95.5],
    ])
  })
})
