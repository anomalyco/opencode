import { expect } from "bun:test"
import { Effect } from "effect"
import { ai, Message, ToolCallPart } from "../../src/effect.js"
import { OpenAIChat } from "../../src/protocols/openai-chat.js"
import { OpenAICompatibleChat } from "../../src/protocols/openai-compatible-chat.js"
import { OpenAIResponses } from "../../src/protocols/openai-responses.js"
import { Auth } from "../../src/route/auth.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { languageModel } from "../lib/model.js"

const tool = { name: "lookup", description: "Look up a value", inputSchema: { type: "object", properties: {} } }

for (const api of [OpenAIChat.api, OpenAIResponses.api]) {
  const model = languageModel({
    id: "gpt-4.1-mini",
    provider: "openai",
    api: api.with({ baseURL: "https://api.openai.test/v1", auth: Auth.bearer("test") }),
  })

  for (const choice of [
    { type: "auto" },
    { type: "none" },
    { type: "required" },
    { type: "tool", name: "lookup" },
  ] as const) {
    it.effect(
      `${api.name} ${choice.type === "tool" ? "rejects" : "omits"} ${choice.type} tool choice without active tools`,
      () =>
        Effect.gen(function* () {
          for (const messages of [
            [Message.user("Say OK.")],
            [
              Message.user("Look up the value."),
              Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })]),
              Message.tool({ id: "call_1", name: "lookup", result: "OK", resultType: "text" }),
            ],
          ]) {
            const compiled = compileRequest(
              ai.request({ model, messages, tools: [], toolChoice: choice, cache: "none" }),
            )
            if (choice.type === "tool") {
              // A forced name must be one of the request's tools.
              const error = yield* compiled.pipe(Effect.flip)
              expect(error.reason).toMatchObject({
                _tag: "InvalidRequest",
                message: 'Tool choice names "lookup", which is not one of the request\'s tools',
              })
              continue
            }
            expect((yield* compiled).body.tool_choice).toBeUndefined()
          }
        }),
    )

    it.effect(`${api.name} preserves ${choice.type} tool choice with active tools`, () =>
      Effect.gen(function* () {
        const prepared = yield* compileRequest(
          ai.request({ model, prompt: "Look up the value.", tools: [tool], toolChoice: choice }),
        )
        expect(prepared.body.tool_choice).toEqual(
          choice.type !== "tool"
            ? choice.type
            : api.name === "chat-completions"
              ? { type: "function", function: { name: "lookup" } }
              : { type: "function", name: "lookup" },
        )
      }),
    )
  }
}

it.effect("OpenAI-compatible Chat sends auto tool choice only when tools are active and none is set", () =>
  Effect.gen(function* () {
    const model = languageModel({
      id: "test-model",
      provider: "custom",
      api: OpenAICompatibleChat.api.with({ baseURL: "https://gateway.test/v1", auth: Auth.bearer("test") }),
    })
    const history = [
      Message.user("Look up the value."),
      Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })]),
      Message.tool({ id: "call_1", name: "lookup", result: "OK", resultType: "text" }),
    ]
    const compiled = (request: Parameters<typeof ai.request>[0]) =>
      compileRequest(ai.request(request)).pipe(Effect.map((prepared) => prepared.body.tool_choice))

    expect(yield* compiled({ model, prompt: "Look up the value.", tools: [tool] })).toBe("auto")
    expect(yield* compiled({ model, prompt: "Look up the value.", tools: [tool], toolChoice: { type: "none" } })).toBe(
      "none",
    )
    expect(yield* compiled({ model, prompt: "Say OK.", tools: [] })).toBeUndefined()
    expect(yield* compiled({ model, messages: history, tools: [], cache: "none" })).toBeUndefined()
  }),
)

it.effect("OpenAI Responses omits allowed tool choice without tool definitions", () =>
  Effect.gen(function* () {
    const model = languageModel({
      id: "gpt-4.1-mini",
      provider: "openai",
      api: OpenAIResponses.api.with({ baseURL: "https://api.openai.test/v1", auth: Auth.bearer("test") }),
    })
    for (const tools of [[], [tool]]) {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Look up the value.",
          tools,
          toolChoice: "required",
          native: { allowedTools: { mode: "required", toolNames: ["lookup"] } },
        }),
      )
      expect(prepared.body.tool_choice).toEqual(
        tools.length === 0
          ? undefined
          : { type: "allowed_tools", mode: "required", tools: [{ type: "function", name: "lookup" }] },
      )
    }
  }),
)
