import { describe, expect, test } from "bun:test"
import { Effect, Layer } from "effect"
import { AI as EffectAI, ai as effectAI, AIError } from "../src/effect.js"
import { AI } from "../src/index.js"
import { AssemblyAI } from "../src/providers/assemblyai.js"
import { XAI } from "../src/providers/xai.js"
import { dynamicResponse, handlerFetch, json, type HandlerInput } from "./lib/http.js"
import { queued } from "./lib/queued-image.js"

const video = XAI.xai({ apiKey: "test", baseURL: "https://xai.test/v1" }).video("grok-imagine-video-1.5", {
  api: "xai-video",
})
const image = queued()
const transcription = AssemblyAI.assemblyai({ apiKey: "test", baseURL: "https://assemblyai.test" }).transcription(
  "universal-2",
  { api: "assemblyai-transcription" },
)

type Modality = "video" | "image" | "transcription"
type Job = { readonly status: Promise<unknown>; readonly result: Promise<unknown> }

const promiseJob = (modality: Modality, body: unknown): Job & { readonly dispose: () => Promise<void> } => {
  const ai = AI.make({ fetch: handlerFetch((input) => Effect.succeed(json(input, body))) })
  const calls = {
    video: () => ({ status: ai.video.status(video, "job_1"), result: ai.video.result(video, "job_1") }),
    image: () => ({ status: ai.image.status(image, "job_1"), result: ai.image.result(image, "job_1") }),
    transcription: () => ({
      status: ai.transcription.status(transcription, "job_1"),
      result: ai.transcription.result(transcription, "job_1"),
    }),
  }[modality]()
  return { ...calls, dispose: () => ai.dispose() }
}

const effectJob = (modality: Modality, body: unknown): Job => {
  const run = <A>(effect: Effect.Effect<A, AIError, EffectAI.Service>) =>
    Effect.runPromise(
      effect.pipe(
        Effect.provide(
          EffectAI.layer.pipe(
            Layer.provideMerge(dynamicResponse((input: HandlerInput) => Effect.succeed(json(input, body)))),
          ),
        ),
      ),
    )
  return {
    video: () => ({
      status: run(effectAI.video.status(video, "job_1")),
      result: run(effectAI.video.result(video, "job_1")),
    }),
    image: () => ({
      status: run(effectAI.image.status(image, "job_1")),
      result: run(effectAI.image.result(image, "job_1")),
    }),
    transcription: () => ({
      status: run(effectAI.transcription.status(transcription, "job_1")),
      result: run(effectAI.transcription.result(transcription, "job_1")),
    }),
  }[modality]()
}

/** A status as plain data, with a failed job's error reduced to its tag and message. */
const view = (value: unknown) => {
  if (value instanceof AIError) return { error: value.reason._tag, message: value.message, details: value.details }
  if (typeof value === "object" && value !== null && "error" in value && value.error instanceof AIError)
    return { ...value, error: value.error.reason._tag, message: value.error.message }
  return value
}

const incomplete = (state: "running" | "cancelled" | "expired", message: string) => ({
  error: "JobIncomplete",
  message,
  details: { kind: "job-incomplete", state, jobId: "job_1" },
})

const unknown = (name: string) => ({
  error: "InvalidProviderOutput",
  message: `${name} reported an unknown job status: "warming_up"`,
  details: { kind: "provider", status: 200, code: undefined },
})

const xaiFailure = "xAI Video generation failed (invalid_argument): Prompt cannot be empty."
const assemblyFailure = "AssemblyAI transcription failed: Audio file could not be decoded"

const rows: ReadonlyArray<{
  readonly modality: Modality
  readonly body: unknown
  readonly status: unknown
  readonly result: unknown
}> = [
  {
    modality: "video",
    body: { status: "pending" },
    status: { status: "running" },
    result: incomplete("running", "xAI Video generation job_1 has not finished; await it before reading the result"),
  },
  {
    modality: "video",
    body: { status: "failed", error: { code: "invalid_argument", message: "Prompt cannot be empty." } },
    status: { status: "failed", error: "InvalidRequest", message: xaiFailure },
    result: {
      error: "InvalidRequest",
      message: xaiFailure,
      details: { kind: "invalid-request", status: 200, code: "invalid_argument", parameter: undefined },
    },
  },
  {
    modality: "video",
    body: { status: "expired" },
    status: { status: "expired" },
    result: incomplete("expired", "xAI Video generation job_1 expired"),
  },
  { modality: "video", body: { status: "warming_up" }, status: unknown("xAI Video"), result: unknown("xAI Video") },
  {
    modality: "image",
    body: { status: "pending" },
    status: { status: "running" },
    result: incomplete("running", "Queued Image generation job_1 has not finished; await it before reading the result"),
  },
  {
    modality: "image",
    body: { status: "failed" },
    status: { status: "failed", error: "ProviderInternal", message: "Queued Image generation failed" },
    result: {
      error: "ProviderInternal",
      message: "Queued Image generation failed",
      details: { kind: "provider", status: 200 },
    },
  },
  {
    modality: "image",
    body: { status: "warming_up" },
    status: unknown("Queued Image"),
    result: unknown("Queued Image"),
  },
  {
    modality: "transcription",
    body: { id: "job_1", status: "processing" },
    status: { status: "running" },
    result: incomplete("running", "AssemblyAI generation job_1 has not finished; await it before reading the result"),
  },
  {
    modality: "transcription",
    body: { id: "job_1", status: "error", error: "Audio file could not be decoded" },
    status: { status: "failed", error: "ProviderInternal", message: assemblyFailure },
    result: { error: "ProviderInternal", message: assemblyFailure, details: { kind: "provider", status: 200 } },
  },
  {
    modality: "transcription",
    body: { id: "job_1", status: "warming_up" },
    status: unknown("AssemblyAI"),
    result: unknown("AssemblyAI"),
  },
]

describe("job status and result outcomes", () => {
  for (const row of rows)
    test(`${row.modality} ${JSON.stringify(row.body)} through the Promise and Effect clients`, async () => {
      const promise = promiseJob(row.modality, row.body)
      const outcomes = [promise, effectJob(row.modality, row.body)]
      const settled = await Promise.all(
        outcomes.map(async (job) => ({
          status: view(await job.status.catch((error: unknown) => error)),
          result: view(await job.result.catch((error: unknown) => error)),
        })),
      )
      await promise.dispose()
      for (const outcome of settled) expect(outcome).toEqual({ status: row.status, result: row.result })
    })
})
