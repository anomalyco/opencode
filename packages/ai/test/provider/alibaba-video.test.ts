import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { HttpClientRequest } from "effect/http"
import { AI, ai, Media } from "../../src/effect.js"
import { Alibaba } from "../../src/providers/alibaba.js"
import { it } from "../lib/effect.js"
import { dynamicResponse } from "../lib/http.js"

const json = { headers: { "content-type": "application/json" } }
const start = JSON.stringify({ output: { task_id: "task-1", task_status: "PENDING" }, request_id: "submit-1" })
const succeeded = JSON.stringify({
  output: {
    task_id: "task-1",
    task_status: "SUCCEEDED",
    video_url: "https://oss.example/video.mp4",
    orig_prompt: "a white cat",
    end_time: "2026-12-28 10:00:05.000",
  },
  usage: { video_duration: 5, video_ratio: "1280*720" },
  request_id: "poll-2",
})

const model = Alibaba.alibaba({ region: "ap-southeast-1", apiKey: "test" }).video("happyhorse-1.1-t2v")

describe("Alibaba Video", () => {
  it.effect("submits an async task, polls it, and returns the video", () =>
    Effect.gen(function* () {
      let calls = 0
      const urls: Array<string> = []
      const layer = AI.layer.pipe(
        Layer.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              urls.push(`${request.method} ${request.url}`)
              calls += 1
              if (calls === 1) {
                expect(request.headers.get("x-dashscope-async")).toBe("enable")
                expect(request.headers.get("authorization")).toBe("Bearer test")
                expect(JSON.parse(input.text)).toEqual({
                  model: "happyhorse-1.1-t2v",
                  input: {
                    prompt: "a white cat sunning on a balcony",
                    media: [
                      { type: "first_frame", url: "https://example.test/first.png" },
                      { type: "reference_video", url: "https://example.test/clip.mp4" },
                    ],
                  },
                  parameters: {
                    resolution: "720P",
                    ratio: "16:9",
                    duration: 5,
                    audio: true,
                    seed: 7,
                    negative_prompt: "blurry",
                    watermark: false,
                    reference_task_type: "auto",
                  },
                })
                return input.respond(start, json)
              }
              if (calls === 2) {
                expect(request.headers.get("x-dashscope-async")).toBeNull()
                return input.respond(JSON.stringify({ output: { task_id: "task-1", task_status: "RUNNING" } }), json)
              }
              return input.respond(succeeded, json)
            }),
          ),
        ),
      )

      const job = yield* ai.video
        .start({
          model,
          prompt: "a white cat sunning on a balcony",
          start: Media.url("https://example.test/first.png"),
          references: [Media.url("https://example.test/clip.mp4", { mediaType: "video/mp4" })],
          aspect: "16:9",
          resolution: "720p",
          duration: 5,
          sound: true,
          native: { seed: 7, negativePrompt: "blurry", watermark: false, referenceTaskType: "auto" },
        })
        .pipe(Effect.provide(layer))
      expect(job.id).toBe("task-1")

      const polled = yield* ai.video.status(model, job.id).pipe(Effect.provide(layer))
      expect(polled.status).toBe("running")

      const response = yield* ai.video.result(model, job.id).pipe(Effect.provide(layer))
      expect(urls).toEqual([
        "POST https://dashscope-intl.aliyuncs.com/api/v1/services/aigc/video-generation/video-synthesis",
        "GET https://dashscope-intl.aliyuncs.com/api/v1/tasks/task-1",
        "GET https://dashscope-intl.aliyuncs.com/api/v1/tasks/task-1",
      ])
      expect(response.videos.map((video) => video.source)).toEqual([
        { type: "url", url: "https://oss.example/video.mp4", mediaType: "video/mp4", expiresAt: 24 * 60 * 60 * 1000 },
      ])
      expect(response.videos[0].info?.durationSeconds).toBe(5)
      expect(response.usage).toMatchObject({ video: { output: { seconds: 5 } } })
      expect(response.native?.alibaba).toMatchObject({ taskID: "task-1", requestID: "poll-2", videoRatio: "1280*720" })
    }),
  )

  it.effect("classifies failed task statuses", () =>
    Effect.gen(function* () {
      const cases = [
        { code: "InvalidParameter", message: "duration out of range", tag: "InvalidRequest" },
        { code: "Throttling", message: "too many requests", tag: "RateLimit" },
        { code: "DataInspectionFailed", message: "content may contain sensitive information", tag: "ContentFilter" },
      ] as const
      for (const [index, item] of cases.entries()) {
        let calls = 0
        const layer = AI.layer.pipe(
          Layer.provide(
            dynamicResponse((input) =>
              Effect.sync(() => {
                calls += 1
                if (calls === 1) return input.respond(start, json)
                return input.respond(
                  JSON.stringify({
                    output: { task_id: "task-1", task_status: "FAILED", code: item.code, message: item.message },
                  }),
                  json,
                )
              }),
            ),
          ),
        )
        const job = yield* ai.video.start({ model, prompt: `case ${index}` }).pipe(Effect.provide(layer))
        const status = yield* ai.video.status(model, job.id).pipe(Effect.provide(layer))
        expect(status.status).toBe("failed")
        if (status.status !== "failed") continue
        expect([status.error.reason._tag, status.error.reason.message.includes(item.message)]).toEqual([item.tag, true])
      }
    }),
  )

  it.effect("fails a completed task without a video URL", () =>
    Effect.gen(function* () {
      let calls = 0
      const layer = AI.layer.pipe(
        Layer.provide(
          dynamicResponse((input) =>
            Effect.sync(() => {
              calls += 1
              const body =
                calls === 1 ? start : JSON.stringify({ output: { task_id: "task-1", task_status: "SUCCEEDED" } })
              return input.respond(body, json)
            }),
          ),
        ),
      )
      const job = yield* ai.video.start({ model, prompt: "test" }).pipe(Effect.provide(layer))
      const error = yield* ai.video.result(model, job.id).pipe(Effect.provide(layer), Effect.flip)
      expect(error.reason._tag).toBe("InvalidOutput")
    }),
  )
})
