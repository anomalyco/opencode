import { internal } from "../../src/api-internal.js"
import { expect } from "bun:test"
import { Effect } from "effect"
import { ai } from "../../src/effect.js"
import { AnthropicMessages } from "../../src/protocols/anthropic-messages.js"
import { compileRequest, prepareTransport } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { languageModel } from "../lib/model.js"

const api = AnthropicMessages.api.with({ baseURL: "https://api.anthropic.com/v1", metadataKey: "anthropic" })

for (const [id, enabled] of [
  ["claude-fable-5-1", true],
  ["claude-mythos-5-1", true],
  ["claude-fable-5.1", true],
  ["anthropic/claude-fable-5.1", true],
  ["claude-fable-5-1@default", true],
  ["claude-fable-5-1@20260901", true],
  ["claude-opus-5-6", true],
  ["claude-sonnet-5-6", true],
  ["claude-opus-5-6@default", true],
  ["anthropic/claude-opus-5.6", true],
  ["claude-sonnet-6", true],
  ["claude-opus-5-20260901", false],
  ["claude-opus-4-8", false],
  ["anthropic/claude-opus-4.8", false],
  ["claude-fable-5@default", false],
  ["kimi-k2.5", false],
] as const) {
  it.effect(`thinking-binding defaults for ${id}`, () =>
    Effect.gen(function* () {
      const request = ai.request({
        model: languageModel({ id, provider: "anthropic", api }),
        prompt: "Hello",
        http: { headers: { "anthropic-beta": "existing-beta" } },
      })
      const compiled = yield* compileRequest(request)
      const prepared = yield* prepareTransport(internal(compiled.model.api), compiled.body, request)
      expect(compiled.body.thinking).toEqual(
        enabled ? { type: "adaptive", block_binding: { prefix_mismatch_behavior: "drop_block" } } : undefined,
      )
      expect(prepared.request.headers["anthropic-beta"]).toBe(
        enabled
          ? "existing-beta,interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01"
          : "existing-beta,interleaved-thinking-2025-05-14",
      )
    }),
  )
}

it.effect("preserves explicit thinking settings and combines required beta headers", () =>
  Effect.gen(function* () {
    for (const thinking of [
      { type: "disabled" },
      { type: "between_tools" },
      { type: "adaptive", block_binding: { prefix_mismatch_behavior: "error" } },
    ] as const) {
      const request = ai.request({
        model: languageModel({ id: "claude-fable-5-1", provider: "anthropic", api }),
        prompt: "Hello",
        native: { thinking, contextManagement: { edits: [{ type: "compact_20260112" }] } },
      })
      const compiled = yield* compileRequest(request)
      const prepared = yield* prepareTransport(internal(compiled.model.api), compiled.body, request)
      expect(compiled.body.thinking).toEqual(thinking)
      expect(prepared.request.headers["anthropic-beta"]).toBe(
        thinking.type === "disabled" || thinking.type === "between_tools"
          ? "interleaved-thinking-2025-05-14,compact-2026-01-12"
          : "interleaved-thinking-2025-05-14,compact-2026-01-12,thinking-binding-controls-2026-08-01",
      )
    }
  }),
)

it.effect("adds thinking-display beta headers for titles and updates", () =>
  Effect.gen(function* () {
    for (const [id, display, expected] of [
      [
        "claude-opus-5-6",
        "titles",
        "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01,thinking-display-titles-2026-12-01",
      ],
      [
        "claude-opus-5-6",
        "updates",
        "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01,thinking-display-updates-2026-08-18",
      ],
      ["claude-opus-5-6", "summarized", "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01"],
      ["claude-opus-5-6", "omitted", "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01"],
      ["claude-opus-4-8", "titles", "interleaved-thinking-2025-05-14,thinking-display-titles-2026-12-01"],
      ["claude-opus-4-8", "updates", "interleaved-thinking-2025-05-14,thinking-display-updates-2026-08-18"],
      ["claude-opus-4-8", "summarized", "interleaved-thinking-2025-05-14"],
    ] as const) {
      const request = ai.request({
        model: languageModel({ id, provider: "anthropic", api }),
        prompt: "Hello",
        native: { thinking: { type: "adaptive", display } },
      })
      const compiled = yield* compileRequest(request)
      const prepared = yield* prepareTransport(internal(compiled.model.api), compiled.body, request)
      expect(prepared.request.headers["anthropic-beta"]).toBe(expected)
    }
  }),
)
