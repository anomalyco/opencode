import { describe, expect } from "bun:test"
import { Effect, Schedule } from "effect"
import { Media, ai, type VideoStatus } from "../../src/effect.js"
import { Meta } from "../../src/providers/meta.js"
import { recordedTests } from "../recorded-test.js"
import { queuedPoll } from "./queued-recording.js"

const model = Meta.meta({ apiKey: process.env.META_API_KEY ?? "fixture" }).video("muse-video-2.0", {
  api: "meta-video",
})

const recorded = recordedTests({
  prefix: "meta-video",
  provider: "meta",
  protocol: "meta-video",
  requires: ["META_API_KEY"],
})

describe("Meta Video recorded", () => {
  recorded.effect(
    "generates a video",
    () =>
      Effect.gen(function* () {
        const job = yield* ai.video.start({
          model,
          prompt: "A single red balloon drifting slowly upward against a clear blue sky. No dialogue.",
          aspect: "16:9",
          duration: 4,
        })
        const observed: Array<VideoStatus> = []
        yield* ai.video.status(model, job.id).pipe(
          Effect.tap((status) => Effect.sync(() => observed.push(status))),
          Effect.repeat({
            schedule: Schedule.spaced(queuedPoll.interval ?? "10 millis"),
            until: (status) => status.status !== "running",
          }),
        )
        expect(observed.at(-1)?.status).toBe("completed")

        const response = yield* ai.video.result(model, job.id)
        expect(response.videos).toHaveLength(1)
        expect(response.videos[0].source.type).toBe("url")
        expect(response.videos[0].info).toEqual({ width: 1280, height: 720, durationSeconds: 4 })
        expect(response.usage?.video?.output).toEqual({ seconds: 4 })
        // The content endpoint only downloads with the API key, which the result attaches to the asset.
        const bytes = yield* ai.media.bytes(response.videos[0])
        expect(Media.detectMediaType(bytes)).toBe("video/mp4")
      }),
    { timeout: 15 * 60 * 1000 },
  )
})
