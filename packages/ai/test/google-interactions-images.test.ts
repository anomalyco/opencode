import { describe, expect, test } from "bun:test"
import { Effect, Layer, Stream } from "effect"
import { AI, Media, ai } from "../src/effect.js"
import { GoogleImages } from "../src/protocols/google-images.js"
import { GoogleInteractionsImages } from "../src/protocols/google-interactions-images.js"
import { Provider } from "../src/provider.js"
import { Google } from "../src/providers/google.js"
import { GoogleVertex } from "../src/providers/google-vertex.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, json, observe, settle, type Call } from "./lib/http.js"

const layer = (handler: Parameters<typeof dynamicResponse>[0]) =>
  AI.layer.pipe(Layer.provideMerge(dynamicResponse(handler)))

const model = Google.google({ apiKey: "test", baseURL: "https://google.test/v1beta" }).image("paper-volcano-eap", {
  api: "google-interactions-images",
})
const id = "v1_img_1"
const started = { id, status: "in_progress", object: "interaction", model: "paper-volcano-eap" }
// Minimal valid 1x1 PNG bytes in base64.
const PNG_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
const completed = {
  id,
  status: "completed",
  model: "paper-volcano-eap",
  usage: {
    total_input_tokens: 14,
    total_cached_tokens: 2,
    total_output_tokens: 1120,
    total_thought_tokens: 154,
    total_tokens: 1288,
    input_tokens_by_modality: [{ modality: "text", tokens: 14 }],
    output_tokens_by_modality: [{ modality: "image", tokens: 1120 }],
  },
  steps: [
    { type: "user_input", content: [{ type: "text", text: "A red circle" }] },
    { type: "thought", content: [{ type: "image", mime_type: "image/png", data: PNG_B64 }] },
    {
      type: "model_output",
      content: [
        { type: "text", text: "Here are the two layers." },
        { type: "image", mime_type: "image/png", data: PNG_B64 },
        { type: "image", mime_type: "image/png", data: PNG_B64 },
      ],
    },
  ],
}

const sent = (input: Parameters<typeof ai.image.start>[0]) =>
  Effect.gen(function* () {
    const calls: Array<Call> = []
    const job = yield* ai.image
      .start(input)
      .pipe(Effect.provide(layer((request) => observe(calls, request).pipe(Effect.map(() => json(request, started))))))
    return { job, calls, body: JSON.parse(calls[0].body) }
  })

// ---------------------------------------------------------------------------
// start / request construction
// ---------------------------------------------------------------------------

describe("ai.image.start / Google Interactions Images", () => {
  it.effect("maps request, response_format, thinking_level, previous_interaction_id and unknown native options", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const job = yield* ai.image
        .start({
          model,
          prompt: "A transparent studio sticker of a red panda",
          aspect: "4:5",
          resolution: "2k",
          native: {
            previous_interaction_id: "v1_prev",
            store: true,
            response_format: { mime_type: "image/png", background: "transparent", delivery: "inline" },
            generation_config: { thinking_level: "high", seed: 7 },
            service_tier: "flex",
            tools: [{ type: "google_search" }],
            future_top_level: { enabled: true },
          },
          http: { headers: { "x-request": "yes" }, query: { trace: "1" } },
        })
        .pipe(
          Effect.provide(
            layer((input) =>
              Effect.gen(function* () {
                const { call } = yield* observe(calls, input)
                expect(call.headers.get("x-goog-api-key")).toBe("test")
                expect(call.headers.get("x-request")).toBe("yes")
                return json(input, started)
              }),
            ),
          ),
        )
      expect(job).toEqual({ id })
      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual([
        "POST https://google.test/v1beta/interactions?trace=1",
      ])
      const body = JSON.parse(calls[0].body)
      expect(body).toEqual({
        model: "paper-volcano-eap",
        input: [{ type: "text", text: "A transparent studio sticker of a red panda" }],
        background: true,
        store: true,
        previous_interaction_id: "v1_prev",
        response_format: {
          type: "image",
          aspect_ratio: "4:5",
          image_size: "2K",
          mime_type: "image/png",
          background: "transparent",
          delivery: "inline",
        },
        generation_config: { thinking_level: "high", seed: 7 },
        service_tier: "flex",
        tools: [{ type: "google_search" }],
        future_top_level: { enabled: true },
      })
      expect(body.generationConfig).toBeUndefined()
    }),
  )

  it.effect("sends minimal body with type image response_format and maps 0.5K to 512", () =>
    Effect.gen(function* () {
      const minimal = yield* sent({ model, prompt: "A dot" })
      expect(minimal.body).toEqual({
        model: "paper-volcano-eap",
        input: [{ type: "text", text: "A dot" }],
        background: true,
        store: true,
        response_format: { type: "image" },
      })
      const half = yield* sent({ model, prompt: "A dot", resolution: "0.5K" })
      expect(half.body.response_format).toEqual({ type: "image", image_size: "512" })
    }),
  )

  it.effect("merges aspect and resolution into an array response_format without overriding explicit entry values", () =>
    Effect.gen(function* () {
      const { body } = yield* sent({
        model,
        prompt: "An illustrated story",
        aspect: "16:9",
        resolution: "2K",
        native: {
          response_format: [{ type: "text" }, { type: "image", mime_type: "image/jpeg", image_size: "4K" }],
        },
      })
      expect(body.response_format).toEqual([
        { type: "text" },
        { type: "image", aspect_ratio: "16:9", image_size: "4K", mime_type: "image/jpeg" },
      ])
    }),
  )

  it.effect("tags base_image and appends mask when native.mask is provided", () =>
    Effect.gen(function* () {
      const base = Media.fromDataUrl(`data:image/png;base64,${PNG_B64}`)
      const style = Media.ref("google", "https://generativelanguage.googleapis.com/v1beta/files/style", "image/jpeg")
      const mask = Media.fromDataUrl(`data:image/png;base64,${PNG_B64}`)
      const { body } = yield* sent({
        model,
        prompt: "Replace the masked mug with a ceramic cup",
        images: [base, style],
        native: { mask },
      })
      expect(body.mask).toBeUndefined()
      expect(body.input).toEqual([
        {
          type: "image",
          data: PNG_B64,
          mime_type: "image/png",
          annotations: [{ type: "image_metadata", reference_type: "base_image" }],
        },
        {
          type: "image",
          uri: "https://generativelanguage.googleapis.com/v1beta/files/style",
          mime_type: "image/jpeg",
        },
        {
          type: "image",
          data: PNG_B64,
          mime_type: "image/png",
          annotations: [{ type: "image_metadata", reference_type: "mask" }],
        },
        { type: "text", text: "Replace the masked mug with a ceramic cup" },
      ])
    }),
  )

  it.effect("honors explicit imageAnnotations without duplicating base_image", () =>
    Effect.gen(function* () {
      const ref = Media.fromDataUrl(`data:image/png;base64,${PNG_B64}`)
      const base = Media.fromDataUrl(`data:image/png;base64,${PNG_B64}`)
      const mask = Media.fromDataUrl(`data:image/png;base64,${PNG_B64}`)
      const { body } = yield* sent({
        model,
        prompt: "Edit the second image",
        images: [ref, base],
        native: {
          mask,
          imageAnnotations: [undefined, [{ type: "image_metadata", reference_type: "base_image" }]],
        },
      })
      expect(body.imageAnnotations).toBeUndefined()
      expect(body.input[0].annotations).toBeUndefined()
      expect(body.input[1].annotations).toEqual([{ type: "image_metadata", reference_type: "base_image" }])
      expect(body.input[2].annotations).toEqual([{ type: "image_metadata", reference_type: "mask" }])
    }),
  )

  it.effect("omits text input when prompt is empty for upscale task modes", () =>
    Effect.gen(function* () {
      const source = Media.fromDataUrl(`data:image/png;base64,${PNG_B64}`)
      const upscale = yield* sent({
        model,
        prompt: "",
        images: [source],
        resolution: "4K",
        native: { generation_config: { image_config: { task: "upscale" } } },
      })
      expect(upscale.body.input).toEqual([{ type: "image", data: PNG_B64, mime_type: "image/png" }])
      expect(upscale.body.generation_config).toEqual({ image_config: { task: "upscale" } })
      expect(upscale.body.response_format).toEqual({ type: "image", image_size: "4K" })

      const chained = yield* sent({
        model,
        prompt: "",
        native: {
          previous_interaction_id: "v1_turn1",
          generation_config: { image_config: { task: "upscale" } },
        },
      })
      expect(chained.body.input).toBeUndefined()
      expect(chained.body.previous_interaction_id).toBe("v1_turn1")
    }),
  )

  it.effect("rejects n > 1 and mask without input images before sending", () =>
    Effect.gen(function* () {
      const tooMany = yield* ai.image.start({ model, prompt: "x", n: 2 }).pipe(Effect.flip)
      expect(tooMany.reason._tag).toBe("Unsupported")
      expect(tooMany.reason).toMatchObject({ operation: "media.n" })

      const orphanMask = yield* ai.image
        .start({ model, prompt: "x", native: { mask: Media.fromDataUrl(`data:image/png;base64,${PNG_B64}`) } })
        .pipe(Effect.flip)
      expect(orphanMask.reason._tag).toBe("InvalidRequest")
    }).pipe(Effect.provide(layer(() => Effect.die("an invalid request reached the network")))),
  )

  it.effect("returns the job for queued or unknown start statuses", () =>
    Effect.gen(function* () {
      const jobs = yield* Effect.forEach(["queued", "provisioning"], (status) =>
        ai.image
          .start({ model, prompt: "x" })
          .pipe(Effect.provide(layer((input) => Effect.succeed(json(input, { ...started, status }))))),
      )
      expect(jobs).toEqual([{ id }, { id }])
    }),
  )
})

// ---------------------------------------------------------------------------
// status, result, cancel, generate, stream
// ---------------------------------------------------------------------------

describe("ai.image.status / result / cancel / generate / stream / Google Interactions Images", () => {
  it.effect("maps documented statuses", () =>
    Effect.gen(function* () {
      const statuses = yield* Effect.forEach(
        [
          "in_progress",
          "completed",
          "incomplete",
          "failed",
          "cancelled",
          "requires_action",
          "queued",
          "idle",
          "budget_exceeded",
        ],
        (status) =>
          ai.image
            .status(model, id)
            .pipe(Effect.provide(layer((input) => Effect.succeed(json(input, { id, status }))))),
      )
      expect(statuses).toEqual([
        { status: "running" },
        { status: "completed" },
        { status: "completed" },
        expect.objectContaining({ status: "failed" }),
        { status: "cancelled" },
        { status: "completed" },
        { status: "running" },
        { status: "completed" },
        { status: "completed" },
      ])
    }),
  )

  it.effect("decodes multiple output images in z-order, skips thoughts, and preserves usage and interactionId", () =>
    Effect.gen(function* () {
      const response = yield* ai.image.result(model, id)
      expect(response.images).toHaveLength(2)
      expect(response.images.map((img) => img.mediaType)).toEqual(["image/png", "image/png"])
      expect(response.images[0].inline()?.base64).toBe(PNG_B64)
      expect(response.usage).toMatchObject({
        inputTokens: 14,
        nonCachedInputTokens: 12,
        cacheReadInputTokens: 2,
        outputTokens: 1274,
        reasoningTokens: 154,
        totalTokens: 1288,
        image: { output: { tokens: 1120 } },
      })
      expect(response.native).toEqual({
        google: {
          interactionId: id,
          model: "paper-volcano-eap",
          status: "completed",
          text: "Here are the two layers.",
        },
      })
    }).pipe(Effect.provide(layer((input) => Effect.succeed(json(input, completed))))),
  )

  it.effect("downloads a Files API image URI with the API key and keeps non-HTTP URIs as provider refs", () => {
    const calls: Array<Call> = []
    const uri = "https://google.test/v1beta/files/img-out:download?alt=media"
    return Effect.gen(function* () {
      const response = yield* ai.image.result(model, id)
      expect(response.images).toHaveLength(2)
      expect(response.images[0].source).toEqual({ type: "url", url: uri, mediaType: "image/png" })
      expect(response.images[1].source).toEqual({
        type: "ref",
        provider: "google",
        id: "gs://bucket/layer1.png",
        mediaType: "image/png",
      })
      expect([...(yield* ai.bytes(response.images[0]))]).toEqual([1, 2, 3])
      expect(calls[1].headers.get("x-goog-api-key")).toBe("test")
    }).pipe(
      Effect.provide(
        layer((input) =>
          observe(calls, input).pipe(
            Effect.map(() =>
              input.request.url === uri
                ? input.respond(Uint8Array.from([1, 2, 3]), { headers: { "content-type": "image/png" } })
                : json(input, {
                    id,
                    status: "completed",
                    steps: [
                      {
                        type: "model_output",
                        content: [
                          { type: "image", mime_type: "image/png", uri },
                          { type: "image", mime_type: "image/png", uri: "gs://bucket/layer1.png" },
                        ],
                      },
                    ],
                  }),
            ),
          ),
        ),
      ),
    )
  })

  it.effect("polls under TestClock for generate and stream", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const events = yield* settle(
        Stream.runCollect(ai.image.stream({ model, prompt: "Layers" }, { poll: { interval: "5 seconds" } })),
        10,
      ).pipe(
        Effect.provide(
          layer((input) =>
            observe(calls, input).pipe(
              Effect.map(({ call, nth }) => {
                if (call.method === "POST") return json(input, started)
                return json(input, nth === 1 ? started : completed)
              }),
            ),
          ),
        ),
      )
      expect(events.map((event) => event.type)).toEqual(["generation-progress", "image", "image", "finish"])
      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual([
        "POST https://google.test/v1beta/interactions",
        `GET https://google.test/v1beta/interactions/${id}`,
        `GET https://google.test/v1beta/interactions/${id}`,
        `GET https://google.test/v1beta/interactions/${id}`,
      ])
    }),
  )

  for (const terminal of [
    {
      body: { id, status: "in_progress" },
      tag: "JobIncomplete",
      message: `Google Interactions Images generation ${id} has not finished; await it before reading the result`,
    },
    {
      body: {
        id,
        status: "failed",
        errors: [{ code: "type.googleapis.com/INVALID_ARGUMENT", message: "transparent requires image/png." }],
      },
      tag: "InvalidRequest",
      message: "Google Interactions Images generation failed (INVALID_ARGUMENT): transparent requires image/png.",
    },
    {
      body: { id, status: "failed", errors: [{ code: "permission-denied", message: "Forbidden." }] },
      tag: "Authentication",
      message: "Google Interactions Images generation failed (PERMISSION_DENIED): Forbidden.",
    },
    {
      body: { id, status: "failed", errors: [{ code: "resource-exhausted", message: "Slow down." }] },
      tag: "RateLimit",
      message: "Google Interactions Images generation failed (RESOURCE_EXHAUSTED): Slow down.",
    },
    {
      body: { id, status: "failed", errors: [{ code: "SAFETY", message: "Blocked." }] },
      tag: "ContentFilter",
      message: "Google Interactions Images generation failed (SAFETY): Blocked.",
    },
    {
      body: { id, status: "failed" },
      tag: "Provider",
      message: "Google Interactions Images generation failed",
    },
    {
      body: { id, status: "cancelled" },
      tag: "JobIncomplete",
      message: `Google Interactions Images generation ${id} was cancelled`,
    },
    {
      body: { id, status: "completed", steps: [], errors: [{ code: "PROHIBITED_CONTENT", message: "No." }] },
      tag: "ContentFilter",
      message: "Google Interactions Images withheld its images: No.",
    },
    {
      body: {
        id,
        status: "completed",
        steps: [{ type: "model_output", content: [{ type: "text", text: "I cannot draw that." }] }],
      },
      tag: "InvalidOutput",
      message: "Google Interactions Images completed without an image: I cannot draw that.",
    },
  ])
    it.effect(`fails the result of a ${terminal.body.status} interaction as ${terminal.tag}`, () =>
      Effect.gen(function* () {
        const error = yield* ai.image.result(model, id).pipe(Effect.flip)
        expect(error.reason._tag).toBe(terminal.tag)
        expect(error.message).toBe(terminal.message)
      }).pipe(Effect.provide(layer((input) => Effect.succeed(json(input, terminal.body))))),
    )

  it.effect("cancels through the interaction cancel endpoint", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      yield* ai.image
        .cancel(model, id)
        .pipe(
          Effect.provide(
            layer((input) =>
              observe(calls, input).pipe(Effect.map(() => json(input, { id, status: "cancelled" }))),
            ),
          ),
        )
      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual([
        `POST https://google.test/v1beta/interactions/${id}/cancel`,
      ])
    }),
  )
})

// ---------------------------------------------------------------------------
// Vertex & catalog selection
// ---------------------------------------------------------------------------

describe("Google Vertex Interactions Images & catalog selection", () => {
  it.effect("routes Vertex project and Express Mode endpoints and emits vertex metadata", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const vertexModel = GoogleVertex.googleVertex({
        accessToken: "vertex-token",
        project: "vertex-project",
        location: "global",
      }).image("gemini-nano-banana-3", { api: "google-interactions-images" })

      const job = yield* ai.image
        .start({
          model: vertexModel,
          prompt: "Upscale",
          images: [Media.ref("google-vertex", "gs://my-bucket/in.png", "image/png")],
          native: { response_format: { delivery: "uri", gcs_uri: "gs://my-bucket/out/" } },
        })
        .pipe(Effect.provide(layer((input) => observe(calls, input).pipe(Effect.map(() => json(input, started))))))
      expect(job).toEqual({ id })
      expect(calls[0].url).toBe("https://aiplatform.googleapis.com/v1beta1/projects/vertex-project/locations/global/interactions")
      expect(calls[0].headers.get("authorization")).toBe("Bearer vertex-token")
      expect(JSON.parse(calls[0].body).input[0]).toEqual({
        type: "image",
        uri: "gs://my-bucket/in.png",
        mime_type: "image/png",
      })

      const result = yield* ai.image
        .result(vertexModel, id)
        .pipe(Effect.provide(layer((input) => Effect.succeed(json(input, completed)))))
      expect(result.native).toEqual({
        vertex: {
          interactionId: id,
          model: "paper-volcano-eap",
          status: "completed",
          text: "Here are the two layers.",
        },
      })
      expect(result.usage?.native).toHaveProperty("vertex")

      const expressModel = GoogleVertex.googleVertex({ apiKey: "vertex-key" }).image("gemini-nano-banana-3", {
        api: "google-interactions-images",
      })
      expect(expressModel.api.baseURL).toBe("https://aiplatform.googleapis.com/v1beta1/locations/global")
      const euModel = GoogleVertex.googleVertex({
        accessToken: "vertex-token",
        project: "vertex-project",
        location: "eu",
      }).image("gemini-nano-banana-3", { api: "google-interactions-images" })
      expect(euModel.api.baseURL).toBe(
        "https://aiplatform.eu.rep.googleapis.com/v1beta1/projects/vertex-project/locations/eu",
      )
    }),
  )

  test("defaults image models to the API named by the provider's catalog while allowing explicit overrides", () => {
    const provider = Provider.make({
      id: "google",
      baseURL: "https://google.test/v1beta",
      apis: { image: [GoogleImages.api, GoogleInteractionsImages.api] },
      catalog: {
        "google-interactions-images": {
          "paper-volcano-eap": {},
        },
      },
    })()
    expect(provider.image("paper-volcano-eap").api.name).toBe("google-interactions-images")
    expect(provider.image("gemini-3.1-flash-image").api.name).toBe("google-images")
    expect(provider.image("paper-volcano-eap", { api: "google-images" }).api.name).toBe("google-images")
    expect(provider.image("gemini-nano-banana-3", { api: "google-interactions-images" }).api.name).toBe(
      "google-interactions-images",
    )
  })
})