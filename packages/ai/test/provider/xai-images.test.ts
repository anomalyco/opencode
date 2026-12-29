import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { Headers, HttpClientRequest } from "effect/http"
import { AI, ai, ModelID, ProviderID } from "../../src/effect.js"
import { XAIImages } from "../../src/protocols/xai-images.js"
import { XAI } from "../../src/providers/xai.js"
import { Auth } from "../../src/route/auth.js"
import { custom } from "../../src/auth-source.js"
import { it } from "../lib/effect.js"
import { dynamicResponse } from "../lib/http.js"

describe("xAI Images", () => {
  it.effect("generates through the OpenAI-compatible Images API", () =>
    Effect.gen(function* () {
      const response = yield* ai.image.generate({
        model: XAI.xai({
          apiKey: "test",
          baseURL: "https://api.xai.test/v1",
          headers: { "x-default": "yes" },
          body: { configured: true },
        }).image("grok-imagine-image", { api: "xai-images" }),
        prompt: "A robot tending a rooftop garden",
        n: 2,
        aspect: "16:9",
        resolution: "4K",
        native: {
          aspect_ratio: "4:3",
          responseFormat: "url",
          response_format: "b64_json",
          future_option: true,
        },
        http: { headers: { "x-request": "yes" }, body: { future_option: "http" }, query: { trace: "1" } },
      })

      expect(response.images).toHaveLength(2)
      expect(response.images[0].mediaType).toBe("image/jpeg")
      expect(yield* ai.media.bytes(response.images[0])).toEqual(Uint8Array.from([1, 2, 3]))
      expect(response.images[1].mediaType).toBe("application/octet-stream")
      expect(response.images[1].source).toEqual({ type: "url", url: "https://api.xai.test/image.jpg" })
      expect(response.usage).toBeUndefined()
      expect(response.native).toEqual({ xai: { usage: { num_images: 2 } } })
    }).pipe(
      Effect.provide(
        AI.layer.pipe(
          Layer.provideMerge(
            dynamicResponse((input) =>
              Effect.gen(function* () {
                const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
                expect(request.url).toBe("https://api.xai.test/v1/images/generations?trace=1")
                expect(request.headers.get("authorization")).toBe("Bearer test")
                expect(request.headers.get("x-default")).toBe("yes")
                expect(request.headers.get("x-request")).toBe("yes")
                expect(JSON.parse(input.text)).toEqual({
                  model: "grok-imagine-image",
                  prompt: "A robot tending a rooftop garden",
                  n: 2,
                  aspect_ratio: "4:3",
                  resolution: "2k",
                  response_format: "b64_json",
                  future_option: "http",
                  configured: true,
                })
                return input.respond(
                  JSON.stringify({
                    data: [
                      { b64_json: "AQID", url: null, mime_type: "image/jpeg" },
                      { b64_json: null, url: "https://api.xai.test/image.jpg", mime_type: null },
                    ],
                    usage: { num_images: 2 },
                  }),
                  { headers: { "content-type": "application/json" } },
                )
              }),
            ),
          ),
        ),
      ),
    ),
  )

  it.effect("supports request-level custom auth", () =>
    ai.image
      .generate({
        model: {
          kind: "image",
          id: ModelID.make("grok-imagine-image"),
          provider: ProviderID.make("xai"),
          api: XAIImages.api.with({ baseURL: "https://api.xai.test/v1" }),
          auth: custom(
            Auth.custom((input) =>
              Effect.succeed(Headers.set(input.headers, "x-custom-auth", new URL(input.url).hostname)),
            ),
          ),
        },
        prompt: "A robot tending a rooftop garden",
      })
      .pipe(
        Effect.provide(
          AI.layer.pipe(
            Layer.provide(
              dynamicResponse((input) =>
                Effect.gen(function* () {
                  const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
                  expect(request.headers.get("x-custom-auth")).toBe("api.xai.test")
                  return input.respond(JSON.stringify({ data: [{ b64_json: "AQID", mime_type: "image/png" }] }), {
                    headers: { "content-type": "application/json" },
                  })
                }),
              ),
            ),
          ),
        ),
      ),
  )
})
