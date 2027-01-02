import { describe, expect } from "bun:test"
import { Duration, Effect, Fiber, Layer, Queue, Stream } from "effect"
import * as TestClock from "effect/testing/TestClock"
import { AI, AIError, Media, ai } from "../src/effect.js"
import { XAI } from "../src/providers/xai.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, json, observe, settle, watchSleeps, type Call, type HandlerInput } from "./lib/http.js"

const layer = (handler: Parameters<typeof dynamicResponse>[0]) =>
  AI.layer.pipe(Layer.provideMerge(dynamicResponse(handler)))

const xai = XAI.xai({ apiKey: "test", baseURL: "https://xai.test/v1" })
const model = xai.video("grok-imagine-video-1.5", { api: "xai-video" })
const done = { status: "done", video: { url: "https://vidgen.x.ai/out.mp4" } }

// ---------------------------------------------------------------------------
// start
// ---------------------------------------------------------------------------

describe("ai.video.start / xAI", () => {
  it.effect("maps the request onto xAI's body and returns the job without polling", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const job = yield* ai.video
        .start({
          model,
          prompt: "Make the water crash down",
          start: Media.image(Media.fromDataUrl("data:image/png;base64,AQID")),
          end: "https://example.test/last.png",
          references: [
            Media.ref("xai", "file_1"),
            Media.url("https://example.test/voice.mp3", { mediaType: "audio/mpeg" }),
          ],
          duration: 10,
          aspect: "16:9",
          resolution: "720p",
          sound: false,
          native: { future_option: true },
          http: { headers: { "x-request": "yes" }, query: { trace: "1" } },
        })
        .pipe(
          Effect.provide(
            layer((input) =>
              Effect.gen(function* () {
                const { call } = yield* observe(calls, input)
                expect(call.headers.get("authorization")).toBe("Bearer test")
                expect(call.headers.get("x-request")).toBe("yes")
                return json(input, { request_id: "req_1" })
              }),
            ),
          ),
        )
      expect(job).toEqual({ id: "req_1" })
      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual([
        "POST https://xai.test/v1/videos/generations?trace=1",
      ])
      expect(JSON.parse(calls[0].body)).toEqual({
        model: "grok-imagine-video-1.5",
        prompt: "Make the water crash down",
        image: { url: "data:image/png;base64,AQID" },
        last_frame: { url: "https://example.test/last.png" },
        reference_images: [{ file_id: "file_1" }],
        reference_audios: [{ url: "https://example.test/voice.mp3" }],
        duration: 10,
        aspect_ratio: "16:9",
        resolution: "720p",
        generate_audio: false,
        future_option: true,
      })
    }),
  )

  it.effect("leaves aspect out for auto when a start image sets the shape, and sends it otherwise", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      yield* Effect.gen(function* () {
        yield* ai.video.start({ model, prompt: "x", start: "https://example.test/first.png", aspect: "auto" })
        yield* ai.video.start({ model, prompt: "x", aspect: "auto" })
      }).pipe(
        Effect.provide(
          layer((input) => observe(calls, input).pipe(Effect.map(() => json(input, { request_id: "req_1" })))),
        ),
      )
      expect(calls.map((call) => JSON.parse(call.body).aspect_ratio)).toEqual([undefined, "auto"])
    }),
  )

  it.effect("sends a native source video to edits or extensions through native.mode", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const video = { url: "https://example.test/in.mp4" }
      yield* Effect.gen(function* () {
        yield* ai.video.start({ model, prompt: "brighter", native: { mode: "edit", video } })
        yield* ai.video.start({ model, prompt: "keep going", native: { mode: "extend", video } })
      }).pipe(
        Effect.provide(
          layer((input) => observe(calls, input).pipe(Effect.map(() => json(input, { request_id: "req_2" })))),
        ),
      )
      expect(calls.map((call) => call.url)).toEqual([
        "https://xai.test/v1/videos/edits",
        "https://xai.test/v1/videos/extensions",
      ])
      expect(calls.map((call) => JSON.parse(call.body))).toEqual([
        { model: "grok-imagine-video-1.5", prompt: "brighter", video },
        { model: "grok-imagine-video-1.5", prompt: "keep going", video },
      ])
    }),
  )

  it.effect("rejects reference videos, which xAI has no field for, before sending", () =>
    Effect.gen(function* () {
      const error = yield* ai.video
        .start({
          model,
          prompt: "x",
          references: [Media.url("https://example.test/motion.mp4", { mediaType: "video/mp4" })],
        })
        .pipe(Effect.flip)
      expect(error.reason._tag).toBe("Unsupported")
      expect(error.message).toBe("grok-imagine-video-1.5 does not support reference video input")
    }).pipe(Effect.provide(layer(() => Effect.die("an unsupported reference reached the network")))),
  )

  it.effect("rejects start and end frames that are known not to be images before sending", () =>
    Effect.gen(function* () {
      const video = yield* ai.video.start({ model, prompt: "x", start: "data:video/mp4;base64,AAAA" }).pipe(Effect.flip)
      expect(video.reason._tag).toBe("InvalidRequest")
      expect(video.message).toContain("expected an image, got video/mp4")
      const audio = yield* ai.video
        .start({ model, prompt: "x", end: Media.url("https://example.test/a.mp3", { mediaType: "audio/mpeg" }) })
        .pipe(Effect.flip)
      expect(audio.reason._tag).toBe("InvalidRequest")
    }).pipe(Effect.provide(layer(() => Effect.die("a non-image frame reached the network")))),
  )

  it.effect("Media.image throws a typed AIError for a known non-image", () =>
    Effect.sync(() => {
      expect(() => Media.image("data:video/mp4;base64,AAAA")).toThrow(AIError)
      expect(() => Media.image("data:video/mp4;base64,AAAA")).toThrow("expected an image, got video/mp4")
    }),
  )

  it.effect("sends frames whose type it can't tell, like URLs and provider file references", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      yield* ai.video
        .start({ model, prompt: "x", start: "https://example.test/frame?id=7", end: Media.ref("xai", "file_1") })
        .pipe(
          Effect.provide(
            layer((input) => observe(calls, input).pipe(Effect.map(() => json(input, { request_id: "r" })))),
          ),
        )
      expect(JSON.parse(calls[0].body)).toMatchObject({
        image: { url: "https://example.test/frame?id=7" },
        last_frame: { file_id: "file_1" },
      })
    }),
  )

  it.effect("rejects durations that aren't positive seconds before sending", () =>
    Effect.gen(function* () {
      for (const duration of [0, -1, Number.POSITIVE_INFINITY]) {
        const error = yield* ai.video.start({ model, prompt: "x", duration }).pipe(Effect.flip)
        expect(error.reason._tag).toBe("InvalidRequest")
      }
    }).pipe(Effect.provide(layer(() => Effect.die("an invalid request reached the network")))),
  )

  it.effect("never retries a failed submit", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const error = yield* ai.video
        .start({ model, prompt: "x" })
        .pipe(
          Effect.flip,
          Effect.provide(layer((input) => observe(calls, input).pipe(Effect.map(() => failure(input, 503))))),
        )
      expect(error.reason._tag).toBe("Provider")
      expect(calls.map((call) => call.method)).toEqual(["POST"])
    }),
  )
})

// ---------------------------------------------------------------------------
// status, result, cancel
// ---------------------------------------------------------------------------

describe("ai.video.status / result / cancel", () => {
  it.effect("reads one status per call by job ID", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const statuses = yield* Effect.gen(function* () {
        const job = yield* ai.video.start({ model, prompt: "x" })
        return [yield* ai.video.status(model, job.id), yield* ai.video.status(model, job.id)]
      }).pipe(
        Effect.provide(
          layer((input) =>
            Effect.gen(function* () {
              const { call, nth } = yield* observe(calls, input)
              if (call.method === "POST") return json(input, { request_id: "req_1" })
              return nth === 1 ? json(input, { status: "pending", progress: 40 }) : json(input, done)
            }),
          ),
        ),
      )
      expect(statuses).toEqual([{ status: "running", progress: 0.4 }, { status: "completed" }])
      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual([
        "POST https://xai.test/v1/videos/generations",
        "GET https://xai.test/v1/videos/req_1",
        "GET https://xai.test/v1/videos/req_1",
      ])
    }),
  )

  it.effect("parses optional segment render progress and accepts completed status", () =>
    Effect.gen(function* () {
      const running = yield* ai.video.status(model, "req_1").pipe(
        Effect.provide(
          layer((input) =>
            Effect.succeed(
              json(input, {
                status: "pending",
                progress: 43.5,
                window: 2,
                total_windows: 5,
                rendered_s: 13,
                eta_s: 82,
                phase: "refining",
                refine_step: 2,
                refine_total: 4,
                preview_urls: ["https://video.test/window-1.mp4", "https://video.test/window-2.mp4"],
              }),
            ),
          ),
        ),
      )
      expect(running).toEqual({
        status: "running",
        progress: 0.435,
        window: 2,
        totalWindows: 5,
        renderedSeconds: 13,
        etaSeconds: 82,
        phase: "refining",
        refineStep: 2,
        refineTotal: 4,
        previewUrls: ["https://video.test/window-1.mp4", "https://video.test/window-2.mp4"],
      })
      const completed = yield* ai.video
        .status(model, "req_1")
        .pipe(Effect.provide(layer((input) => Effect.succeed(json(input, { status: "completed", video: done.video })))))
      expect(completed).toEqual({ status: "completed" })
    }),
  )

  it.effect("encodes the job ID into the request path", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      yield* ai.video
        .status(model, "../files?x=1")
        .pipe(Effect.provide(layer((input) => observe(calls, input).pipe(Effect.map(() => json(input, done))))))
      expect(calls.map((call) => call.url)).toEqual(["https://xai.test/v1/videos/..%2Ffiles%3Fx%3D1"])
    }),
  )

  it.effect("returns the finished video as an expiring URL with xAI metadata", () =>
    Effect.gen(function* () {
      const response = yield* ai.video.result(model, "req_1")
      expect(response.videos[0].source).toEqual({
        type: "url",
        url: "https://vidgen.x.ai/out.mp4",
        mediaType: "video/mp4",
      })
      expect(response.videos[0].info).toEqual({ durationSeconds: 10 })
      expect(response.native).toEqual({
        xai: { requestId: "req_1", model: "grok-imagine-video-1.5", respectModeration: true },
      })
    }).pipe(
      Effect.provide(
        layer((input) =>
          Effect.succeed(
            json(input, {
              status: "done",
              video: { url: "https://vidgen.x.ai/out.mp4", duration: 10, respect_moderation: true },
              model: "grok-imagine-video-1.5",
            }),
          ),
        ),
      ),
    ),
  )

  it.effect("does not attribute custom-hosted video model errors to xAI", () =>
    Effect.gen(function* () {
      const custom = XAI.xai({ apiKey: "test", baseURL: "https://gateway.test/xai/v1" }).video("custom-video", {
        api: "xai-video",
      })
      const refErr = yield* ai.video
        .start({
          model: custom,
          prompt: "x",
          references: [Media.url("https://example.test/motion.mp4", { mediaType: "video/mp4" })],
        })
        .pipe(Effect.flip, Effect.provide(layer(() => Effect.die("should not send"))))
      expect(refErr.message).toBe("custom-video does not support reference video input")
      expect(refErr.message.toLowerCase()).not.toContain("xai")

      const pendingErr = yield* ai.video
        .result(custom, "req_1")
        .pipe(
          Effect.flip,
          Effect.provide(layer((input) => Effect.succeed(json(input, { status: "pending", progress: 40 })))),
        )
      expect(pendingErr.message).toBe("Video generation req_1 has not finished; await it before reading the result")
      expect(pendingErr.message.toLowerCase()).not.toContain("xai")

      const failErr = yield* ai.video
        .result(custom, "req_1")
        .pipe(
          Effect.flip,
          Effect.provide(layer((input) => Effect.succeed(json(input, { status: "failed", error: { message: "boom" } })))),
        )
      expect(failErr.message).toBe("Video generation failed: boom")
      expect(failErr.message.toLowerCase()).not.toContain("xai")

      const expiredErr = yield* ai.video
        .result(custom, "req_1")
        .pipe(Effect.flip, Effect.provide(layer((input) => Effect.succeed(json(input, { status: "expired" })))))
      expect(expiredErr.message).toBe("Video generation req_1 expired")
      expect(expiredErr.message.toLowerCase()).not.toContain("xai")

      const modErr = yield* ai.video
        .result(custom, "req_1")
        .pipe(
          Effect.flip,
          Effect.provide(layer((input) => Effect.succeed(json(input, { status: "done", video: { respect_moderation: false } })))),
        )
      expect(modErr.message).toBe("Video was withheld for moderation")
      expect(modErr.message.toLowerCase()).not.toContain("xai")

      const emptyErr = yield* ai.video
        .result(custom, "req_1")
        .pipe(Effect.flip, Effect.provide(layer((input) => Effect.succeed(json(input, { status: "done", video: {} })))))
      expect(emptyErr.message).toBe("Video generation completed without a video URL")
      expect(emptyErr.message.toLowerCase()).not.toContain("xai")
    }),
  )

  it.effect("fails a result read before the job finishes", () =>
    Effect.gen(function* () {
      const error = yield* ai.video.result(model, "req_1").pipe(Effect.flip)
      expect(error.reason._tag).toBe("JobIncomplete")
      expect(error.message).toBe("Video generation req_1 has not finished; await it before reading the result")
      expect(error.reason.body).toBe(JSON.stringify({ status: "pending", progress: 40 }))
    }).pipe(Effect.provide(layer((input) => Effect.succeed(json(input, { status: "pending", progress: 40 }))))),
  )

  for (const terminal of [
    {
      body: { status: "failed", error: { code: "invalid_argument", message: "Prompt cannot be empty." } },
      tag: "InvalidRequest",
      message: "Video generation failed (invalid_argument): Prompt cannot be empty.",
    },
    {
      body: { status: "failed", error: { code: "failed_precondition", message: "Extension is not supported." } },
      tag: "InvalidRequest",
      message: "Video generation failed (failed_precondition): Extension is not supported.",
    },
    {
      body: {
        status: "failed",
        error: { code: "imagine:content-moderated", message: "Generated video rejected by content moderation." },
      },
      tag: "ContentFilter",
      message:
        "Video generation failed (imagine:content-moderated): Generated video rejected by content moderation.",
    },
    {
      body: { status: "failed", error: { code: "permission_denied", message: "Team lacks access." } },
      tag: "Authentication",
      message: "Video generation failed (permission_denied): Team lacks access.",
    },
    {
      body: { status: "failed", error: { code: "service_unavailable", message: "Overloaded." } },
      tag: "Provider",
      message: "Video generation failed (service_unavailable): Overloaded.",
    },
    {
      body: { status: "failed", error: { code: "constructor", message: "Future code." } },
      tag: "Provider",
      message: "Video generation failed (constructor): Future code.",
    },
    { body: { status: "expired" }, tag: "JobIncomplete", message: "Video generation req_1 expired" },
  ]) {
    it.effect(
      `fails the result of ${terminal.body.error?.code ?? terminal.body.status} jobs with the provider body`,
      () =>
        Effect.gen(function* () {
          const error = yield* ai.video.result(model, "req_1").pipe(Effect.flip)
          expect(error.reason._tag).toBe(terminal.tag)
          expect(error.message).toBe(terminal.message)
          expect(error.reason.body).toBe(JSON.stringify(terminal.body))
        }).pipe(Effect.provide(layer((input) => Effect.succeed(json(input, terminal.body))))),
    )
  }

  it.effect("returns moderated results and fails withheld videos as a content policy failure", () =>
    Effect.gen(function* () {
      const flagged = yield* ai.video
        .result(model, "req_1")
        .pipe(
          Effect.provide(
            layer((input) =>
              Effect.succeed(
                json(input, { status: "done", video: { url: "https://vidgen.x.ai/o.mp4", respect_moderation: false } }),
              ),
            ),
          ),
        )
      expect(flagged.native).toEqual({ xai: { requestId: "req_1", respectModeration: false } })
      for (const video of [{ respect_moderation: false }, { url: "", respect_moderation: false }]) {
        const withheld = yield* ai.video
          .result(model, "req_1")
          .pipe(Effect.flip, Effect.provide(layer((input) => Effect.succeed(json(input, { status: "done", video })))))
        expect(withheld.reason._tag).toBe("ContentFilter")
      }
    }),
  )

  it.effect("sends DELETE /videos/:id on cancel and treats expired with phase=cancelled as cancelled", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      yield* ai.video.cancel(model, "req_1").pipe(
        Effect.provide(
          layer((input) =>
            Effect.gen(function* () {
              yield* observe(calls, input)
              return json(input, { request_id: "req_1", status: "expired", phase: "cancelled" })
            }),
          ),
        ),
      )
      expect(calls).toHaveLength(1)
      expect(calls[0]!.method).toBe("DELETE")
      expect(calls[0]!.url).toContain("/videos/req_1")

      const cancelled = yield* ai.video
        .status(model, "req_1")
        .pipe(Effect.provide(layer((input) => Effect.succeed(json(input, { status: "expired", phase: "cancelled" })))))
      expect(cancelled).toEqual({ status: "cancelled" })

      const expired = yield* ai.video
        .status(model, "req_1")
        .pipe(Effect.provide(layer((input) => Effect.succeed(json(input, { status: "expired" })))))
      expect(expired).toEqual({ status: "expired" })
    }),
  )
})

// ---------------------------------------------------------------------------
// generate, stream
// ---------------------------------------------------------------------------

const polled = (calls: Array<Call>) =>
  layer((input) =>
    Effect.gen(function* () {
      const { call, nth } = yield* observe(calls, input)
      if (call.method === "POST") return json(input, { request_id: "req_1" })
      return nth === 1 ? json(input, { status: "pending", progress: 40 }) : json(input, done)
    }),
  )

describe("ai.video.generate / stream", () => {
  it.effect("generate submits, polls the job until it finishes, then reads the result", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const response = yield* settle(
        ai.video.generate({ model, prompt: "x" }, { poll: { interval: "1 second" } }),
        5,
      ).pipe(Effect.provide(polled(calls)))
      expect(response.videos.map((video) => video.source)).toMatchObject([{ type: "url", url: done.video.url }])
      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual([
        "POST https://xai.test/v1/videos/generations",
        "GET https://xai.test/v1/videos/req_1",
        "GET https://xai.test/v1/videos/req_1",
        "GET https://xai.test/v1/videos/req_1",
      ])
    }),
  )

  it.effect("stream emits progress, then each video and finish", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const events = yield* settle(
        Stream.runCollect(ai.video.stream({ model, prompt: "x" }, { poll: { interval: "1 second" } })),
        5,
      ).pipe(Effect.provide(polled(calls)))
      expect(events.map((event) => event.type)).toEqual(["generation-progress", "video", "finish"])
      expect(events[0]).toEqual({ type: "generation-progress", id: "req_1", progress: 0.4 })
      expect(calls).toHaveLength(4)
    }),
  )

  it.effect("generate fails with a Timeout reason when the job outlives poll.timeout", () =>
    Effect.gen(function* () {
      const error = yield* settle(
        ai.video.generate({ model, prompt: "x" }, { poll: { interval: "1 second", timeout: "3 seconds" } }),
        5,
      ).pipe(
        Effect.flip,
        Effect.provide(
          layer((input) =>
            Effect.succeed(
              input.request.method === "POST"
                ? json(input, { request_id: "req_1" })
                : json(input, { status: "pending" }),
            ),
          ),
        ),
      )
      expect(error.reason._tag).toBe("Timeout")
    }),
  )
})

// ---------------------------------------------------------------------------
// Transient read failures
// ---------------------------------------------------------------------------

const failure = (input: HandlerInput, status: number, headers?: Record<string, string>) =>
  json(input, { error: `HTTP ${status}` }, { status, headers })

describe("ai.video / transient read failures", () => {
  it.effect("retries a 503 status read and a 503 result read", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const response = yield* settle(
        Effect.gen(function* () {
          expect(yield* ai.video.status(model, "req_1")).toEqual({ status: "completed" })
          return yield* ai.video.result(model, "req_1")
        }),
        5,
      ).pipe(
        Effect.provide(
          layer((input) =>
            Effect.gen(function* () {
              const { nth } = yield* observe(calls, input)
              // 1: status fails, 2: status succeeds, 3: result fails, 4: result succeeds.
              return nth === 1 || nth === 3 ? failure(input, 503) : json(input, done)
            }),
          ),
        ),
      )
      expect(response.videos[0].source).toMatchObject({ type: "url", url: "https://vidgen.x.ai/out.mp4" })
      expect(calls).toHaveLength(4)
    }),
  )

  it.effect("waits for a 429 retry-after before reading the status again", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const watched = yield* watchSleeps(
        ai.video.status(model, "req_1").pipe(
          Effect.provide(
            layer((input) =>
              Effect.gen(function* () {
                const { nth } = yield* observe(calls, input)
                return nth === 1 ? failure(input, 429, { "retry-after": "10" }) : json(input, done)
              }),
            ),
          ),
        ),
      )
      // The request's own timeout sleeps too; wait for the retry-after one.
      yield* Queue.take(watched.sleeps).pipe(Effect.repeat({ until: (slept) => Duration.toSeconds(slept) === 10 }))
      yield* TestClock.adjust("9 seconds")
      expect(calls).toHaveLength(1)
      yield* TestClock.adjust("1 second")
      expect(yield* Fiber.join(watched.fiber)).toEqual({ status: "completed" })
      expect(calls).toHaveLength(2)
    }),
  )

  it.effect("fails a 400 status read without retrying", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const error = yield* ai.video
        .status(model, "req_1")
        .pipe(
          Effect.flip,
          Effect.provide(layer((input) => observe(calls, input).pipe(Effect.map(() => failure(input, 400))))),
        )
      expect(error.reason._tag).toBe("InvalidRequest")
      expect(calls).toHaveLength(1)
    }),
  )
})

// ---------------------------------------------------------------------------
// Media streaming
// ---------------------------------------------------------------------------

describe("ai.media.chunks", () => {
  it.effect("streams a URL asset's bytes from the network with its download headers", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const asset = Media.url("https://vidgen.x.ai/out.mp4", { mediaType: "video/mp4", headers: { "x-key": "k" } })
      const chunks = yield* ai.media
        .chunks(asset)
        .pipe(
          Stream.runCollect,
          Effect.provide(
            dynamicResponse((input) =>
              observe(calls, input).pipe(Effect.map(() => input.respond(new Uint8Array([1, 2, 3])))),
            ),
          ),
        )
      expect(new Uint8Array(chunks.flatMap((chunk) => [...chunk]))).toEqual(new Uint8Array([1, 2, 3]))
      expect(calls[0].headers.get("x-key")).toBe("k")
    }),
  )

  it.effect("streams inline bytes without a request", () =>
    Effect.gen(function* () {
      const chunks = yield* ai.media.chunks(Media.bytes(new Uint8Array([4, 5]), "video/mp4")).pipe(Stream.runCollect)
      expect(chunks).toEqual([new Uint8Array([4, 5])])
    }).pipe(Effect.provide(dynamicResponse(() => Effect.die("inline bytes reached the network")))),
  )
})
