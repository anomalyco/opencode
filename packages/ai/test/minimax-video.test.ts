import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { AI, Media, ai } from "../src/effect.js"
import { MiniMax } from "../src/providers/minimax.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, json, observe, type Call } from "./lib/http.js"

const layer = (handler: Parameters<typeof dynamicResponse>[0]) =>
  AI.layer.pipe(Layer.provideMerge(dynamicResponse(handler)))

const minimax = MiniMax.minimax({ apiKey: "test", baseURL: "https://minimax.test" })
const h3 = minimax.video("MiniMax-H3-Lite", { api: "minimax-video" })
const id = "task_1"

const task = (fields: Record<string, unknown>) => ({ task: { id: "task_1", model: "MiniMax-H3-Lite", ...fields } })
const succeeded = task({
  status: "succeeded",
  content: { url: "https://cdn.minimax.test/out.mp4" },
  resolution: "480P",
  duration: 4,
  ratio: "16:9",
  usage: { total_seconds: 4, output_seconds: 4, input_image_count: 0 },
})

/** The calls and parsed bodies MiniMax receives for each submitted request. */
const sent = (requests: ReadonlyArray<Omit<Parameters<typeof ai.video.start>[0], "prompt">>) =>
  Effect.gen(function* () {
    const calls: Array<Call> = []
    yield* Effect.forEach(requests, (request) => ai.video.start({ prompt: "test", ...request })).pipe(
      Effect.provide(
        layer((input) => observe(calls, input).pipe(Effect.map(() => json(input, { task_id: "task_1" })))),
      ),
    )
    return calls.map((call) => ({ url: call.url, body: JSON.parse(call.body) }))
  })

// ---------------------------------------------------------------------------
// H3 (v2) start
// ---------------------------------------------------------------------------

describe("MiniMax Video / H3 start", () => {
  it.effect("maps every shared field onto the v2 content array and returns the job without polling", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const job = yield* ai.video
        .start({
          model: h3,
          prompt: "Make the water crash down",
          references: [
            Media.fromDataUrl("data:image/png;base64,AQID"),
            Media.url("https://example.test/motion.mp4", { mediaType: "video/mp4" }),
            Media.url("https://example.test/voice.mp3", { mediaType: "audio/mpeg" }),
            Media.ref("minimax", "file_1"),
          ],
          duration: 6,
          aspect: "16:9",
          resolution: "768p",
          sound: true,
          native: { extra: { prompt_expansion_mode: "disabled" }, future_option: true },
          http: { headers: { "x-request": "yes" }, query: { trace: "1" } },
        })
        .pipe(
          Effect.provide(
            layer((input) =>
              Effect.gen(function* () {
                const { call } = yield* observe(calls, input)
                expect(call.headers.get("authorization")).toBe("Bearer test")
                expect(call.headers.get("x-request")).toBe("yes")
                return json(input, { task_id: "task_1" })
              }),
            ),
          ),
        )
      expect(job).toEqual({ id: "task_1" })
      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual([
        "POST https://minimax.test/v2/video_generation?trace=1",
      ])
      expect(JSON.parse(calls[0].body)).toEqual({
        model: "MiniMax-H3-Lite",
        content: [
          { type: "text", text: "Make the water crash down" },
          { type: "image_url", image_url: { url: "data:image/png;base64,AQID" }, role: "reference_image" },
          { type: "video_url", video_url: { url: "https://example.test/motion.mp4" }, role: "reference_video" },
          { type: "audio_url", audio_url: { url: "https://example.test/voice.mp3" }, role: "reference_audio" },
          { type: "image_url", image_url: { url: "mm_file://file_1" }, role: "reference_image" },
        ],
        duration: 6,
        ratio: "16:9",
        resolution: "768P",
        extra: { prompt_expansion_mode: "disabled" },
        future_option: true,
      })
    }),
  )

  it.effect("sends first and last frames by role and maps auto to adaptive", () =>
    Effect.gen(function* () {
      const requests = yield* sent([
        {
          model: h3,
          start: "https://example.test/first.png",
          end: "https://example.test/last.png",
          aspect: "auto",
          resolution: "2k",
        },
      ])
      expect(requests[0].body).toEqual({
        model: "MiniMax-H3-Lite",
        content: [
          { type: "text", text: "test" },
          { type: "image_url", image_url: { url: "https://example.test/first.png" }, role: "first_frame" },
          { type: "image_url", image_url: { url: "https://example.test/last.png" }, role: "last_frame" },
        ],
        ratio: "adaptive",
        resolution: "2K",
      })
    }),
  )

  it.effect("defaults a text-only ratio to 16:9 and leaves resolution and duration unset", () =>
    Effect.gen(function* () {
      const requests = yield* sent([{ model: h3 }, { model: h3, aspect: "auto" }])
      expect(requests.map((request) => request.body)).toEqual([
        { model: "MiniMax-H3-Lite", content: [{ type: "text", text: "test" }], ratio: "16:9" },
        { model: "MiniMax-H3-Lite", content: [{ type: "text", text: "test" }], ratio: "16:9" },
      ])
    }),
  )

  it.effect("sends nothing for sound, which MiniMax has no field for", () =>
    Effect.gen(function* () {
      const requests = yield* sent([
        { model: h3, sound: false },
        { model: h3, sound: true },
      ])
      expect(requests.map((request) => "generate_audio" in request.body || "sound" in request.body)).toEqual([
        false,
        false,
      ])
    }),
  )

  it.effect("drops the version from a baseURL shared with the other MiniMax APIs", () =>
    Effect.gen(function* () {
      const requests = yield* sent(
        ["https://api.minimax.cn/v1", "https://api.minimax.cn/v1/", "https://api.minimax.cn/"].map((baseURL) => ({
          model: MiniMax.minimax({ apiKey: "test", baseURL }).video("MiniMax-H3", { api: "minimax-video" }),
        })),
      )
      expect(requests.map((request) => request.url)).toEqual(
        Array.from({ length: 3 }, () => "https://api.minimax.cn/v2/video_generation"),
      )
    }),
  )

  it.effect("returns MiniMax's HTTP errors typed", () =>
    Effect.gen(function* () {
      const body = {
        type: "error",
        error: {
          type: "bad_request_error",
          message: "invalid params, ratio is required for t2va (text-only) and cannot be 'adaptive' (2013)",
          http_code: "400",
        },
      }
      const error = yield* ai.video
        .start({ model: h3, prompt: "x", resolution: "480p", duration: 4 })
        .pipe(Effect.flip, Effect.provide(layer((input) => Effect.succeed(json(input, body, { status: 400 })))))
      expect(error.reason._tag).toBe("InvalidRequest")
    }),
  )
})

// ---------------------------------------------------------------------------
// H3 status, result, cancel
// ---------------------------------------------------------------------------

describe("MiniMax Video / H3 status, result and cancel", () => {
  it.effect("reads statuses from a JSON round-tripped token and fails unknown ones", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const raw: unknown = id
      const statuses = yield* Effect.forEach(["queued", "running", "succeeded", "failed", "cancelled"], (status) =>
        ai.video
          .status(h3, raw)
          .pipe(
            Effect.provide(
              layer((input) => observe(calls, input).pipe(Effect.map(() => json(input, task({ status }))))),
            ),
          ),
      )
      expect(
        statuses.map((value) =>
          value.status === "failed" ? { status: "failed", tag: value.error.reason._tag } : value,
        ),
      ).toEqual([
        { status: "running" },
        { status: "running" },
        { status: "completed" },
        { status: "failed", tag: "ProviderInternal" },
        { status: "cancelled" },
      ])
      expect(calls[0].url).toBe("https://minimax.test/v2/query/video_generation/task_1")
      const unknown = yield* Effect.forEach(["warming_up", "constructor"], (status) =>
        ai.video
          .status(h3, raw)
          .pipe(Effect.flip, Effect.provide(layer((input) => Effect.succeed(json(input, task({ status })))))),
      )
      expect(unknown.map((error) => error.reason._tag)).toEqual(["InvalidProviderOutput", "InvalidProviderOutput"])
      const missing = yield* ai.video
        .status(h3, raw)
        .pipe(Effect.flip, Effect.provide(layer((input) => Effect.succeed(json(input, task({}))))))
      expect(missing.message).toBe("MiniMax Video returned a task without a status")
    }),
  )

  it.effect("returns the finished video with duration, usage and metadata", () =>
    Effect.gen(function* () {
      const response = yield* ai.video.result(h3, id)
      expect(response.videos[0].source).toEqual({
        type: "url",
        url: "https://cdn.minimax.test/out.mp4",
        mediaType: "video/mp4",
      })
      expect(response.videos[0].info).toEqual({ durationSeconds: 4 })
      expect(response.usage).toEqual({ video: { output: { seconds: 4 } } })
      expect(response.native).toEqual({
        minimax: {
          taskId: "task_1",
          model: "MiniMax-H3-Lite",
          resolution: "480P",
          ratio: "16:9",
          usage: { total_seconds: 4, output_seconds: 4, input_image_count: 0 },
        },
      })
    }).pipe(Effect.provide(layer((input) => Effect.succeed(json(input, succeeded))))),
  )

  it.effect("reads the flat response format too", () =>
    Effect.gen(function* () {
      const response = yield* ai.video.result(h3, id)
      expect(response.videos[0].source).toMatchObject({ url: "https://cdn.minimax.test/out.mp4" })
    }).pipe(Effect.provide(layer((input) => Effect.succeed(json(input, succeeded.task))))),
  )

  it.effect("fails a result read before the task finishes", () =>
    Effect.gen(function* () {
      const error = yield* ai.video.result(h3, id).pipe(Effect.flip)
      expect(error.reason._tag).toBe("JobIncomplete")
      expect(error.message).toContain("has not finished")
    }).pipe(Effect.provide(layer((input) => Effect.succeed(json(input, task({ status: "running" })))))),
  )

  for (const terminal of [
    {
      body: task({
        status: "failed",
        error: { code: "1026", message: "video description contains sensitive content" },
      }),
      tag: "ContentPolicy",
      message: "MiniMax Video generation failed (1026): video description contains sensitive content",
    },
    {
      body: task({ status: "failed", error: { code: "1027", message: "output contains sensitive content" } }),
      tag: "ContentPolicy",
      message: "MiniMax Video generation failed (1027): output contains sensitive content",
    },
    {
      body: task({ status: "failed", error: { code: "2013", message: "invalid params" } }),
      tag: "InvalidRequest",
      message: "MiniMax Video generation failed (2013): invalid params",
    },
    {
      body: task({ status: "failed", error: { code: "1008", message: "insufficient balance" } }),
      tag: "QuotaExceeded",
      message: "MiniMax Video generation failed (1008): insufficient balance",
    },
    {
      body: task({ status: "failed", error: { code: "constructor", message: "future" } }),
      tag: "ProviderInternal",
      message: "MiniMax Video generation failed (constructor): future",
    },
    {
      body: task({ status: "cancelled" }),
      tag: "JobIncomplete",
      message: "MiniMax Video generation task_1 was cancelled",
    },
    {
      body: task({ status: "succeeded" }),
      tag: "InvalidProviderOutput",
      message: "MiniMax Video completed without a video URL",
    },
  ]) {
    it.effect(`fails the result of ${terminal.message} with the provider body`, () =>
      Effect.gen(function* () {
        const error = yield* ai.video.result(h3, id).pipe(Effect.flip)
        expect(error.reason._tag).toBe(terminal.tag)
        expect(error.message).toBe(terminal.message)
        expect(error.reason.body).toBe(JSON.stringify(terminal.body))
      }).pipe(Effect.provide(layer((input) => Effect.succeed(json(input, terminal.body))))),
    )
  }

  it.effect("cancels with DELETE on the task", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      yield* ai.video
        .cancel(h3, id)
        .pipe(
          Effect.provide(
            layer((input) =>
              observe(calls, input).pipe(Effect.map(() => json(input, { task_id: "task_1", action: "cancelled" }))),
            ),
          ),
        )
      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual([
        "DELETE https://minimax.test/v2/video_generation/task_1",
      ])
    }),
  )
})
