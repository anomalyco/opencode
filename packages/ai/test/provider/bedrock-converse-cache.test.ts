import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, CacheHint, Media, Message, ToolCallPart } from "../../src/effect.js"
import { AmazonBedrock } from "../../src/providers/amazon-bedrock.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { languageModel } from "../lib/model.js"

const bedrock = AmazonBedrock.amazonBedrock({ apiKey: "fixture" })

describe("Bedrock Converse cache policy", () => {
  it.effect("declares explicit caching only for the Claude releases it caches", () =>
    Effect.sync(() => {
      const explicit = (id: string) => {
        const cache = bedrock.model(id).capabilities?.cache
        return cache === false ? undefined : cache?.explicit
      }
      expect(explicit("meta.llama3-3-70b-instruct-v1:0")).toBeUndefined()
      expect(explicit("amazon.nova-lite-v1:0")).toBeUndefined()
      expect(explicit("anthropic.claude-3-haiku-20240307-v1:0")).toBeUndefined()
      expect(explicit("us.anthropic.claude-sonnet-4-5-20250929-v1:0")).toBe(true)
    }),
  )

  for (const id of [
    "deepseek.r1-v1:0",
    "meta.llama3-3-70b-instruct-v1:0",
    "mistral.mistral-large-2402-v1:0",
    "qwen.qwen3-coder-480b-a35b-v1:0",
    "openai.gpt-oss-120b-1:0",
    "cohere.command-r-v1:0",
    "anthropic.claude-instant-v1",
    "anthropic.claude-v1",
    "anthropic.claude-v2",
    "anthropic.claude-v2:1",
    "anthropic.claude-3-haiku-20240307-v1:0",
    "anthropic.claude-3-sonnet-20240229-v1:0",
    "anthropic.claude-3-opus-20240229-v1:0",
    "anthropic.claude-3-5-sonnet-20240620-v1:0",
    "amazon.nova-lite-v1:0",
    "global.amazon.nova-2-lite-v1:0",
    "custom-model",
    "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123",
  ]) {
    for (const policy of [undefined, "auto", "none", { tools: true, system: true, messages: { tail: 3 } }] as const) {
      it.effect(`omits checkpoints for ${id} (${JSON.stringify(policy)})`, () =>
        Effect.gen(function* () {
          // Exercise both automatic placement and manual hints at every lowering site.
          const cache = policy === "none" ? new CacheHint({ type: "ephemeral", ttl: "1h" }) : undefined
          const prepared = yield* compileRequest(
            ai.request({
              model: bedrock.model(id),
              cache: policy,
              system: [{ type: "text", text: "System prefix", cache }],
              tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object" }, cache }],
              messages: [
                Message.user([{ type: "text", text: "Question", cache }]),
                Message.system([{ type: "text", text: "Update", cache }]),
                Message.assistant([
                  { type: "text", text: "Answer", cache },
                  { type: "reasoning", text: "Unsigned reasoning", cache },
                  ToolCallPart.make({ id: "call_1", name: "lookup", input: {} }),
                ]),
                Message.tool({ id: "call_1", name: "lookup", result: "Result", cache }),
              ],
            }),
          )

          expect(JSON.stringify(prepared.body)).not.toContain("cachePoint")
          expect(prepared.body).toMatchObject({
            modelId: id,
            system: [{ text: "System prefix" }],
            toolConfig: { tools: [{ toolSpec: { name: "lookup" } }] },
            messages: [
              { role: "user", content: [{ text: "Question" }, { text: "<system-update>\nUpdate\n</system-update>" }] },
              {
                role: "assistant",
                content: [{ text: "Answer" }, { toolUse: { name: "lookup" } }],
              },
              { role: "user", content: [{ toolResult: { content: [{ text: "Result" }] } }] },
            ],
          })
        }),
      )
    }
  }

  for (const [id, ttl] of [
    ["anthropic.claude-3-5-sonnet-20241022-v2:0", undefined],
    ["us.anthropic.claude-3-5-haiku-20241022-v1:0", undefined],
    ["eu.anthropic.claude-3-7-sonnet-20250219-v1:0", undefined],
    ["apac.anthropic.claude-sonnet-4-20250514-v1:0", undefined],
    ["anthropic.claude-opus-4-20250514-v1:0", undefined],
    ["anthropic.claude-opus-4-1-20250805-v1:0", undefined],
    ["anthropic.claude-sonnet-4-5-20250929-v1:0", "1h"],
    ["global.anthropic.claude-sonnet-99", "1h"],
    ["anthropic.claude-new-family-99", "1h"],
    ["arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-sonnet-4-6", "1h"],
    ["arn:aws:bedrock:us-east-1:123456789012:inference-profile/us.anthropic.claude-sonnet-4-6", "1h"],
  ] as const) {
    for (const ttlRequest of [undefined, "1h"] as const) {
      it.effect(`preserves Claude checkpoints for ${id} (TTL: ${ttlRequest ?? "default"})`, () =>
        Effect.gen(function* () {
          const prepared = yield* compileRequest(
            ai.request({
              model: bedrock.model(id),
              system: [
                { type: "text", text: "Agent" },
                { type: "text", text: "Project" },
              ],
              tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object" } }],
              prompt: "Question",
              cache:
                ttlRequest === undefined
                  ? undefined
                  : { tools: true, system: true, messages: { tail: 1 }, ttl: ttlRequest },
            }),
          )
          const marker = {
            cachePoint: ttlRequest === undefined || ttl === undefined ? { type: "default" } : { type: "default", ttl },
          }

          expect(prepared.body).toMatchObject({
            modelId: id,
            toolConfig: { tools: [{ toolSpec: { name: "lookup" } }, marker] },
            system: [{ text: "Agent" }, marker, { text: "Project" }, marker],
            messages: [{ role: "user", content: [{ text: "Question" }, marker] }],
          })
          if (ttlRequest === undefined || ttl === undefined)
            expect(JSON.stringify(prepared.body)).not.toContain('"ttl"')
        }),
      )
    }
  }

  const arn = "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123"

  for (const ttlRequest of [undefined, "1h"] as const) {
    it.effect(
      `emits checkpoints for an opaque ARN declaring Anthropic's cache markers (TTL: ${ttlRequest ?? "default"})`,
      () =>
        Effect.gen(function* () {
          const prepared = yield* compileRequest(
            ai.request({
              model: languageModel({
                ...bedrock.model(arn),
                capabilities: { cache: { explicit: { targets: ["tools", "system", "messages"] } } },
              }),
              system: [
                { type: "text", text: "Agent" },
                { type: "text", text: "Project" },
              ],
              tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object" } }],
              prompt: "Question",
              cache:
                ttlRequest === undefined
                  ? undefined
                  : { tools: true, system: true, messages: { tail: 1 }, ttl: ttlRequest },
            }),
          )
          const marker = { cachePoint: ttlRequest === undefined ? { type: "default" } : { type: "default", ttl: "1h" } }

          expect(prepared.body).toMatchObject({
            modelId: arn,
            toolConfig: { tools: [{ toolSpec: { name: "lookup" } }, marker] },
            system: [{ text: "Agent" }, marker, { text: "Project" }, marker],
            messages: [{ role: "user", content: [{ text: "Question" }, marker] }],
          })
          if (ttlRequest === undefined) expect(JSON.stringify(prepared.body)).not.toContain('"ttl"')
        }),
    )
  }

  for (const id of [arn, "amazon.nova-lite-v1:0"]) {
    it.effect(`ignores Qwen's cache markers for ${id}`, () =>
      Effect.gen(function* () {
        const prepared = yield* compileRequest(
          ai.request({
            model: languageModel({
              ...bedrock.model(id),
              capabilities: { cache: { explicit: { targets: ["system", "messages"] } } },
            }),
            system: "System prefix",
            prompt: "Question",
          }),
        )

        expect(JSON.stringify(prepared.body)).not.toContain("cachePoint")
      }),
    )
  }

  it.effect("emits a cachePoint after media and tool-call parts", () =>
    Effect.gen(function* () {
      const model = bedrock.model("anthropic.claude-sonnet-4-5-20250929-v1:0")
      const mediaOnly = yield* compileRequest(
        ai.request({
          model,
          messages: [Message.user([{ type: "media", media: Media.base64("AAECAw==", "image/png") }])],
        }),
      )
      expect(mediaOnly.body).toMatchObject({
        messages: [{ role: "user", content: [{ image: { format: "png" } }, { cachePoint: { type: "default" } }] }],
      })

      const assistantTool = yield* compileRequest(
        ai.request({
          model,
          cache: { tools: false, system: false, messages: "latest-assistant" },
          tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object" } }],
          messages: [
            Message.user("Question"),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })]),
            Message.tool({ id: "call_1", name: "lookup", result: "Result" }),
          ],
        }),
      )
      expect(assistantTool.body).toMatchObject({
        messages: [
          { role: "user" },
          { role: "assistant", content: [{ toolUse: { name: "lookup" } }, { cachePoint: { type: "default" } }] },
          { role: "user" },
        ],
      })
    }),
  )
})
