import { afterEach, describe, expect, setSystemTime, test } from "bun:test"
import { costFacts, estimateCost, type Facts } from "../src/cost.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { ToolSchemaProjection } from "../src/protocols/utils/tool-schema.js"
import { providerErrorMessage } from "../src/provider-error.js"
import { httpFailure } from "../src/route/executor.js"
import { ToolDefinition, Usage, type Cost, type JsonSchema, type UsageInput } from "../src/schema/index.js"
import { languageModel } from "./lib/model.js"

interface ErrorVector {
  readonly name: string
  readonly status?: number
  readonly headers?: Record<string, string>
  readonly body?: string
  readonly message?: string
  readonly nowEpochMs?: number
  readonly expected: {
    readonly reason: string
    readonly problem?: string
    readonly retryable: boolean
    readonly retryAfterMs?: number
    readonly code?: string
  }
  readonly rustPending?: boolean
}

interface ToolSchemaVector {
  readonly name: string
  readonly sanitizer: "none" | "gemini" | "moonshot"
  readonly input: JsonSchema
  readonly expected: JsonSchema
  readonly rustPending?: boolean
}

const errorVectors: ReadonlyArray<ErrorVector> = await Bun.file(
  new URL("./fixtures/conformance/error-classification.json", import.meta.url),
).json()

interface CostFixture {
  readonly estimate: ReadonlyArray<{
    readonly name: string
    readonly cost: Cost
    readonly usage: UsageInput
    readonly facts: Facts
    readonly expectedUsd: number
  }>
  readonly facts: ReadonlyArray<{
    readonly name: string
    readonly usage: UsageInput
    readonly body?: unknown
    readonly nowEpochMs: number
    readonly cacheTTL?: string
    readonly expected: Facts
  }>
}

const toolSchemaVectors: ReadonlyArray<ToolSchemaVector> = await Bun.file(
  new URL("./fixtures/conformance/tool-schema.json", import.meta.url),
).json()

const costFixture: CostFixture = await Bun.file(
  new URL("./fixtures/conformance/cost.json", import.meta.url),
).json()

describe("shared conformance vectors", () => {
  afterEach(() => {
    setSystemTime()
  })

  describe("error classification", () => {
    test.each(errorVectors)("$name", (vector) => {
      if (vector.nowEpochMs !== undefined) setSystemTime(new Date(vector.nowEpochMs))
      const body = vector.body ?? ""
      const message =
        vector.message ??
        providerErrorMessage(body) ??
        (vector.status !== undefined ? `Provider request failed with HTTP ${vector.status}` : body)
      const error = httpFailure({
        message,
        url: vector.status !== undefined ? "https://api.example/v1" : undefined,
        status: vector.status,
        responseHeaders: vector.headers,
        responseBody: body,
      })

      expect(error.reason._tag).toBe(vector.expected.reason)
      if (vector.expected.problem !== undefined) {
        expect(error.reason._tag === "Provider" ? error.reason.problem : undefined).toBe(vector.expected.problem)
      }
      expect(error.isRetryable).toBe(vector.expected.retryable)
      expect(error.retryAfterMs).toBe(vector.expected.retryAfterMs)
      if (vector.expected.code !== undefined) {
        expect("code" in error.reason ? error.reason.code : undefined).toBe(vector.expected.code)
      }
    })
  })

  describe("tool schema projection", () => {
    test.each(toolSchemaVectors)("$name", (vector) => {
      const model = languageModel({
        id: "conformance-model",
        provider: "conformance",
        api: OpenAIChat.api,
        compatibility: { sanitizer: vector.sanitizer },
      })
      const projected = ToolSchemaProjection.tools(
        [new ToolDefinition({ name: "probe", description: "Probe", inputSchema: vector.input })],
        model,
      )
      const first = projected[0]
      expect(first?.type).toBe("tool")
      if (first?.type === "tool") expect(first.inputSchema).toEqual(vector.expected)
    })
  })

  describe("cost estimation", () => {
    test.each(costFixture.estimate)("$name", (vector) => {
      expect(estimateCost(vector.cost, Usage.make(vector.usage), vector.facts)).toBeCloseTo(vector.expectedUsd, 12)
    })
  })

  describe("cost facts", () => {
    test.each(costFixture.facts)("$name", (vector) => {
      const actual = Object.fromEntries(
        Object.entries(costFacts(Usage.make(vector.usage), vector.body, new Date(vector.nowEpochMs), vector.cacheTTL)).filter(
          ([, value]) => value !== undefined,
        ),
      )
      expect(actual).toEqual(vector.expected)
    })
  })
})
