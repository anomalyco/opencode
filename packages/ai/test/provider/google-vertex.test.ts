import { describe, expect, test } from "bun:test"
import { Effect } from "effect"
import { HttpClientRequest } from "effect/http"
import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { ai, Message, ToolCallPart } from "../../src/effect.js"
import { GoogleVertex } from "../../src/providers/google-vertex.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, fixedResponse } from "../lib/http.js"
import { deltaChunk, finishChunk } from "../lib/openai-chunks.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"
import { languageModel } from "../lib/model.js"

describe("Google Vertex providers", () => {
  test("loads CLOUDSDK_CONFIG credentials and preserves quota-project overrides", async () => {
    const directory = await mkdtemp(join(tmpdir(), "vertex-adc-"))
    try {
      await Bun.write(
        join(directory, "application_default_credentials.json"),
        JSON.stringify({
          type: "authorized_user",
          client_id: "fixture-client",
          client_secret: "fixture-secret",
          refresh_token: "fixture-refresh-token",
          quota_project_id: "file-quota",
        }),
      )
      // Isolate Google's environment and credential caches; no token refresh or model call.
      const child = Bun.spawn(
        [
          process.execPath,
          "-e",
          `import { GoogleADC } from ${JSON.stringify(join(import.meta.dir, "../../src/protocols/utils/google-adc.ts"))};
           const client = await GoogleADC.loadClient("fixture-project");
           console.log(JSON.stringify({
             custom: client.credentials.refresh_token === "fixture-refresh-token",
             quota: client.quotaProjectId,
           }));`,
        ],
        {
          env: {
            ...process.env,
            HOME: directory,
            APPDATA: directory,
            CLOUDSDK_CONFIG: directory,
            GOOGLE_APPLICATION_CREDENTIALS: undefined,
            google_application_credentials: undefined,
            GOOGLE_CLOUD_QUOTA_PROJECT: "environment-quota",
            METADATA_SERVER_DETECTION: "none",
          },
          stdout: "pipe",
          stderr: "pipe",
        },
      )
      const result = JSON.parse(await new Response(child.stdout).text())
      expect({ exitCode: await child.exited, stderr: await new Response(child.stderr).text() }).toEqual({
        exitCode: 0,
        stderr: "",
      })
      expect(result).toEqual({ custom: true, quota: "environment-quota" })
    } finally {
      await rm(directory, { recursive: true, force: true })
    }
  })

  test("retries a failed ADC load and reports why it failed", async () => {
    const directory = await mkdtemp(join(tmpdir(), "vertex-adc-"))
    try {
      // Isolate Google's environment; both loads fail before any token refresh or model call.
      const child = Bun.spawn(
        [
          process.execPath,
          "-e",
          `import { ai } from ${JSON.stringify(join(import.meta.dir, "../../src/index.ts"))};
           import { GoogleVertex } from ${JSON.stringify(join(import.meta.dir, "../../src/providers/google-vertex.ts"))};
           const model = GoogleVertex.googleVertex({ project: "fixture-project", location: "global" }).model("gemini-3.5-flash");
           const attempt = () => ai.generate({ model, prompt: "Hello" }).catch((error) => error.reason);
           const first = await attempt();
           await Bun.write(${JSON.stringify(join(directory, "application_default_credentials.json"))}, JSON.stringify({ type: "fixture" }));
           const second = await attempt();
           console.log(JSON.stringify([first, second].map((reason) => ({ tag: reason._tag, message: reason.message, cause: reason.cause instanceof Error }))));`,
        ],
        {
          env: {
            ...process.env,
            HOME: directory,
            APPDATA: directory,
            CLOUDSDK_CONFIG: directory,
            GOOGLE_APPLICATION_CREDENTIALS: undefined,
            google_application_credentials: undefined,
            METADATA_SERVER_DETECTION: "none",
          },
          stdout: "pipe",
          stderr: "pipe",
        },
      )
      const stdout = await new Response(child.stdout).text()
      expect({ exitCode: await child.exited, stderr: await new Response(child.stderr).text() }).toEqual({
        exitCode: 0,
        stderr: "",
      })
      const [first, second] = JSON.parse(stdout)
      expect(first).toEqual({
        tag: "Authentication",
        message: expect.stringContaining(
          "Google Application Default Credentials: Could not load the default credentials",
        ),
        cause: true,
      })
      expect(second).toEqual({
        tag: "Authentication",
        message: expect.stringContaining("Google Application Default Credentials: "),
        cause: true,
      })
      expect(second.message).not.toBe(first.message)
    } finally {
      await rm(directory, { recursive: true, force: true })
    }
  })

  test("reports an unreachable ADC token endpoint as a retryable network error", async () => {
    const directory = await mkdtemp(join(tmpdir(), "vertex-adc-"))
    try {
      await Bun.write(
        join(directory, "application_default_credentials.json"),
        JSON.stringify({
          type: "authorized_user",
          client_id: "fixture-client",
          client_secret: "fixture-secret",
          refresh_token: "fixture-refresh-token",
        }),
      )
      // A proxy on a closed port makes the token refresh fail to connect, as a network outage would.
      const child = Bun.spawn(
        [
          process.execPath,
          "-e",
          `import { ai } from ${JSON.stringify(join(import.meta.dir, "../../src/index.ts"))};
           import { GoogleVertex } from ${JSON.stringify(join(import.meta.dir, "../../src/providers/google-vertex.ts"))};
           const model = GoogleVertex.googleVertex({ project: "fixture-project", location: "global" }).model("gemini-3.5-flash");
           const reason = await ai.generate({ model, prompt: "Hello" }).catch((error) => error.reason);
           console.log(JSON.stringify({ tag: reason._tag, retryable: reason.isRetryable }));`,
        ],
        {
          env: {
            ...process.env,
            HOME: directory,
            APPDATA: directory,
            CLOUDSDK_CONFIG: directory,
            GOOGLE_APPLICATION_CREDENTIALS: undefined,
            google_application_credentials: undefined,
            METADATA_SERVER_DETECTION: "none",
            HTTPS_PROXY: "http://127.0.0.1:9",
            https_proxy: "http://127.0.0.1:9",
            NO_PROXY: undefined,
            no_proxy: undefined,
          },
          stdout: "pipe",
          stderr: "pipe",
        },
      )
      const stdout = await new Response(child.stdout).text()
      expect({ exitCode: await child.exited, stderr: await new Response(child.stderr).text() }).toEqual({
        exitCode: 0,
        stderr: "",
      })
      expect(JSON.parse(stdout)).toEqual({ tag: "Network", retryable: true })
    } finally {
      await rm(directory, { recursive: true, force: true })
    }
  })

  test("classifies ETIMEOUT and wrappers with own code: undefined as retryable network errors", async () => {
    const { networkError } = await import("../../src/route/executor-service.js")
    const dns = networkError(
      Object.assign(new Error("queryA ETIMEOUT oauth2.googleapis.com"), { code: "ETIMEOUT" }),
      "request",
    )
    expect(dns?.reason._tag).toBe("Network")
    expect(dns?.reason.isRetryable).toBe(true)

    const wrapped = networkError(
      Object.assign(new Error("request failed"), {
        code: undefined,
        cause: Object.assign(new Error("connect ECONNRESET"), { code: "ECONNRESET" }),
      }),
      "request",
    )
    expect(wrapped?.reason._tag).toBe("Network")
    expect(wrapped?.reason.isRetryable).toBe(true)
  })

  it.effect("sends Gemini requests to the global Vertex endpoint", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: GoogleVertex.googleVertex({
            accessToken: "vertex-token",
            location: "global",
            project: "vertex-project",
          }).model("gemini-3.5-flash", { api: "generate-content" }),
          prompt: "Say hello.",
        }),
      ).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(request.url).toBe(
                "https://aiplatform.googleapis.com/v1beta1/projects/vertex-project/locations/global/publishers/google/models/gemini-3.5-flash:streamGenerateContent?alt=sse",
              )
              expect(request.headers.get("authorization")).toBe("Bearer vertex-token")
              expect(yield* Effect.promise(() => request.json())).toMatchObject({
                contents: [{ role: "user", parts: [{ text: "Say hello." }] }],
              })
              return input.respond(
                sseEvents({
                  candidates: [
                    {
                      content: { role: "model", parts: [{ text: "Hello." }] },
                      finishReason: "STOP",
                    },
                  ],
                }),
                { headers: { "content-type": "text/event-stream" } },
              )
            }),
          ),
        ),
      )

      expect(response.text).toBe("Hello.")
    }),
  )

  it.effect("adds billing labels to Vertex Gemini requests", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: GoogleVertex.googleVertex({
            accessToken: "vertex-token",
            project: "vertex-project",
            labels: { component: "opencode", environment: "test" },
          }).model("gemini-3.5-flash"),
          prompt: "Say hello.",
        }),
      )

      expect(prepared.body).toMatchObject({
        labels: { component: "opencode", environment: "test" },
      })
    }),
  )

  it.effect("maps service tiers to the Vertex shared PayGo header", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: GoogleVertex.googleVertex({
            accessToken: "vertex-token",
            location: "global",
            project: "vertex-project",
            serviceTier: "flex",
          }).model("gemini-2.5-flash"),
          prompt: "Say hello.",
        }),
      ).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(request.headers.get("x-vertex-ai-llm-shared-request-type")).toBe("flex")
              expect(yield* Effect.promise(() => request.json())).not.toHaveProperty("serviceTier")
              return input.respond(
                sseEvents({
                  candidates: [
                    {
                      content: { role: "model", parts: [{ text: "Hello." }] },
                      finishReason: "STOP",
                    },
                  ],
                }),
                { headers: { "content-type": "text/event-stream" } },
              )
            }),
          ),
        ),
      )

      expect(response.text).toBe("Hello.")
    }),
  )

  it.effect("preserves function call ids in lowered Vertex bodies", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: GoogleVertex.googleVertex({
            accessToken: "vertex-token",
            project: "vertex-project",
          }).model("gemini-3.5-flash", { api: "generate-content" }),
          messages: [
            Message.assistant([
              ToolCallPart.make({
                id: "call_1",
                name: "lookup",
                input: { query: "weather" },
                native: { vertex: { functionCallId: "provider_call_1" } },
              }),
            ]),
            Message.tool({
              id: "call_1",
              name: "lookup",
              result: "sunny",
              resultType: "text",
              native: { vertex: { functionCallId: "provider_call_1" } },
            }),
          ],
        }),
      )

      expect(prepared.body.contents).toMatchObject([
        { role: "model", parts: [{ functionCall: { id: "call_1", name: "lookup", args: { query: "weather" } } }] },
        {
          role: "user",
          parts: [
            {
              functionResponse: {
                id: "call_1",
                name: "lookup",
                response: { name: "lookup", content: "sunny" },
              },
            },
          ],
        },
      ])
    }),
  )

  it.effect("round-trips Vertex Gemini metadata through signed content, tool calls, and usage", () =>
    Effect.gen(function* () {
      const model = GoogleVertex.googleVertex({
        accessToken: "vertex-token",
        project: "vertex-project",
      }).model("gemini-3.5-flash", { api: "generate-content" })
      const response = yield* generateResponse(ai.request({ model, prompt: "Check the weather." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              candidates: [
                {
                  content: {
                    role: "model",
                    parts: [
                      { text: "Thinking.", thought: true, thoughtSignature: "reasoning_sig" },
                      { text: "Checking.", thoughtSignature: "text_sig" },
                      {
                        functionCall: { id: "provider_call_1", name: "lookup", args: { query: "weather" } },
                        thoughtSignature: "tool_sig",
                      },
                    ],
                  },
                  finishReason: "STOP",
                },
              ],
              promptFeedback: { blockReasonMessage: "Reviewed" },
              usageMetadata: { promptTokenCount: 5, candidatesTokenCount: 2, thoughtsTokenCount: 1 },
            }),
          ),
        ),
      )
      const reasoning = response.events.find((event) => event.type === "reasoning-end")
      const text = response.events.find((event) => event.type === "text-delta")
      const toolCall = response.toolCalls[0]

      expect(reasoning?.native).toEqual({ vertex: { thoughtSignature: "reasoning_sig" } })
      expect(text?.native).toEqual({ vertex: { thoughtSignature: "text_sig" } })
      expect(toolCall).toMatchObject({
        id: "provider_call_1",
        native: { vertex: { thoughtSignature: "tool_sig" } },
      })
      expect(response.usage?.native).toEqual({
        vertex: { promptTokenCount: 5, candidatesTokenCount: 2, thoughtsTokenCount: 1 },
      })
      expect(response.events.at(-1)?.native).toEqual({
        vertex: { promptFeedback: { blockReasonMessage: "Reviewed" } },
      })

      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              { type: "reasoning", text: "Thinking.", native: reasoning?.native },
              { type: "text", text: "Checking.", native: text?.native },
              ToolCallPart.make({
                id: toolCall.id,
                name: toolCall.name,
                input: toolCall.input,
                native: toolCall.native,
              }),
            ]),
            Message.tool({ id: toolCall.id, name: toolCall.name, result: "sunny", resultType: "text" }),
          ],
        }),
      )

      expect(prepared.body.contents).toEqual([
        {
          role: "model",
          parts: [
            { text: "Thinking.", thought: true, thoughtSignature: "reasoning_sig" },
            { text: "Checking.", thoughtSignature: "text_sig" },
            {
              functionCall: { id: "provider_call_1", name: "lookup", args: { query: "weather" } },
              thoughtSignature: "tool_sig",
            },
          ],
        },
        {
          role: "user",
          parts: [
            {
              functionResponse: {
                id: "provider_call_1",
                name: "lookup",
                response: { name: "lookup", content: "sunny" },
              },
            },
          ],
        },
      ])
    }),
  )

  it.effect("projects Anthropic Messages onto the Vertex raw-predict API", () =>
    Effect.gen(function* () {
      const model = GoogleVertex.googleVertex({
        accessToken: "vertex-token",
        location: "eu",
        project: "vertex-project",
      }).model("claude-sonnet-4-6", { api: "messages" })
      const response = yield* generateResponse(
        ai.request({
          model,
          prompt: "Say hello.",
        }),
      ).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(request.url).toBe(
                "https://aiplatform.eu.rep.googleapis.com/v1/projects/vertex-project/locations/eu/publishers/anthropic/models/claude-sonnet-4-6:streamRawPredict",
              )
              expect(request.headers.get("authorization")).toBe("Bearer vertex-token")
              expect(request.headers.get("anthropic-version")).toBe("2023-06-01")
              const body = yield* Effect.promise(() => request.json())
              expect(body).toMatchObject({
                anthropic_version: "vertex-2023-10-16",
                messages: [{ role: "user", content: [{ type: "text", text: "Say hello." }] }],
                stream: true,
              })
              expect(body).not.toHaveProperty("model")
              return input.respond(
                sseEvents(
                  { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
                  { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Hello." } },
                  { type: "content_block_stop", index: 0 },
                  { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } },
                  { type: "message_stop" },
                ),
                { headers: { "content-type": "text/event-stream" } },
              )
            }),
          ),
        ),
      )

      expect(model.provider).toBe("google-vertex")
      expect(response.text).toBe("Hello.")
      expect(response.usage?.native).toHaveProperty("vertex")
    }),
  )

  it.effect("sends MaaS requests through Vertex Chat Completions", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: GoogleVertex.googleVertex({
            accessToken: "vertex-token",
            location: "global",
            project: "vertex-project",
          }).model("deepseek-ai/deepseek-v3.2-maas", { api: "chat-completions" }),
          prompt: "Say hello.",
        }),
      ).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(request.url).toBe(
                "https://aiplatform.googleapis.com/v1/projects/vertex-project/locations/global/endpoints/openapi/chat/completions",
              )
              expect(request.headers.get("authorization")).toBe("Bearer vertex-token")
              expect(yield* Effect.promise(() => request.json())).toMatchObject({
                model: "deepseek-ai/deepseek-v3.2-maas",
                messages: [{ role: "user", content: "Say hello." }],
                stream: true,
                stream_options: { include_usage: true },
              })
              return input.respond(sseEvents(deltaChunk({ content: "Hello." }), finishChunk("stop")), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      )

      expect(response.text).toBe("Hello.")
    }),
  )

  // Captured from xai/grok-4.6 on Vertex: one keepalive every 15s until the first token.
  it.effect("ignores keepalives sent as data while a partner model reasons", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: GoogleVertex.googleVertex({
            accessToken: "vertex-token",
            location: "global",
            project: "vertex-project",
          }).model("xai/grok-4.6", { api: "chat-completions" }),
          prompt: "Say hello.",
        }),
      ).pipe(
        Effect.provide(
          fixedResponse(
            `data: : keepalive\n\ndata: : keepalive\n\n${sseEvents(
              deltaChunk({ role: "assistant", content: "Hello." }),
              finishChunk("stop"),
            )}`,
          ),
        ),
      )

      expect(response.text).toBe("Hello.")
      expect(response.finish).toEqual({ reason: "stop", raw: "stop" })
    }),
  )

  it.effect("sends Grok requests through Vertex Responses", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: GoogleVertex.googleVertex({
            accessToken: "vertex-token",
            location: "global",
            project: "vertex-project",
          }).model("xai/grok-4.20-reasoning", { api: "responses" }),
          prompt: "Say hello.",
        }),
      ).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(request.url).toBe(
                "https://aiplatform.googleapis.com/v1/projects/vertex-project/locations/global/endpoints/openapi/responses",
              )
              expect(request.headers.get("authorization")).toBe("Bearer vertex-token")
              expect(yield* Effect.promise(() => request.json())).toMatchObject({
                model: "xai/grok-4.20-reasoning",
                input: [{ role: "user", content: [{ type: "input_text", text: "Say hello." }] }],
                store: false,
                stream: true,
              })
              return input.respond(
                sseEvents(
                  { type: "response.output_item.added", item: { type: "message", id: "msg_1" } },
                  { type: "response.output_text.delta", item_id: "msg_1", delta: "Hello." },
                  { type: "response.completed", response: { id: "resp_1" } },
                ),
                { headers: { "content-type": "text/event-stream" } },
              )
            }),
          ),
        ),
      )

      expect(response.text).toBe("Hello.")
    }),
  )

  it.effect("applies Gemini schema rules to the Gemini API and Gemini models unless opted out", () =>
    Effect.gen(function* () {
      const vertex = { accessToken: "vertex-token", location: "us-central1", project: "vertex-project" }
      const inputSchema = { type: "object", required: ["query", "missing"], properties: { query: { type: "string" } } }
      const request = (model: Parameters<typeof ai.request>[0]["model"]) =>
        compileRequest(
          ai.request({
            model,
            prompt: "Use the tool.",
            tools: [{ name: "lookup", description: "Lookup.", inputSchema }],
          }),
        )

      const normalized = { ...inputSchema, required: ["query"] }
      const tunedModel = GoogleVertex.googleVertex(vertex).model("endpoints/1234567890")
      const tuned = yield* request(tunedModel)
      expect(tuned.body.tools?.[0]?.functionDeclarations[0]?.parametersJsonSchema).toEqual(normalized)
      const optedOut = yield* request(languageModel({ ...tunedModel, compatibility: { sanitizer: "none" } }))
      expect(optedOut.body.tools?.[0]?.functionDeclarations[0]?.parametersJsonSchema).toEqual(inputSchema)
      const geminiChat = yield* request(
        GoogleVertex.googleVertex(vertex).model("google/gemini-3.8-flash", { api: "chat-completions" }),
      )
      expect(geminiChat.body.tools?.[0]?.function.parameters).toEqual(normalized)

      const chat = yield* request(
        GoogleVertex.googleVertex(vertex).model("deepseek-ai/deepseek-v3.2-maas", { api: "chat-completions" }),
      )
      expect(chat.body.tools?.[0]?.function.parameters).toEqual(inputSchema)
      const responses = yield* request(
        GoogleVertex.googleVertex(vertex).model("xai/grok-4.20-reasoning", { api: "responses" }),
      )
      expect(responses.body.tools?.[0]).toMatchObject({ parameters: inputSchema })
      const messages = yield* request(GoogleVertex.googleVertex(vertex).model("claude-sonnet-4-6", { api: "messages" }))
      expect(messages.body.tools?.[0]).toMatchObject({ input_schema: inputSchema })
    }),
  )

  it.effect("routes tuned Gemini models through their deployed endpoint", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: GoogleVertex.googleVertex({
            accessToken: "vertex-token",
            location: "us-central1",
            project: "vertex-project",
          }).model("endpoints/1234567890"),
          prompt: "Say hello.",
        }),
      ).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(request.url).toBe(
                "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/vertex-project/locations/us-central1/endpoints/1234567890:streamGenerateContent?alt=sse",
              )
              return input.respond(
                sseEvents({
                  candidates: [
                    {
                      content: { role: "model", parts: [{ text: "Hello." }] },
                      finishReason: "STOP",
                    },
                  ],
                }),
                { headers: { "content-type": "text/event-stream" } },
              )
            }),
          ),
        ),
      )

      expect(response.text).toBe("Hello.")
    }),
  )

  it.effect("continues split Gemini responses with the Vertex request body", () =>
    Effect.gen(function* () {
      const sent: Array<{ readonly authorization: string | null; readonly body: Record<string, unknown> }> = []
      const responses = [
        sseEvents({
          candidates: [
            {
              content: { role: "model", parts: [{ text: "Hel" }] },
              finishReason: "CONTINUATION",
              continuationToken: "token-1",
            },
          ],
        }),
        sseEvents({ candidates: [{ content: { role: "model", parts: [{ text: "lo." }] }, finishReason: "STOP" }] }),
      ]
      const response = yield* generateResponse(
        ai.request({
          model: GoogleVertex.googleVertex({
            accessToken: "vertex-token",
            project: "vertex-project",
            labels: { component: "opencode" },
            serviceTier: "flex",
          }).model("gemini-test"),
          prompt: "Say hello.",
        }),
      ).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.sync(() => {
              sent.push({ authorization: input.request.headers.authorization ?? null, body: JSON.parse(input.text) })
              return input.respond(responses[sent.length - 1], { headers: { "content-type": "text/event-stream" } })
            }),
          ),
        ),
      )

      expect(response.text).toBe("Hello.")
      expect(response.events.filter((event) => event.type === "text-start")).toHaveLength(1)
      expect(sent.map((request) => request.authorization)).toEqual(["Bearer vertex-token", "Bearer vertex-token"])
      expect(sent[0].body).toMatchObject({ labels: { component: "opencode" } })
      expect(sent[0].body).not.toHaveProperty("serviceTier")
      expect(sent[1].body).toEqual({ ...sent[0].body, continuationToken: "token-1" })
    }),
  )

  it.effect("rejects tuned Gemini models in express mode", () =>
    Effect.sync(() => {
      expect(() => GoogleVertex.googleVertex({ apiKey: "fixture" }).model("endpoints/1234567890")).toThrow(
        "Google Vertex tuned models do not support Express Mode API keys",
      )
    }),
  )

  it.effect("sends per-request apiKey in x-goog-api-key on Express-capable Vertex APIs", () =>
    Effect.gen(function* () {
      const seen: Array<Record<string, string>> = []
      const capture = dynamicResponse((input) =>
        Effect.sync(() => {
          seen.push({ ...input.request.headers })
          return input.respond("{}", { status: 400 })
        }),
      )
      const express = GoogleVertex.googleVertex({ apiKey: "k1" }).model("gemini-2.5-flash")
      const oauth = GoogleVertex.googleVertex({ accessToken: "t1", project: "p", location: "us-central1" }).model(
        "gemini-2.5-flash",
      )
      yield* ai
        .generate(ai.request({ model: express, prompt: "Hi", apiKey: "k2" }))
        .pipe(Effect.provide(capture), Effect.ignore)
      yield* ai
        .generate(ai.request({ model: oauth, prompt: "Hi", apiKey: "k2" }))
        .pipe(Effect.provide(capture), Effect.ignore)

      expect(seen).toHaveLength(2)
      seen.forEach((headers) => {
        expect(headers["x-goog-api-key"]).toBe("k2")
        expect(headers.authorization).toBeUndefined()
      })
    }),
  )

  it.effect("omits cacheControl when cache is none on Vertex Gemini", () =>
    Effect.gen(function* () {
      const model = GoogleVertex.googleVertex({
        accessToken: "vertex-token",
        location: "global",
        project: "vertex-project",
      }).model("gemini-2.5-flash")
      const prepared = yield* compileRequest(ai.request({ model, prompt: "Hi", cache: "none" }))

      expect(prepared.body).not.toHaveProperty("cacheControl")
      expect(prepared.body.generationConfig).toBeUndefined()
    }),
  )
})
