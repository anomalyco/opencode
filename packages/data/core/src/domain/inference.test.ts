import { Database } from "bun:sqlite"
import { describe, expect, test } from "bun:test"
import {
  buildRetentionQueries,
  buildStatsQueries,
  toGeoAggregate,
  toModelAggregate,
  toProviderAggregate,
  toRetentionAggregate,
} from "./inference"
import {
  modelAuthor,
  normalizeInferenceModel,
  RETIRED_STAT_MODELS,
  statModel,
  statProvider,
} from "./model-normalization"
import { catalogIdentity } from "./catalog-identity"
import { rowsFromAggregates } from "./model"

describe("inference stat normalization", () => {
  test("normalizes model suffixes used by router/provider variants", () => {
    expect(normalizeInferenceModel("GPT-5-Free")).toBe("gpt-5")
    expect(normalizeInferenceModel("deepseek-v4-flash-free")).toBe("deepseek-v4-flash")
    expect(normalizeInferenceModel("deepseek-v4-flash:global")).toBe("deepseek-v4-flash")
    expect(normalizeInferenceModel("mimo-v2.5-free")).toBe("mimo-v2.5")
    expect(normalizeInferenceModel("nemotron-3-super-free")).toBe("nemotron-3-super")
    expect(normalizeInferenceModel("mimo-v2.5-free:global")).toBe("mimo-v2.5")
    expect(normalizeInferenceModel("hy3-preview:free")).toBe("hy3-preview")
  })

  test("maps normalized model ids to public authors", () => {
    expect(modelAuthor("big-pickle")).toBe("unknown")
    expect(modelAuthor("claude-sonnet-4-5")).toBe("anthropic")
    expect(modelAuthor("deepseek-v4-pro")).toBe("deepseek")
    expect(modelAuthor("gemini-3.5-flash")).toBe("google")
    expect(modelAuthor("glm-5.1")).toBe("zhipu")
    expect(modelAuthor("gpt-5.5-pro")).toBe("openai")
    expect(modelAuthor("grok-build-0.1")).toBe("xai")
    expect(modelAuthor("hy3-preview")).toBe("tencent")
    expect(modelAuthor("kimi-k2.6")).toBe("moonshot")
    expect(modelAuthor("longcat-2.5-preview")).toBe("meituan")
    expect(modelAuthor("mimo-v2-omni")).toBe("xiaomi")
    expect(modelAuthor("minimax-m2.7")).toBe("minimax")
    expect(modelAuthor("muse-spark-1.2-contributor")).toBe("meta")
    expect(modelAuthor("muse-ember-1.0")).toBe("meta")
    expect(modelAuthor("nemotron-3-super-free")).toBe("nvidia")
    expect(modelAuthor("qwen3.7-max")).toBe("qwen")
    expect(modelAuthor("alpha-gpt-next")).toBeUndefined()
    expect(modelAuthor("omen-alpha")).toBe("unknown")
    expect(modelAuthor("OMEN-ALPHA-free:global")).toBe("unknown")
  })

  test("uses provider.model to resolve opencode route providers", () => {
    expect(statModel("big-pickle", "claude-sonnet-4-5")).toBe("claude-sonnet-4-5")
    expect(statModel("big-pickle", "gpt-5-free")).toBe("gpt-5")
    expect(statModel("big-pickle", "xiaomi/mimo-v2.5")).toBe("mimo-v2.5")
    expect(statModel("big-pickle", "")).toBe("unknown")
    expect(statProvider("big-pickle", "claude-sonnet-4-5", "opencode")).toBe("anthropic")
    expect(statProvider("big-pickle", "gpt-5", "opencode")).toBe("openai")
    expect(statProvider("big-pickle", "", "opencode")).toBe("unknown")
    expect(statProvider("unknown", "", "custom-provider")).toBe("custom-provider")
  })

  test("attributes hy4 preview traffic to Tencent instead of the unknown provider", () => {
    expect(modelAuthor("hy4-preview")).toBe("tencent")
    expect(toModelAggregate(aggregate("hy4-preview", "opencode"))).toMatchObject([
      { model: "hy4-preview", provider: "tencent" },
    ])
    expect(toProviderAggregate(aggregate("hy4-preview", "opencode"))).toMatchObject([{ provider: "tencent" }])
    expect(toGeoAggregate({ ...aggregate("hy4-preview", "opencode"), country: "US" })).toMatchObject([
      { model: "hy4-preview", provider: "tencent" },
    ])
  })

  test("ignores Object.prototype keys when resolving model aliases", () => {
    ;["__proto__", "constructor", "toString", "valueOf", "hasOwnProperty"].forEach((key) => {
      expect(statModel(key, undefined)).toBe(key.toLowerCase())
      expect(statProvider(key, undefined, key)).toBe(key)
    })
  })

  test("maps oversized model ids to unknown before aggregation", () => {
    expect(statModel("x".repeat(256), "")).toBe("x".repeat(256))
    expect(statModel("x".repeat(257), "")).toBe("unknown")
    expect(statModel("big-pickle", `provider/${"x".repeat(257)}`)).toBe("unknown")

    const [query] = buildStatsQueries(new Date("2026-09-16T00:00:00.000Z"), new Date("2026-09-16T04:00:00.000Z"), {
      namespace: "inference",
      table: "generation",
      dataset: "zen",
    })
    expect(query).toContain("WHEN length(")
    expect(query).toContain(") > 256 THEN 'unknown'")
  })

  test("keeps stealth model usage without exposing the route provider", () => {
    expect(statProvider("omen-alpha", "gpt-test-model", "test-provider")).toBe("unknown")
    expect(statProvider("OMEN-ALPHA-free:global", "gpt-test-model", "test-provider")).toBe("unknown")
    expect(statProvider("omen-alpha", "", "test-provider")).toBe("unknown")
    expect(statProvider("exo-free", "gpt-test-model", "hidden-provider")).toBe("unknown")

    const exo = { ...aggregate("exo-free", "hidden-provider"), provider_model: "hidden-route-model" }
    expect(toModelAggregate(exo)).toMatchObject([{ model: "exo", provider: "unknown", requests: 1 }])
    expect(toProviderAggregate(exo)).toMatchObject([{ provider: "unknown", requests: 1 }])

    const row = { ...aggregate("omen-alpha", "test-provider"), provider_model: "gpt-test-model" }
    expect(toModelAggregate(row)).toMatchObject([{ model: "omen-alpha", provider: "unknown", requests: 1 }])
    expect(toProviderAggregate(row)).toMatchObject([{ provider: "unknown", requests: 1 }])
    expect(toGeoAggregate({ ...row, country: "US" })).toMatchObject([
      { model: "omen-alpha", provider: "unknown", country: "US", requests: 1 },
    ])
    expect(toRetentionAggregate({ ...row, cohort_date: "2026-08-10", eligible_users: "12" })).toMatchObject([
      { model: "omen-alpha", provider: "unknown", eligibleUsers: 12 },
    ])
    ;[
      ["crux-alpha-free", "crux-alpha"],
      ["opencode/crux-alpha-free", "crux-alpha"],
      ["opencode-go/crux-alpha", "crux-alpha"],
      ["opencode-go/union-alpha", "union-alpha"],
      ["opencode/union-alpha", "union-alpha"],
      ["tinsel-alpha-free", "tinsel-alpha"],
      ["opencode/tinsel-alpha-free", "tinsel-alpha"],
    ].forEach(([model, stealth]) => {
      expect(statModel(model, "")).toBe(stealth)
      expect(statProvider(model, "gpt-test-model", "test-provider")).toBe("unknown")

      const row = { ...aggregate(model, "test-provider"), provider_model: "gpt-test-model" }
      expect(toModelAggregate(row)).toMatchObject([{ model: stealth, provider: "unknown", requests: 1 }])
      expect(toProviderAggregate(row)).toMatchObject([{ provider: "unknown", requests: 1 }])
      expect(toGeoAggregate({ ...row, country: "US" })).toMatchObject([
        { model: stealth, provider: "unknown", country: "US", requests: 1 },
      ])
      expect(toRetentionAggregate({ ...row, cohort_date: "2026-08-10", eligible_users: "12" })).toMatchObject([
        { model: stealth, provider: "unknown", eligibleUsers: 12 },
      ])
    })
  })

  test("rolls HungerG traffic up under Step 5 and StepFun", () => {
    ;[
      "hungerg",
      "hungerg-free",
      "opencode/hungerg-free",
      "opencode-go/hungerg-free",
      "OPENCODE-GO/HungerG-free:global",
    ].forEach((model) => {
      expect(statModel(model, "")).toBe("step-5")
      expect(statProvider(model, "hidden-route-model", "hidden-provider")).toBe("stepfun")

      const row = { ...aggregate(model, "hidden-provider"), provider_model: "hidden-route-model" }
      expect(toModelAggregate(row)).toMatchObject([{ model: "step-5", provider: "stepfun", requests: 1 }])
      expect(toProviderAggregate(row)).toMatchObject([{ provider: "stepfun", requests: 1 }])
    })
    expect(modelAuthor("step-5")).toBe("stepfun")
    expect(statModel("step-5-preview", "")).toBe("step-5-preview")
    expect(statModel("step-5-preview-free", "")).toBe("step-5-preview")
    expect(statProvider("step-5-preview", "", "unknown")).toBe("stepfun")
    expect(RETIRED_STAT_MODELS).toContain("hungerg")
    expect(RETIRED_STAT_MODELS).not.toContain("step-5-preview")
  })

  test("rolls Hy4 flash Free traffic up under Hy4 flash and splits Hy4.1 flash at the rename", () => {
    ;[
      "hy4-flash-free",
      "opencode/hy4-flash-free",
      "opencode-go/hy4-flash-free",
      "OPENCODE-GO/HY4-FLASH-FREE:global",
    ].forEach((model) => {
      expect(statModel(model, "")).toBe("hy4-flash")
      expect(statModel(model, "", "2026-12-24T02:59:59Z")).toBe("hy4-flash")
      expect(statModel(model, "", "2026-12-24T03:00:00Z")).toBe("hy4.1-flash")
      expect(statProvider(model, "", "unknown")).toBe("tencent")

      const before = {
        ...aggregate(model, "unknown"),
        provider_model: "tencent/hy4-flash",
        started_at: "2026-12-24T02:59:00Z",
      }
      expect(toModelAggregate(before)).toMatchObject([{ model: "hy4-flash", provider: "tencent", requests: 1 }])
      const after = {
        ...aggregate(model, "unknown"),
        provider_model: "tencent/hy4-flash",
        started_at: "2026-12-24T03:01:00Z",
      }
      expect(toModelAggregate(after)).toMatchObject([{ model: "hy4.1-flash", provider: "tencent", requests: 1 }])
      expect(toProviderAggregate(before)).toMatchObject([{ provider: "tencent", requests: 1 }])
    })
    expect(modelAuthor("hy4-flash")).toBe("tencent")
    expect(modelAuthor("hy4.1-flash")).toBe("tencent")
    expect(statModel("hy4.1-flash", "")).toBe("hy4.1-flash")
    expect(modelAuthor("step-5")).toBe("stepfun")
  })

  test("merges renamed models under their current name", () => {
    expect(statModel("deepseek-v4-flash-0731", "")).toBe("deepseek-v4-flash")
    expect(statModel("deepseek-v4-flash-0731-free", "")).toBe("deepseek-v4-flash")
    expect(statModel("deepseek-v4-flash-dsv4-flash-final-rnaovd", "")).toBe("deepseek-v4-flash")
    expect(statModel("deepseek-v4-flash-vision-exp", "")).toBe("deepseek-v4-flash-vision-exp")
    expect(statModel("x-preview-f", "")).toBe("glm-5.3-flash")
    expect(statModel("ox-alpha", "")).toBe("glm-5.3-flash")
    expect(statModel("ox-alpha-free", "")).toBe("glm-5.3-flash")
    expect(statModel("cat-jam-free", "")).toBe("beam-1.0-501b-a23b")
    expect(statModel("beam-free", "")).toBe("beam-1.0-501b-a23b")
    expect(statModel("beam-contributor", "")).toBe("beam-1.0-501b-a23b")
    expect(statModel("beam-1.0-501b-a23b", "")).toBe("beam-1.0-501b-a23b")
    expect(RETIRED_STAT_MODELS).toContain("cat-jam")
    expect(RETIRED_STAT_MODELS).toContain("beam")
    expect(RETIRED_STAT_MODELS).toContain("beam-contributor")
    expect(statProvider("cat-jam-free", "", "unknown")).toBe("reflection")
    expect(statProvider("beam-free", "", "unknown")).toBe("reflection")
    expect(statProvider("beam-contributor", "", "unknown")).toBe("reflection")
    expect(statModel("ll-alpha-free", "")).toBe("flint-40b")
    expect(statModel("flint-40b-free", "")).toBe("flint-40b")
    expect(RETIRED_STAT_MODELS).toContain("ll-alpha")
    expect(statProvider("ll-alpha-free", "", "unknown")).toBe("recursive")
    expect(statModel("space-bunny-free", "")).toBe("minimax-m3.1-flash")
    expect(statModel("space-bunny", "")).toBe("minimax-m3.1-flash")
    expect(statModel("minimax-m3.1-flash-free", "")).toBe("minimax-m3.1-flash")
    expect(RETIRED_STAT_MODELS).toContain("space-bunny")
    expect(statProvider("space-bunny-free", "hidden-route-model", "hidden-provider")).toBe("minimax")
    expect(statModel("glm-5.3-flash-free", "")).toBe("glm-5.3-flash")
    expect(statModel("big-pickle", "zhipuai/ox-alpha-free")).toBe("glm-5.3-flash")
    expect(statModel("xiaomi/mimo-v2.5", "")).toBe("mimo-v2.5")
    expect(toModelAggregate(aggregate("x-preview-f", "unknown"))).toMatchObject([
      {
        provider: "zhipu",
        model: "glm-5.3-flash",
      },
    ])
    expect(toProviderAggregate(aggregate("ox-alpha", "unknown"))).toMatchObject([{ provider: "zhipu" }])
    expect(statModel("crouton-alpha-free", "")).toBe("muse-ember-1.0")
    expect(RETIRED_STAT_MODELS).toContain("crouton-alpha")
    expect(statProvider("crouton-alpha-free", "", "unknown")).toBe("meta")
  })

  test("renames DeepSeek Flash to V4.1 without merging V4 or vision usage", () => {
    ;[
      "deepseek-flash",
      "DEEPSEEK-FLASH-free:global",
      "deepseek-v4.1-flash",
      "deepseek-v4.1-flash-free",
      "deepseek-v4-1-flash-opencode-bo44an",
    ].forEach((model) => {
      expect(statModel(model, "")).toBe("deepseek-v4.1-flash")
      expect(toModelAggregate(aggregate(model, "deepseek"))).toMatchObject([
        { model: "deepseek-v4.1-flash", provider: "deepseek" },
      ])
      expect(toGeoAggregate({ ...aggregate(model, "deepseek"), country: "US" })).toMatchObject([
        { model: "deepseek-v4.1-flash", provider: "deepseek", country: "US" },
      ])
      expect(toRetentionAggregate({ ...aggregate(model, "deepseek"), cohort_date: "2026-08-10" })).toMatchObject([
        { model: "deepseek-v4.1-flash", provider: "deepseek" },
      ])
    })
    expect(statModel("big-pickle", "deepseek/deepseek-flash")).toBe("deepseek-v4.1-flash")
    expect(statModel("big-pickle", "radixark/deepseek-v4-1-flash-opencode-bo44an")).toBe("deepseek-v4.1-flash")
    expect(statModel("deepseek-v4-flash", "")).toBe("deepseek-v4-flash")
    expect(statModel("deepseek-v4-flash-vision-exp", "")).toBe("deepseek-v4-flash-vision-exp")
    expect(RETIRED_STAT_MODELS).toContain("deepseek-flash")
    expect(RETIRED_STAT_MODELS).toContain("deepseek-v4-1-flash-opencode-bo44an")
    expect(RETIRED_STAT_MODELS).not.toContain("deepseek-v4.1-flash")
  })

  test("model aggregates prefer provider.model and use normalized model", () => {
    expect(toModelAggregate(aggregate("alpha-gpt-next", "openai"))).toEqual([])

    expect(toModelAggregate(aggregate("deepseek-v4-flash-free", "not-public-provider"))).toMatchObject([
      {
        period_key: "2026-05-20",
        provider: "deepseek",
        model: "deepseek-v4-flash",
      },
    ])

    expect(
      toModelAggregate({ ...aggregate("big-pickle", "opencode"), provider_model: "claude-sonnet-4-5" }),
    ).toMatchObject([
      {
        provider: "anthropic",
        model: "claude-sonnet-4-5",
        provider_model: "claude-sonnet-4-5",
      },
    ])
  })

  test("uses catalog labs in SQL and retains them in aggregate conversion", () => {
    const labs = catalogIdentity({
      models: { "meituan/longcat-2.5-preview": {}, "cohere/north-mini-code": {}, "zhipuai/glm-5.3": {} },
      providers: {
        opencode: {
          models: {
            "longcat-2.5-preview-free": { canonical_model_id: "meituan/longcat-2.5-preview" },
            "north-mini-code": { canonical_model_id: "cohere/north-mini-code" },
            "glm-5.3": { canonical_model_id: "zhipuai/glm-5.3" },
          },
        },
      },
    })
    const catalog = { ...labs, zen: ["north-mini-code"] }
    const [query] = buildStatsQueries(
      new Date("2026-09-27"),
      new Date("2026-09-28"),
      {
        namespace: "inference",
        table: "generation",
        dataset: "zen",
      },
      catalog,
    )

    expect(query).toContain(
      "WHEN lower(raw_provider) = 'opencode' AND lower(raw_model) = 'longcat-2.5-preview-free' THEN 'meituan'",
    )
    expect(query).toContain("WHEN lower(model) = 'longcat-2.5-preview' THEN 'meituan'")
    expect(query).toContain("WHEN lower(model) = 'north-mini-code' THEN 'cohere'")
    expect(query).toContain("WHEN strpos(lower(model), 'glm') > 0 THEN 'zhipu'")
    expect(query).not.toContain("WHEN lower(model) = 'glm-5.3' THEN 'zhipuai'")
    expect(toModelAggregate(aggregate("longcat-2.5-preview", "meituan"), catalog)).toMatchObject([
      { model: "longcat-2.5-preview", provider: "meituan" },
    ])
    expect(toGeoAggregate({ ...aggregate("longcat-2.5-preview", "meituan"), country: "US" }, catalog)).toMatchObject([
      { model: "longcat-2.5-preview", provider: "meituan", country: "US" },
    ])
  })

  test("provider aggregates never keep opencode as the provider", () => {
    expect(toProviderAggregate({ ...aggregate("big-pickle", "opencode"), provider_model: "gpt-5" })).toMatchObject([
      { provider: "openai" },
    ])
    expect(toProviderAggregate(aggregate("big-pickle", "opencode"))).toMatchObject([{ provider: "unknown" }])
    expect(toProviderAggregate(aggregate("muse-spark-1.2-contributor", "unknown"))).toMatchObject([
      { provider: "meta" },
    ])
  })

  test("geo aggregates never keep opencode or big-pickle dimensions", () => {
    expect(toGeoAggregate({ ...aggregate("big-pickle", "opencode"), country: "US" })).toMatchObject([
      { provider: "unknown", model: "unknown", country: "US" },
    ])
  })

  test("model aggregates use ISO week period keys", () => {
    expect(
      toModelAggregate({
        ...aggregate("gpt-5.5-pro", "openai"),
        grain: "week",
        period_key: "2026-W20",
      }),
    ).toMatchObject([{ period_key: "2026-W20" }])
  })

  test("excludes hidden models from stats and retention queries", () => {
    const source = { namespace: "inference", table: "generation", dataset: "zen", hiddenModels: ["hidden-model"] }
    const queries = [
      ...buildStatsQueries(new Date("2026-08-10T00:00:00.000Z"), new Date("2026-08-11T00:00:00.000Z"), source),
      ...buildRetentionQueries(new Date("2026-08-10T00:00:00.000Z"), new Date("2026-08-24T00:00:00.000Z"), source).map(
        (item) => item.query,
      ),
    ]

    expect(queries.length).toBeGreaterThan(0)
    queries.forEach((query) => expect(query).toContain("lower(model) NOT IN ('alpha-gpt-next', 'hidden-model')"))
  })

  test("excludes requests rejected before routing from stats and retention queries", () => {
    const source = { namespace: "inference", table: "generation", dataset: "zen" }
    const queries = [
      ...buildStatsQueries(new Date("2026-08-10T00:00:00.000Z"), new Date("2026-08-11T00:00:00.000Z"), source),
      ...buildRetentionQueries(new Date("2026-08-10T00:00:00.000Z"), new Date("2026-08-24T00:00:00.000Z"), source).map(
        (item) => item.query,
      ),
    ]

    expect(queries.length).toBeGreaterThan(0)
    queries.forEach((query) => expect(query).toContain("AND attempts > 0\n"))
  })

  test("builds bounded R2 SQL queries for each day and week", () => {
    const queries = buildStatsQueries(new Date("2026-08-10T00:00:00.000Z"), new Date("2026-08-12T12:00:00.000Z"), {
      namespace: "inference",
      table: "generation",
      dataset: "zen",
    })

    expect(queries).toHaveLength(8)
    queries.forEach((query) => {
      expect(query).toContain("WHERE lower(model) NOT IN ('alpha-gpt-next')")
      expect(query).toContain(
        "CASE\n      WHEN lower(model) IN ('crux-alpha', 'exo', 'frantic-ferret', 'iceman', 'iceman-contributor', 'omen-alpha', 'pulse-alpha', 'seaglass-alpha', 'tidepool-alpha', 'tinsel-alpha', 'union-alpha') THEN 'unknown'\n",
      )
      expect(query).toContain("= 'opencode/crux-alpha' THEN 'crux-alpha'")
      expect(query).toContain("= 'opencode-go/union-alpha' THEN 'union-alpha'")
      expect(query).toContain("= 'opencode/union-alpha' THEN 'union-alpha'")
      expect(query).toContain("= 'opencode/tinsel-alpha' THEN 'tinsel-alpha'")
      expect(query).toContain("= 'hungerg' THEN 'step-5'")
      expect(query).toContain("= 'deepseek-flash' THEN 'deepseek-v4.1-flash'")
      expect(query).toContain(
        "IN ('hy4-flash', 'opencode-go/hy4-flash', 'opencode/hy4-flash') AND started_at >= '2026-12-24T03:00:00Z' THEN 'hy4.1-flash'",
      )
    })
    expect(queries[0]).toContain("'week' AS grain")
    expect(queries[0]).toContain("'2026-W33' AS period_key")
    expect(queries[2]).toContain("'2026-08-10' AS period_key")
    expect(queries[6]).toContain("'2026-08-12' AS period_key")
    expect(queries[0]).toContain('FROM "inference"."generation"')
    expect(queries[0]).toContain("event_type = 'generation.completed'")
    expect(queries[0]).toContain(
      "AND (product IN ('go', 'go-plus', 'go-teams') OR (COALESCE(product, '') <> 'custom' AND (lower(COALESCE(model_tier, '')) = 'free'",
    )
    expect(queries[0]).toContain("COALESCE(NULLIF(lower(model_tier), ''), '') AS raw_tier")
    expect(queries[0]).toContain("WHEN lower(COALESCE(raw_tier, '')) = 'free'")
    expect(queries[0]).toContain("regexp_replace(NULLIF(route_model, ''), '^.*/', '')")
    expect(queries[0]).toContain("= 'deepseek-v4-flash-0731' THEN 'deepseek-v4-flash'")
    expect(queries[0]).toContain("= 'deepseek-v4-flash-dsv4-flash-final-rnaovd' THEN 'deepseek-v4-flash'")
    expect(queries[0]).not.toContain("= 'deepseek-v4-flash-vision-exp' THEN 'deepseek-v4-flash'")
    expect(queries[0]).toContain("= 'ox-alpha' THEN 'glm-5.3-flash'")
    expect(queries[0]).toContain("= 'x-preview-f' THEN 'glm-5.3-flash'")
    expect(queries[0]).toContain("OR lower(raw_model) IN ('gpt-5-nano', 'grok-code', 'big-pickle')")
    expect(queries[0]).toContain("OR lower(raw_model) LIKE '%-free'")
    expect(queries[0]).toContain("THEN 'Free'")
    expect(queries[0]).not.toContain("LIMIT")
    expect(queries[0]).toContain("approx_distinct(session) AS sessions")
    expect(queries[1]).toContain("'geo_model' ELSE 'geo'")
    expect(queries[1]).toContain("0 AS sessions")
  })

  test("aligns periods to UTC calendar boundaries", () => {
    const queries = buildStatsQueries(new Date("2026-06-17T15:56:00.000Z"), new Date("2026-06-19T15:56:00.000Z"), {
      namespace: "inference",
      table: "generation",
      dataset: "zen",
    })

    expect(queries).toHaveLength(8)
    expect(queries[0]).toContain("'2026-W25' AS period_key")
    expect(queries[0]).toContain("started_at >= '2026-06-15T00:00:00.000Z'")
    expect(queries[2]).toContain("'2026-06-17' AS period_key")
    expect(queries[2]).toContain("started_at >= '2026-06-17T00:00:00.000Z'")
    expect(queries[2]).toContain("started_at < '2026-06-18T00:00:00.000Z'")
    expect(queries[6]).toContain("'2026-06-19' AS period_key")
    expect(queries[6]).toContain("started_at < '2026-06-19T15:56:00.000Z'")
  })

  test("uses an exclusive live and legacy source handoff", () => {
    const [query] = buildStatsQueries(new Date("2026-08-11T00:00:00.000Z"), new Date("2026-08-12T00:00:00.000Z"), {
      namespace: "inference",
      table: "generation",
      dataset: "zen",
    })

    expect(query).toContain("(source = 'inference-legacy' AND started_at < '2026-08-11T10:57:48.186Z')")
    expect(query).toContain("(source = 'inference' AND started_at >= '2026-08-11T10:57:48.186Z')")
  })

  test("counts every Go product level, including Go Teams", () => {
    const source = { namespace: "inference", table: "generation", dataset: "zen" }
    const [query] = buildStatsQueries(
      new Date("2026-08-11T00:00:00.000Z"),
      new Date("2026-08-12T00:00:00.000Z"),
      source,
    )

    expect(query).toContain("product IN ('go', 'go-plus', 'go-teams')")
    expect(
      buildRetentionQueries(new Date("2026-08-10T00:00:00.000Z"), new Date("2026-08-31T00:00:00.000Z"), source)[0]
        ?.query,
    ).toContain("product IN ('go', 'go-plus', 'go-teams')")
  })

  test("applies the public Zen listing before model aliases and Free naming rules", () => {
    const source = { namespace: "inference", table: "generation", dataset: "zen" }
    const catalog = { offerings: new Map(), models: new Map(), zen: ["model-a", "model's-id"] }
    const start = new Date("2026-12-07")
    const end = new Date("2026-12-21")
    using db = new Database(":memory:")
    db.run(`CREATE TABLE requests (product TEXT, payment_source TEXT, model_requested TEXT, model_tier TEXT);
      INSERT INTO requests VALUES
        ('standard', 'balance', 'model-a', 'zen'),
        ('standard', 'balance', 'model''s-id', 'zen'),
        ('standard', 'balance', 'model-b', 'zen'),
        ('standard', 'balance', 'model-a-free', 'zen'),
        ('standard', 'free', 'model-c-free', 'free'),
        ('go', 'balance', 'model-d', 'go'),
        ('custom', 'byok', 'model-a', 'free');`)

    // Run the generated source filters without the R2-specific aggregate functions.
    const admitted = (query: string) => {
      const filter = query.slice(query.indexOf("WHERE event_type"), query.indexOf("AND __ingest_ts"))
      return db
        .query(
          `SELECT model_requested FROM (
        SELECT rowid AS position, *, 'generation.completed' AS event_type, 'inference' AS source,
          '2026-12-07' AS started_at, 1 AS attempts FROM requests
      ) ${filter} ORDER BY position`,
        )
        .values()
        .flat()
    }
    const usage = buildStatsQueries(start, new Date("2026-12-08"), source, catalog)
    expect(usage).toHaveLength(4)
    for (const query of usage) expect(admitted(query)).toEqual(["model-a", "model's-id", "model-c-free", "model-d"])
    const [retention] = buildRetentionQueries(start, end, source, catalog)
    expect(admitted(retention.query)).toEqual(["model-a", "model's-id", "model-d"])
    const [missing] = buildRetentionQueries(start, end, source)
    expect(admitted(missing.query)).toEqual(["model-d"])
  })

  test("admits paid Zen to daily and weekly usage and geography while excluding custom and BYOK", () => {
    const queries = buildStatsQueries(
      new Date("2026-12-15T00:00Z"),
      new Date("2026-12-16T00:00Z"),
      {
        namespace: "inference",
        table: "generation",
        dataset: "zen",
        hiddenModels: ["hidden"],
      },
      { offerings: new Map(), models: new Map(), zen: ["model-a"] },
    )
    expect(queries).toHaveLength(4)
    for (const query of queries) {
      expect(query).toContain("OR (product = 'standard' AND payment_source = 'balance')")
      expect(query).toContain("WHEN paid_zen THEN 'Zen'")
      expect(query).toContain("COALESCE(payment_source, '') <> 'byok'")
      expect(query).toContain("COALESCE(product, '') <> 'custom'")
      expect(query).toContain("WHERE lower(model) NOT IN ('alpha-gpt-next', 'hidden')")
      expect(query).not.toContain("tier <> 'Zen'")
    }
    for (const usage of [queries[0], queries[2]]) {
      expect(usage).toContain("COALESCE(tier, 'all') AS tier")
      expect(usage).toContain("(provider, model),\n  (provider)")
    }
  })

  test("ranks the combined rollup without resumming distinct users and sessions across products", () => {
    const model = aggregate("gpt-test", "openai")
    const rows = rowsFromAggregates(
      [
        { ...model, tier: "Go", requests: "20" },
        { ...model, tier: "Free", requests: "30" },
        { ...model, tier: "Zen", requests: "50" },
        { ...model, tier: "all", requests: "100", unique_users: "2", sessions: "2" },
      ].flatMap((item) => toModelAggregate(item)),
    )
    expect(rows).toHaveLength(4)
    expect(rows.find((row) => row.tier === "all")).toMatchObject({ requests: 100, unique_users: 2, sessions: 2 })
    expect(rows.find((row) => row.tier === "Zen")).toMatchObject({ requests: 50, rank_by_requests: 1 })
  })

  test("builds complete week-over-week retention queries", () => {
    const queries = buildRetentionQueries(new Date("2026-08-10T00:00:00.000Z"), new Date("2026-08-31T00:00:00.000Z"), {
      namespace: "inference",
      table: "generation",
      dataset: "zen",
    })

    expect(queries).toHaveLength(2)
    queries.forEach(({ query }) => {
      expect(query).toContain("= 'deepseek-flash' THEN 'deepseek-v4.1-flash'")
      expect(query).toContain(
        "IN ('hy4-flash', 'opencode-go/hy4-flash', 'opencode/hy4-flash') AND started_at >= '2026-12-24T03:00:00Z' THEN 'hy4.1-flash'",
      )
    })
    expect(queries.map((query) => query.cohortDates)).toEqual([["2026-08-10"], ["2026-08-17"]])
    expect(queries[0]?.query).toContain(
      "AND (product IN ('go', 'go-plus', 'go-teams') OR (product = 'standard' AND payment_source = 'balance'))",
    )
    expect(queries[0]?.query).toContain("AND COALESCE(payment_source, '') <> 'byok'")
    expect(queries[0]?.query).toContain("AND lower(model) NOT IN ('alpha-gpt-next')")
    expect(queries[0]?.query).toContain(
      "CASE\n      WHEN lower(model) IN ('crux-alpha', 'exo', 'frantic-ferret', 'iceman', 'iceman-contributor', 'omen-alpha', 'pulse-alpha', 'seaglass-alpha', 'tidepool-alpha', 'tinsel-alpha', 'union-alpha') THEN 'unknown'\n",
    )
    expect(queries[0]?.query).toContain("= 'opencode-go/union-alpha' THEN 'union-alpha'")
    expect(queries[0]?.query).toContain("= 'opencode/union-alpha' THEN 'union-alpha'")
    expect(queries[0]?.query).toContain("COUNT(*) AS model_requests")
    expect(queries[0]?.query).toContain("SUM(model_requests) AS total_requests")
    expect(queries[0]?.query).toContain("MAX(model_requests) AS max_model_requests")
    expect(queries[0]?.query).toContain("(activity_week, product_tier, user_key, provider, model)")
    expect(queries[0]?.query).toContain("(activity_week, user_key, provider, model)")
    expect(queries[0]?.query).toContain("GROUP BY cohort_date, tier, user_key")
    expect(queries[0]?.query).toContain("INNER JOIN user_totals")
    expect(queries[0]?.query).toContain("model_usage.tier = user_totals.tier")
    expect(queries[0]?.query).toContain("model_usage.model_requests = user_totals.max_model_requests")
    expect(queries[0]?.query).toContain("user_totals.total_requests >= 10")
    expect(queries[0]?.query).toContain(
      "CAST(model_usage.model_requests AS double) / NULLIF(user_totals.total_requests, 0) >= 0.8",
    )
    expect(queries[0]?.query).not.toContain(" OVER (")
    expect(queries[0]?.query).toContain("WHEN '2026-08-17' THEN '2026-08-10'")
    expect(queries[0]?.query).not.toContain("WHEN '2026-08-24' THEN '2026-08-17'")
    expect(queries[1]?.query).toContain("WHEN '2026-08-24' THEN '2026-08-17'")
    expect(queries[0]?.query).toContain("started_at >= '2026-08-10T00:00:00.000Z'")
    expect(queries[0]?.query).toContain("started_at < '2026-08-24T00:00:00.000Z'")
    expect(queries[1]?.query).toContain("started_at >= '2026-08-17T00:00:00.000Z'")
    expect(queries[1]?.query).toContain("started_at < '2026-08-31T00:00:00.000Z'")
    expect(queries[0]?.query).toContain("LEFT JOIN returned ON primary_models.user_key = returned.user_key")
    expect(queries[0]?.query).toContain("primary_models.cohort_date = returned.cohort_date")
    expect(queries[0]?.query).toContain("(activity_week, product_tier, user_key)")
    expect(queries[0]?.query).toContain("(activity_week, user_key)")
    expect(queries[0]?.query).toContain("primary_models.tier = returned.tier")
    expect(queries[0]?.query).toContain("COUNT(*) AS eligible_users")
    expect(queries[0]?.query).toContain("LIMIT 10000")
  })

  test("splits a full retention window without dropping or duplicating cohorts", () => {
    const source = { namespace: "inference", table: "generation", dataset: "zen" }
    const queries = buildRetentionQueries(new Date("2026-07-16T19:00:00Z"), new Date("2026-09-10T00:00:00Z"), source)

    expect(queries.flatMap((query) => query.cohortDates)).toEqual([
      "2026-07-13",
      "2026-07-20",
      "2026-07-27",
      "2026-08-03",
      "2026-08-10",
      "2026-08-17",
      "2026-08-24",
    ])
    queries.forEach((query) => {
      const start = new Date(`${query.cohortDates[0]}T00:00:00Z`)
      const end = new Date(start.getTime() + 14 * 86_400_000)
      expect(query).toEqual(buildRetentionQueries(start, end, source)[0])
    })
    expect(buildRetentionQueries(new Date("2026-08-31T00:00:00Z"), new Date("2026-09-10T00:00:00Z"), source)).toEqual(
      [],
    )
  })

  test("maps retention query results", () => {
    expect(
      toRetentionAggregate({
        cohort_date: "2026-08-10",
        dataset: "zen",
        tier: "all",
        provider: "deepseek",
        model: "deepseek-v4-flash-free",
        eligible_users: "125",
        retained_users: "74",
      }),
    ).toEqual([
      {
        cohortDate: "2026-08-10",
        dataset: "zen",
        tier: "all",
        provider: "deepseek",
        model: "deepseek-v4-flash",
        eligibleUsers: 125,
        retainedUsers: 74,
      },
    ])
  })
})

function aggregate(model: string, provider: string) {
  return {
    grain: "day",
    period_key: "2026-05-20",
    dataset: "zen",
    tier: "Paid",
    provider,
    model,
    sessions: "1",
    requests: "1",
    sample_count: "1",
  }
}
