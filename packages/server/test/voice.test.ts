import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { Voice } from "@opencode/core/voice"
import { makeGlobalNode, makeLocationNode } from "@opencode/util/effect/app-node"
import { httpClient } from "@opencode/util/effect/app-node-platform"
import { Effect, Layer } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const voice = makeLocationNode({
  service: Voice.Service,
  layer: Layer.succeed(
    Voice.Service,
    Voice.Service.of({
      models: () =>
        Effect.succeed({
          models: [
            {
              model: "gpt-live-1",
              name: "GPT-Live 1",
              engine: "openai-live",
              provider: "openai",
              transports: ["webrtc"],
              available: true,
            },
            {
              model: "gpt-realtime-2.1",
              name: "GPT-Realtime-2.1",
              engine: "openai-realtime",
              provider: "openai",
              transports: ["webrtc", "websocket"],
              available: true,
            },
            {
              model: "grok-voice-3.0",
              name: "Grok Voice 3.0",
              engine: "xai-realtime",
              provider: "xai",
              transports: ["websocket"],
              available: false,
            },
            {
              model: "gemini-3.8-live",
              name: "Gemini 3.8 Live",
              engine: "gemini-live",
              provider: "google",
              transports: ["websocket"],
              available: false,
            },
          ],
          default: "gpt-live-1",
        }),
      session: (input) => {
        if (input.model === "invalid")
          return Effect.fail(new Voice.InvalidRequestError({ message: "Unsupported voice model" }))
        if (input.model === "unavailable")
          return Effect.fail(new Voice.UnavailableError({ message: "OpenAI API key is required", service: "openai" }))
        return Effect.succeed(
          input.transport.type === "webrtc"
            ? { type: "webrtc" as const, sdp: `answer:${input.model}:${input.transport.sdp}` }
            : {
                type: "websocket" as const,
                url: `wss://api.x.ai/v1/realtime?model=${input.model}`,
                token: "ek_test",
                expiresAt: 1760000000,
                ...(input.model === "gemini-live-duplex-1" ? { interaction: "v1_live" } : {}),
              },
        )
      },
    }),
  ),
  deps: [],
})

it.live("routes experimental voice models and session endpoints", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-voice-endpoint-")))
    const global = path.join(tmp.path, "global")
    yield* Effect.promise(() => fs.mkdir(global))
    const handler = yield* ServerFetch.make(
      {
        database: { path: ":memory:" },
        config: { directory: global },
        fs: { filewatcher: false },
        models: { fetch: false },
      },
      { overrides: [Voice.node.replace(voice)] },
    )
    const modelsRes = yield* Effect.promise(() =>
      handler(new Request("http://opencode.local/api/experimental/voice/models")),
    )
    expect(modelsRes.status).toBe(200)
    expect(yield* Effect.promise(() => modelsRes.json())).toEqual({
      data: {
        models: [
          {
            model: "gpt-live-1",
            name: "GPT-Live 1",
            engine: "openai-live",
            provider: "openai",
            transports: ["webrtc"],
            available: true,
          },
          {
            model: "gpt-realtime-2.1",
            name: "GPT-Realtime-2.1",
            engine: "openai-realtime",
            provider: "openai",
            transports: ["webrtc", "websocket"],
            available: true,
          },
          {
            model: "grok-voice-3.0",
            name: "Grok Voice 3.0",
            engine: "xai-realtime",
            provider: "xai",
            transports: ["websocket"],
            available: false,
          },
          {
            model: "gemini-3.8-live",
            name: "Gemini 3.8 Live",
            engine: "gemini-live",
            provider: "google",
            transports: ["websocket"],
            available: false,
          },
        ],
        default: "gpt-live-1",
      },
    })

    const post = (body: unknown) =>
      Effect.promise(() =>
        handler(
          new Request("http://opencode.local/api/experimental/voice/session", {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(body),
          }),
        ),
      )

    const rtcRes = yield* post({
      model: "gpt-live-1",
      session: { voice: "marin" },
      transport: { type: "webrtc", sdp: "v=0", dcid: 4 },
    })
    expect(rtcRes.status).toBe(200)
    expect(yield* Effect.promise(() => rtcRes.json())).toEqual({
      data: { transport: { type: "webrtc", sdp: "answer:gpt-live-1:v=0" } },
    })

    const wsRes = yield* post({ model: "grok-voice-3.0", transport: { type: "websocket" } })
    expect(wsRes.status).toBe(200)
    expect(yield* Effect.promise(() => wsRes.json())).toEqual({
      data: {
        transport: {
          type: "websocket",
          url: "wss://api.x.ai/v1/realtime?model=grok-voice-3.0",
          token: "ek_test",
          expiresAt: 1760000000,
        },
      },
    })

    const liveRes = yield* post({ model: "gemini-live-duplex-1", transport: { type: "websocket" } })
    expect(liveRes.status).toBe(200)
    expect(yield* Effect.promise(() => liveRes.json())).toMatchObject({
      data: { transport: { type: "websocket", token: "ek_test", interaction: "v1_live" } },
    })

    expect((yield* post({ model: "invalid", transport: { type: "websocket" } })).status).toBe(400)
    expect((yield* post({ model: "unavailable", transport: { type: "websocket" } })).status).toBe(503)
  }),
)

const liveModelConfig = JSON.stringify({
  providers: {
    opencode: {
      models: {
        "jeff-live": {
          name: "Jeff Live",
          type: "realtime",
          family: "gpt-live",
          realtime: { protocol: "openai-live", transports: ["webrtc"] },
          settings: { baseURL: "https://opencode.ai/inference/openai/v1" },
          capabilities: { tools: true, input: ["text", "audio"], output: ["text", "audio"] },
        },
      },
    },
  },
})

const waitForVoiceModel = (
  handler: (request: Request) => Promise<Response>,
  model: string,
  headers?: Record<string, string>,
) =>
  Effect.gen(function* () {
    for (let attempt = 0; attempt < 30; attempt++) {
      const res = yield* Effect.promise(() =>
        handler(new Request("http://opencode.local/api/experimental/voice/models", { headers })),
      )
      const body = (yield* Effect.promise(() => res.json())) as {
        data?: {
          default?: string
          models?: Array<{
            model: string
            name: string
            available: boolean
            engine: string
            provider: string
            transports: string[]
          }>
        }
      }
      const match = body.data?.models?.find((item) => item.model === model)
      if (match?.available) return { default: body.data?.default, match }
      yield* Effect.sleep("50 millis")
    }
    return undefined
  })

const mockConsoleHttp = (consoleConfig: unknown) =>
  httpClient.replace(
    makeGlobalNode({
      service: HttpClient.HttpClient,
      layer: Layer.succeed(
        HttpClient.HttpClient,
        HttpClient.make((request) =>
          Effect.succeed(
            HttpClientResponse.fromWeb(
              request,
              new URL(request.url).pathname.endsWith("/api/v2/config")
                ? Response.json(consoleConfig)
                : new Response("Not found", { status: 404 }),
            ),
          ),
        ),
      ),
      deps: [],
    }),
  )

it.live("discovers private realtime models from Console config with empty user overrides and from project config via directory header", () =>
  Effect.gen(function* () {
    const prevOpencode = process.env.OPENCODE_API_KEY
    const prevOpenai = process.env.OPENAI_API_KEY
    process.env.OPENCODE_API_KEY = "test-opencode-key"
    process.env.OPENAI_API_KEY = "test-openai-key"
    yield* Effect.addFinalizer(() =>
      Effect.sync(() => {
        if (prevOpencode === undefined) delete process.env.OPENCODE_API_KEY
        else process.env.OPENCODE_API_KEY = prevOpencode
        if (prevOpenai === undefined) delete process.env.OPENAI_API_KEY
        else process.env.OPENAI_API_KEY = prevOpenai
      }),
    )

    // 1. Console /api/v2/config supplies realtime metadata; user global config and project overrides are both empty.
    const tmpConsole = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-voice-console-")))
    const emptyGlobalConsole = path.join(tmpConsole.path, "global")
    yield* Effect.promise(() => fs.mkdir(emptyGlobalConsole, { recursive: true }))
    const consoleHandler = yield* ServerFetch.make(
      {
        database: { path: ":memory:" },
        config: { directory: emptyGlobalConsole },
        fs: { filewatcher: false },
        models: { fetch: false },
      },
      { overrides: [mockConsoleHttp(JSON.parse(liveModelConfig))] },
    )
    const fromConsole = yield* waitForVoiceModel(consoleHandler, "opencode/jeff-live")
    expect(fromConsole).toEqual({
      default: "opencode/jeff-live",
      match: {
        model: "opencode/jeff-live",
        name: "Jeff Live",
        engine: "openai-live",
        provider: "opencode",
        transports: ["webrtc"],
        available: true,
      },
    })

    // 2. Console and global config have no realtime models; project .opencode/opencode.json defines one.
    const tmpProject = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-voice-project-")))
    const emptyGlobal = path.join(tmpProject.path, "global")
    const workspace = path.join(tmpProject.path, "workspace")
    yield* Effect.promise(() => fs.mkdir(emptyGlobal, { recursive: true }))
    yield* Effect.promise(() => fs.mkdir(path.join(workspace, ".opencode"), { recursive: true }))
    yield* Effect.promise(() => fs.writeFile(path.join(workspace, ".opencode", "opencode.json"), liveModelConfig))
    const projectHandler = yield* ServerFetch.make(
      {
        database: { path: ":memory:" },
        config: { directory: emptyGlobal },
        fs: { filewatcher: false },
        models: { fetch: false },
      },
      { overrides: [mockConsoleHttp({ providers: {} })] },
    )
    const fromProject = yield* waitForVoiceModel(projectHandler, "opencode/jeff-live", {
      "x-opencode-directory": encodeURIComponent(workspace),
    })
    expect(fromProject).toEqual({
      default: "opencode/jeff-live",
      match: {
        model: "opencode/jeff-live",
        name: "Jeff Live",
        engine: "openai-live",
        provider: "opencode",
        transports: ["webrtc"],
        available: true,
      },
    })
  }),
)
