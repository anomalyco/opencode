import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, Media, Message } from "../../src/effect.js"
import { OpenAI } from "../../src/providers/openai.js"
import { recordedTests } from "../recorded-test.js"
import { generateResponse } from "../lib/response.js"

const openai = OpenAI.openai({
  apiKey: process.env.OPENAI_API_KEY ?? "fixture",
})

// Recorded against a 3 s 160×120 clip, red then blue with a 440 Hz tone, uploaded through the Files API with
// `purpose: "user_data"` and deleted afterwards. To re-record, upload a clip and set OPENAI_VIDEO_FILE_ID.
const fileID = process.env.OPENAI_VIDEO_FILE_ID ?? "file-FDnSyDSpr9NK2RWUs6wz1E"

const recorded = recordedTests({
  prefix: "openai-responses-video",
  provider: "openai",
  protocol: "openai-responses",
  requires: ["OPENAI_API_KEY", "OPENAI_VIDEO_FILE_ID"],
})

describe("OpenAI Responses video_read recorded", () => {
  recorded.effect(
    "reads an uploaded video and replays the reads in a follow-up",
    () =>
      Effect.gen(function* () {
        const model = openai.model("gpt-6.3-astra")
        const tools = [OpenAI.videoRead()]
        const video = Message.user([
          { type: "media", media: Media.ref("openai", fileID, "video/mp4") },
          { type: "text", text: "Which colors appear, and at what time does it change? Answer in one sentence." },
        ])
        const first = yield* generateResponse(
          ai.request({ model, messages: [video], tools, native: { reasoningEffort: "low" } }),
        )

        const reads = first.events.filter((event) => event.type === "tool-result" && event.name === "video_read")
        expect(reads.length).toBeGreaterThanOrEqual(2)
        expect(reads.every((event) => event.type === "tool-result" && event.providerExecuted)).toBe(true)
        expect(first.text.toLowerCase()).toContain("red")
        expect(first.text.toLowerCase()).toContain("blue")

        const second = yield* generateResponse(
          ai.request({
            model,
            messages: [video, first.message, Message.user("What does the audio sound like? Answer in one sentence.")],
            tools,
            native: { reasoningEffort: "low" },
          }),
        )
        expect(second.text.length).toBeGreaterThan(0)
      }),
    { timeout: 120_000 },
  )
})
