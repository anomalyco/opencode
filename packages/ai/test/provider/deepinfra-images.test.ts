import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { HttpClientRequest } from "effect/http"
import { AI, ai, Media } from "../../src/effect.js"
import { model } from "../../src/providers/deepinfra/images.js"
import { it } from "../lib/effect.js"
import { dynamicResponse } from "../lib/http.js"

describe("DeepInfra Images", () => {
  // Request and response shapes from https://docs.deepinfra.com/apis/image-generation and the `/images/edits` OpenAPI
  // schema, which names its upload `image`; a live edit sent as `image[]` fails with 422 `body.image` "Field required".
  it.effect("generates and edits one image through DeepInfra's OpenAI Images API", () =>
    Effect.gen(function* () {
      const image = model("PrunaAI/p-image-Edit", { apiKey: "test" })
      const generated = yield* ai.image.generate({ model: image, prompt: "An astronaut riding a horse", aspect: "1:1" })
      const edited = yield* ai.image.generate({
        model: image,
        prompt: "Add a hat",
        images: [Media.bytes(new Uint8Array([1, 2, 3]), "image/png")],
      })
      const several = yield* ai.image
        .generate({
          model: image,
          prompt: "Add a hat",
          images: [Media.bytes(new Uint8Array([1]), "image/png"), Media.bytes(new Uint8Array([2]), "image/png")],
        })
        .pipe(Effect.flip)
      expect(several.message).toContain("take one input image")
      expect(yield* ai.media.bytes(generated.images[0])).toEqual(new Uint8Array([1, 2, 3]))
      expect(yield* ai.media.bytes(edited.images[0])).toEqual(new Uint8Array([4, 5, 6]))
    }).pipe(
      Effect.provide(
        AI.layer.pipe(
          Layer.provide(
            dynamicResponse((input) =>
              Effect.gen(function* () {
                const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
                expect(request.headers.get("authorization")).toBe("Bearer test")
                if (request.url.endsWith("/images/generations")) {
                  expect(request.url).toBe("https://api.deepinfra.com/v1/openai/images/generations")
                  expect(JSON.parse(input.text)).toEqual({
                    model: "PrunaAI/p-image-Edit",
                    prompt: "An astronaut riding a horse",
                    size: "1024x1024",
                  })
                  return input.respond(JSON.stringify({ created: 1, data: [{ b64_json: "AQID" }] }), {
                    headers: { "content-type": "application/json" },
                  })
                }
                expect(request.url).toBe("https://api.deepinfra.com/v1/openai/images/edits")
                const form = yield* Effect.promise(() => request.formData())
                expect([...form.keys()]).toEqual(["model", "prompt", "image"])
                expect(form.get("model")).toBe("PrunaAI/p-image-Edit")
                expect(form.get("prompt")).toBe("Add a hat")
                return input.respond(JSON.stringify({ created: 1, data: [{ b64_json: "BAUG" }] }), {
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
