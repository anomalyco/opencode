import { internal } from "../../src/api-internal.js"
import { expect } from "bun:test"
import { Effect, Layer } from "effect"
import { HttpClientRequest } from "effect/http"
import { AI, ai, StreamEvent, Media, Message, ToolDefinition } from "../../src/effect.js"
import { Meta } from "../../src/providers/meta.js"
import { MetaMessages } from "../../src/protocols/meta-messages.js"
import { AnthropicMessages } from "../../src/protocols/anthropic-messages.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, fixedResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"

it.effect("Meta selects Messages and lowers native search alongside ordinary functions", () =>
  Effect.gen(function* () {
    const model = Meta.meta({ apiKey: "fixture", baseURL: "https://gateway.example/v1" }).model("muse-spark-1.3", {
      api: "messages",
    })
    expect(internal(model.api)).toMatchObject({ baseURL: "https://gateway.example/v1", path: "/messages" })
    expect(MetaMessages.protocol.stream).toBe(AnthropicMessages.protocol.stream)
    const compiled = yield* compileRequest(
      ai.request({
        model,
        prompt: "Search",
        tools: [
          Meta.webSearch({ userLocation: { country: "US" } }),
          ToolDefinition.make({ name: "lookup", description: "Lookup", inputSchema: { type: "object" } }),
        ],
        native: { effort: "low" },
        maxTokens: 1024,
      }),
    )
    expect(compiled.body).toMatchObject({
      max_tokens: 1024,
      thinking: { type: "adaptive", display: "omitted" },
      output_config: { effort: "low" },
      tools: [
        { type: "web_search", name: "web_search", user_location: { type: "approximate", country: "US" } },
        {
          name: "lookup",
          description: "Lookup",
          input_schema: { type: "object" },
          cache_control: { type: "ephemeral" },
        },
      ],
    })
    const entrypoint = yield* Effect.promise(() => import("@opencode/ai/providers/meta/messages"))
    expect(entrypoint.model("muse-spark-1.3", {}).api.name).toBe("messages")
  }),
)

it.effect("Meta rejects unsupported native tools instead of sending them as local functions", () =>
  Effect.gen(function* () {
    for (const input of [
      {
        model: Meta.meta().model("muse-spark-1.3"),
        tool: ToolDefinition.make({
          name: "foreign",
          description: "Foreign tool",
          inputSchema: {},
          native: { other: { type: "web_search" } },
        }),
      },
      { model: Meta.meta().model("muse-spark-1.3", { api: "messages" }), tool: Meta.imageGeneration() },
      {
        model: Meta.meta().model("muse-spark-1.3", { api: "messages" }),
        tool: Meta.webSearch({ searchContextSize: "low" }),
      },
    ]) {
      const error = yield* compileRequest(
        ai.request({ model: input.model, prompt: "Hello", tools: [input.tool] }),
      ).pipe(Effect.flip)
      expect(error.reason._tag).toBe("InvalidRequest")
    }
  }),
)

it.effect("Meta Images preserves request overlays, bearer auth, JSON edit inputs and URL output formats", () =>
  Effect.gen(function* () {
    const response = yield* ai.image.generate({
      model: Meta.meta({
        apiKey: "fixture",
        baseURL: "https://gateway.example/v1",
        headers: { "x-client": "test" },
      }).image("muse-image-1.0", { api: "meta-images" }),
      prompt: "Edit",
      images: [Media.bytes(Uint8Array.from([1, 2, 3]), "image/png")],
      format: "webp",
      native: {
        responseFormat: "url",
        reasoningStrength: "low",
        toolEnablement: { enable_web_search: false },
        output_format: "png",
      },
      http: { body: { output_format: "jpeg", future_option: true }, query: { trace: "1" } },
    })
    expect(response.images[0].mediaType).toBe("image/jpeg")
    expect(response.images[0].source).toEqual({
      type: "url",
      url: "https://images.example/result.jpg",
      mediaType: "image/jpeg",
    })
  }).pipe(
    Effect.provide(
      AI.layer.pipe(
        Layer.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(request.url).toBe("https://gateway.example/v1/images/edits?trace=1")
              expect(input.request.headers.authorization).toBe("Bearer fixture")
              expect(input.request.headers["x-client"]).toBe("test")
              expect(JSON.parse(input.text)).toEqual({
                model: "muse-image-1.0",
                prompt: "Edit",
                images: [{ image_url: "data:image/png;base64,AQID" }],
                output_format: "jpeg",
                response_format: "url",
                reasoning_strength: "low",
                tool_enablement: { enable_web_search: false },
                future_option: true,
              })
              return input.respond(JSON.stringify({ data: [{ url: "https://images.example/result.jpg" }] }), {
                headers: { "content-type": "application/json" },
              })
            }),
          ),
        ),
      ),
    ),
  ),
)

it.effect("Meta Images validates the final output format before sending the request", () =>
  Effect.gen(function* () {
    const error = yield* ai.image
      .generate({
        model: Meta.meta({ apiKey: "fixture" }).image("muse-image-1.0", { api: "meta-images" }),
        prompt: "Draw",
        format: "png",
        http: { body: { output_format: 42 } },
      })
      .pipe(Effect.flip)
    expect(error.reason._tag).toBe("InvalidRequest")
  }).pipe(
    Effect.provide(
      AI.layer.pipe(Layer.provide(dynamicResponse(() => Effect.die("Invalid image requests must not reach HTTP")))),
    ),
  ),
)

for (const streamed of [false, true]) {
  it.effect(
    `Meta recovers terminal image output ${streamed ? "without duplicating streamed items" : "with its signed replay handle"}`,
    () =>
      Effect.gen(function* () {
        const item = { type: "image_generation_call", id: "ig_signed", status: "completed", result: "iVBORw0KGgo=" }
        const request = ai.request({
          model: Meta.meta({ apiKey: "fixture" }).model("muse-image-1.0"),
          prompt: "Draw",
        })
        const response = yield* generateResponse(request).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "response.created", response: { id: "resp_image" } },
                ...(streamed
                  ? [
                      { type: "response.output_item.added", output_index: 0, item },
                      { type: "response.output_item.done", output_index: 0, item },
                    ]
                  : []),
                { type: "response.completed", response: { id: "resp_image", output: [item] } },
              ),
            ),
          ),
        )
        expect(response.events.filter((event) => event.type === "tool-result")).toHaveLength(1)
        expect(response.events.filter((event) => event.type === "finish")).toHaveLength(1)
        expect(response.events.filter((event) => event.type === "tool-result")[0]?.result).toEqual({
          type: "content",
          value: [{ type: "file", mime: "image/png", uri: "data:image/png;base64,iVBORw0KGgo=" }],
        })
        const replay = yield* compileRequest({
          ...request,
          messages: [...request.messages, response.message, Message.user("Edit")],
        })
        expect(replay.body.input).toContainEqual({
          type: "image_generation_call",
          id: "ig_signed",
          status: "completed",
          result: null,
        })
      }),
  )
}

it.effect("Meta rejects malformed image data from terminal-only Responses output", () =>
  Effect.gen(function* () {
    const error = yield* ai
      .generate(ai.request({ model: Meta.meta({ apiKey: "fixture" }).model("muse-image-1.0"), prompt: "Draw" }))
      .pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              type: "response.completed",
              response: {
                id: "resp_invalid",
                output: [{ type: "image_generation_call", id: "ig_invalid", result: "!not-base64!" }],
              },
            }),
          ),
        ),
        Effect.flip,
      )
    expect(error.reason._tag).toBe("InvalidProviderOutput")
  }),
)
