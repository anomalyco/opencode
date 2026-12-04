import { describe, expect, test } from "bun:test"
import { ChatCompletions } from "@opencode/ai/apis"
import { Api, ai, Provider, StreamEvent } from "@opencode/ai"
import { sseEvents } from "./lib/sse.js"

describe("custom providers from the Promise entry", () => {
  test("serve a built-in API on the caller's host", async () => {
    const host = Provider.make({
      id: "my-host",
      baseURL: "https://llm.test/v1",
      auth: Provider.apiKey("MY_HOST_API_KEY"),
      apis: { language: ChatCompletions },
    })
    const seen: Array<string> = []
    const text = await ai.text(
      { model: host({ apiKey: "secret" }).model("my-model"), prompt: "Hello" },
      {
        middleware: async (request) => {
          seen.push(`${request.url} ${request.headers.get("authorization")}`)
          return new Response(
            sseEvents({ choices: [{ delta: { content: "Hi" } }] }, { choices: [{ delta: {}, finish_reason: "stop" }] }),
            { headers: { "content-type": "text/event-stream" } },
          )
        },
      },
    )
    expect(text).toBe("Hi")
    expect(seen).toEqual(["https://llm.test/v1/chat/completions Bearer secret"])
  })

  test("serve an Api.make generator, sending its fetch through the caller's middleware", async () => {
    const echo = Provider.make({
      id: "echo",
      apis: {
        language: Api.make({
          name: "echo",
          kind: "language",
          async *stream(request, model, options) {
            const response = await options.fetch("https://echo.test/answer", {
              method: "POST",
              body: JSON.stringify({ model: model.id, messages: request.messages.length }),
            })
            yield StreamEvent.textDelta({ id: "text-0", text: await response.text() })
            yield StreamEvent.finish({ reason: "stop" })
          },
        }),
      },
    })
    const seen: Array<string> = []
    const text = await ai.text(
      { model: echo().model("m1"), prompt: "hi" },
      {
        middleware: async (request) => {
          seen.push(`${request.method} ${request.url} ${await request.text()}`)
          return new Response("answer")
        },
      },
    )
    expect(text).toBe("answer")
    expect(seen).toEqual(['POST https://echo.test/answer {"model":"m1","messages":1}'])
  })

  test("send an Api.make generator's fetch to the provider's base URL with its auth and headers", async () => {
    const relay = Provider.make({
      id: "relay",
      baseURL: "https://relay.test/v1",
      auth: Provider.apiKey("RELAY_API_KEY"),
      apis: {
        language: Api.make({
          name: "relay",
          kind: "language",
          async *stream(_request, _model, options) {
            const response = await options.fetch(`${options.baseURL}/answer`, { method: "POST", body: "hi" })
            await options.fetch("https://media.test/image.png")
            yield StreamEvent.textDelta({ id: "text-0", text: await response.text() })
            yield StreamEvent.finish({ reason: "stop" })
          },
        }),
      },
    })
    const seen: Array<ReadonlyArray<string | null>> = []
    const text = await ai.text(
      { model: relay({ apiKey: "secret", headers: { "x-custom": "1" } }).model("m"), prompt: "hi" },
      {
        middleware: async (request) => {
          seen.push([request.url, request.headers.get("authorization"), request.headers.get("x-custom")])
          return new Response("answer")
        },
      },
    )
    expect(text).toBe("answer")
    expect(seen).toEqual([
      ["https://relay.test/v1/answer", "Bearer secret", "1"],
      ["https://media.test/image.png", null, null],
    ])
  })

  test("fail an Api.make call with what its generator throws, as an AIError", async () => {
    const failing = Provider.make({
      id: "failing",
      apis: {
        language: Api.make({
          name: "failing",
          kind: "language",
          // oxlint-disable-next-line require-yield
          async *stream() {
            throw new Error("boom")
          },
        }),
      },
    })
    await expect(ai.text({ model: failing().model("m"), prompt: "hi" })).rejects.toMatchObject({
      reason: { _tag: "UnknownProvider", message: "boom" },
    })
  })
})
