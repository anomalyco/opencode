import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { AI, Media, ai } from "../../src/effect.js"
import { Alibaba } from "../../src/providers/alibaba.js"
import { model as videoModel } from "../../src/providers/alibaba/videos.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, json, observe, type Call } from "../lib/http.js"

const layer = (handler: Parameters<typeof dynamicResponse>[0]) =>
  AI.layer.pipe(Layer.provideMerge(dynamicResponse(handler)))

const model = Alibaba.alibaba({ region: "ap-southeast-1", apiKey: "test" }).video("happywan")

const succeeded = {
  output: {
    task_id: "task-1",
    task_status: "SUCCEEDED",
    video_url: "https://oss.example/video.mp4",
    output_format: "mp4",
    orig_prompt: "a white cat",
    actual_prompt: "a white cat on a sunny balcony",
    end_time: "2026-12-28 10:00:05.000",
  },
  usage: {
    duration: 8,
    input_video_duration: 3,
    output_video_duration: 5,
    ratio: "16:9",
    SR: 720,
  },
  request_id: "poll-2",
}

describe("Alibaba Video", () => {
  it.effect("submits with X-DashScope-Async on POST only and maps frames, references, and options", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const response = yield* ai.video
        .generate(
          {
            model,
            prompt: "a white cat sunning on a balcony",
            start: Media.url("https://example.test/first.png"),
            end: Media.url("https://example.test/last.png"),
            references: [
              Media.url("https://example.test/style.png", { mediaType: "image/png" }),
              Media.url("https://example.test/clip.mp4", { mediaType: "video/mp4" }),
              Media.url("https://example.test/sound.wav", { mediaType: "audio/wav" }),
            ],
            aspect: "auto",
            resolution: "720p",
            duration: 5,
            sound: true,
            native: {
              seed: 7,
              negativePrompt: "blurry",
              promptExtend: true,
              watermark: false,
              referenceTaskType: "auto",
              future_option: 1,
            },
            http: { headers: { "x-request": "yes" } },
          },
          { poll: { interval: "1 millis" } },
        )
        .pipe(
          Effect.provide(
            layer((input) =>
              Effect.gen(function* () {
                const { call } = yield* observe(calls, input)
                if (calls.length === 1) {
                  expect(call.headers.get("authorization")).toBe("Bearer test")
                  expect(call.headers.get("x-dashscope-async")).toBe("enable")
                  expect(call.headers.get("x-request")).toBe("yes")
                  return json(input, { output: { task_id: "task-1", task_status: "PENDING" }, request_id: "submit-1" })
                }
                expect(call.headers.get("x-dashscope-async")).toBeNull()
                expect(call.headers.get("x-request")).toBe("yes")
                return json(input, succeeded)
              }),
            ),
          ),
        )

      expect(calls[0].method).toBe("POST")
      expect(calls[0].url).toBe("https://dashscope-intl.aliyuncs.com/api/v1/services/aigc/video-generation/video-synthesis")
      expect(JSON.parse(calls[0].body)).toEqual({
        model: "happywan",
        input: {
          prompt: "a white cat sunning on a balcony",
          negative_prompt: "blurry",
          media: [
            { type: "first_frame", url: "https://example.test/first.png" },
            { type: "last_frame", url: "https://example.test/last.png" },
            { type: "reference_image", url: "https://example.test/style.png" },
            { type: "reference_video", url: "https://example.test/clip.mp4" },
            { type: "reference_audio", url: "https://example.test/sound.wav" },
          ],
        },
        parameters: {
          resolution: "720P",
          duration: 5,
          audio: true,
          seed: 7,
          prompt_extend: true,
          watermark: false,
          reference_task_type: "auto",
          future_option: 1,
        },
      })
      expect(calls.slice(1).every((call) => call.method === "GET")).toBe(true)
      expect(calls[1].url).toBe("https://dashscope-intl.aliyuncs.com/api/v1/tasks/task-1")

      expect(response.videos).toHaveLength(1)
      expect(response.videos[0].source).toEqual({
        type: "url",
        url: "https://oss.example/video.mp4",
        mediaType: "video/mp4",
        expiresAt: 86_400_000,
      })
      expect(response.videos[0].mediaType).toBe("video/mp4")
      expect(response.videos[0].info?.durationSeconds).toBe(5)
      expect(response.usage?.video).toEqual({ input: { seconds: 3 }, output: { seconds: 5 } })
      expect(response.native?.alibaba).toMatchObject({
        taskID: "task-1",
        requestID: "poll-2",
        ratio: "16:9",
        origPrompt: "a white cat",
        actualPrompt: "a white cat on a sunny balcony",
      })
    }),
  )

  it.effect("cancels via POST /api/v1/tasks/{id}/cancel without X-DashScope-Async", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      yield* ai.video.cancel(model, "task/1").pipe(
        Effect.provide(
          layer((input) =>
            Effect.gen(function* () {
              const { call } = yield* observe(calls, input)
              expect(call.headers.get("x-dashscope-async")).toBeNull()
              return json(input, "req-cancel-1")
            }),
          ),
        ),
      )
      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual([
        "POST https://dashscope-intl.aliyuncs.com/api/v1/tasks/task%2F1/cancel",
      ])
    }),
  )

  it.effect("supports Token Plan host-root baseURL via the videos entrypoint and uppercases 4k", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const tokenPlan = videoModel("happyhorse-1.1-t2v", {
        baseURL: "https://token-plan.maas.qwencloudapi.com",
        apiKey: "test",
      })
      const job = yield* ai.video
        .start({ model: tokenPlan, prompt: "waves", resolution: "4k", aspect: "16:9" })
        .pipe(
          Effect.provide(
            layer((input) =>
              observe(calls, input).pipe(Effect.map(() => json(input, { output: { task_id: "tp-1" } }))),
            ),
          ),
        )
      expect(job.id).toBe("tp-1")
      expect(calls[0].url).toBe(
        "https://token-plan.maas.qwencloudapi.com/api/v1/services/aigc/video-generation/video-synthesis",
      )
      expect(JSON.parse(calls[0].body)).toEqual({
        model: "happyhorse-1.1-t2v",
        input: { prompt: "waves" },
        parameters: { resolution: "4K", ratio: "16:9" },
      })
    }),
  )

  it.effect("maps PENDING, RUNNING, CANCELED, UNKNOWN, and failure codes", () =>
    Effect.gen(function* () {
      const statusOf = (body: unknown) =>
        ai.video.status(model, "task-1").pipe(Effect.provide(layer((input) => Effect.succeed(json(input, body)))))

      expect(yield* statusOf({ output: { task_status: "PENDING" } })).toEqual({ status: "running" })
      expect(yield* statusOf({ output: { task_status: "RUNNING" } })).toEqual({ status: "running" })
      expect(yield* statusOf({ output: { task_status: "CANCELED" } })).toEqual({ status: "cancelled" })
      expect(yield* statusOf({ output: { task_status: "UNKNOWN" } })).toEqual({ status: "expired" })

      const cases = [
        ["InvalidParameter.Duration", "InvalidRequest"],
        ["InvalidApiKey", "Authentication"],
        ["Throttling.RateQuota", "RateLimit"],
        ["DataInspectionFailed", "ContentFilter"],
        ["IPInfringementSuspect", "ContentFilter"],
        ["OutputVideoSensitiveContentDetected", "ContentFilter"],
        ["InternalError.Algo", "Provider"],
      ] as const
      for (const [code, tag] of cases) {
        const status = yield* statusOf({ output: { task_status: "FAILED", code, message: "boom" } })
        expect(status.status).toBe("failed")
        if (status.status === "failed") expect(status.error.reason._tag).toBe(tag)
      }
    }),
  )

  it.effect("fails with InvalidOutput when a succeeded task has no video_url", () =>
    Effect.gen(function* () {
      const error = yield* ai.video
        .result(model, "task-1")
        .pipe(
          Effect.flip,
          Effect.provide(layer((input) => Effect.succeed(json(input, { output: { task_status: "SUCCEEDED" } })))),
        )
      expect(error.reason._tag).toBe("InvalidOutput")
    }),
  )
  it.effect("encodes legacy wan2.6, wan2.7, happyhorse i2v, and video-edit wire shapes", () =>
    Effect.gen(function* () {
      const provider = Alibaba.alibaba({ region: "ap-southeast-1", apiKey: "test" })
      const submit = (req: Parameters<typeof ai.video.start>[0]) =>
        Effect.gen(function* () {
          const calls: Array<Call> = []
          yield* ai.video
            .start(req)
            .pipe(
              Effect.provide(
                layer((input) =>
                  observe(calls, input).pipe(Effect.map(() => json(input, { output: { task_id: "t-1" } }))),
                ),
              ),
            )
          return JSON.parse(calls[0].body)
        })

      // wan2.6-i2v-flash: img_url + audio_url, resolution only (no ratio).
      expect(
        yield* submit({
          model: provider.video("wan2.6-i2v-flash"),
          prompt: "rap",
          start: Media.url("https://example.test/first.png"),
          references: [Media.url("https://example.test/rap.mp3", { mediaType: "audio/mpeg" })],
          resolution: "720p",
          aspect: "16:9",
          sound: true,
        }),
      ).toEqual({
        model: "wan2.6-i2v-flash",
        input: {
          prompt: "rap",
          img_url: "https://example.test/first.png",
          audio_url: "https://example.test/rap.mp3",
        },
        parameters: { resolution: "720P", audio: true },
      })

      // wan2.6-r2v: reference_urls + size from resolution & aspect.
      expect(
        yield* submit({
          model: provider.video("wan2.6-r2v"),
          prompt: "duet",
          references: [
            Media.url("https://example.test/a.mp4", { mediaType: "video/mp4" }),
            Media.url("https://example.test/b.png", { mediaType: "image/png" }),
          ],
          resolution: "720p",
          aspect: "9:16",
        }),
      ).toEqual({
        model: "wan2.6-r2v",
        input: {
          prompt: "duet",
          reference_urls: ["https://example.test/a.mp4", "https://example.test/b.png"],
        },
        parameters: { size: "720*1280" },
      })

      // wan2.6-t2v: audio_url + default 1080P tier when only aspect is set, and explicit WxH normalization.
      expect(
        yield* submit({
          model: provider.video("wan2.6-t2v"),
          prompt: "fox",
          references: [Media.url("https://example.test/bg.mp3", { mediaType: "audio/mpeg" })],
          aspect: "1:1",
        }),
      ).toEqual({
        model: "wan2.6-t2v",
        input: { prompt: "fox", audio_url: "https://example.test/bg.mp3" },
        parameters: { size: "1440*1440" },
      })
      expect(
        yield* submit({
          model: provider.video("wan2.6-t2v"),
          prompt: "fox",
          resolution: "1280x720",
        }),
      ).toEqual({
        model: "wan2.6-t2v",
        input: { prompt: "fox" },
        parameters: { size: "1280*720" },
      })

      // Unsupported legacy size fails typed instead of silently dropping resolution/aspect.
      const badSize = yield* submit({
        model: provider.video("wan2.6-t2v"),
        prompt: "fox",
        resolution: "4k",
        aspect: "16:9",
      }).pipe(Effect.flip)
      expect(badSize.reason._tag).toBe("Unsupported")

      // wan2.7-i2v: input.media with first_clip + driving_audio, no ratio.
      expect(
        yield* submit({
          model: provider.video("wan2.7-i2v"),
          prompt: "continue",
          start: Media.url("https://example.test/first.png"),
          references: [
            Media.url("https://example.test/clip.mp4", { mediaType: "video/mp4" }),
            Media.url("https://example.test/beat.wav", { mediaType: "audio/wav" }),
          ],
          resolution: "1080p",
          aspect: "16:9",
        }),
      ).toEqual({
        model: "wan2.7-i2v",
        input: {
          prompt: "continue",
          media: [
            { type: "first_frame", url: "https://example.test/first.png" },
            { type: "first_clip", url: "https://example.test/clip.mp4" },
            { type: "driving_audio", url: "https://example.test/beat.wav" },
          ],
        },
        parameters: { resolution: "1080P" },
      })

      // wan2.7-t2v: audio_url + resolution & ratio.
      expect(
        yield* submit({
          model: provider.video("wan2.7-t2v"),
          prompt: "rain",
          references: [Media.url("https://example.test/rain.mp3", { mediaType: "audio/mpeg" })],
          resolution: "720p",
          aspect: "16:9",
        }),
      ).toEqual({
        model: "wan2.7-t2v",
        input: { prompt: "rain", audio_url: "https://example.test/rain.mp3" },
        parameters: { resolution: "720P", ratio: "16:9" },
      })

      // Video-edit models: source video uses type "video"; happyhorse omits ratio, wan2.7-videoedit keeps it.
      expect(
        yield* submit({
          model: provider.video("happyhorse-1.0-video-edit"),
          prompt: "add sweater",
          references: [
            Media.url("https://example.test/src.mp4", { mediaType: "video/mp4" }),
            Media.url("https://example.test/sweater.webp", { mediaType: "image/webp" }),
          ],
          resolution: "720p",
          aspect: "16:9",
        }),
      ).toEqual({
        model: "happyhorse-1.0-video-edit",
        input: {
          prompt: "add sweater",
          media: [
            { type: "video", url: "https://example.test/src.mp4" },
            { type: "reference_image", url: "https://example.test/sweater.webp" },
          ],
        },
        parameters: { resolution: "720P" },
      })
      expect(
        yield* submit({
          model: provider.video("wan2.7-videoedit"),
          prompt: "restyle",
          references: [Media.url("https://example.test/src.mp4", { mediaType: "video/mp4" })],
          resolution: "720p",
          aspect: "9:16",
        }),
      ).toEqual({
        model: "wan2.7-videoedit",
        input: {
          prompt: "restyle",
          media: [{ type: "video", url: "https://example.test/src.mp4" }],
        },
        parameters: { resolution: "720P", ratio: "9:16" },
      })

      // happyhorse-1.1-i2v: omits ratio.
      expect(
        yield* submit({
          model: provider.video("happyhorse-1.1-i2v"),
          prompt: "run",
          start: Media.url("https://example.test/first.png"),
          resolution: "720p",
          aspect: "16:9",
        }),
      ).toEqual({
        model: "happyhorse-1.1-i2v",
        input: {
          prompt: "run",
          media: [{ type: "first_frame", url: "https://example.test/first.png" }],
        },
        parameters: { resolution: "720P" },
      })
      // Non-media shapes (and wan2.7-r2v standalone audio) reject inputs they cannot carry instead of dropping them.
      const img = Media.url("https://example.test/a.png", { mediaType: "image/png" })
      const aud = Media.url("https://example.test/a.mp3", { mediaType: "audio/mpeg" })
      const untyped = Media.url("https://example.test/blob")
      const rejected: ReadonlyArray<Parameters<typeof ai.video.start>[0]> = [
        { model: provider.video("wan2.6-t2v"), prompt: "p", start: img },
        { model: provider.video("wan2.6-t2v"), prompt: "p", end: img },
        { model: provider.video("wan2.7-t2v"), prompt: "p", start: img },
        { model: provider.video("wan2.7-t2v"), prompt: "p", references: [img] },
        { model: provider.video("wan2.7-t2v"), prompt: "p", references: [untyped] },
        { model: provider.video("wan2.7-t2v"), prompt: "p", references: [aud, aud] },
        { model: provider.video("wan2.6-i2v"), prompt: "p", start: img, end: img },
        { model: provider.video("wan2.6-i2v"), prompt: "p", start: img, references: [img] },
        { model: provider.video("wan2.6-i2v"), prompt: "p", references: [untyped] },
        { model: provider.video("wan2.6-i2v"), prompt: "p", start: img, references: [aud, aud] },
        { model: provider.video("wan2.6-r2v"), prompt: "p", start: img, references: [img] },
        { model: provider.video("wan2.6-r2v"), prompt: "p", end: img, references: [img] },
        { model: provider.video("wan2.6-r2v"), prompt: "p", references: [aud] },
        { model: provider.video("wan2.7-r2v"), prompt: "p", references: [img, aud] },
      ]
      for (const req of rejected) {
        const err = yield* submit(req).pipe(Effect.flip)
        expect(err.reason._tag).toBe("Unsupported")
      }
    }),
  )
})
