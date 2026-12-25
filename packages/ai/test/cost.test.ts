import { describe, expect, test } from "bun:test"
import { estimateCost } from "../src/cost.js"
import { Usage, type Cost } from "../src/schema/index.js"

const cases: ReadonlyArray<readonly [name: string, cost: Cost, usage: Usage, usd: number]> = [
  [
    "an override with unset combinators",
    { text: { input: { price: 2, overrides: [{ when: { all: undefined, context: { gt: 1000 } }, price: 4 }] } } },
    new Usage({ inputTokens: 2000 }),
    (2000 * 4) / 1_000_000,
  ],
  [
    "per-token prices with cache reads, the first cache write lifetime and reasoning at the output price",
    { text: { input: { price: 2, cache: { read: 0.2, write: { "5m": 2.5, "1h": 4 } } }, output: { price: 10 } } },
    new Usage({
      inputTokens: 1000,
      nonCachedInputTokens: 600,
      cacheReadInputTokens: 300,
      cacheWriteInputTokens: 100,
      outputTokens: 500,
      reasoningTokens: 200,
    }),
    (600 * 2 + 300 * 0.2 + 100 * 2.5 + 500 * 10) / 1_000_000,
  ],
  [
    "an override whose context condition holds",
    {
      text: {
        input: { price: 2, overrides: [{ when: { context: { gt: 1000 } }, price: 4 }] },
        output: { price: 10, overrides: [{ when: { context: { gt: 1000 } }, price: 15 }] },
      },
    },
    new Usage({ inputTokens: 2000, outputTokens: 100 }),
    (2000 * 4 + 100 * 15) / 1_000_000,
  ],
  [
    "a matching multiplier on text, one naming an unknown condition skipped, web search per 1,000 unscaled",
    {
      text: { input: { price: 2 }, output: { price: 10 } },
      webSearch: { price: 10 },
      multipliers: [
        { when: { serviceTier: { equals: "priority" } }, factor: { text: 2 } },
        { when: { not: { region: { equals: "global" } } }, factor: 1.1 },
      ],
    },
    new Usage({ inputTokens: 1000, outputTokens: 100, webSearches: 3 }),
    ((1000 * 2 + 100 * 10) * 2) / 1_000_000 + (3 * 10) / 1000,
  ],
  [
    "per-image output and per-second audio input",
    { image: { output: { price: 0.04, unit: "image" } }, audio: { input: { price: 0.001, unit: "second" } } },
    new Usage({ image: { output: { images: 2 } }, audio: { input: { seconds: 30 } } }),
    2 * 0.04 + 30 * 0.001,
  ],
  [
    "clamps negative fresh input, visible output, and media-subtracted tokens to zero",
    {
      text: { input: { price: 10, cache: { read: 1 } }, output: { price: 30, reasoning: 5 } },
      image: { input: { price: 2 } },
    },
    new Usage({
      inputTokens: 100,
      cacheReadInputTokens: 200,
      outputTokens: 10,
      reasoningTokens: 50,
      image: { input: { tokens: 20 } },
    }),
    (200 * 1 + 50 * 5 + 20 * 2) / 1_000_000,
  ],
  [
    "clamps fresh input to zero when media input tokens exceed text input tokens",
    {
      text: { input: { price: 10 } },
      image: { input: { price: 2 } },
    },
    new Usage({
      inputTokens: 100,
      image: { input: { tokens: 200 } },
    }),
    (200 * 2) / 1_000_000,
  ],
]

describe("estimateCost", () => {
  test.each(cases)("%s", (_, cost, usage, usd) => {
    expect(
      estimateCost(cost, usage, { context: usage.inputTokens, serviceTier: "priority", batch: false }),
    ).toBeCloseTo(usd, 12)
  })
})

import { Effect } from "effect"
import { ai } from "../src/effect.js"
import { AnthropicMessages } from "../src/protocols/anthropic-messages.js"
import { Auth } from "../src/route/auth.js"
import { it } from "./lib/effect.js"
import { fixedResponse } from "./lib/http.js"
import { languageModel } from "./lib/model.js"
import { sseEvents } from "./lib/sse.js"

describe("estimateCost cache write lifetime", () => {
  it.effect("prices cache writes of a 1h-cache request at the 1h write price", () =>
    Effect.gen(function* () {
      const model = languageModel({
        id: "claude-sonnet-4-5",
        provider: "anthropic",
        api: AnthropicMessages.api.with({
          baseURL: "https://api.anthropic.test/v1/",
          auth: Auth.header("x-api-key", "test"),
          metadataKey: "anthropic",
        }),
        capabilities: { cache: { explicit: true } },
        cost: {
          text: {
            input: { price: 3, cache: { read: 0.3, write: { "5m": 3.75, "1h": 6 } } },
            output: { price: 15 },
          },
        },
      })
      const body = sseEvents(
        { type: "message_start", message: { usage: { input_tokens: 0, cache_creation_input_tokens: 1_000_000 } } },
        { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
        { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Hi" } },
        { type: "content_block_stop", index: 0 },
        { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 0 } },
        { type: "message_stop" },
      )
      const response = yield* ai
        .generate({ model, system: "Be brief.", prompt: "Say hi.", cache: { ttl: "1h" } })
        .pipe(Effect.provide(fixedResponse(body)))
      expect(response.usage?.cost?.usd).toBeCloseTo(6, 9)
    }),
  )
})

describe("estimateCost http.body overlay", () => {
  const api = AnthropicMessages.api.with({
    baseURL: "https://api.anthropic.test/v1/",
    auth: Auth.header("x-api-key", "test"),
    metadataKey: "anthropic",
  })
  const cost: Cost = {
    text: { input: { price: 3 }, output: { price: 15 } },
    multipliers: [
      { when: { serviceTier: { equals: "priority" } }, factor: 2 },
      { when: { serviceTier: { equals: "fast" } }, factor: 6 },
    ],
  }
  const reply = sseEvents(
    { type: "message_start", message: { usage: { input_tokens: 1_000_000 } } },
    { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
    { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Hi" } },
    { type: "content_block_stop", index: 0 },
    { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 0 } },
    { type: "message_stop" },
  )
  const run = (input: {
    readonly modelBody?: Record<string, unknown>
    readonly native?: Record<string, unknown>
    readonly body?: Record<string, unknown>
  }) =>
    ai
      .generate({
        model: languageModel({
          id: "claude-sonnet-4-5",
          provider: "anthropic",
          api,
          cost,
          options: input.modelBody === undefined ? undefined : { http: { body: input.modelBody } },
        }),
        prompt: "Say hi.",
        native: input.native,
        http: input.body === undefined ? undefined : { body: input.body },
      })
      .pipe(
        Effect.provide(fixedResponse(reply)),
        Effect.map((response) => response.usage?.cost?.usd),
      )

  it.effect("prices service_tier and speed from merged http.body overlays", () =>
    Effect.gen(function* () {
      expect(yield* run({ body: { service_tier: "priority" } })).toBeCloseTo(6, 9)
      expect(yield* run({ body: { speed: "fast" } })).toBeCloseTo(18, 9)
      expect(yield* run({ native: { service_tier: "priority" }, body: { service_tier: "standard_only" } })).toBeCloseTo(
        3,
        9,
      )
      expect(yield* run({ native: { service_tier: "priority" }, body: { service_tier: null } })).toBeCloseTo(3, 9)
      expect(yield* run({ native: { service_tier: "priority" }, body: { service_tier: undefined } })).toBeCloseTo(6, 9)
      expect(yield* run({ native: { speed: "fast" }, body: { speed: "standard" } })).toBeCloseTo(3, 9)
      expect(yield* run({ modelBody: { service_tier: "priority" } })).toBeCloseTo(6, 9)
      expect(
        yield* run({ modelBody: { service_tier: "priority" }, body: { service_tier: "standard_only" } }),
      ).toBeCloseTo(3, 9)
    }),
  )
})
