import { resolve } from "../../src/route/credential.js"
import { internal } from "../../src/api-internal.js"
import { expect } from "bun:test"
import { ConfigProvider, Effect } from "effect"
import { Headers } from "effect/http"
import { ai, Media, Message } from "../../src/effect.js"
import { Auth } from "../../src/route/auth.js"
import { Meta } from "../../src/providers/meta.js"
import { OpenAIChat } from "../../src/protocols/openai-chat.js"
import { OpenResponses } from "../../src/protocols/open-responses.js"
import { MetaResponses } from "../../src/protocols/meta-responses.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { dynamicResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"
import { session, unused } from "../lib/websocket.js"
import { languageModel } from "../lib/model.js"

it.effect("Meta composes baseline protocols with provider-owned endpoints and defaults", () =>
  Effect.gen(function* () {
    const meta = Meta.meta({ apiKey: "fixture" })
    const responses = meta.model("muse-spark-1.3")
    const chat = meta.model("muse-spark-1.3", { api: "chat-completions" })
    expect(internal(responses.api).protocol.body).toBe(MetaResponses.protocol.body)
    expect(MetaResponses.protocol.stream.event).toBe(OpenResponses.protocol.stream.event)
    expect(internal(chat.api).protocol.body).toBe(OpenAIChat.protocol.body)
    for (const model of [responses, chat]) {
      expect(model.provider).toBe("meta")
      expect(model.api.metadataKey).toBe("meta")
      expect(model.api.baseURL).toBe("https://api.meta.ai/v1")
    }
    expect(internal(responses.api).path).toBe("/responses")
    expect(internal(chat.api).path).toBe("/chat/completions")
    const compiled = yield* compileRequest(ai.request({ model: responses, prompt: "Hello" }))
    expect(compiled.protocol).toBe("meta-responses")
    expect(compiled.body).toMatchObject({ store: false, include: ["reasoning.encrypted_content"] })
    expect(compiled.body.reasoning).toBeUndefined()
  }),
)

it.effect("Meta Responses serializes inline audio and video as native parts", () =>
  Effect.gen(function* () {
    const model = Meta.meta({ apiKey: "fixture" }).model("muse-ember-1.1")
    const compiled = yield* compileRequest(
      ai.request({
        model,
        messages: [
          Message.user([
            { type: "media", media: Media.base64("UklGRg==", "audio/wav"), filename: "speech.wav" },
            { type: "media", media: Media.base64("AAECAw==", "audio/mpeg"), filename: "speech.mp3" },
            { type: "media", media: Media.base64("AAECAw==", "video/mp4"), filename: "clip.mp4" },
          ]),
        ],
      }),
    )
    expect(compiled.body.input).toEqual([
      {
        type: "message",
        role: "user",
        content: [
          { type: "input_audio", input_audio: { data: "UklGRg==", format: "wav" } },
          { type: "input_audio", input_audio: { data: "AAECAw==", format: "mp3" } },
          { type: "input_video", video_url: "data:video/mp4;base64,AAECAw==" },
        ],
      },
    ])
  }),
)

it.effect("Meta Responses stays on HTTP when a WebSocket executor is supplied", () =>
  Effect.gen(function* () {
    for (const baseURL of ["https://api.meta.ai/v1", "https://gateway.example/v1"]) {
      const response = yield* generateResponse(
        ai.request({
          model: Meta.meta({ apiKey: "fixture", baseURL }).model("muse-spark-1.3"),
          prompt: "Hello",
        }),
        { webSocket: session },
      ).pipe(
        Effect.provideContext(unused("Meta must not execute WebSocket requests")),
        Effect.provide(
          dynamicResponse((input) =>
            Effect.sync(() => {
              expect(input.request.method).toBe("POST")
              expect(input.request.url).toBe(`${baseURL}/responses`)
              expect(input.request.headers.authorization).toBe("Bearer fixture")
              expect(input.request.headers["openai-beta"]).toBeUndefined()
              expect(JSON.parse(input.text)).toMatchObject({ model: "muse-spark-1.3", stream: true })
              return input.respond(
                sseEvents(
                  { type: "response.created", response: { id: "resp_http" } },
                  {
                    type: "response.output_item.done",
                    output_index: 0,
                    item: {
                      id: "msg_http",
                      type: "message",
                      role: "assistant",
                      content: [{ type: "output_text", text: "Hello" }],
                    },
                  },
                  { type: "response.completed", response: { id: "resp_http" } },
                ),
                { headers: { "content-type": "text/event-stream" } },
              )
            }),
          ),
        ),
      )
      expect(response.text).toBe("Hello")
      expect(response.finish.reason).toBe("stop")
    }
  }),
)

it.effect("Meta package selectors preserve overrides and Chat token policy on custom endpoints", () =>
  Effect.gen(function* () {
    const chatModel = (id: string, settings: Meta.Settings) =>
      Meta.meta(settings).model(id, { api: "chat-completions" })
    for (const select of [Meta.model, chatModel]) {
      const model = select("future-model", {
        apiKey: "fixture",
        baseURL: "https://gateway.example/v1",
        headers: { "x-client": "test" },
        body: { custom: "value" },
        reasoningEffort: "future-effort",
      })
      expect(model.api.baseURL).toBe("https://gateway.example/v1")
      expect(model.options?.http?.headers).toEqual({ "x-client": "test" })
      expect(model.options?.http?.body).toEqual({ custom: "value" })
      const compiled = yield* compileRequest(
        ai.request({
          model,
          prompt: "Hello",
          maxTokens: 64,
          native: { store: true, include: [] },
        }),
      )
      if (select === Meta.model) {
        expect(compiled.body).toMatchObject({
          store: true,
          max_output_tokens: 64,
          reasoning: { effort: "future-effort" },
        })
        expect(compiled.body.include).toBeUndefined()
      }
      if (select === chatModel) {
        expect(compiled.body).toMatchObject({ max_completion_tokens: 64, reasoning_effort: "future-effort" })
        expect(compiled.body.max_tokens).toBeUndefined()
        expect(compiled.body.store).toBeUndefined()
      }
    }
  }),
)

it.effect("Meta resolves environment credentials and accepts explicit auth overrides", () =>
  Effect.gen(function* () {
    for (const api of ["responses", "chat-completions"] as const) {
      const build = (settings?: Meta.Settings) => Meta.meta(settings).model("muse-spark-1.3", { api })
      for (const scenario of [
        { model: () => build(), authorization: "Bearer environment-key" },
        { model: () => build({ apiKey: "explicit-key" }), authorization: "Bearer explicit-key" },
        {
          model: () => {
            const model = build()
            return languageModel({ ...model, auth: undefined, api: model.api.with({ auth: Auth.none }) })
          },
          authorization: undefined,
        },
      ]) {
        const model = scenario.model()
        const headers = yield* resolve(internal(model.api).auth, model.auth).apply({
          request: ai.request({ model, prompt: "Hello" }),
          method: "POST",
          url: "https://api.meta.ai/v1/responses",
          body: "{}",
          headers: Headers.empty,
        })
        expect(headers.authorization).toBe(scenario.authorization)
      }
    }
  }).pipe(Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env: { META_API_KEY: "environment-key" } })))),
)
