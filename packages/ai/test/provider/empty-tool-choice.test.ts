import { expect } from "bun:test"
import { Effect } from "effect"
import { ai, Message, ToolCallPart } from "../../src/effect.js"
import { OpenAIChat } from "../../src/protocols/openai-chat.js"
import { OpenAIResponses } from "../../src/protocols/openai-responses.js"
import { Auth } from "../../src/route/auth.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"

const tool = { name: "lookup", description: "Look up a value", inputSchema: { type: "object", properties: {} } }

for (const route of [OpenAIChat.route, OpenAIResponses.route]) {
  const model = route
    .with({ endpoint: { baseURL: "https://api.openai.test/v1" }, auth: Auth.bearer("test") })
    .model({ id: "gpt-4.1-mini" })

  for (const choice of [
    { type: "auto" },
    { type: "none" },
    { type: "required" },
    { type: "tool", name: "lookup" },
  ] as const) {
    it.effect(
      `${route.id} ${choice.type === "tool" ? "rejects" : "omits"} ${choice.type} tool choice without active tools`,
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

    it.effect(`${route.id} preserves ${choice.type} tool choice with active tools`, () =>
      Effect.gen(function* () {
        const prepared = yield* compileRequest(
          ai.request({ model, prompt: "Look up the value.", tools: [tool], toolChoice: choice }),
        )
        expect(prepared.body.tool_choice).toEqual(
          choice.type !== "tool"
            ? choice.type
            : route.id === "openai-chat"
              ? { type: "function", function: { name: "lookup" } }
              : { type: "function", name: "lookup" },
        )
      }),
    )
  }
}

it.effect("OpenAI Responses omits allowed tool choice without tool definitions", () =>
  Effect.gen(function* () {
    const model = OpenAIResponses.route
      .with({ endpoint: { baseURL: "https://api.openai.test/v1" }, auth: Auth.bearer("test") })
      .model({ id: "gpt-4.1-mini" })
    for (const tools of [[], [tool]]) {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Look up the value.",
          tools,
          toolChoice: "required",
          providerOptions: { allowedTools: { mode: "required", toolNames: ["lookup"] } },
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
