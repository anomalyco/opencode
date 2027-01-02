import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { Config } from "@opencode/core/config"
import { Environment } from "@opencode/core/environment/index"
import { Generate } from "@opencode/core/generate"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Mcp } from "@opencode/core/mcp/index"
import { Plugin } from "@opencode/core/plugin"
import { AbsolutePath } from "@opencode/core/schema"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer, Option, Predicate, Stream } from "effect"
import { tmpdir, tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { eventually } from "../../core/test/lib/eventually"
import { fakeStdio } from "../../core/test/mcp/fixture/fake-stdio"
import { ServerFetch } from "../src/fetch"

const generate = makeLocationNode({
  service: Generate.Service,
  layer: Layer.effect(
    Generate.Service,
    Effect.gen(function* () {
      const config = yield* Config.Service
      return Generate.Service.of({
        text: () =>
          config.entries().pipe(
            Effect.map((entries) =>
              JSON.stringify({
                model: Config.latest(entries, "model"),
              }),
            ),
          ),
        image: () => Effect.die("unused"),
        decisions: () => Effect.die("unused"),
        transcription: (input) =>
          Effect.succeed({
            text: `${input.audio.mime} ${input.model.id}`,
            language: input.language,
            duration: 1.5,
            ...(input.timestamps === "segment"
              ? { segments: [{ text: "Hi", startSeconds: 0.25, endSeconds: 0.75 }] }
              : {}),
          }),
        speech: () => Effect.die("unused"),
        video: {
          start: () => Effect.die("unused"),
          status: () => Effect.die("unused"),
          result: () => Effect.die("unused"),
          cancel: () => Effect.die("unused"),
        },
      })
    }),
  ),
  deps: [Config.node],
})

it.live("does not start another MCP server for stateless decisions", () =>
  Effect.gen(function* () {
    const base = yield* tmpdirScoped("opencode-generate-base-")
    const project = yield* tmpdirScoped("opencode-generate-project-")
    const fake = fakeStdio()
    const fixture = { type: "local", command: ["fake-mcp"], protocol: "legacy" }
    const { handler, context } = yield* ServerFetch.makeWithContext(
      {
        database: { path: ":memory:" },
        config: { directory: base.path, content: JSON.stringify({ mcp: { servers: { fixture } } }) },
        fs: { filewatcher: false },
        models: { fetch: false },
      },
      { overrides: [Environment.node.replace(fake.environment)] },
    )
    const locations = Context.get(context, LocationServiceMap.Service)
    const models = Effect.fnUntraced(function* (directory: string, count: number) {
      const url = new URL("http://opencode.local/api/model")
      url.searchParams.set("location[directory]", directory)
      expect((yield* Effect.promise(() => handler(new Request(url)))).status).toBe(200)
      const ref = Location.Ref.make({ directory: AbsolutePath.make(directory) })
      const cached = Option.getOrThrow(yield* locations.contextEffectOption(ref))
      yield* Context.get(cached, Plugin.Service).awaitActivation
      const mcp = Context.get(cached, Mcp.Service)
      yield* eventually(mcp.servers(), (servers) => servers[0]?.status.status === "connected")
      expect(fake.state.spawns).toBe(count)
    })

    yield* models(project.path, 1)
    const response = yield* Effect.promise(() =>
      handler(
        new Request("http://opencode.local/api/experimental/generate/decisions", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({
            model: { providerID: "nowhere", id: "nothing" },
            input: [{ type: "text", text: "I was charged twice." }],
            questions: [{ type: "predicate", name: "refund", instructions: "Is this a refund request?" }],
          }),
        }),
      ),
    )
    expect(response.status).toBe(404)
    expect(yield* Effect.promise(() => response.json())).toMatchObject({ _tag: "ModelNotFoundError" })
    const ref = Location.Ref.make({ directory: AbsolutePath.make(base.path) })
    for (const cached of yield* locations.cachedContexts(ref)) {
      yield* Context.get(cached, Plugin.Service).awaitActivation
      expect(yield* Context.get(cached, Mcp.Service).servers()).toHaveLength(0)
    }
    expect(fake.state.spawns).toBe(1)

    // Opening the base directory as a regular location must still start its server.
    yield* models(base.path, 2)
  }),
)

it.live("uses base configuration without depending on process.cwd()", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-generate-endpoint-")))
    const global = path.join(tmp.path, "global")
    const project = path.join(tmp.path, "project")
    yield* Effect.promise(() => Promise.all([fs.mkdir(global), fs.mkdir(project)]))
    yield* Effect.promise(() =>
      Promise.all([
        fs.writeFile(path.join(global, "opencode.json"), JSON.stringify({ model: "base/default" })),
        fs.writeFile(path.join(project, "opencode.json"), JSON.stringify({ model: "project/default" })),
      ]),
    )
    const handler = yield* ServerFetch.make(
      {
        database: { path: ":memory:" },
        config: { directory: global },
        fs: { filewatcher: false },
        models: { fetch: false },
      },
      { overrides: [Generate.node.replace(generate)] },
    )

    expect(global).not.toBe(process.cwd())
    expect(yield* request(handler, new URL("http://opencode.local/api/experimental/generate/text"))).toEqual({
      model: { providerID: "base", model: "default" },
    })

    const legacy = new URL("http://opencode.local/api/experimental/generate/text")
    legacy.searchParams.set("location[directory]", project)
    expect(yield* request(handler, legacy)).toEqual({
      model: { providerID: "base", model: "default" },
    })

    const deprecatedPath = new URL("http://opencode.local/api/experimental/generate")
    expect(yield* request(handler, deprecatedPath)).toEqual({
      model: { providerID: "base", model: "default" },
    })
  }),
)

it.live("transcribes through the Generate service and wraps the result in data", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-generate-transcription-")))
    const handler = yield* ServerFetch.make(
      {
        database: { path: ":memory:" },
        config: { directory: tmp.path },
        fs: { filewatcher: false },
        models: { fetch: false },
      },
      { overrides: [Generate.node.replace(generate)] },
    )
    const transcription = yield* Effect.promise(() =>
      handler(
        new Request("http://opencode.local/api/experimental/generate/transcription", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({
            model: { providerID: "opencode", id: "grok-voice-transcribe-2.0" },
            audio: { data: "UklGRg==", mime: "audio/wav" },
            language: "en",
          }),
        }),
      ),
    )
    expect(transcription.status).toBe(200)
    expect(yield* Effect.promise(() => transcription.json())).toEqual({
      data: { text: "audio/wav grok-voice-transcribe-2.0", language: "en", duration: 1.5 },
    })
    const timed = yield* Effect.promise(() =>
      handler(
        new Request("http://opencode.local/api/experimental/generate/transcription", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({
            model: { providerID: "opencode", id: "jeff-asr" },
            audio: { data: "UklGRg==", mime: "audio/wav" },
            timestamps: "segment",
          }),
        }),
      ),
    )
    expect(timed.status).toBe(200)
    expect(yield* Effect.promise(() => timed.json())).toEqual({
      data: {
        text: "audio/wav jeff-asr",
        duration: 1.5,
        segments: [{ text: "Hi", startSeconds: 0.25, endSeconds: 0.75 }],
      },
    })
  }),
)

it.live("streams speech audio with its format's media type", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-generate-speech-")))
    const requests: unknown[] = []
    const speaker = makeLocationNode({
      service: Generate.Service,
      layer: Layer.succeed(
        Generate.Service,
        Generate.Service.of({
          text: () => Effect.die("unused"),
          image: () => Effect.die("unused"),
          decisions: () => Effect.die("unused"),
          transcription: () => Effect.die("unused"),
          speech: (input) =>
            Effect.sync(() => {
              requests.push(input)
              return { mime: "audio/wav", stream: Stream.make(Uint8Array.of(82, 73), Uint8Array.of(70, 70)) }
            }),
          video: {
            start: () => Effect.die("unused"),
            status: () => Effect.die("unused"),
            result: () => Effect.die("unused"),
            cancel: () => Effect.die("unused"),
          },
        }),
      ),
      deps: [],
    })
    const handler = yield* ServerFetch.make(
      {
        database: { path: ":memory:" },
        config: { directory: tmp.path },
        fs: { filewatcher: false },
        models: { fetch: false },
      },
      { overrides: [Generate.node.replace(speaker)] },
    )
    const body = {
      model: { providerID: "opencode", id: "eleven-v4-turbo" },
      text: "Hola [laughs]",
      voice: "A3b5TePKEPlJ2JbL6n1c",
      format: "wav",
      speed: 1.1,
    }

    const response = yield* Effect.promise(() =>
      handler(
        new Request("http://opencode.local/api/experimental/generate/speech", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(body),
        }),
      ),
    )

    expect(response.status).toBe(200)
    expect(response.headers.get("content-type")).toBe("audio/wav")
    expect(new Uint8Array(yield* Effect.promise(() => response.arrayBuffer()))).toEqual(Uint8Array.of(82, 73, 70, 70))
    expect(requests).toEqual([body])
  }),
)

it.live("rejects unknown image, decision and transcription models and duplicate question names", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-generate-media-")))
    const handler = yield* ServerFetch.make({
      database: { path: ":memory:" },
      config: { directory: tmp.path },
      fs: { filewatcher: false },
      models: { fetch: false },
    })
    const model = { providerID: "nowhere", id: "nothing" }
    const question = { type: "predicate", name: "refund", instructions: "Is this a refund request?" }
    const post = (path: string, body: unknown) =>
      Effect.promise(() =>
        handler(
          new Request(`http://opencode.local/api/experimental/generate/${path}`, {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(body),
          }),
        ),
      )
    for (const [path, body] of [
      ["image", { model, prompt: "a red square" }],
      ["speech", { model, text: "Hello" }],
      ["decisions", { model, input: [{ type: "text", text: "I was charged twice." }], questions: [question] }],
      ["transcription", { model, audio: { data: "UklGRg==", mime: "audio/wav" }, language: "en" }],
    ] as const) {
      const response = yield* post(path, body)
      expect(response.status).toBe(404)
      expect(yield* Effect.promise(() => response.json())).toMatchObject({ _tag: "ModelNotFoundError" })
    }
    const duplicate = yield* post("decisions", { model, input: [], questions: [question, question] })
    expect(duplicate.status).toBe(400)
  }),
)

function request(handler: (request: Request) => Promise<Response>, url: URL) {
  return Effect.promise(() =>
    handler(
      new Request(url, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ prompt: "hello" }),
      }),
    ).then(async (response) => {
      expect(response.status).toBe(200)
      const body: unknown = await response.json()
      if (!Predicate.isObject(body) || !Predicate.isObject(body.data) || typeof body.data.text !== "string")
        throw new Error("Expected a generate response")
      const result: unknown = JSON.parse(body.data.text)
      return result
    }),
  )
}
