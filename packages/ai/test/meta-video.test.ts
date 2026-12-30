import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { AI, Media, ai } from "../src/effect.js"
import { Meta } from "../src/providers/meta.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, json, observe, type Call, type HandlerInput } from "./lib/http.js"

const layer = (handler: Parameters<typeof dynamicResponse>[0]) =>
  AI.layer.pipe(Layer.provideMerge(dynamicResponse(handler)))

const model = Meta.meta({ apiKey: "test", baseURL: "https://meta.test/v1" }).video("muse-video-2.0", {
  api: "meta-video",
})
const id = "video_abc"
const started = (input: HandlerInput) =>
  json(input, { type: "video", id, object: "video", model: "muse-video-2.0", status: "queued", progress: 0 })

const record = (calls: Array<Call>) => layer((input) => observe(calls, input).pipe(Effect.map(() => started(input))))

describe("ai.video.start / Meta", () => {
  it.effect("sends the start image first among the references, each kind in its own list", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const job = yield* ai.video
        .start({
          model,
          prompt: "@Image1 walks into @Image2 to the beat of @Audio1, moving like @Video1",
          start: Media.image(Media.fromDataUrl("data:image/png;base64,AQID")),
          references: [
            "https://example.test/bar.png",
            Media.ref("meta", "file-img", "image/png"),
            Media.url("https://example.test/motion.mp4", { mediaType: "video/mp4" }),
            Media.ref("meta", "video_prev", "video/mp4"),
            Media.url("https://example.test/voice.mp3", { mediaType: "audio/mpeg" }),
          ],
          duration: 6,
          aspect: "9:16",
          resolution: "720p",
          native: { previous_video: { video_id: "video_before" }, safety_identifier: "user-1" },
        })
        .pipe(Effect.provide(record(calls)))
      expect(job).toEqual({ id })
      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual(["POST https://meta.test/v1/videos"])
      expect(calls[0].headers.get("authorization")).toBe("Bearer test")
      expect(JSON.parse(calls[0].body)).toEqual({
        model: "muse-video-2.0",
        prompt: "@Image1 walks into @Image2 to the beat of @Audio1, moving like @Video1",
        reference_images: [
          { image_url: "data:image/png;base64,AQID" },
          { image_url: "https://example.test/bar.png" },
          { file_id: "file-img" },
        ],
        reference_videos: [{ video_url: "https://example.test/motion.mp4" }, { video_id: "video_prev" }],
        reference_audios: [{ audio_url: "https://example.test/voice.mp3" }],
        duration: 6,
        ratio: "9:16",
        resolution: "720p",
        previous_video: { video_id: "video_before" },
        safety_identifier: "user-1",
      })
    }),
  )

  it.effect("rejects an end frame and a silent video before sending", () =>
    Effect.gen(function* () {
      const end = yield* ai.video.start({ model, prompt: "x", end: "https://example.test/last.png" }).pipe(Effect.flip)
      expect(end.reason._tag).toBe("Unsupported")
      const silent = yield* ai.video.start({ model, prompt: "x", sound: false }).pipe(Effect.flip)
      expect(silent.reason._tag).toBe("Unsupported")
    }).pipe(Effect.provide(layer(() => Effect.die("an unsupported request reached the network")))),
  )

  it.effect("starts from OpenCode's create answer, which carries only the id and status", () =>
    Effect.gen(function* () {
      const job = yield* ai.video.start({ model, prompt: "x" })
      expect(job).toEqual({ id })
    }).pipe(
      Effect.provide(
        layer((input) => Effect.succeed(json(input, { type: "video", id, object: "video", status: "queued" }))),
      ),
    ),
  )
})

describe("ai.video.status / result / Meta", () => {
  it.effect("maps Meta statuses", () =>
    Effect.gen(function* () {
      const statuses = yield* Effect.forEach(["queued", "in_progress", "completed", "failed"], (status) =>
        ai.video.status(model, id).pipe(Effect.provide(layer((input) => Effect.succeed(json(input, { id, status }))))),
      )
      expect(statuses).toEqual([
        { status: "running" },
        { status: "running" },
        { status: "completed" },
        expect.objectContaining({ status: "failed" }),
      ])
    }),
  )

  it.effect("downloads the content path with the API key and reads OpenCode's billing as the cost", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const gateway = Meta.meta({ apiKey: "zen", baseURL: "https://opencode.test/inference/meta/v1" }).video(
        "muse-video-2.0",
        { api: "meta-video" },
      )
      const response = yield* Effect.gen(function* () {
        const result = yield* ai.video.result(gateway, id)
        expect(yield* ai.media.bytes(result.videos[0])).toEqual(Uint8Array.from([1, 2, 3]))
        return result
      }).pipe(
        Effect.provide(
          layer((input) =>
            Effect.gen(function* () {
              const { call } = yield* observe(calls, input)
              if (call.url.endsWith("/content"))
                return input.respond(Uint8Array.from([1, 2, 3]), { headers: { "content-type": "video/mp4" } })
              return json(input, {
                type: "video",
                id,
                object: "video",
                status: "completed",
                progress: 100,
                completed_at: 1797478488,
                usage: { cost: 0.32, opencode: { tier: "pay" }, is_byok: false },
              })
            }),
          ),
        ),
      )
      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual([
        `GET https://opencode.test/inference/meta/v1/videos/${id}`,
        `GET https://opencode.test/inference/meta/v1/videos/${id}/content`,
      ])
      expect(calls[1].headers.get("authorization")).toBe("Bearer zen")
      expect(response.videos[0].source).toEqual({
        type: "url",
        url: `https://opencode.test/inference/meta/v1/videos/${id}/content`,
        mediaType: "video/mp4",
        expiresAt: (1797478488 + 30 * 24 * 60 * 60) * 1000,
      })
      expect(response.usage).toEqual({ cost: { usd: 0.32, source: "provider" } })
    }),
  )

  it.effect("reports Meta's metered seconds and the clip's size and length", () =>
    Effect.gen(function* () {
      const response = yield* ai.video.result(model, id)
      expect(response.videos[0].info).toEqual({ width: 720, height: 1280, durationSeconds: 6 })
      expect(response.usage).toEqual({ video: { input: { seconds: 5 }, output: { seconds: 6 } } })
      expect(response.native).toEqual({
        meta: {
          id,
          model: "muse-video-2.0",
          size: "720x1280",
          seconds: 6,
          usage: { output_video_seconds: 6, input_video_seconds: 5, input_images: 0 },
        },
      })
    }).pipe(
      Effect.provide(
        layer((input) =>
          Effect.succeed(
            json(input, {
              id,
              model: "muse-video-2.0",
              status: "completed",
              size: "720x1280",
              seconds: "6",
              usage: { output_video_seconds: 6, input_video_seconds: 5, input_images: 0 },
            }),
          ),
        ),
      ),
    ),
  )

  for (const terminal of [
    {
      error: { code: "content_policy_violation", message: "Blocked", retryable: false, block_reasons: [] },
      tag: "ContentFilter",
    },
    { error: { code: "invalid_request", message: "Bad video", retryable: false }, tag: "InvalidRequest" },
    { error: { code: "service_overloaded", message: "Busy", retryable: true }, tag: "Provider" },
  ])
    it.effect(`fails a ${terminal.error.code} job as ${terminal.tag}`, () =>
      Effect.gen(function* () {
        const error = yield* ai.video.result(model, id).pipe(Effect.flip)
        expect(error.reason._tag).toBe(terminal.tag)
        expect(error.message).toBe(`Meta Video generation failed (${terminal.error.code}): ${terminal.error.message}`)
      }).pipe(
        Effect.provide(layer((input) => Effect.succeed(json(input, { id, status: "failed", error: terminal.error })))),
      ),
    )
})
