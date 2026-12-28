import { describe, expect } from "bun:test"
import { Effect, Schedule } from "effect"
import { ai, Media, type ImageStatus } from "../../src/effect.js"
import { Google } from "../../src/providers/google.js"
import { dimensions } from "../lib/image.js"
import { recordedTests } from "../recorded-test.js"

// `paper-volcano-eap` requires EAP allowlist access (HTTP 404 on standard keys), so these cassettes record against
// `gemini-nano-banana-3`, Google's closest GA image model on `/v1beta/interactions`.
const model = Google.google({
  apiKey: process.env.GEMINI_API_KEY ?? "fixture",
}).image("gemini-nano-banana-3", { api: "interactions-images" })

const pollInterval = process.env.RECORD === "true" ? "3 seconds" : 0

const recorded = recordedTests({
  prefix: "google-interactions-images",
  provider: "google",
  protocol: "google-interactions-images",
  requires: ["GEMINI_API_KEY"],
})

describe("Google Interactions Images recorded", () => {
  recorded.effect(
    "generates an image",
    () =>
      Effect.gen(function* () {
        const job = yield* ai.image.start({
          model,
          prompt: "A simple flat blue circle centered on a plain white background.",
          aspect: "1:1",
          resolution: "1K",
          native: {
            response_format: { mime_type: "image/jpeg" },
            generation_config: { thinking_level: "minimal" },
          },
        })
        const observed: Array<ImageStatus> = []
        yield* ai.image.status(model, job.id).pipe(
          Effect.tap((status) => Effect.sync(() => observed.push(status))),
          Effect.repeat({
            schedule: Schedule.spaced(pollInterval),
            until: (status) => status.status !== "running",
          }),
        )
        expect(observed.at(-1)?.status).toBe("completed")

        const response = yield* ai.image.result(model, job.id)
        expect(response.images).toHaveLength(1)
        expect(response.images[0].mediaType).toBe("image/jpeg")
        expect(dimensions(yield* ai.media.bytes(response.images[0]))).toEqual({ width: 1024, height: 1024 })
        expect(response.usage?.image?.output?.tokens).toBeGreaterThan(0)
        expect(response.native?.google?.interactionId).toBe(job.id)
      }),
    { timeout: 5 * 60 * 1000 },
  )

  recorded.effect(
    "chains a stateful edit with previous_interaction_id",
    () =>
      Effect.gen(function* () {
        const first = yield* ai.image.generate(
          {
            model,
            prompt: "A simple flat red square centered on a plain white background.",
            aspect: "1:1",
            resolution: "1K",
            native: {
              store: true,
              response_format: { mime_type: "image/jpeg" },
              generation_config: { thinking_level: "minimal" },
            },
          },
          { poll: { interval: pollInterval } },
        )
        const firstId = first.native?.google?.interactionId
        expect(typeof firstId).toBe("string")

        const edited = yield* ai.image.generate(
          {
            model,
            prompt: "Turn the red square into a green triangle on the same plain white background.",
            aspect: "1:1",
            resolution: "1K",
            native: {
              previous_interaction_id: String(firstId),
              store: true,
              response_format: { mime_type: "image/jpeg" },
              generation_config: { thinking_level: "minimal" },
            },
          },
          { poll: { interval: pollInterval } },
        )
        expect(edited.images).toHaveLength(1)
        expect(edited.images[0].mediaType).toBe("image/jpeg")
        expect((yield* ai.media.bytes(edited.images[0])).length).toBeGreaterThan(0)
        expect(edited.native?.google?.interactionId).not.toBe(firstId)
      }),
    { timeout: 5 * 60 * 1000 },
  )

  recorded.effect(
    "edits an input image",
    () =>
      Effect.gen(function* () {
        const response = yield* ai.image.generate(
          {
            model,
            prompt:
              "Transform this minimal source into a bright orange sun icon with eight rounded rays on a pale blue background.",
            images: [
              Media.bytes(
                yield* Effect.promise(() => Bun.file("test/fixtures/images/edit-source.jpg").bytes()),
                "image/jpeg",
              ),
            ],
            aspect: "1:1",
            resolution: "1K",
            native: {
              response_format: { mime_type: "image/jpeg" },
              generation_config: { thinking_level: "minimal" },
            },
          },
          { poll: { interval: pollInterval } },
        )
        expect(response.images).toHaveLength(1)
        expect(response.images[0].mediaType).toBe("image/jpeg")
        expect(dimensions(yield* ai.media.bytes(response.images[0]))).toEqual({ width: 1024, height: 1024 })
        expect(response.usage?.image?.output?.tokens).toBeGreaterThan(0)
      }),
    { timeout: 5 * 60 * 1000 },
  )

  recorded.effect(
    "cancels a background generation",
    () =>
      Effect.gen(function* () {
        const job = yield* ai.image.start({
          model,
          prompt: "An intricate hand-drawn architectural cutaway of a lighthouse.",
          aspect: "1:1",
          resolution: "2K",
          native: {
            response_format: { mime_type: "image/jpeg" },
            generation_config: { thinking_level: "high" },
          },
        })
        yield* ai.image.cancel(model, job.id)
      }),
    { timeout: 2 * 60 * 1000 },
  )
})
