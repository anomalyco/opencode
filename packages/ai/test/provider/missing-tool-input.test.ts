import { expect } from "bun:test"
import { Effect, Schema } from "effect"
import { ai, Message, ToolCallPart } from "../../src/effect.js"
import { AnthropicMessages } from "../../src/protocols/anthropic-messages.js"
import { BedrockConverse } from "../../src/protocols/bedrock-converse.js"
import { CohereChat } from "../../src/protocols/cohere-chat.js"
import { MistralChat } from "../../src/protocols/mistral-chat.js"
import { OpenAIChat } from "../../src/protocols/openai-chat.js"
import { OpenAIResponses } from "../../src/protocols/openai-responses.js"
import { Auth } from "../../src/route/auth.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { languageModel } from "../lib/model.js"

for (const api of [OpenAIChat.api, OpenAIResponses.api]) {
  const model = languageModel({
    id: "gpt-4.1-mini",
    provider: "openai",
    api: api.with({ baseURL: "https://api.openai.test/v1", auth: Auth.bearer("test") }),
  })
  const chat = api.name === "chat-completions"

  it.effect(`${api.name} serializes schema-valid undefined historical tool input as an empty object`, () =>
    Effect.gen(function* () {
      const message = Schema.decodeUnknownSync(Message)({
        role: "assistant",
        content: [{ type: "tool-call", id: "call_1", name: "lookup", input: undefined }],
      })
      expect(Schema.is(Message)(message)).toBe(true)
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Look up the value."),
            message,
            Message.tool({ id: "call_1", name: "lookup", result: "Missing input", resultType: "error" }),
          ],
        }),
      )
      if (chat)
        expect(prepared.body.messages).toContainEqual({
          role: "assistant",
          content: null,
          tool_calls: [{ id: "call_1", type: "function", function: { name: "lookup", arguments: "{}" } }],
        })
      if (!chat)
        expect(prepared.body.input).toContainEqual({
          type: "function_call",
          call_id: "call_1",
          name: "lookup",
          arguments: "{}",
          status: "completed",
        })
      expect(message.content[0]).toEqual({ type: "tool-call", id: "call_1", name: "lookup", input: undefined })
    }),
  )

  it.effect(`${api.name} preserves defined historical tool inputs`, () =>
    Effect.gen(function* () {
      for (const [input, encoded] of [
        [null, "null"],
        [[], "[]"],
        [42, "42"],
        ["invalid", '"invalid"'],
        [{ value: "original" }, '{"value":"original"}'],
      ] as const) {
        const prepared = yield* compileRequest(
          ai.request({
            model,
            messages: [
              Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input })]),
              Message.tool({ id: "call_1", name: "lookup", result: "Invalid input", resultType: "error" }),
            ],
          }),
        )
        if (chat) expect(prepared.body.messages[0].tool_calls[0].function.arguments).toBe(encoded)
        if (!chat) expect(prepared.body.input[0].arguments).toBe(encoded)
      }
    }),
  )
}

for (const [name, api] of [
  ["mistral-chat", MistralChat.api],
  ["cohere-chat", CohereChat.api],
] as const) {
  it.effect(`${name} serializes schema-valid undefined historical tool input as an empty object`, () =>
    Effect.gen(function* () {
      const model = languageModel({
        id: "fixture-model",
        provider: name,
        api: api.with({ baseURL: "https://api.example.test/v1", auth: Auth.bearer("test") }),
      })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Look up the value."),
            Schema.decodeUnknownSync(Message)({
              role: "assistant",
              content: [{ type: "tool-call", id: "call12345", name: "lookup", input: undefined }],
            }),
            Message.tool({ id: "call12345", name: "lookup", result: "Missing input", resultType: "error" }),
          ],
        }),
      )
      const assistant = prepared.body.messages.find((message: { role: string }) => message.role === "assistant")
      expect(assistant.tool_calls[0].function.arguments).toBe("{}")
    }),
  )
}

for (const [name, api, id] of [
  ["anthropic-messages", AnthropicMessages.api, "claude-sonnet-4-5"],
  ["bedrock-converse", BedrockConverse.api, "anthropic.claude-sonnet-4-5"],
] as const) {
  const model = languageModel({
    id,
    provider: name,
    api: api.with({ baseURL: "https://api.example.test/v1", auth: Auth.bearer("test") }),
  })
  const toolUse = (body: { messages: Array<{ role: string; content: Array<Record<string, unknown>> }> }) => {
    const wire = JSON.parse(JSON.stringify(body)) as typeof body
    const block = wire.messages.find((message) => message.role === "assistant")?.content[0]
    return (block?.toolUse ?? block) as Record<string, unknown>
  }

  it.effect(`${name} serializes schema-valid undefined historical tool input as an empty object`, () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Look up the value."),
            Schema.decodeUnknownSync(Message)({
              role: "assistant",
              content: [{ type: "tool-call", id: "call12345", name: "lookup", input: undefined }],
            }),
            Message.tool({ id: "call12345", name: "lookup", result: "Missing input", resultType: "error" }),
          ],
        }),
      )
      expect(toolUse(prepared.body).input).toEqual({})
    }),
  )

  it.effect(`${name} preserves defined historical tool inputs`, () =>
    Effect.gen(function* () {
      for (const input of [null, [], 42, "invalid", { value: "original" }]) {
        const prepared = yield* compileRequest(
          ai.request({
            model,
            messages: [
              Message.user("Look up the value."),
              Message.assistant([ToolCallPart.make({ id: "call12345", name: "lookup", input })]),
              Message.tool({ id: "call12345", name: "lookup", result: "Invalid input", resultType: "error" }),
            ],
          }),
        )
        expect(toolUse(prepared.body).input).toEqual(input)
      }
    }),
  )
}

it.effect("anthropic-messages serializes undefined server_tool_use input as an empty object", () =>
  Effect.gen(function* () {
    const model = languageModel({
      id: "claude-sonnet-4-5",
      provider: "anthropic-messages",
      api: AnthropicMessages.api.with({ baseURL: "https://api.example.test/v1", auth: Auth.bearer("test") }),
    })
    const prepared = yield* compileRequest(
      ai.request({
        model,
        messages: [
          Message.user("Search for it."),
          Schema.decodeUnknownSync(Message)({
            role: "assistant",
            content: [
              {
                type: "tool-call",
                id: "srvtoolu_1",
                name: "web_search",
                input: undefined,
                providerExecuted: true,
              },
            ],
          }),
          Message.user("Thanks."),
        ],
      }),
    )
    const wire = JSON.parse(JSON.stringify(prepared.body)) as {
      messages: Array<{ role: string; content: Array<Record<string, unknown>> }>
    }
    expect(wire.messages.find((message) => message.role === "assistant")?.content[0]).toEqual({
      type: "server_tool_use",
      id: "srvtoolu_1",
      name: "web_search",
      input: {},
    })
  }),
)