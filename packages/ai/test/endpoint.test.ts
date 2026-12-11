import { describe, expect, test } from "bun:test"
import { Duration, Effect } from "effect"
import { ai } from "../src/effect.js"
import { polling } from "../src/generation.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import * as Endpoint from "../src/route/endpoint.js"
import { LanguageModel } from "../src/schema/index.js"

const request = () =>
  ai.request({
    model: LanguageModel.make({
      id: "model-1",
      provider: "test",
      api: OpenAIChat.api,
    }),
    prompt: "hello",
  })

describe("Endpoint", () => {
  test("appends a static path to the model's baseURL", () => {
    const url = Effect.runSync(
      Endpoint.render(Endpoint.path("/chat", { baseURL: "https://api.example.test/v1/" }), {
        request: request(),
        body: {},
      }),
    )

    expect(url.toString()).toBe("https://api.example.test/v1/chat")
  })

  test("endpoint query params are appended to the rendered URL", () => {
    const url = Effect.runSync(
      Endpoint.render(
        Endpoint.path("/chat?alt=sse", {
          baseURL: "https://custom.example.test/root/",
          query: { "api-version": "2026-01-01", alt: "json" },
        }),
        {
          request: request(),
          body: {},
        },
      ),
    )

    expect(url.toString()).toBe("https://custom.example.test/root/chat?alt=json&api-version=2026-01-01")
  })

  test("path may be a function of the validated body", () => {
    const url = Effect.runSync(
      Endpoint.render(
        Endpoint.path<{ readonly modelId: string }>(
          ({ body }) => `/model/${encodeURIComponent(body.modelId)}/converse-stream`,
          { baseURL: "https://bedrock-runtime.us-east-1.amazonaws.com" },
        ),
        {
          request: request(),
          body: { modelId: "us.amazon.nova-micro-v1:0" },
        },
      ),
    )

    expect(url.toString()).toBe(
      "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.amazon.nova-micro-v1%3A0/converse-stream",
    )
  })

  test("a base URL or poll duration that does not parse fails as an invalid request, not a defect", async () => {
    const errors = await Effect.runPromise(
      Effect.all(
        [
          Endpoint.render(Endpoint.path("/chat", { baseURL: "api.example.test/v1" }), { request: request(), body: {} }),
          polling({ poll: { timeout: "soon" as Duration.Input } }),
        ].map(Effect.flip),
      ),
    )

    expect(errors.map((error) => error.reason._tag)).toEqual(["InvalidRequest", "InvalidRequest"])
  })
})
