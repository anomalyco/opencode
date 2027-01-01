import { describe, expect, test } from "bun:test"
import { mkdtemp, readdir, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { Effect, Schema } from "effect"
import { HttpClientRequest } from "effect/http"
import { AIError, Media, Message } from "../src/effect.js"
import { SpeechEvent } from "../src/speech.js"
import { AI, type RunOptions, tool, ai } from "../src/index.js"
import { AssemblyAI } from "../src/providers/assemblyai.js"
import { OpenAI } from "../src/providers/openai.js"
import { XAI } from "../src/providers/xai.js"
import { handlerFetch, json } from "./lib/http.js"
import { finishChunk, toolCallChunk } from "./lib/openai-chunks.js"
import { sseEvents } from "./lib/sse.js"

const openai = OpenAI.openai({ apiKey: "test", baseURL: "https://openai.test/v1" })
const xai = XAI.xai({ apiKey: "test", baseURL: "https://xai.test/v1" })
const assemblyai = AssemblyAI.assemblyai({ apiKey: "test", baseURL: "https://assemblyai.test" }).transcription(
  "universal-2",
  {
    api: "assemblyai-transcription",
  },
)
const audio = Media.url("https://audio.test/hello.mp3")

const chatBody = sseEvents(
  { choices: [{ delta: { content: "Hello" } }] },
  { choices: [{ delta: { content: " world" } }] },
  { choices: [{ delta: {}, finish_reason: "stop" }] },
)

/**
 * Executor layer that answers chat completions with SSE text, image generations with one base64 PNG, xAI video
 * requests with a pending submission that succeeds on the second poll, speech with raw audio or SSE audio deltas, OpenAI
 * transcription with JSON or SSE text deltas, AssemblyAI transcripts that complete on the second poll, and `slow.test`
 * chat completions that send one text delta and never finish.
 */
const executor = (seen: Array<string>, requested?: (url: string) => void) =>
  handlerFetch((input) =>
    Effect.gen(function* () {
      const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
      seen.push(web.url)
      requested?.(web.url)
      if (web.url.endsWith("/images/generations"))
        return JSON.parse(input.text).stream === true
          ? input.respond(
              sseEvents(
                {
                  type: "image_generation.partial_image",
                  b64_json: "AQ==",
                  partial_image_index: 0,
                  output_format: "png",
                },
                { type: "image_generation.completed", b64_json: "AQID", output_format: "png" },
              ),
              { headers: { "content-type": "text/event-stream" } },
            )
          : input.respond(JSON.stringify({ data: [{ b64_json: "AQID" }], output_format: "png" }), {
              headers: { "content-type": "application/json" },
            })
      if (web.url.startsWith("https://slow.test"))
        return input.respond(
          new ReadableStream({
            start: (controller) =>
              controller.enqueue(
                new TextEncoder().encode(`data: ${JSON.stringify({ choices: [{ delta: { content: "Hello" } }] })}\n\n`),
              ),
          }),
          { headers: { "content-type": "text/event-stream" } },
        )
      if (web.url.endsWith("/chat/completions"))
        return input.respond(chatBody, { headers: { "content-type": "text/event-stream" } })
      if (web.url.endsWith("/audio/speech"))
        return JSON.parse(input.text).stream_format === "sse"
          ? input.respond(
              sseEvents(
                { type: "speech.audio.delta", audio: "AQI=" },
                { type: "speech.audio.delta", audio: "Aw==" },
                { type: "speech.audio.done", usage: { input_tokens: 4, output_tokens: 8, total_tokens: 12 } },
              ),
              { headers: { "content-type": "text/event-stream" } },
            )
          : input.respond(Uint8Array.from([1, 2, 3]), { headers: { "content-type": "audio/pcm" } })
      if (web.url.endsWith("/audio/transcriptions"))
        return input.text.includes('name="stream"')
          ? input.respond(
              sseEvents(
                { type: "transcript.text.delta", delta: "Hello" },
                { type: "transcript.text.delta", delta: " there." },
                { type: "transcript.text.done", text: "Hello there." },
              ),
              { headers: { "content-type": "text/event-stream" } },
            )
          : input.respond(JSON.stringify({ text: "Hello there." }), {
              headers: { "content-type": "application/json" },
            })
      if (web.url.endsWith("/v2/transcript"))
        return input.respond(JSON.stringify({ id: "tr_1", status: "queued" }), {
          headers: { "content-type": "application/json" },
        })
      if (web.url.endsWith("/v2/transcript/tr_1")) {
        const polls = seen.filter((url) => url.endsWith("/v2/transcript/tr_1")).length
        return input.respond(
          JSON.stringify(
            polls === 1
              ? { id: "tr_1", status: "processing" }
              : { id: "tr_1", status: "completed", text: "Hello there." },
          ),
          { headers: { "content-type": "application/json" } },
        )
      }
      if (web.url.endsWith("/videos/generations"))
        return input.respond(JSON.stringify({ request_id: "req_1" }), {
          headers: { "content-type": "application/json" },
        })
      if (web.url.endsWith("/videos/req_1")) {
        const polls = seen.filter((url) => url.endsWith("/videos/req_1")).length
        return input.respond(
          JSON.stringify(
            polls === 1
              ? { status: "pending", progress: 50 }
              : { status: "done", video: { url: "https://vidgen.x.ai/out.mp4" } },
          ),
          { headers: { "content-type": "application/json" } },
        )
      }
      return input.respond(JSON.stringify({ error: { message: "not found" } }), {
        status: 404,
        headers: { "content-type": "application/json" },
      })
    }),
  )

describe("AI promise client", () => {
  test("the default client has no dispose to kill its shared runtime", () => {
    expect("dispose" in ai).toBe(false)
    expect(Symbol.asyncDispose in ai).toBe(false)
    // @ts-expect-error The default client cannot be disposed with `await using`.
    const disposable: AsyncDisposable = ai
    void disposable
  })

  test("generates text, images, and streams over one managed runtime, and queues images", async () => {
    const seen: Array<string> = []
    const ai = AI.make({ fetch: executor(seen) })

    const request = ai.request({
      model: openai.model("gpt-4o-mini", { api: "chat-completions" }),
      prompt: "Say hello.",
    })
    const text = await ai.generate(request)
    expect(Message.text(text.message)).toBe("Hello world")
    expect(
      Message.text(
        (await ai.generate({ model: openai.model("gpt-4o-mini", { api: "chat-completions" }), prompt: "Say hello." }))
          .message,
      ),
    ).toBe("Hello world")

    const image = await ai.image.generate({
      model: openai.image("gpt-image-2", { api: "openai-images" }),
      prompt: "A lighthouse",
    })
    expect(image.images[0]).toBeInstanceOf(Media.Asset)
    expect(image.images[0].mediaType).toBe("image/png")
    expect(await ai.media.bytes(image.images[0])).toEqual(Uint8Array.from([1, 2, 3]))
    expect(await ai.media.dataUrl(image.images[0])).toBe("data:image/png;base64,AQID")
    const requested = await ai.image.generate(
      ai.image.request({ model: openai.image("gpt-image-2", { api: "openai-images" }), prompt: "A lighthouse" }),
    )
    expect(requested.images[0].mediaType).toBe("image/png")

    const deltas: Array<string> = []
    for await (const event of ai.stream(request)) {
      if (event.type === "text-delta") deltas.push(event.text)
    }
    expect(deltas).toEqual(["Hello", " world"])
    const directDeltas: Array<string> = []
    for await (const event of ai.stream({
      model: openai.model("gpt-4o-mini", { api: "chat-completions" }),
      prompt: "Say hello.",
    })) {
      if (event.type === "text-delta") directDeltas.push(event.text)
    }
    expect(directDeltas).toEqual(deltas)

    const imageEvents: Array<string> = []
    for await (const event of ai.image.stream({
      model: openai.image("gpt-image-2", { api: "openai-images" }),
      prompt: "A lighthouse",
    })) {
      imageEvents.push(event.type)
    }
    expect(imageEvents).toEqual(["image-partial", "image", "finish"])

    expect(seen).toEqual([
      "https://openai.test/v1/chat/completions",
      "https://openai.test/v1/chat/completions",
      "https://openai.test/v1/images/generations",
      "https://openai.test/v1/images/generations",
      "https://openai.test/v1/chat/completions",
      "https://openai.test/v1/chat/completions",
      "https://openai.test/v1/images/generations",
    ])

    await ai.dispose()
  })

  test("starts video jobs and reads their status and result by token over the same runtime", async () => {
    const seen: Array<string> = []
    const ai = AI.make({ fetch: executor(seen) })
    const model = xai.video("grok-imagine-video-1.5", { api: "xai-video" })

    const job = await ai.video.start({ model, prompt: "A kite" })
    expect(job).toEqual({ id: "req_1" })

    // The ID is plain text: store it and read the job back from any process.
    const id = job.id
    expect(await ai.video.status(model, id)).toEqual({ status: "running", progress: 0.5 })
    expect(await ai.video.status(model, id)).toEqual({ status: "completed" })
    const response = await ai.video.result(model, id)
    expect(response.videos[0]).toBeInstanceOf(Media.Asset)
    expect(response.videos[0].source).toMatchObject({ type: "url", url: "https://vidgen.x.ai/out.mp4" })
    expect(await ai.video.cancel(model, id)).toBeUndefined()

    expect(seen).toEqual([
      "https://xai.test/v1/videos/generations",
      "https://xai.test/v1/videos/req_1",
      "https://xai.test/v1/videos/req_1",
      "https://xai.test/v1/videos/req_1",
      "https://xai.test/v1/videos/req_1",
    ])
    await ai.dispose()
  })

  test("rejects image job calls on an inline route without a request", async () => {
    const seen: Array<string> = []
    const ai = AI.make({ fetch: executor(seen) })
    const model = openai.image("gpt-image-2", { api: "openai-images" })
    const reasons = await Promise.all(
      [
        ai.image.start({ model, prompt: "A lighthouse" }),
        ai.image.status(model, "job_1"),
        ai.image.result(model, "job_1"),
        ai.image.cancel(model, "job_1"),
      ].map((call) => call.then(() => undefined).catch((error: unknown) => error)),
    )
    expect(reasons).toEqual(
      ["start", "status", "result", "cancel"].map((operation) =>
        expect.objectContaining({
          reason: expect.objectContaining({ _tag: "Unsupported", operation: `image.${operation}` }),
        }),
      ),
    )
    expect(seen).toEqual([])
    await ai.dispose()
  })

  test("forwards per-call options to generate, stream, and loop, and checks compaction support", async () => {
    const seen: Array<string> = []
    const ai = AI.make({ fetch: executor([]) })
    const options: RunOptions = {
      middleware: async (request, next) => {
        seen.push(request.url)
        return next(request)
      },
    }
    const request = { model: openai.model("gpt-4o-mini", { api: "chat-completions" }), prompt: "Say hello." }

    expect(Message.text((await ai.generate(request, options)).message)).toBe("Hello world")
    await Array.fromAsync(ai.stream(request, options))
    await Array.fromAsync(ai.loop({ ...request, tools: [] }, options))
    expect(seen).toEqual(Array(3).fill("https://openai.test/v1/chat/completions"))

    const responses = ai.request({ model: openai.model("gpt-5"), prompt: "Hello" })
    expect(ai.canCompact(responses)).toBe(true)
    expect(ai.canCompact(responses, { mechanism: "trigger" })).toBe(true)
    expect(ai.canCompact(ai.request(request))).toBe(false)
    await ai.dispose()
  })

  test("reads a started transcription's status and result by job ID", async () => {
    const ai = AI.make({ fetch: executor([]) })
    const job = await ai.transcription.start({ model: assemblyai, audio })
    expect(job).toEqual({ id: "tr_1" })
    expect(await ai.transcription.status(assemblyai, job.id)).toEqual({ status: "running" })
    expect(await ai.transcription.status(assemblyai, job.id)).toEqual({ status: "completed" })
    expect((await ai.transcription.result(assemblyai, job.id)).text).toBe("Hello there.")
    expect(await ai.transcription.cancel(assemblyai, job.id).catch((error: unknown) => error)).toMatchObject({
      reason: { _tag: "Unsupported", operation: "transcription.cancel" },
    })
    await ai.dispose()
  })

  test("streams a queued transcription's progress, then its transcript", async () => {
    const ai = AI.make({ fetch: executor([]) })
    const events: Array<string> = []
    for await (const event of ai.transcription.stream({ model: assemblyai, audio }, { poll: { interval: 10 } }))
      events.push(event.type)
    expect(events).toEqual(["generation-progress", "finish"])
    await ai.dispose()
  })

  test("chunks yields an asset's bytes as they download", async () => {
    const download = async () =>
      new Response(
        new ReadableStream({
          start: (controller) => {
            controller.enqueue(Uint8Array.from([1, 2]))
            controller.enqueue(Uint8Array.from([3]))
            controller.close()
          },
        }),
        { headers: { "content-type": "image/png" } },
      )
    const ai = AI.make({ fetch: Object.assign(download, { preconnect: globalThis.fetch.preconnect }) })
    const read = async (asset: Media.Asset) => {
      const chunks: Array<Uint8Array> = []
      for await (const chunk of ai.media.chunks(asset)) chunks.push(chunk)
      return chunks
    }
    try {
      expect(await read(Media.bytes(Uint8Array.from([1, 2, 3]), "image/png"))).toEqual([Uint8Array.from([1, 2, 3])])
      expect(await read(Media.base64("AQID", "image/png"))).toEqual([Uint8Array.from([1, 2, 3])])
      expect((await read(Media.url("https://cdn.test/image.png"))).flatMap((chunk) => [...chunk])).toEqual([1, 2, 3])
    } finally {
      await ai.dispose()
    }
  })

  test("reads, writes, and decodes assets without leaving promises", async () => {
    const ai = AI.make({ fetch: executor([]) })
    const dir = await mkdtemp(join(tmpdir(), "ai-promise-"))
    try {
      const png = Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3])
      await Bun.write(join(dir, "source.bin"), png)

      const asset = await ai.media.file(join(dir, "source.bin"))
      expect(asset.mediaType).toBe("image/png")
      await ai.media.write(asset, join(dir, "copy.png"))
      expect(await ai.media.bytes(await ai.media.file(join(dir, "copy.png")))).toEqual(png)

      // A failed download leaves the existing file as it was and cleans up its temporary file.
      const failed = await ai.media
        .write(Media.url("https://cdn.test/expired.png"), join(dir, "copy.png"))
        .catch((error: unknown) => error)
      expect(failed instanceof AIError && failed.reason.http?.status).toBe(404)
      expect(await ai.media.bytes(await ai.media.file(join(dir, "copy.png")))).toEqual(png)
      expect((await readdir(dir)).sort()).toEqual(["copy.png", "source.bin"])
    } finally {
      await rm(dir, { recursive: true })
      await ai.dispose()
    }
  })

  test("generates, streams, and starts transcriptions over the same runtime", async () => {
    const ai = AI.make({ fetch: executor([]) })
    const audio = Media.url("https://audio.test/hello.mp3")
    const bytes = Media.bytes(Uint8Array.from([0x49, 0x44, 0x33]), "audio/mpeg")

    expect(
      (
        await ai.transcription.generate({
          model: openai.transcription("gpt-4o-mini-transcribe", { api: "openai-transcription" }),
          audio: bytes,
        })
      ).text,
    ).toBe("Hello there.")

    const deltas: Array<string> = []
    for await (const event of ai.transcription.stream({
      model: openai.transcription("gpt-4o-mini-transcribe", { api: "openai-transcription" }),
      audio: bytes,
    }))
      if (event.type === "text-delta") deltas.push(event.text)
    expect(deltas).toEqual(["Hello", " there."])

    const model = AssemblyAI.assemblyai({ apiKey: "test", baseURL: "https://assemblyai.test" }).transcription(
      "universal-2",
      {
        api: "assemblyai-transcription",
      },
    )
    expect(await ai.transcription.start({ model, audio })).toEqual({ id: "tr_1" })
    expect((await ai.transcription.generate({ model, audio }, { poll: { interval: 10 } })).text).toBe("Hello there.")
    await ai.dispose()
  })

  test("generates and streams speech over the same runtime", async () => {
    const ai = AI.make({ fetch: executor([]) })
    const model = openai.speech("gpt-4o-mini-tts", { api: "openai-speech" })

    const response = await ai.speech.generate({ model, text: "Hello", voice: "coral", format: "pcm" })
    expect(await ai.media.bytes(response.audio)).toEqual(Uint8Array.from([1, 2, 3]))

    const events: Array<SpeechEvent> = []
    for await (const event of ai.speech.stream({ model, text: "Hello", voice: "coral" })) events.push(event)
    expect(events.map((event) => event.type)).toEqual(["audio-delta", "audio-delta", "finish"])
    const finish = events.find((event) => event.type === "finish")
    expect(await ai.media.bytes(finish!.audio)).toEqual(Uint8Array.from([1, 2, 3]))
    await ai.dispose()
  })

  test("rethrows AIError unchanged and honors abort signals", async () => {
    const ai = AI.make({ fetch: executor([]) })

    const failure = await ai
      .generate(ai.request({ model: openai.model("gpt-5"), prompt: "Hello" }))
      .then(() => undefined)
      .catch((error: unknown) => error)
    expect(failure).toBeInstanceOf(AIError)
    expect(failure instanceof AIError && failure.reason.http?.status).toBe(404)

    const invalidLLM = await ai
      // @ts-expect-error Invalid input must reject with AIError instead of throwing synchronously.
      .generate({ model: openai.model("gpt-5"), messages: [{ role: "bogus" }] })
      .catch((error: unknown) => error)
    expect(invalidLLM instanceof AIError && invalidLLM.reason._tag).toBe("InvalidRequest")

    const invalid = await ai.image
      .generate({ model: openai.image("gpt-image-2", { api: "openai-images" }), prompt: "A lighthouse", n: 1.5 })
      .catch((error: unknown) => error)
    expect(invalid instanceof AIError && invalid.reason._tag).toBe("InvalidRequest")

    const controller = new AbortController()
    controller.abort()
    const aborted = await ai
      .generate(ai.request({ model: openai.model("gpt-4o-mini", { api: "chat-completions" }), prompt: "Hello" }), {
        signal: controller.signal,
      })
      .then(() => "completed")
      .catch(() => "aborted")
    expect(aborted).toBe("aborted")

    await ai.dispose()
  })

  test("an already aborted call rejects with no request, value or file", async () => {
    const seen: Array<string> = []
    const ai = AI.make({ fetch: executor(seen) })
    const controller = new AbortController()
    controller.abort()
    const signal = controller.signal
    const asset = Media.bytes(Uint8Array.from([1, 2, 3]), "image/png")
    const directory = await mkdtemp(join(tmpdir(), "ai-aborted-"))
    try {
      const results = await Promise.all(
        [
          ai.media.bytes(asset, { signal }),
          ai.generate({ model: openai.model("gpt-4o-mini", { api: "chat-completions" }), prompt: "Hello" }, { signal }),
          ai.media.write(asset, join(directory, "out.png"), { signal }),
        ].map((call) =>
          call.then(
            () => "resolved",
            (error: unknown) => error === signal.reason,
          ),
        ),
      )
      expect(results).toEqual([true, true, true])
      expect(seen).toEqual([])
      expect(await readdir(directory)).toEqual([])
    } finally {
      await rm(directory, { recursive: true, force: true })
      await ai.dispose()
    }
  })

  test("aborted calls reject and aborted streams throw with the signal's reason", async () => {
    let requested = Promise.withResolvers<void>()
    const ai = AI.make({ fetch: executor([], () => requested.resolve()) })
    const slow = OpenAI.openai({ apiKey: "test", baseURL: "https://slow.test/v1" }).model("gpt-4o-mini", {
      api: "chat-completions",
    })
    const aborted = new AbortController()
    aborted.abort()
    const reason = new Error("mine")

    const rejected = await ai
      .generate({ model: slow, prompt: "Hello" }, { signal: aborted.signal })
      .catch((error: unknown) => error)
    expect(rejected).toBe(aborted.signal.reason)
    expect(rejected).toMatchObject({ name: "AbortError" })

    const inFlight = new AbortController()
    requested = Promise.withResolvers<void>()
    const pending = ai
      .generate({ model: slow, prompt: "Hello" }, { signal: inFlight.signal })
      .catch((error: unknown) => error)
    await requested.promise
    inFlight.abort(reason)
    expect(await pending).toBe(reason)

    const preAborted = await Array.fromAsync(
      ai.speech.stream(
        { model: openai.speech("gpt-4o-mini-tts", { api: "openai-speech" }), text: "Hello" },
        { signal: aborted.signal },
      ),
    ).catch((error: unknown) => error)
    expect(preAborted).toBe(aborted.signal.reason)
    expect(preAborted).toMatchObject({ name: "AbortError" })

    const midStream = new AbortController()
    const deltas: Array<string> = []
    const midStreamFailure = await Array.fromAsync(
      ai.stream({ model: slow, prompt: "Hello" }, { signal: midStream.signal }),
      (event) => {
        if (event.type !== "text-delta") return
        deltas.push(event.text)
        midStream.abort()
      },
    ).catch((error: unknown) => error)
    expect(deltas).toEqual(["Hello"])
    expect(midStreamFailure).toBe(midStream.signal.reason)
    expect(midStreamFailure).toMatchObject({ name: "AbortError" })

    const polling = new AbortController()
    const events: Array<string> = []
    const eventsFailure = await Array.fromAsync(
      ai.transcription.stream({ model: assemblyai, audio }, { poll: { interval: 60_000 }, signal: polling.signal }),
      (event) => {
        events.push(event.type)
        polling.abort(reason)
      },
    ).catch((error: unknown) => error)
    expect(events).toEqual(["generation-progress"])
    expect(eventsFailure).toBe(reason)

    await ai.dispose()
  })

  test("breaking out of an abortable stream cleans up without throwing", async () => {
    const ai = AI.make({ fetch: executor([]) })
    const slow = OpenAI.openai({ apiKey: "test", baseURL: "https://slow.test/v1" }).model("gpt-4o-mini", {
      api: "chat-completions",
    })
    const controller = new AbortController()
    const deltas: Array<string> = []
    for await (const event of ai.stream({ model: slow, prompt: "Hello" }, { signal: controller.signal })) {
      if (event.type !== "text-delta") continue
      deltas.push(event.text)
      break
    }
    controller.abort()
    expect(deltas).toEqual(["Hello"])
    await ai.dispose()
  })

  test("a loop aborted by one tool starts no later tool of the step", async () => {
    const bodies: Array<string> = []
    const ai = AI.make({
      fetch: handlerFetch((input) => {
        bodies.push(input.text)
        return Effect.succeed(
          input.respond(
            sseEvents(
              toolCallChunk("call-1", "wait", "{}"),
              toolCallChunk("call-2", "stop", "{}", 1),
              toolCallChunk("call-3", "wait", "{}", 2),
              finishChunk("tool_calls"),
            ),
            { headers: { "content-type": "text/event-stream" } },
          ),
        )
      }),
    })
    const controller = new AbortController()
    const reason = new Error("stopped by a tool")
    const started: Array<{ readonly id: string; readonly signal: AbortSignal }> = []
    const wait = tool({
      name: "wait",
      description: "Wait until aborted.",
      input: Schema.Struct({}),
      execute: (_, context) => {
        started.push(context)
        return new Promise<string>(() => {})
      },
    })
    const stop = tool({
      name: "stop",
      description: "Abort the loop.",
      input: Schema.Struct({}),
      execute: async (_, context) => {
        started.push(context)
        controller.abort(reason)
        return "stopped"
      },
    })

    const failure = await ai
      .loop(
        { model: openai.model("gpt-4o-mini", { api: "chat-completions" }), prompt: "Go", tools: [wait, stop] },
        { signal: controller.signal },
      )
      .collect()
      .catch((error: unknown) => error)

    expect(failure).toBe(reason)
    expect(started.map((context) => context.id)).toEqual(["call-1", "call-2"])
    expect(started[0]?.signal.aborted).toBe(true)
    expect(bodies).toHaveLength(1)
    await ai.dispose()
  })

  test("loops with async tools and sends rejections back to the model as error results", async () => {
    const bodies: Array<string> = []
    const ai = AI.make({
      fetch: handlerFetch((input) => {
        bodies.push(input.text)
        return Effect.succeed(
          input.respond(
            bodies.length === 1
              ? sseEvents(
                  toolCallChunk("call-1", "read_file", JSON.stringify({ path: "a.txt" })),
                  toolCallChunk("call-2", "read_file", JSON.stringify({ path: "missing.txt" }), 1),
                  toolCallChunk("call-3", "read_file", JSON.stringify({ path: "empty.txt" }), 2),
                  finishChunk("tool_calls"),
                )
              : chatBody,
            { headers: { "content-type": "text/event-stream" } },
          ),
        )
      }),
    })
    const read_file = tool({
      name: "read_file",
      description: "Read a file.",
      input: Schema.Struct({ path: Schema.String }),
      execute: async ({ path }) => {
        if (path === "missing.txt") throw new Error(`No such file: ${path}`)
        if (path === "empty.txt") return
        return "hello"
      },
    })

    const events = await Array.fromAsync(
      ai.loop({
        model: openai.model("gpt-4o-mini", { api: "chat-completions" }),
        prompt: "Read the files.",
        tools: [read_file],
      }),
    )

    expect(events.filter((event) => event.type === "tool-result").map((event) => event.result)).toEqual([
      { type: "text", value: "hello" },
      { type: "error", value: "No such file: missing.txt" },
      { type: "json", value: null },
    ])
    expect(JSON.parse(bodies[1]).messages.filter((message: { role: string }) => message.role === "tool")).toEqual([
      expect.objectContaining({ tool_call_id: "call-1", content: "hello" }),
      expect.objectContaining({ tool_call_id: "call-2", content: "No such file: missing.txt" }),
      expect.objectContaining({ tool_call_id: "call-3", content: "null" }),
    ])
    expect(events.filter((event) => event.type === "text-delta").map((event) => event.text)).toEqual([
      "Hello",
      " world",
    ])
    await ai.dispose()
  })

  test("an abort during a tool rejects the loop instead of sending the tool's abort to the model", async () => {
    const bodies: Array<string> = []
    const ai = AI.make({
      fetch: handlerFetch((input) => {
        bodies.push(input.text)
        return Effect.succeed(
          input.respond(sseEvents(toolCallChunk("call-1", "wait", "{}"), finishChunk("tool_calls")), {
            headers: { "content-type": "text/event-stream" },
          }),
        )
      }),
    })
    const controller = new AbortController()
    const wait = tool({
      name: "wait",
      description: "Wait until aborted.",
      input: Schema.Struct({}),
      execute: (_input, context) =>
        new Promise((_resolve, reject) => {
          context.signal.addEventListener("abort", () => reject(context.signal.reason))
          controller.abort()
        }),
    })

    const rejected = await Array.fromAsync(
      ai.loop(
        { model: openai.model("gpt-4o-mini", { api: "chat-completions" }), prompt: "Wait.", tools: [wait] },
        { signal: controller.signal },
      ),
    ).catch((error: unknown) => error)

    expect(rejected).toBe(controller.signal.reason)
    expect(bodies).toHaveLength(1)
    await ai.dispose()
  })

  test("collects a stream and a loop into their final results", async () => {
    const ai = AI.make({
      fetch: handlerFetch((input) =>
        Effect.succeed(
          input.respond(
            JSON.parse(input.text).messages.some((message: { role: string }) => message.role === "tool")
              ? chatBody
              : sseEvents(
                  toolCallChunk("call-1", "read_file", JSON.stringify({ path: "a.txt" })),
                  finishChunk("tool_calls"),
                ),
            { headers: { "content-type": "text/event-stream" } },
          ),
        ),
      ),
    })
    const execute = async () => "hello"
    const read_file = tool({
      name: "read_file",
      description: "Read a file.",
      input: Schema.Struct({ path: Schema.String }),
      execute,
    })
    const model = openai.model("gpt-4o-mini", { api: "chat-completions" })
    // The tool keeps the given `execute`, and the loop still runs a spread copy of it.
    expect(read_file.execute).toBe(execute)

    const looped = await ai.loop({ model, prompt: "Read the file.", tools: [{ ...read_file }] }).collect()
    expect(Message.text(looped.message)).toBe("Hello world")
    expect(looped.steps).toHaveLength(2)
    expect(looped.messages.map((message) => message.role)).toEqual(["assistant", "tool", "assistant"])
    expect(looped.finish.reason).toBe("stop")

    const generated = await ai.generate({ model, prompt: "Read the file." })
    expect(generated.message.role).toBe("assistant")
    expect(generated.finish.reason).toBe("tool-calls")

    // Spreading a Promise tool with a replaced execute still runs, receives AbortSignal, and converts errors.
    let receivedSignal: AbortSignal | undefined
    const replaced = {
      ...read_file,
      execute: async (input: { readonly path: string }, context: { readonly signal: AbortSignal }) => {
        receivedSignal = context.signal
        return `replaced:${input.path}`
      },
    }
    const spreadLooped = await ai.loop({ model, prompt: "Read the file.", tools: [replaced] }).collect()
    expect(receivedSignal).toBeInstanceOf(AbortSignal)
    expect(Message.text(spreadLooped.message)).toBe("Hello world")
    expect(spreadLooped.messages[1]?.role === "tool" && spreadLooped.messages[1].content[0]?.result).toEqual({
      type: "text",
      value: "replaced:a.txt",
    })

    // Same for a spread Promise tool added via Message.tools(...).
    let addedSignal: AbortSignal | undefined
    const added = {
      ...read_file,
      execute: async (input: { readonly path: string }, context: { readonly signal: AbortSignal }) => {
        addedSignal = context.signal
        return `added:${input.path}`
      },
    }
    const addedLooped = await ai
      .loop({ model, messages: [Message.user("Read the file."), Message.tools({ add: [added] })], tools: [] })
      .collect()
    expect(addedSignal).toBeInstanceOf(AbortSignal)
    expect(addedLooped.messages[1]?.role === "tool" && addedLooped.messages[1].content[0]?.result).toEqual({
      type: "text",
      value: "added:a.txt",
    })
    await ai.dispose()
  })

  test("rejects calls on a disposed client with InvalidRequest and makes dispose idempotent", async () => {
    let calls = 0
    const model = openai.model("gpt-4o-mini", { api: "chat-completions" })
    const countingFetch = handlerFetch((input) => {
      calls++
      return Effect.succeed(input.respond(chatBody, { headers: { "content-type": "text/event-stream" } }))
    })

    // 1) Client disposed after use
    const used = AI.make({ fetch: countingFetch })
    expect(await used.text({ model, prompt: "Hi" })).toBe("Hello world")
    expect(calls).toBe(1)
    await used.dispose()
    await used.dispose()

    const textError = await used.text({ model, prompt: "Hi" }).catch((error: unknown) => error)
    expect(textError).toBeInstanceOf(AIError)
    expect((textError as AIError).reason).toMatchObject({ _tag: "InvalidRequest", message: "client is disposed" })

    const streamError = await (async () => {
      try {
        for await (const _ of used.stream({ model, prompt: "Hi" })) {
          // should not yield
        }
        return undefined
      } catch (error) {
        return error
      }
    })()
    expect(streamError).toBeInstanceOf(AIError)
    expect((streamError as AIError).reason).toMatchObject({ _tag: "InvalidRequest", message: "client is disposed" })

    const writeError = await used.media
      .write(Media.bytes(Uint8Array.from([1, 2]), "image/png"), join(tmpdir(), "should-not-exist.png"))
      .catch((error: unknown) => error)
    expect(writeError).toBeInstanceOf(AIError)
    expect((writeError as AIError).reason).toMatchObject({ _tag: "InvalidRequest", message: "client is disposed" })

    // 2) Client disposed before first use never builds a runtime or hits the network
    const unused = AI.make({ fetch: countingFetch })
    await unused.dispose()
    const unusedError = await unused.text({ model, prompt: "Hi" }).catch((error: unknown) => error)
    expect(unusedError).toBeInstanceOf(AIError)
    expect((unusedError as AIError).reason).toMatchObject({ _tag: "InvalidRequest", message: "client is disposed" })
    expect(calls).toBe(1)
  })
  test("compacts through the endpoint and the trigger, and rejects unsupported routes with AIError", async () => {
    const checkpoint = { type: "compaction", id: "cmp_1", encrypted_content: "opaque" }
    const paths: Array<string> = []
    const ai = AI.make({
      fetch: handlerFetch((input) =>
        Effect.gen(function* () {
          const path = new URL((yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)).url).pathname
          paths.push(path)
          if (path === "/v1/responses/compact")
            return json(input, {
              object: "response.compaction",
              output: [checkpoint],
              usage: { input_tokens: 100, output_tokens: 10, total_tokens: 110 },
            })
          expect(JSON.parse(input.text).input.at(-1)).toEqual({ type: "compaction_trigger" })
          return input.respond(
            sseEvents({ type: "response.completed", response: { id: "resp_1", output: [checkpoint] } }),
            { headers: { "content-type": "text/event-stream" } },
          )
        }),
      ),
    })
    const request = ai.request({ model: openai.model("gpt-5"), prompt: "Hello" })

    const compacted = await ai.compact(request)
    expect(compacted.replacement.flatMap((message) => message.content.map((part) => part.type))).toEqual(["compaction"])
    expect(compacted.usage?.totalTokens).toBe(110)

    const triggered = await ai.compact(request, { mechanism: "trigger" })
    expect(triggered.checkpoint).toMatchObject({ id: "cmp_1", encrypted: "opaque" })
    expect(triggered.responseID).toBe("resp_1")
    expect(paths).toEqual(["/v1/responses/compact", "/v1/responses"])

    const unsupported = await ai
      // @ts-expect-error Untyped callers on routes without a compact endpoint must reject with AIError.
      .compact(ai.request({ model: openai.model("gpt-4o-mini", { api: "chat-completions" }), prompt: "Hello" }))
      .catch((error: unknown) => error)
    expect(unsupported instanceof AIError && unsupported.reason._tag).toBe("Unsupported")
    expect(paths).toHaveLength(2)
    await ai.dispose()
  })

  test("text rejects built requests and tools at runtime without sending", async () => {
    const seen: Array<string> = []
    const client = AI.make({ fetch: executor(seen) })
    const model = openai.model("gpt-4o-mini", { api: "chat-completions" })
    const built = client.request({ model, prompt: "Hello" })

    const calls = [
      // @ts-expect-error Built requests are rejected at compile time and runtime.
      () => client.text(built),
      // @ts-expect-error Plain input with `tools` is rejected at compile time and runtime.
      () => client.text({ model, prompt: "Hello", tools: [] }),
      // @ts-expect-error Plain input with `toolChoice` is rejected at compile time and runtime.
      () => client.text({ model, prompt: "Hello", toolChoice: "auto" }),
      () =>
        client.text({
          model,
          messages: [
            Message.tools({ add: [tool({ name: "echo", description: "Echo", input: Schema.String })] }),
            Message.user("Hello"),
          ],
        }),
    ]
    for (const call of calls) {
      const error = await call().catch((err: unknown) => err)
      expect(error).toBeInstanceOf(AIError)
      expect(error instanceof AIError && error.reason._tag).toBe("InvalidRequest")
      expect(error instanceof AIError && error.message).toContain("ai.generate")
    }
    expect(seen).toEqual([])
    await client.dispose()
  })

  test("the default client is created lazily", () => {
    expect(typeof ai.generate).toBe("function")
    expect(typeof ai.image.generate).toBe("function")
    expect(typeof ai.video.start).toBe("function")
    expect(typeof ai.speech.generate).toBe("function")
  })

  test("await using closes the client's own WebSocket pool when the block exits", async () => {
    const state = { opens: 0, closes: 0 }
    const closed = Promise.withResolvers<void>()
    const server = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch: (request, server) => (server.upgrade(request) ? undefined : new Response("upgrade", { status: 426 })),
      websocket: {
        open: () => void state.opens++,
        close: () => {
          state.closes++
          closed.resolve()
        },
        message: (socket) => {
          const item = { type: "message", id: "msg_1", role: "assistant", status: "completed" }
          const frames = [
            { type: "response.created", response: { id: "resp_1" } },
            { type: "response.output_item.added", output_index: 0, item },
            { type: "response.output_text.delta", item_id: "msg_1", output_index: 0, delta: "Hi" },
            {
              type: "response.output_item.done",
              output_index: 0,
              item: { ...item, content: [{ type: "output_text", text: "Hi" }] },
            },
            { type: "response.completed", response: { id: "resp_1", status: "completed" } },
          ]
          frames.forEach((frame) => socket.send(JSON.stringify(frame)))
        },
      },
    })
    try {
      const model = OpenAI.openai({ apiKey: "test", baseURL: server.url.toString() }).model("gpt-5.3-codex")
      {
        await using client = AI.make({
          fetch: handlerFetch(() => Effect.die("unexpected HTTP")),
          webSocket: true,
        })
        const response = await client.generate({ model, prompt: "hi" }, { webSocket: { session: "chat" } })
        expect(Message.text(response.message)).toBe("Hi")
        expect(state.opens).toBe(1)
        expect(state.closes).toBe(0)
      }
      await closed.promise
      expect(state.opens).toBe(1)
      expect(state.closes).toBe(1)
    } finally {
      await server.stop(true)
    }
  })
})
