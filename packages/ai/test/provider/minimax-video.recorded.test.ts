import { describe, expect } from "bun:test"
import { Effect, Schedule } from "effect"
import { ai, type VideoModel, type VideoStatus } from "../../src/effect.js"
import { MiniMax } from "../../src/providers/minimax.js"
import { recordedTests } from "../recorded-test.js"
import { queuedPoll } from "./queued-recording.js"

const minimax = MiniMax.minimax({ apiKey: process.env.MINIMAX_API_KEY ?? "fixture" })

const recorded = recordedTests({
  prefix: "minimax-video",
  provider: "minimax",
  protocol: "minimax-video",
  requires: ["MINIMAX_API_KEY"],
})

const settle = (model: VideoModel, id: string) =>
  Effect.gen(function* () {
    const observed: Array<VideoStatus> = []
    yield* ai.video.status(model, id).pipe(
      Effect.tap((status) => Effect.sync(() => observed.push(status))),
      Effect.repeat({
        schedule: Schedule.spaced(queuedPoll.interval ?? "10 millis"),
        until: (status) => status.status !== "running",
      }),
    )
    return observed
  })

describe("MiniMax Video recorded", () => {
  recorded.effect(
    "generates an H3 video",
    () =>
      Effect.gen(function* () {
        const model = minimax.model("MiniMax-H3-Lite", { api: "minimax-video" })
        // H3 needs resolution and duration, and a ratio when the prompt is the only input.
        const job = yield* ai.video.start({
          model,
          prompt: "A single red balloon drifting slowly upward against a clear blue sky.",
          aspect: "16:9",
          resolution: "480p",
          duration: 4,
        })
        const observed = yield* settle(model, job.id)
        expect(observed.at(-1)?.status).toBe("completed")

        const response = yield* ai.video.result(model, job.id)
        expect(response.videos).toHaveLength(1)
        expect(response.videos[0].source.type).toBe("url")
        expect(response.videos[0].info?.durationSeconds).toBe(4)
        expect(response.usage).toEqual({
          inputTokens: 0,
          outputTokens: 41664,
          totalTokens: 41664,
          video: { output: { seconds: 4, tokens: 41664 } },
        })
        expect(response.providerMetadata?.minimax).toMatchObject({ model: "MiniMax-H3-Lite", resolution: "480P" })
      }),
    { timeout: 15 * 60 * 1000 },
  )
})
