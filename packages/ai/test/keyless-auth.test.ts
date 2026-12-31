import { afterAll, beforeAll, describe, expect, test } from "bun:test"
import { ai, Message } from "../src/index.js"
import { AmazonBedrock } from "../src/providers/amazon-bedrock.js"
import { Anthropic } from "../src/providers/anthropic.js"
import { Azure } from "../src/providers/azure.js"
import { GoogleVertex } from "../src/providers/google-vertex.js"
import { OpenAICompatible } from "../src/providers/openai-compatible.js"
import { sseEvents } from "./lib/sse.js"

const seen: Array<Headers> = []
let server: ReturnType<typeof Bun.serve>

beforeAll(() => {
  server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      seen.push(request.headers)
      if (new URL(request.url).pathname.endsWith("/images/generations"))
        return Response.json({ data: [{ b64_json: "AQID" }], output_format: "png" })
      if (new URL(request.url).pathname.endsWith("/messages"))
        return new Response(
          sseEvents(
            { type: "message_start", message: { usage: { input_tokens: 1, output_tokens: 0 } } },
            { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
            { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "ok" } },
            { type: "content_block_stop", index: 0 },
            { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
            { type: "message_stop" },
          ),
          { headers: { "content-type": "text/event-stream" } },
        )
      return new Response(
        sseEvents({ choices: [{ delta: { content: "ok" } }] }, { choices: [{ delta: {}, finish_reason: "stop" }] }),
        { headers: { "content-type": "text/event-stream" } },
      )
    },
  })
})

afterAll(() => server.stop(true))

const baseURL = () => `http://127.0.0.1:${server.port}/v1`

const lastHeaders = () => {
  const headers = seen.at(-1)
  if (!headers) throw new Error("stub saw no request")
  return headers
}

describe("apiKey: false", () => {
  test("an OpenAI-compatible model without a key still fails by default", async () => {
    const model = OpenAICompatible.model("local", { baseURL: baseURL() })
    await expect(ai.generate({ model, prompt: "hi" })).rejects.toThrow("Missing auth credential: apiKey")
  })

  test("an OpenAI-compatible model sends no Authorization header", async () => {
    const model = OpenAICompatible.model("local", { apiKey: false, baseURL: baseURL() })
    const response = await ai.generate({ model, prompt: "hi" })
    expect(Message.text(response.message)).toBe("ok")
    expect(lastHeaders().get("authorization")).toBeNull()
  })

  test("custom headers are the only auth sent", async () => {
    const model = OpenAICompatible.openaiCompatible({
      apiKey: false,
      baseURL: baseURL(),
      headers: { "x-gateway-token": "t" },
    }).model("local")
    await ai.generate({ model, prompt: "hi" })
    expect(lastHeaders().get("authorization")).toBeNull()
    expect(lastHeaders().get("x-gateway-token")).toBe("t")
  })

  test("image models share the keyless auth", async () => {
    const model = OpenAICompatible.openaiCompatible({ apiKey: false, baseURL: baseURL() }).image("gpt-image-2", {
      api: "openai-images",
    })
    const response = await ai.image.generate({ model, prompt: "a lighthouse" })
    expect(response.images).toHaveLength(1)
    expect(lastHeaders().get("authorization")).toBeNull()
  })

  test("Anthropic sends no x-api-key header", async () => {
    const model = Anthropic.model("claude-local", { apiKey: false, baseURL: baseURL() })
    const response = await ai.generate({ model, prompt: "hi" })
    expect(Message.text(response.message)).toBe("ok")
    expect(lastHeaders().get("x-api-key")).toBeNull()
    expect(lastHeaders().get("authorization")).toBeNull()
  })

  test("Amazon Bedrock leaves the caller's Authorization header and does not sign", async () => {
    const previous = process.env.AWS_BEARER_TOKEN_BEDROCK
    process.env.AWS_BEARER_TOKEN_BEDROCK = "ambient"
    try {
      const model = AmazonBedrock.amazonBedrock({
        apiKey: false,
        baseURL: `http://127.0.0.1:${server.port}`,
        region: "us-west-2",
        headers: { authorization: "Bearer identity-token" },
      }).model("anthropic.claude-local")
      await ai.generate({ model, prompt: "hi" }, { retry: false }).catch(() => undefined)
      expect(lastHeaders().get("authorization")).toBe("Bearer identity-token")
      expect(lastHeaders().get("x-amz-date")).toBeNull()
    } finally {
      if (previous === undefined) delete process.env.AWS_BEARER_TOKEN_BEDROCK
      else process.env.AWS_BEARER_TOKEN_BEDROCK = previous
    }
  })

  for (const auth of ["sigv4", "bearer"] as const)
    test(`Amazon Bedrock rejects apiKey: false with auth: ${auth}`, () => {
      expect(() =>
        AmazonBedrock.amazonBedrock({ apiKey: false, auth, region: "us-west-2" }).model("anthropic.claude-local"),
      ).toThrow("Amazon Bedrock auth cannot be combined with apiKey: false")
    })
})

// Core sends a company sign-in's token as `authorization` with `apiKey: false`; these providers must keep it.
describe("apiKey: false with the caller's authorization header", () => {
  const headers = { authorization: "Bearer identity-token" }
  // Only the headers matter here, so a response the API can't decode is fine.
  const send = (model: Parameters<typeof ai.generate>[0]["model"]) =>
    ai.generate({ model, prompt: "hi" }, { retry: false }).catch(() => undefined)

  test.each(["responses", "chat-completions", "messages"])("Azure %s keeps it and sends no key", async (api) => {
    await send(Azure.azure({ apiKey: false, baseURL: baseURL(), headers }).model("gpt-local", { api }))
    expect(lastHeaders().get("authorization")).toBe("Bearer identity-token")
    expect(lastHeaders().get("api-key")).toBeNull()
    expect(lastHeaders().get("x-api-key")).toBeNull()
  })

  test("Azure still replaces it with an API key", async () => {
    await send(Azure.azure({ apiKey: "azure-key", baseURL: baseURL(), headers }).model("gpt-local"))
    expect(lastHeaders().get("authorization")).toBeNull()
    expect(lastHeaders().get("api-key")).toBe("azure-key")
  })

  test.each(["generate-content", "messages", "chat-completions"])(
    "Google Vertex %s keeps it instead of Application Default Credentials",
    async (api) => {
      await send(
        GoogleVertex.googleVertex({ apiKey: false, project: "p", baseURL: baseURL(), headers }).model("vertex-local", {
          api,
        }),
      )
      expect(lastHeaders().get("authorization")).toBe("Bearer identity-token")
      expect(lastHeaders().get("x-goog-api-key")).toBeNull()
    },
  )
})
