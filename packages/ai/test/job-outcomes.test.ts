import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { AI, ai } from "../src/effect.js"
import { AssemblyAI } from "../src/providers/assemblyai.js"
import { MiniMax } from "../src/providers/minimax.js"
import { XAI } from "../src/providers/xai.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, json } from "./lib/http.js"
import { queued } from "./lib/queued-image.js"

const xai = XAI.xai({ apiKey: "test", baseURL: "https://xai.test/v1" }).video("grok-imagine-video-1.5", {
  api: "xai-video",
})
const minimax = MiniMax.minimax({ apiKey: "test", baseURL: "https://minimax.test" }).video("MiniMax-H3-Lite", {
  api: "minimax-video",
})
const image = queued()
const assemblyai = AssemblyAI.assemblyai({ apiKey: "test", baseURL: "https://assemblyai.test" }).transcription(
  "universal-2",
  { api: "assemblyai-transcription" },
)

const jobs = {
  video: [ai.video.status(xai, "job_1"), ai.video.result(xai, "job_1")],
  minimax: [ai.video.status(minimax, "job_1"), ai.video.result(minimax, "job_1")],
  image: [ai.image.status(image, "job_1"), ai.image.result(image, "job_1")],
  transcription: [ai.transcription.status(assemblyai, "job_1"), ai.transcription.result(assemblyai, "job_1")],
} as const

// [job, provider body, status() outcome, result() failure]
const rows: ReadonlyArray<readonly [keyof typeof jobs, unknown, string, string]> = [
  ["video", { status: "pending" }, "running", "JobIncomplete"],
  ["video", { status: "failed", error: { code: "invalid_argument" } }, "failed InvalidRequest", "InvalidRequest"],
  ["video", { status: "expired" }, "expired", "JobIncomplete"],
  ["video", { status: "warming_up" }, "InvalidProviderOutput", "InvalidProviderOutput"],
  ["minimax", { task: { id: "job_1" } }, "InvalidProviderOutput", "InvalidProviderOutput"],
  ["image", { status: "failed" }, "failed ProviderInternal", "ProviderInternal"],
  ["transcription", { id: "job_1", status: "processing" }, "running", "JobIncomplete"],
  ["transcription", { id: "job_1", status: "error" }, "failed ProviderInternal", "ProviderInternal"],
]

describe("job status and result outcomes", () => {
  for (const [job, body, status, result] of rows)
    it.effect(`${job} ${JSON.stringify(body)}`, () =>
      Effect.gen(function* () {
        const [readStatus, readResult] = jobs[job]
        const read = Effect.all([
          readStatus.pipe(
            Effect.match({
              onFailure: (error) => error.reason._tag,
              onSuccess: (value) => (value.status === "failed" ? `failed ${value.error.reason._tag}` : value.status),
            }),
          ),
          readResult.pipe(
            Effect.flip,
            Effect.map((error) => error.reason._tag),
          ),
        ])
        const reply = dynamicResponse((input) => Effect.succeed(json(input, body)))
        expect(yield* read.pipe(Effect.provide(AI.layer.pipe(Layer.provideMerge(reply))))).toEqual([status, result])
      }),
    )
})
