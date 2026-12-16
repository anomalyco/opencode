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

for (const [name, api, block] of [
  ["anthropic-messages", AnthropicMessages.api, "tool_use"],
  ["anthropic-messages", AnthropicMessages.api, "server_tool_use"],
  ["bedrock-converse", BedrockConverse.api, "toolUse"],
] as const) {
  it.effect(`${name} serializes undefined ${block} input as an empty object`, () =>
    Effect.gen(function* () {
      const model = languageModel({
        id: "fixture-model",
        provider: name,
        api: api.with({ baseURL: "https://api.example.test/v1", auth: Auth.bearer("test") }),
      })
      const server = block === "server_tool_use"
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Look up the value."),
            Schema.decodeUnknownSync(Message)({
              role: "assistant",
              content: [
                {
                  type: "tool-call",
                  id: "call12345",
                  name: server ? "web_search" : "lookup",
                  input: undefined,
                  providerExecuted: server,
                },
              ],
            }),
            ...(server
              ? []
              : [Message.tool({ id: "call12345", name: "lookup", result: "Missing input", resultType: "error" })]),
          ],
        }),
      )
      const body = JSON.parse(JSON.stringify(prepared.body))
      const assistant = body.messages.find((message: { role: string }) => message.role === "assistant")
      if (name === "anthropic-messages") expect(assistant.content[0]).toMatchObject({ type: block, input: {} })
      if (name === "bedrock-converse") expect(assistant.content[0].toolUse.input).toEqual({})
    }),
  )
}
