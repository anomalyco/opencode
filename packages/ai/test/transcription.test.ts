import { describe, expect } from "bun:test"
import { Effect, Layer, Stream } from "effect"
import { HttpClientRequest } from "effect/http"
import { AI, Media } from "../src/effect.js"
import { Transcription, type TranscriptionEvent } from "../src/transcription.js"
import { AssemblyAI } from "../src/providers/assemblyai.js"
import { Deepgram } from "../src/providers/deepgram.js"
import { ElevenLabs } from "../src/providers/elevenlabs.js"
import { Google } from "../src/providers/google.js"
import { OpenAI } from "../src/providers/openai.js"
import { OpenCode } from "../src/providers/opencode.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, json, observe, type Call } from "./lib/http.js"
import { sseEvents } from "./lib/sse.js"

const layer = (handler: Parameters<typeof dynamicResponse>[0]) =>
  AI.layer.pipe(Layer.provideMerge(dynamicResponse(handler)))

const audio = Media.bytes(Uint8Array.from([0x49, 0x44, 0x33, 4, 0, 0]), "audio/mpeg")
const openai = OpenAI.openai({ apiKey: "test", baseURL: "https://openai.test/v1" })
const openaiTranscription = (id: string) => openai.transcription(id, { api: "openai-transcription" })
const deepgram = Deepgram.deepgram({ apiKey: "test", baseURL: "https://deepgram.test" }).transcription("nova-3", {
  api: "deepgram-transcription",
})
const google = Google.google({ apiKey: "test", baseURL: "https://google.test/v1beta" }).transcription(
  "gemini-3.5-transcribe",
  {
    api: "google-transcription",
  },
)
/**
 * Multipart fields of a recorded request, with repeated names collected in order. The boundary comes from the body:
 * each conversion of a FormData request to a web request picks a fresh one, so the recorded headers may not match.
 */
const formFields = (call: Call) =>
  Effect.promise(() =>
    new Response(call.body, {
      headers: { "content-type": `multipart/form-data; boundary=${call.body.slice(2, call.body.indexOf("\r\n"))}` },
    }).formData(),
  ).pipe(
    Effect.map((form) =>
      Object.fromEntries([...new Set(form.keys())].map((key) => [key, form.getAll(key).map((value) => String(value))])),
    ),
  )

const assemblyai = AssemblyAI.assemblyai({ apiKey: "aai-key", baseURL: "https://assemblyai.test" }).transcription(
  "universal-3-5-pro",
  { api: "assemblyai-transcription" },
)
const elevenlabs = ElevenLabs.elevenlabs({ apiKey: "test", baseURL: "https://elevenlabs.test" }).transcription(
  "scribe_v2",
  {
    api: "elevenlabs-transcription",
  },
)

describe("Transcription", () => {
  it.effect("rejects what a route cannot honor before sending anything", () =>
    Effect.gen(function* () {
      const errors = yield* Effect.all(
        [
          Transcription.generate({ model: openaiTranscription("gpt-4o-mini-transcribe"), audio, diarize: true }),
          Transcription.generate({ model: openaiTranscription("gpt-4o-mini-transcribe"), audio, timestamps: "word" }),
          Transcription.generate({ model: openaiTranscription("gpt-4o-transcribe-diarize"), audio, prompt: "Names" }),
          Transcription.generate({ model: deepgram, audio, prompt: "OpenCode" }),
          Transcription.generate({ model: google, audio, speakers: 2 }),
          Transcription.start({ model: deepgram, audio }),
          Transcription.generate({ model: deepgram, audio, http: { body: { callback: "https://hook.test" } } }),
          Transcription.generate({
            model: openaiTranscription("gpt-transcribe"),
            audio: Media.url("https://a.test/x.mp3"),
          }),
          Transcription.start({
            model: assemblyai,
            audio: Media.ref("file_1", { provider: "openai", mediaType: "audio/mpeg" }),
          }),
          Transcription.generate({
            model: openaiTranscription("gpt-transcribe"),
            audio: Media.bytes(Uint8Array.from([1, 2, 3]), "audio/x-unknown"),
          }),
          Transcription.generate({
            model: Google.google({ apiKey: "test" }).transcription("gemini-3.6-flash", { api: "google-transcription" }),
            audio,
          }),
        ].map((effect) => Effect.flip(effect)),
      )
      expect(errors.map((error) => [error.reason._tag, "operation" in error.reason && error.reason.operation])).toEqual(
        [
          ["Unsupported", "media.diarize"],
          ["Unsupported", "media.timestamps"],
          ["Unsupported", "media.prompt"],
          ["Unsupported", "media.prompt"],
          ["Unsupported", "media.speakers"],
          ["Unsupported", "transcription.start"],
          ["InvalidRequest", false],
          ["InvalidRequest", false],
          ["InvalidRequest", false],
          ["InvalidRequest", false],
          ["Unsupported", "transcription.model"],
        ],
      )
    }).pipe(Effect.provide(layer(() => Effect.die("an unsupported request reached the network")))),
  )

  it.effect("ignores unknown OpenAI stream events and fails on an error event with the frame", () =>
    Effect.gen(function* () {
      const sse = (...frames: ReadonlyArray<string>) => frames.map((frame) => `data: ${frame}\n\n`).join("")
      const failure = `{"type":"error","error":{"type":"server_error","code":"server_error","message":"The server had an error"}}`
      const bodies = [
        sse(
          `{"type":"transcript.text.delta","delta":"Hi"}`,
          `{"type":"transcript.text.future","payload":1}`,
          `{"type":"transcript.text.done","text":"Hi"}`,
          "[DONE]",
        ),
        sse(`{"type":"transcript.text.delta","delta":"Hi"}`, failure),
      ]
      const model = openaiTranscription("gpt-4o-mini-transcribe")
      const program = Effect.gen(function* () {
        const events = Array.from(yield* Stream.runCollect(Transcription.stream({ model, audio })))
        const error = yield* Stream.runCollect(Transcription.stream({ model, audio })).pipe(Effect.flip)
        return { events, error }
      })
      const { events, error } = yield* program.pipe(
        Effect.provide(
          layer((input) =>
            Effect.sync(() =>
              input.respond(bodies.shift() ?? "", { headers: { "content-type": "text/event-stream" } }),
            ),
          ),
        ),
      )

      expect(events.map((event) => event.type)).toEqual(["text-delta", "finish"])
      expect(error.reason).toMatchObject({ _tag: "Provider", body: failure })
      expect(error.message).toContain("The server had an error")
    }),
  )

  it.effect("streams whisper-1 as a single finish from a plain request", () =>
    Effect.gen(function* () {
      const bodies: Array<string> = []
      const events = Array.from(
        yield* Stream.runCollect(Transcription.stream({ model: openaiTranscription("whisper-1"), audio })).pipe(
          Effect.provide(
            layer((input) =>
              Effect.sync(() => {
                bodies.push(input.text)
                return input.respond(
                  JSON.stringify({ text: "Hello there.", usage: { type: "duration", seconds: 2 } }),
                  { headers: { "content-type": "application/json" } },
                )
              }),
            ),
          ),
        ),
      )

      expect(bodies[0]).not.toContain('name="stream"')
      expect(events).toEqual([
        expect.objectContaining({
          type: "finish",
          text: "Hello there.",
          usage: { audio: { input: { seconds: 2 } }, native: { openai: { type: "duration", seconds: 2 } } },
        }),
      ])
    }),
  )

  it.effect("ignores usage in a shape other than OpenAI's, such as OpenRouter's", () =>
    Effect.gen(function* () {
      const response = yield* Transcription.generate({
        model: openaiTranscription("openai/whisper-large-v3-turbo"),
        audio,
      }).pipe(
        Effect.provide(
          layer((input) =>
            Effect.succeed(
              input.respond(JSON.stringify({ text: "Hello there.", usage: { seconds: 1, cost: 0.0000075 } }), {
                headers: { "content-type": "application/json" },
              }),
            ),
          ),
        ),
      )

      expect(response.text).toBe("Hello there.")
      expect(response.usage).toBeUndefined()
    }),
  )

  it.effect("streams diarized segments and finishes with the accumulated segments", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const body = sseEvents(
        { type: "transcript.text.segment", id: "seg_0", text: " Hello", start: 0.25, end: 0.7, speaker: "A" },
        { type: "transcript.text.segment", id: "seg_1", text: " there.", start: 0.7, end: 1.25, speaker: "B" },
        { type: "transcript.text.done", text: "Hello there.", usage: { type: "duration", seconds: 2 } },
      )
      const events = Array.from(
        yield* Stream.runCollect(
          Transcription.stream({ model: openaiTranscription("gpt-4o-transcribe-diarize"), audio, diarize: true }),
        ).pipe(
          Effect.provide(
            layer((input) =>
              observe(calls, input).pipe(
                Effect.as(input.respond(body, { headers: { "content-type": "text/event-stream" } })),
              ),
            ),
          ),
        ),
      )

      const form = yield* formFields(calls[0])
      expect(form).toMatchObject({
        model: ["gpt-4o-transcribe-diarize"],
        response_format: ["diarized_json"],
        chunking_strategy: ["auto"],
        stream: ["true"],
      })
      const segments = [
        { text: "Hello", startSeconds: 0.25, endSeconds: 0.7, speaker: "A" },
        { text: "there.", startSeconds: 0.7, endSeconds: 1.25, speaker: "B" },
      ]
      expect(events).toEqual([
        { type: "segment", segment: segments[0] },
        { type: "segment", segment: segments[1] },
        expect.objectContaining({
          type: "finish",
          text: "Hello there.",
          segments,
          usage: { audio: { input: { seconds: 2 } }, native: { openai: { type: "duration", seconds: 2 } } },
        }),
      ])
    }),
  )

  it.effect("requests OpenCode's jeff-asr word timestamps as verbose_json", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const response = yield* Transcription.generate({
        model: OpenCode.opencode({ apiKey: "test" }).transcription("jeff-asr"),
        audio,
        timestamps: "word",
      }).pipe(
        Effect.provide(
          layer((input) =>
            observe(calls, input).pipe(
              Effect.as(
                json(input, {
                  task: "transcribe",
                  text: "Hello world",
                  language: "en",
                  duration: 1.25,
                  words: [
                    { word: "Hello", start: 0.0, end: 0.44 },
                    { word: "world", start: 0.48, end: 0.92 },
                  ],
                  segments: [{ id: 0, seek: 0, text: " Hello world", start: 0.0, end: 0.92 }],
                }),
              ),
            ),
          ),
        ),
      )

      expect(calls[0].url).toBe("https://opencode.ai/inference/openai/v1/audio/transcriptions")
      expect(yield* formFields(calls[0])).toMatchObject({
        model: ["jeff-asr"],
        response_format: ["verbose_json"],
        "timestamp_granularities[]": ["word"],
      })
      expect(response).toMatchObject({
        text: "Hello world",
        words: [
          { text: "Hello", startSeconds: 0.0, endSeconds: 0.44 },
          { text: "world", startSeconds: 0.48, endSeconds: 0.92 },
        ],
        segments: [{ text: "Hello world", startSeconds: 0.0, endSeconds: 0.92 }],
        durationSeconds: 1.25,
      })
    }),
  )

  it.effect("requests whisper-1 segment timestamps as verbose_json", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const response = yield* Transcription.generate({
        model: openaiTranscription("whisper-1"),
        audio,
        timestamps: "segment",
      }).pipe(
        Effect.provide(
          layer((input) =>
            observe(calls, input).pipe(
              Effect.as(
                json(input, {
                  text: "Hello there.",
                  language: "English",
                  duration: 1.25,
                  segments: [
                    { id: 0, text: " Hello", start: 0.25, end: 0.7 },
                    { id: 1, text: " there.", start: 0.7, end: 1.25 },
                  ],
                  usage: { type: "duration", seconds: 2 },
                }),
              ),
            ),
          ),
        ),
      )

      const form = yield* formFields(calls[0])
      expect(form).toMatchObject({
        model: ["whisper-1"],
        response_format: ["verbose_json"],
        "timestamp_granularities[]": ["segment"],
      })
      expect(form.stream).toBeUndefined()
      expect(response).toMatchObject({
        text: "Hello there.",
        segments: [
          { text: "Hello", startSeconds: 0.25, endSeconds: 0.7 },
          { text: "there.", startSeconds: 0.7, endSeconds: 1.25 },
        ],
        language: "english",
        durationSeconds: 1.25,
        usage: { audio: { input: { seconds: 2 } }, native: { openai: { type: "duration", seconds: 2 } } },
      })
    }),
  )

  it.effect("fails an OpenAI stream that ends without transcript.text.done as incomplete", () =>
    Effect.gen(function* () {
      const events: Array<TranscriptionEvent> = []
      const error = yield* Transcription.stream({ model: openaiTranscription("gpt-4o-mini-transcribe"), audio }).pipe(
        Stream.runForEach((event) => Effect.sync(() => events.push(event))),
        Effect.flip,
        Effect.provide(
          layer((input) =>
            Effect.succeed(
              input.respond(sseEvents({ type: "transcript.text.delta", delta: "Hel" }), {
                headers: { "content-type": "text/event-stream" },
              }),
            ),
          ),
        ),
      )

      expect(events).toEqual([{ type: "text-delta", text: "Hel" }])
      expect(error.reason).toMatchObject({ _tag: "Provider", problem: "incomplete-stream" })
      expect(error.reason.http?.status).toBe(200)
    }),
  )

  it.effect("takes audio as an asset or plain bytes, URLs and data URLs, sending what the asset would", () =>
    Effect.gen(function* () {
      const bytes = Uint8Array.from([0x49, 0x44, 0x33, 4, 0, 0])
      const send = (input: Media.Input) => {
        const calls: Array<Call> = []
        return Transcription.generate({ model: deepgram, audio: input }).pipe(
          Effect.provide(
            layer((request) =>
              observe(calls, request).pipe(
                Effect.as(json(request, { results: { channels: [{ alternatives: [{ transcript: "Hi." }] }] } })),
              ),
            ),
          ),
          Effect.map(() => ({ type: calls[0].headers.get("content-type"), body: calls[0].body })),
        )
      }
      const asset = yield* send(audio)
      expect(asset.type).toBe("audio/mpeg")
      expect(yield* send(bytes)).toEqual(asset)
      expect(yield* send(bytes.buffer)).toEqual(asset)
      expect(yield* send(`data:audio/mpeg;base64,${Buffer.from(bytes).toString("base64")}`)).toEqual(asset)
      expect(yield* send(new URL("https://a.test/call.mp3"))).toEqual(yield* send(Media.url("https://a.test/call.mp3")))
      expect(yield* send("https://a.test/call.mp3")).toEqual({
        type: "application/json",
        body: JSON.stringify({ url: "https://a.test/call.mp3" }),
      })
      expect(Transcription.request({ model: deepgram, audio }).audio).toBe(audio)
    }),
  )

  it.effect("sends a Deepgram URL source as a JSON body and repeats array query parameters", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const response = yield* Transcription.generate({
        model: deepgram,
        audio: Media.url("https://a.test/call.mp3", { mediaType: "audio/mpeg" }),
        language: "en",
        native: { keyterm: ["OpenCode", "Effect"] },
      }).pipe(
        Effect.provide(
          layer((input) =>
            observe(calls, input).pipe(
              Effect.as(
                json(input, {
                  metadata: { request_id: "dg_1", duration: 2 },
                  results: { channels: [{ alternatives: [{ transcript: "Hello there." }] }] },
                }),
              ),
            ),
          ),
        ),
      )

      expect(calls).toHaveLength(1)
      const url = new URL(calls[0].url)
      expect(url.origin + url.pathname).toBe("https://deepgram.test/v1/listen")
      expect([...url.searchParams]).toEqual([
        ["model", "nova-3"],
        ["smart_format", "true"],
        ["language", "en"],
        ["keyterm", "OpenCode"],
        ["keyterm", "Effect"],
      ])
      expect(calls[0].headers.get("content-type")).toBe("application/json")
      expect(JSON.parse(calls[0].body)).toEqual({ url: "https://a.test/call.mp3" })
      expect(response).toMatchObject({
        text: "Hello there.",
        usage: { audio: { input: { seconds: 2 } } },
        native: { deepgram: { requestId: "dg_1" } },
      })
    }),
  )

  it.effect("transcribes an AssemblyAI URL source without uploading it first", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const response = yield* Transcription.generate({
        model: assemblyai,
        audio: Media.url("https://a.test/call.mp3", { mediaType: "audio/mpeg" }),
      }).pipe(
        Effect.provide(
          layer((input) =>
            Effect.gen(function* () {
              const { call } = yield* observe(calls, input)
              if (call.method === "POST") return json(input, { id: "tr_1", status: "queued" })
              return json(input, { id: "tr_1", status: "completed", text: "Hello there.", audio_duration: 2 })
            }),
          ),
        ),
      )

      expect(calls.map((call) => `${call.method} ${call.url}`)).toEqual([
        "POST https://assemblyai.test/v2/transcript",
        "GET https://assemblyai.test/v2/transcript/tr_1",
        "GET https://assemblyai.test/v2/transcript/tr_1",
      ])
      expect(JSON.parse(calls[0].body)).toEqual({
        audio_url: "https://a.test/call.mp3",
        speech_models: ["universal-3-5-pro"],
        language_detection: true,
      })
      expect(response).toMatchObject({ text: "Hello there.", usage: { audio: { input: { seconds: 2 } } } })
    }),
  )

  it.effect("uploads inline audio to AssemblyAI, reads the job by ID, and surfaces failed transcripts", () =>
    Effect.gen(function* () {
      const calls: Array<{
        readonly method: string
        readonly url: string
        readonly auth: string | null
        readonly body: string
      }> = []
      const json = (value: unknown) => ({
        body: JSON.stringify(value),
        init: { headers: { "content-type": "application/json" } },
      })
      const polls = () => calls.filter((call) => call.url.endsWith("/tr_1")).length
      const failed = JSON.stringify({ id: "tr_2", status: "error", error: "Audio file could not be decoded" })
      const program = Effect.gen(function* () {
        const job = yield* Transcription.start({ model: assemblyai, audio, diarize: true, speakers: 2 })
        expect(job).toEqual({ id: "tr_1" })
        expect(yield* Transcription.status(assemblyai, job.id)).toEqual({ status: "running" })
        expect(yield* Transcription.status(assemblyai, job.id)).toEqual({ status: "running" })
        const response = yield* Transcription.result(assemblyai, job.id)
        expect(yield* Transcription.status(assemblyai, "tr_2")).toMatchObject({ status: "failed" })
        const failure = yield* Transcription.result(assemblyai, "tr_2").pipe(Effect.flip)
        return { response, failure }
      }).pipe(
        Effect.provide(
          layer((input) =>
            Effect.gen(function* () {
              const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              calls.push({
                method: web.method,
                url: web.url,
                auth: web.headers.get("authorization"),
                body: input.text,
              })
              if (web.url.endsWith("/tr_2"))
                return input.respond(failed, { headers: { "content-type": "application/json" } })
              const reply = web.url.endsWith("/v2/upload")
                ? json({ upload_url: "https://cdn.assemblyai.test/upload/1" })
                : web.method === "POST"
                  ? json({ id: "tr_1", status: "queued" })
                  : polls() < 3
                    ? json({ id: "tr_1", status: "processing" })
                    : json({
                        id: "tr_1",
                        status: "completed",
                        text: "Hello there.",
                        words: [
                          { text: "Hello", start: 250, end: 700, confidence: 0.9, speaker: "A" },
                          { text: "there.", start: 700, end: 1250, confidence: 0.8, speaker: "B" },
                        ],
                        utterances: [
                          { text: "Hello", start: 250, end: 700, speaker: "A" },
                          { text: "there.", start: 700, end: 1250, speaker: "B" },
                        ],
                        language_code: "en_us",
                        audio_duration: 2,
                      })
              return input.respond(reply.body, reply.init)
            }),
          ),
        ),
      )

      const { response, failure } = yield* program

      expect(calls.slice(0, 2).map((call) => [call.method, call.url, call.auth])).toEqual([
        ["POST", "https://assemblyai.test/v2/upload", "aai-key"],
        ["POST", "https://assemblyai.test/v2/transcript", "aai-key"],
      ])
      expect(JSON.parse(calls[1].body)).toEqual({
        audio_url: "https://cdn.assemblyai.test/upload/1",
        speech_models: ["universal-3-5-pro"],
        language_detection: true,
        speaker_labels: true,
        speakers_expected: 2,
      })
      expect(calls[2].url).toBe("https://assemblyai.test/v2/transcript/tr_1")
      expect(response.segments).toEqual([
        { text: "Hello", startSeconds: 0.25, endSeconds: 0.7, speaker: "A" },
        { text: "there.", startSeconds: 0.7, endSeconds: 1.25, speaker: "B" },
      ])
      expect(response.words?.[1]).toEqual({
        text: "there.",
        startSeconds: 0.7,
        endSeconds: 1.25,
        speaker: "B",
        confidence: 0.8,
      })
      expect(response).toMatchObject({
        text: "Hello there.",
        language: "en_us",
        usage: { audio: { input: { seconds: 2 } } },
      })
      expect(failure.reason).toMatchObject({ _tag: "Provider", body: failed })
    }),
  )

  it.effect("enables AssemblyAI speaker labels when only an expected speaker count is given", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      yield* Transcription.start({ model: assemblyai, audio: Media.url("https://a.test/call.mp3"), speakers: 2 }).pipe(
        Effect.provide(
          layer((input) => observe(calls, input).pipe(Effect.as(json(input, { id: "tr_1", status: "queued" })))),
        ),
      )
      expect(calls.map((call) => JSON.parse(call.body))).toEqual([
        {
          audio_url: "https://a.test/call.mp3",
          speech_models: ["universal-3-5-pro"],
          language_detection: true,
          speaker_labels: true,
          speakers_expected: 2,
        },
      ])
    }),
  )

  it.effect("rejects ElevenLabs prompts, webhooks, per-channel transcripts, and untimed diarization", () =>
    Effect.gen(function* () {
      const errors = yield* Effect.all(
        [
          Transcription.generate({ model: elevenlabs, audio, prompt: "OpenCode" }),
          Transcription.generate({ model: elevenlabs, audio, native: { webhook: true } }),
          Transcription.generate({ model: elevenlabs, audio, http: { body: { use_multi_channel: true } } }),
          Transcription.generate({
            model: elevenlabs,
            audio,
            diarize: true,
            native: { timestamps_granularity: "none" },
          }),
          Transcription.generate({
            model: elevenlabs,
            audio: Media.ref("file_1", { provider: "elevenlabs", mediaType: "audio/mpeg" }),
          }),
        ].map((effect) => Effect.flip(effect)),
      )
      expect(errors.map((error) => [error.reason._tag, "operation" in error.reason && error.reason.operation])).toEqual(
        [
          ["Unsupported", "media.prompt"],
          ["Unsupported", "transcription.webhook"],
          ["Unsupported", "transcription.multichannel"],
          ["Unsupported", "media.timestamps"],
          ["InvalidRequest", false],
        ],
      )
    }).pipe(Effect.provide(layer(() => Effect.die("an unsupported request reached the network")))),
  )

  it.effect("sends ElevenLabs URL audio as source_url and groups diarized words into speaker turns", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const token = (text: string, type: string, start: number, end: number, speaker_id?: string) => ({
        text,
        type,
        start,
        end,
        speaker_id,
        logprob: 0,
      })
      const response = yield* Transcription.generate({
        model: elevenlabs,
        audio: Media.url("https://a.test/call.mp3"),
        language: "en",
        speakers: 2,
        native: { keyterms: ["OpenCode", "Scribe"], tag_audio_events: true, diarize: false },
      }).pipe(
        Effect.provide(
          layer((input) =>
            observe(calls, input).pipe(
              Effect.as(
                json(input, {
                  language_code: "ENG",
                  text: "Ready? (laughs) Yes. Go",
                  words: [
                    token("Ready?", "word", 0, 0.5, "speaker_0"),
                    token(" ", "spacing", 0.5, 0.6, "speaker_0"),
                    token("(laughs)", "audio_event", 0.6, 1, "speaker_0"),
                    token(" ", "spacing", 1, 1.1, "speaker_0"),
                    token("Yes.", "word", 1.2, 1.5, "speaker_1"),
                    token(" ", "spacing", 1.5, 1.6, "speaker_1"),
                    token("Go", "word", 1.6, 1.9, "speaker_0"),
                  ],
                  transcription_id: "tr_1",
                  audio_duration_secs: 2,
                }),
              ),
            ),
          ),
        ),
      )

      // `observe` re-encodes the FormData with a new boundary, so read the boundary from the sent body.
      const boundary = /^--(\S+)/.exec(calls[0].body)?.[1]
      const form = yield* Effect.promise(() =>
        new Response(calls[0].body, {
          headers: { "content-type": `multipart/form-data; boundary=${boundary}` },
        }).formData(),
      )
      expect(calls[0].url).toBe("https://elevenlabs.test/v1/speech-to-text")
      expect(calls[0].headers.get("xi-api-key")).toBe("test")
      expect(Array.from(form.entries())).toEqual([
        ["model_id", "scribe_v2"],
        ["source_url", "https://a.test/call.mp3"],
        ["language_code", "en"],
        ["diarize", "true"],
        ["num_speakers", "2"],
        ["keyterms", "OpenCode"],
        ["keyterms", "Scribe"],
        ["tag_audio_events", "true"],
      ])
      expect(response.segments).toEqual([
        { text: "Ready?", startSeconds: 0, endSeconds: 0.5, speaker: "speaker_0" },
        { text: "Yes.", startSeconds: 1.2, endSeconds: 1.5, speaker: "speaker_1" },
        { text: "Go", startSeconds: 1.6, endSeconds: 1.9, speaker: "speaker_0" },
      ])
      expect(response.words?.map((word) => [word.text, word.speaker, word.confidence])).toEqual([
        ["Ready?", "speaker_0", 1],
        ["Yes.", "speaker_1", 1],
        ["Go", "speaker_0", 1],
      ])
      expect(response.language).toBe("eng")
      expect(response.usage).toEqual({ audio: { input: { seconds: 2 } } })
      expect(response.native).toEqual({ elevenlabs: { transcriptionId: "tr_1" } })
    }),
  )

  it.effect("rejects non-positive speaker counts before sending", () =>
    Effect.gen(function* () {
      for (const speakers of [0, -1, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
        const started = yield* Transcription.start({ model: assemblyai, audio, speakers }).pipe(Effect.flip)
        const generated = yield* Transcription.generate({ model: assemblyai, audio, speakers }).pipe(Effect.flip)
        expect(started.reason._tag).toBe("InvalidRequest")
        expect(generated.reason._tag).toBe("InvalidRequest")
      }
    }).pipe(Effect.provide(layer(() => Effect.die("an invalid transcription request reached the network")))),
  )

  it.effect("fails cancel as unsupported without sending a request, since AssemblyAI has no cancel endpoint", () =>
    Effect.gen(function* () {
      const error = yield* Transcription.cancel(assemblyai, "tr_1").pipe(Effect.flip)
      expect(error.reason).toMatchObject({ _tag: "Unsupported", operation: "transcription.cancel" })
    }).pipe(Effect.provide(layer(() => Effect.die("cancel reached the network")))),
  )

  it.effect("counts Gemini thinking tokens in outputTokens and preserves cache reads and raw usageMetadata", () =>
    Effect.gen(function* () {
      const response = yield* Transcription.generate({
        model: Google.google({ apiKey: "test", baseURL: "https://google.test/v1beta" }).transcription(
          "gemini-3.5-transcribe",
          { api: "google-transcription" },
        ),
        audio,
      })
      expect({
        outputTokens: response.usage?.outputTokens,
        reasoningTokens: response.usage?.reasoningTokens,
        cacheReadInputTokens: response.usage?.cacheReadInputTokens,
        nonCachedInputTokens: response.usage?.nonCachedInputTokens,
        rawThoughts: (response.usage?.native?.google as Record<string, unknown> | undefined)?.thoughtsTokenCount,
      }).toEqual({
        outputTokens: 60,
        reasoningTokens: 50,
        cacheReadInputTokens: 40,
        nonCachedInputTokens: 60,
        rawThoughts: 50,
      })
    }).pipe(
      Effect.provide(
        layer((input) =>
          Effect.succeed(
            input.respond(
              JSON.stringify({
                candidates: [{ content: { parts: [{ audioTranscription: { text: "hello" } }] }, finishReason: "STOP" }],
                usageMetadata: {
                  promptTokenCount: 100,
                  cachedContentTokenCount: 40,
                  candidatesTokenCount: 10,
                  thoughtsTokenCount: 50,
                  totalTokenCount: 160,
                },
                modelVersion: "gemini-3.5-transcribe",
              }),
              { headers: { "content-type": "application/json" } },
            ),
          ),
        ),
      ),
    ),
  )

  it.effect("keeps the AssemblyAI transcript ID when start returns an unknown status", () =>
    Effect.gen(function* () {
      const job = yield* Transcription.start({
        model: assemblyai,
        audio: Media.url("https://example.test/a.mp3", { mediaType: "audio/mpeg" }),
      })
      expect(job).toEqual({ id: "tr-1" })
    }).pipe(
      Effect.provide(
        layer((input) =>
          Effect.succeed(
            input.respond(JSON.stringify({ id: "tr-1", status: "waiting" }), {
              headers: { "content-type": "application/json" },
            }),
          ),
        ),
      ),
    ),
  )

  it.effect("sends http.query on AssemblyAI prepare uploads like on submit", () => {
    const urls: Array<string> = []
    return Effect.gen(function* () {
      yield* Transcription.start({
        model: assemblyai,
        audio,
        http: { query: { tenant: "t1" }, headers: { "x-tenant": "t1" } },
      })
      expect(urls).toEqual([
        "POST https://assemblyai.test/v2/upload?tenant=t1",
        "POST https://assemblyai.test/v2/transcript?tenant=t1",
      ])
    }).pipe(
      Effect.provide(
        layer((input) => {
          urls.push(`${input.request.method} ${input.request.url}`)
          const body = input.request.url.includes("/v2/upload")
            ? { upload_url: "https://cdn.assemblyai.test/upload/1" }
            : { id: "tr_1", status: "queued" }
          return Effect.succeed(input.respond(JSON.stringify(body), { headers: { "content-type": "application/json" } }))
        }),
      ),
    )
  })

  it.effect("rejects reading an AssemblyAI result before the transcript finishes", () =>
    Effect.gen(function* () {
      const error = yield* Transcription.result(assemblyai, "tr_1").pipe(Effect.flip)
      expect(error.reason._tag).toBe("JobIncomplete")
      expect(error.message).toBe("AssemblyAI generation tr_1 has not finished; await it before reading the result")
      expect(error.reason.body).toBe(JSON.stringify({ id: "tr_1", status: "processing" }))
      expect(error.reason.http?.status).toBe(200)
    }).pipe(
      Effect.provide(
        layer((input) =>
          Effect.succeed(
            input.respond(JSON.stringify({ id: "tr_1", status: "processing" }), {
              headers: { "content-type": "application/json" },
            }),
          ),
        ),
      ),
    ),
  )
})
