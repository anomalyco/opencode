import { describe, expect, test } from "bun:test"
import { mkdtemp, readdir, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { Effect, Layer, Schema } from "effect"
import { HttpClientRequest } from "effect/http"
import { AIError, Media, Message } from "../src/effect.js"
import { SpeechEvent } from "../src/experimental.js"
import { RequestExecutor } from "../src/route/executor.js"
import { AI } from "../src/index.js"
import { AssemblyAI, OpenAI, XAI } from "../src/providers.js"
import { handlerLayer, json } from "./lib/http.js"
import { finishChunk, toolCallChunk } from "./lib/openai-chunks.js"
import { sseEvents } from "./lib/sse.js"

const openai = OpenAI.openai({ apiKey: "test", baseURL: "https://openai.test/v1" })
const xai = XAI.xai({ apiKey: "test", baseURL: "https://xai.test/v1" })
const assemblyai = AssemblyAI.assemblyai({ apiKey: "test", baseURL: "https://assemblyai.test" }).model("universal-2", {
  api: "assemblyai-transcription",
})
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
const executor = (seen: Array<string>) =>
  RequestExecutor.layer.pipe(
    Layer.provide(
      handlerLayer((input) =>
        Effect.gen(function* () {
          const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
          seen.push(web.url)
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
                    new TextEncoder().encode(
                      `data: ${JSON.stringify({ choices: [{ delta: { content: "Hello" } }] })}\n\n`,
                    ),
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
          if (web.url === "https://vidgen.x.ai/out.mp4")
            return input.respond(Uint8Array.from([4, 5, 6]), { headers: { "content-type": "video/mp4" } })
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
      ),
    ),
  )

describe("AI promise client", () => {
  test("generates text, images, and streams over one managed runtime, and queues images", async () => {
    const seen: Array<string> = []
    const ai = AI.make({ layer: executor(seen) })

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
      model: openai.model("gpt-image-2", { api: "openai-images" }),
      prompt: "A lighthouse",
    })
    expect(image.images[0]).toBeInstanceOf(Media.Asset)
    expect(image.images[0].mediaType).toBe("image/png")
    expect(await ai.run(image.images[0].bytes())).toEqual(Uint8Array.from([1, 2, 3]))
    const requested = await ai.image.generate(
      ai.image.request({ model: openai.model("gpt-image-2", { api: "openai-images" }), prompt: "A lighthouse" }),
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
      model: openai.model("gpt-image-2", { api: "openai-images" }),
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
    const ai = AI.make({ layer: executor(seen) })
    const model = xai.model("grok-imagine-video-1.5", { api: "xai-video" })

    const job = await ai.video.start({ model, prompt: "A kite" })
    expect(job).toEqual({ id: "req_1" })

    // The ID is plain text: store it and read the job back from any process.
    const id = job.id
    expect(await ai.video.status(model, id)).toEqual({ status: "running", progress: 0.5 })
    expect(await ai.video.status(model, id)).toEqual({ status: "completed" })
    const response = await ai.video.result(model, id)
    expect(response.videos[0]).toBeInstanceOf(Media.Asset)
    expect(response.videos[0].source).toMatchObject({ type: "url", url: "https://vidgen.x.ai/out.mp4" })
    expect(await ai.video.cancel(model, id).catch((error: unknown) => error)).toMatchObject({
      reason: { _tag: "UnsupportedOperation" },
    })

    expect(seen).toEqual([
      "https://xai.test/v1/videos/generations",
      "https://xai.test/v1/videos/req_1",
      "https://xai.test/v1/videos/req_1",
      "https://xai.test/v1/videos/req_1",
    ])
    await ai.dispose()
  })

  test("awaits the reads of assets it returns, through its own executor", async () => {
    const seen: Array<string> = []
    const ai = AI.make({ layer: executor(seen) })
    const model = xai.model("grok-imagine-video-1.5", { api: "xai-video" })
    await ai.video.status(model, "req_1")
    await ai.video.status(model, "req_1")
    const [video] = (await ai.video.result(model, "req_1")).videos

    const chunks: Array<number> = []
    for await (const chunk of video.stream()) chunks.push(...chunk)
    expect(chunks).toEqual([4, 5, 6])
    expect(await video.bytes()).toEqual(Uint8Array.from([4, 5, 6]))
    expect(await video.base64()).toBe("BAUG")
    expect(await video.dataUrl()).toBe(`data:${video.mediaType};base64,BAUG`)
    const owned = await video.materialize()
    expect(owned.source.type).toBe("bytes")
    expect(await owned.bytes()).toEqual(Uint8Array.from([4, 5, 6]))
    expect(seen.filter((url) => url === "https://vidgen.x.ai/out.mp4")).toHaveLength(2)

    const image = await ai.image.generate({ model: openai.model("gpt-image-2", { api: "openai-images" }), prompt: "A" })
    expect(await image.images[0].bytes()).toEqual(Uint8Array.from([1, 2, 3]))
    const speech = await Array.fromAsync(
      ai.experimental.speech.stream({
        model: openai.model("gpt-4o-mini-tts", { api: "openai-speech" }),
        text: "Hi",
        voice: "coral",
      }),
    )
    const finish = speech.find((event) => event.type === "finish")
    expect(await finish?.audio.bytes()).toEqual(Uint8Array.from([1, 2, 3]))
    expect(await (await ai.materialize(video)).base64()).toBe("BAUG")
    await ai.dispose()
  })

  test("awaits the reads of assets built with Media", async () => {
    const asset = Media.bytes(Uint8Array.from([1, 2, 3]), "image/png")
    expect(await asset.base64()).toBe("AQID")
    expect(await asset.dataUrl()).toBe("data:image/png;base64,AQID")
    expect(await Media.base64("AQID", "image/png").bytes()).toEqual(Uint8Array.from([1, 2, 3]))
    expect(await Effect.runPromise(asset.base64().pipe(Effect.provide(RequestExecutor.fetchLayer)))).toBe("AQID")
  })

  test("rejects image job calls on an inline route without a request", async () => {
    const seen: Array<string> = []
    const ai = AI.make({ layer: executor(seen) })
    const model = openai.model("gpt-image-2", { api: "openai-images" })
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
          reason: expect.objectContaining({ _tag: "UnsupportedOperation", operation: `image.${operation}` }),
        }),
      ),
    )
    expect(seen).toEqual([])
    await ai.dispose()
  })

  test("forwards per-call options to generate, stream, and loop, and checks compaction support", async () => {
    const seen: Array<string> = []
    const ai = AI.make({ layer: executor([]) })
    const options: AI.RunOptions = {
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

  test("exposes a generation's snapshot and terminal state", async () => {
    const ai = AI.make({ layer: executor([]) })
    const generation = await ai.experimental.transcription.start({ model: assemblyai, audio })
    expect(generation.snapshot).toEqual({ id: "tr_1", status: "running" })
    expect(generation.terminal).toBe(false)
    const refreshed = await generation.refresh()
    expect(refreshed.terminal).toBe(false)
    expect((await refreshed.refresh()).terminal).toBe(true)
    await ai.dispose()
  })

  test("observes a started generation's events and fetches its result", async () => {
    const ai = AI.make({ layer: executor([]) })
    const generation = await ai.experimental.transcription.start({ model: assemblyai, audio })

    const events: Array<string> = []
    for await (const event of generation.events({ poll: { interval: 10 } })) events.push(event.type)
    expect(events).toEqual(["generation-progress", "generation-finished"])
    expect(generation.status).toBe("running")
    expect((await generation.result()).text).toBe("Hello there.")
    await ai.dispose()
  })

  test("reads, writes, and decodes assets without leaving promises", async () => {
    const ai = AI.make({ layer: executor([]) })
    const dir = await mkdtemp(join(tmpdir(), "ai-promise-"))
    try {
      const png = Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3])
      await Bun.write(join(dir, "source.bin"), png)

      const asset = await ai.file(join(dir, "source.bin"))
      expect(asset.mediaType).toBe("image/png")
      await ai.write(asset, join(dir, "copy.png"))
      expect(await ai.bytes(await ai.file(join(dir, "copy.png")))).toEqual(png)

      // A failed download leaves the existing file as it was and cleans up its temporary file.
      const failed = await ai
        .write(Media.url("https://cdn.test/expired.png"), join(dir, "copy.png"))
        .catch((error: unknown) => error)
      expect(failed instanceof AIError && failed.reason.http?.status).toBe(404)
      expect(await ai.bytes(await ai.file(join(dir, "copy.png")))).toEqual(png)
      expect((await readdir(dir)).sort()).toEqual(["copy.png", "source.bin"])
    } finally {
      await rm(dir, { recursive: true })
      await ai.dispose()
    }
  })

  test("generates, streams, and starts transcriptions over the same runtime", async () => {
    const ai = AI.make({ layer: executor([]) })
    const audio = Media.url("https://audio.test/hello.mp3")
    const bytes = Media.bytes(Uint8Array.from([0x49, 0x44, 0x33]), "audio/mpeg")

    expect(
      (
        await ai.experimental.transcription.generate({
          model: openai.model("gpt-4o-mini-transcribe", { api: "openai-transcription" }),
          audio: bytes,
        })
      ).text,
    ).toBe("Hello there.")

    const deltas: Array<string> = []
    for await (const event of ai.experimental.transcription.stream({
      model: openai.model("gpt-4o-mini-transcribe", { api: "openai-transcription" }),
      audio: bytes,
    }))
      if (event.type === "text-delta") deltas.push(event.delta)
    expect(deltas).toEqual(["Hello", " there."])

    const model = AssemblyAI.assemblyai({ apiKey: "test", baseURL: "https://assemblyai.test" }).model("universal-2", {
      api: "assemblyai-transcription",
    })
    const generation = await ai.experimental.transcription.start({ model, audio })
    expect(generation.token).toEqual({ transcriptID: "tr_1" })
    expect((await generation.await({ poll: { interval: 10 } })).text).toBe("Hello there.")
    await ai.dispose()
  })

  test("generates and streams speech over the same runtime", async () => {
    const ai = AI.make({ layer: executor([]) })
    const model = openai.model("gpt-4o-mini-tts", { api: "openai-speech" })

    const response = await ai.experimental.speech.generate({ model, text: "Hello", voice: "coral", format: "pcm" })
    expect(await ai.run(response.audio.bytes())).toEqual(Uint8Array.from([1, 2, 3]))

    const events: Array<SpeechEvent> = []
    for await (const event of ai.experimental.speech.stream({ model, text: "Hello", voice: "coral" }))
      events.push(event)
    expect(events.map((event) => event.type)).toEqual(["audio-delta", "audio-delta", "finish"])
    const finish = events.find((event) => event.type === "finish")
    expect(await ai.run(finish!.audio.bytes())).toEqual(Uint8Array.from([1, 2, 3]))
    await ai.dispose()
  })

  test("rethrows AIError unchanged and honors abort signals", async () => {
    const ai = AI.make({ layer: executor([]) })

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
      .generate({ model: openai.model("gpt-image-2", { api: "openai-images" }), prompt: "A lighthouse", n: 1.5 })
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

  test("aborted calls reject and aborted streams throw with the signal's reason", async () => {
    const ai = AI.make({ layer: executor([]) })
    const slow = OpenAI.openai({ apiKey: "test", baseURL: "https://slow.test/v1" }).model("gpt-4o-mini", {
      api: "chat-completions",
    })
    const aborted = new AbortController()
    aborted.abort()
    const reason = new Error("mine")

    const rejected = await ai.run(Effect.never, { signal: aborted.signal }).catch((error: unknown) => error)
    expect(rejected).toBe(aborted.signal.reason)
    expect(rejected).toMatchObject({ name: "AbortError" })

    const inFlight = new AbortController()
    setTimeout(() => inFlight.abort(reason), 10)
    expect(
      await ai.generate({ model: slow, prompt: "Hello" }, { signal: inFlight.signal }).catch((error: unknown) => error),
    ).toBe(reason)

    const preAborted = await Array.fromAsync(
      ai.experimental.speech.stream(
        { model: openai.model("gpt-4o-mini-tts", { api: "openai-speech" }), text: "Hello" },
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

    const generation = await ai.experimental.transcription.start({ model: assemblyai, audio })
    const polling = new AbortController()
    const events: Array<string> = []
    const eventsFailure = await Array.fromAsync(
      generation.events({ poll: { interval: 60_000 }, signal: polling.signal }),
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
    const ai = AI.make({ layer: executor([]) })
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

  test("loops with async tools and sends rejections back to the model as error results", async () => {
    const bodies: Array<string> = []
    const ai = AI.make({
      layer: RequestExecutor.layer.pipe(
        Layer.provide(
          handlerLayer((input) => {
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
        ),
      ),
    })
    const read_file = AI.tool({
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

  test("collects a stream and a loop into their final results", async () => {
    const ai = AI.make({
      layer: RequestExecutor.layer.pipe(
        Layer.provide(
          handlerLayer((input) =>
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
        ),
      ),
    })
    const read_file = AI.tool({
      name: "read_file",
      description: "Read a file.",
      input: Schema.Struct({ path: Schema.String }),
      execute: async () => "hello",
    })
    const model = openai.model("gpt-4o-mini", { api: "chat-completions" })

    const looped = await ai.collect(ai.loop({ model, prompt: "Read the file.", tools: [read_file] }))
    expect(Message.text(looped.message)).toBe("Hello world")
    expect(looped.steps).toHaveLength(2)
    expect(looped.messages.map((message) => message.role)).toEqual(["assistant", "tool", "assistant"])
    expect(looped.finish.reason).toBe("stop")

    const streamed = await ai.collect(ai.stream({ model, prompt: "Read the file." }))
    expect(streamed.steps).toHaveLength(1)
    expect(streamed.messages).toEqual([streamed.steps[0].message])
    expect(streamed.finish.reason).toBe("tool-calls")
    await ai.dispose()
  })

  test("generates a decoded object", async () => {
    const ai = AI.make({
      layer: RequestExecutor.layer.pipe(
        Layer.provide(
          handlerLayer((input) =>
            Effect.succeed(
              input.respond(
                sseEvents(
                  toolCallChunk("call-1", "generate_object", JSON.stringify({ city: "Paris" })),
                  finishChunk("tool_calls"),
                ),
                { headers: { "content-type": "text/event-stream" } },
              ),
            ),
          ),
        ),
      ),
    })

    const response = await ai.generate({
      model: openai.model("gpt-4o-mini", { api: "chat-completions" }),
      prompt: "Pick a city.",
      schema: Schema.Struct({ city: Schema.String }),
    })

    expect(response.object.city).toBe("Paris")
    await ai.dispose()
  })

  test("compacts through the endpoint and the trigger, and rejects unsupported routes with AIError", async () => {
    const checkpoint = { type: "compaction", id: "cmp_1", encrypted_content: "opaque" }
    const paths: Array<string> = []
    const ai = AI.make({
      layer: RequestExecutor.layer.pipe(
        Layer.provide(
          handlerLayer((input) =>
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
        ),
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
    expect(unsupported instanceof AIError && unsupported.reason._tag).toBe("UnsupportedOperation")
    expect(paths).toHaveLength(2)
    await ai.dispose()
  })

  test("the default client is created lazily", () => {
    expect(typeof AI.ai.generate).toBe("function")
    expect(typeof AI.ai.image.generate).toBe("function")
    expect(typeof AI.ai.video.start).toBe("function")
    expect(typeof AI.ai.experimental.speech.generate).toBe("function")
  })
})
