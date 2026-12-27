import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, type LanguageModel, type GenerationOptionsFields } from "../../src/effect.js"
import { compileRequest } from "../../src/route/client.js"
import { AmazonBedrock } from "../../src/providers/amazon-bedrock.js"
import { it } from "../lib/effect.js"
import { languageModel } from "../lib/model.js"
import { dynamicResponse } from "../lib/http.js"

const binding = { prefix_mismatch_behavior: "drop_block" }
const beta = ["thinking-binding-controls-2026-08-01"]

const bedrock = (id: string, settings: Parameters<typeof AmazonBedrock.model>[1] = {}) =>
  AmazonBedrock.model(id, { baseURL: "https://bedrock-runtime.test", apiKey: "test-bearer", ...settings })

const fields = (model: LanguageModel, generation?: GenerationOptionsFields) =>
  compileRequest(
    ai.request({
      model,
      system: "You are concise.",
      prompt: "Say hello.",
      cache: "none",
      ...generation,
    }),
  ).pipe(Effect.map((prepared) => prepared.body.additionalModelRequestFields))

describe("Bedrock Converse thinking block binding", () => {
  for (const id of [
    "global.anthropic.claude-fable-5-1",
    "us.anthropic.claude-fable-5-1-v1:0",
    "anthropic.claude-fable-5.1",
    "anthropic.claude-mythos-5-1",
    "us.anthropic.claude-opus-5-5",
    "global.anthropic.claude-sonnet-5-5",
    "global.anthropic.claude-opus-5-6",
    "global.anthropic.claude-sonnet-5-6",
    "anthropic.claude-opus-6",
  ]) {
    it.effect(`defaults adaptive thinking to drop_block with the beta for ${id}`, () =>
      Effect.gen(function* () {
        expect(yield* fields(bedrock(id))).toEqual({
          thinking: { type: "adaptive", block_binding: binding },
          anthropic_beta: beta,
        })
      }),
    )
  }

  for (const id of [
    "global.anthropic.claude-opus-5",
    "us.anthropic.claude-sonnet-5",
    "global.anthropic.claude-fable-5",
    "anthropic.claude-fable-5-v1:0",
    "global.anthropic.claude-opus-4-8",
    "us.anthropic.claude-opus-4-5-20251101-v1:0",
    "us.anthropic.claude-haiku-4-5-20251001-v1:0",
    "anthropic.claude-3-5-sonnet-20241022-v2:0",
    "us.amazon.nova-2-lite-v1:0",
  ]) {
    it.effect(`leaves ${id} untouched`, () =>
      Effect.gen(function* () {
        expect(yield* fields(bedrock(id))).toBeUndefined()
      }),
    )
  }

  it.effect("binds a manual thinking budget and keeps top_k", () =>
    Effect.gen(function* () {
      expect(
        yield* fields(
          bedrock("global.anthropic.claude-fable-5-1", { thinking: { type: "enabled", budgetTokens: 4_000 } }),
          { maxTokens: 64_000, topK: 40 },
        ),
      ).toEqual({
        top_k: 40,
        thinking: { type: "enabled", budget_tokens: 4_000, block_binding: binding },
        anthropic_beta: beta,
      })
    }),
  )

  it.effect("does not bind disabled thinking", () =>
    Effect.gen(function* () {
      expect(
        yield* fields(
          bedrock("global.anthropic.claude-fable-5-1", {
            body: { additionalModelRequestFields: { thinking: { type: "disabled" } } },
          }),
        ),
      ).toBeUndefined()
    }),
  )

  it.effect("honors the capability override in both directions", () =>
    Effect.gen(function* () {
      const arn = "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123"
      expect(yield* fields(bedrock(arn))).toBeUndefined()
      expect(
        yield* fields(languageModel({ ...bedrock(arn), capabilities: { reasoning: { blockBinding: true } } })),
      ).toEqual({ thinking: { type: "adaptive", block_binding: binding }, anthropic_beta: beta })
      expect(
        yield* fields(
          languageModel({
            ...bedrock("global.anthropic.claude-fable-5-1"),
            capabilities: { reasoning: { blockBinding: false } },
          }),
        ),
      ).toBeUndefined()
    }),
  )

  it.effect("adds the thinking-titles beta only when display is titles", () =>
    Effect.gen(function* () {
      expect(
        yield* fields(
          bedrock("global.anthropic.claude-opus-5-6", { thinking: { type: "adaptive", display: "titles" } }),
        ),
      ).toEqual({
        thinking: { type: "adaptive", display: "titles", block_binding: binding },
        anthropic_beta: ["thinking-binding-controls-2026-08-01", "thinking-display-titles-2026-12-01"],
      })
      expect(
        yield* fields(
          bedrock("global.anthropic.claude-opus-4-8", { thinking: { type: "adaptive", display: "titles" } }),
        ),
      ).toEqual({
        thinking: { type: "adaptive", display: "titles" },
        anthropic_beta: ["thinking-display-titles-2026-12-01"],
      })
      expect(
        yield* fields(
          bedrock("global.anthropic.claude-opus-5-6", { thinking: { type: "adaptive", display: "summarized" } }),
        ),
      ).toEqual({
        thinking: { type: "adaptive", display: "summarized", block_binding: binding },
        anthropic_beta: beta,
      })
    }),
  )

  it.effect("adds the thinking-updates beta when display is updates", () =>
    Effect.gen(function* () {
      expect(
        yield* fields(
          bedrock("global.anthropic.claude-opus-5-6", { thinking: { type: "adaptive", display: "updates" } }),
        ),
      ).toEqual({
        thinking: { type: "adaptive", display: "updates", block_binding: binding },
        anthropic_beta: ["thinking-binding-controls-2026-08-01", "thinking-display-updates-2026-08-18"],
      })
    }),
  )

  it.effect("merges native anthropic_beta with the required betas", () =>
    Effect.gen(function* () {
      expect(
        yield* fields(
          bedrock("global.anthropic.claude-fable-5-1", {
            native: { anthropic_beta: ["custom-beta", "thinking-binding-controls-2026-08-01"] },
          }),
        ),
      ).toEqual({
        thinking: { type: "adaptive", block_binding: binding },
        anthropic_beta: ["thinking-binding-controls-2026-08-01", "custom-beta"],
      })
    }),
  )

  it.effect("merges http.body anthropic_beta with the required betas", () =>
    Effect.gen(function* () {
      const sent: string[] = []
      yield* ai
        .generate(
          ai.request({
            model: bedrock("global.anthropic.claude-fable-5-1", {
              body: { additionalModelRequestFields: { anthropic_beta: ["custom-beta"] }, stop: ["a"] },
            }),
            prompt: "Say hello.",
            cache: "none",
          }),
        )
        .pipe(
          Effect.provide(
            dynamicResponse((input) =>
              Effect.sync(() => {
                sent.push(input.text)
                return input.respond("{}", { status: 400 })
              }),
            ),
          ),
          Effect.ignore,
        )
      expect(JSON.parse(sent[0]!).additionalModelRequestFields).toEqual({
        thinking: { type: "adaptive", block_binding: binding },
        anthropic_beta: ["thinking-binding-controls-2026-08-01", "custom-beta"],
      })
    }),
  )
})
