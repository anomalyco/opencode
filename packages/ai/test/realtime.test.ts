import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { HttpClientRequest } from "effect/http"
import { TestClock } from "effect/testing"
import { Realtime } from "../src/experimental.js"
import { Secret } from "../src/secret.js"
import { it } from "./lib/effect.js"
import { dynamicResponse } from "./lib/http.js"

describe("experimental Realtime", () => {
  it.effect("connects OpenAI GPT-Live, OpenAI Realtime, xAI Grok Voice, and Google Gemini Live", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(1760000000_000)

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[0],
          model: "gpt-live-1",
          apiKey: Secret.make("sk-openai"),
          session: { instructions: "Be concise.", voice: "marin" },
          transport: { type: "webrtc", sdp: "v=0\r\no=offer\r\n", dcid: 4 },
        }),
      ).toEqual({ type: "webrtc", sdp: "v=0\r\no=live-answer\r\n" })

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[1],
          model: "gpt-realtime-2.1",
          apiKey: Secret.make("sk-openai"),
          session: { type: "realtime", instructions: "Brief." },
          transport: { type: "webrtc", sdp: "v=0\r\no=offer\r\n", dcid: 4 },
        }),
      ).toEqual({ type: "webrtc", sdp: "v=0\r\no=rtc-answer\r\n" })

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[1],
          model: "gpt-realtime-2.1",
          apiKey: Secret.make("sk-openai"),
          session: { type: "realtime", instructions: "Brief." },
          transport: { type: "websocket" },
        }),
      ).toEqual({
        type: "websocket",
        url: "wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1",
        token: "ek_1",
        expiresAt: 1760000060,
      })

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[2],
          model: "grok-voice-3.0",
          apiKey: Secret.make("xai-key"),
          session: { voice: "ara" },
          transport: { type: "websocket" },
        }),
      ).toEqual({
        type: "websocket",
        url: "wss://api.x.ai/v1/realtime?model=grok-voice-3.0",
        token: "ek_2",
        expiresAt: 1760000120,
      })

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[3],
          model: "gemini-3.8-live",
          apiKey: Secret.make("gemini-key"),
          session: {
            generationConfig: { responseModalities: ["AUDIO"] },
            systemInstruction: { parts: [{ text: "Brief." }] },
          },
          transport: { type: "websocket" },
        }),
      ).toEqual({
        type: "websocket",
        url: "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained",
        token: "auth_tokens/ek_3",
        expiresAt: 1760000060,
      })
    }).pipe(
      Effect.provide(
        dynamicResponse((input) =>
          Effect.gen(function* () {
            const req = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
            if (req.url === "https://api.openai.com/v1/live/sessions") {
              expect(req.headers.get("authorization")).toBe("Bearer sk-openai")
              expect(JSON.parse(input.text)).toEqual({
                session: { instructions: "Be concise.", voice: "marin", model: "gpt-live-1" },
                transport: { type: "webrtc", sdp: "v=0\r\no=offer\r\n", dcid: 4 },
              })
              return input.respond(
                JSON.stringify({ session: { id: "s1" }, transport: { sdp: "v=0\r\no=live-answer\r\n" } }),
              )
            }
            if (req.url === "https://api.openai.com/v1/realtime/calls?dcid=4") {
              expect(req.headers.get("authorization")).toBe("Bearer sk-openai")
              const boundary = input.text.slice(2, input.text.indexOf("\r\n"))
              const form = yield* Effect.promise(() =>
                new Response(input.text, {
                  headers: { "content-type": `multipart/form-data; boundary=${boundary}` },
                }).formData(),
              )
              expect(form.get("sdp")).toBe("v=0\r\no=offer\r\n")
              expect(JSON.parse(String(form.get("session")))).toEqual({
                type: "realtime",
                instructions: "Brief.",
                model: "gpt-realtime-2.1",
              })
              return input.respond("v=0\r\no=rtc-answer\r\n", { headers: { "content-type": "application/sdp" } })
            }
            if (req.url === "https://api.openai.com/v1/realtime/client_secrets") {
              expect(req.headers.get("authorization")).toBe("Bearer sk-openai")
              expect(JSON.parse(input.text)).toEqual({
                expires_after: { anchor: "created_at", seconds: 60 },
                session: { type: "realtime", instructions: "Brief.", model: "gpt-realtime-2.1" },
              })
              return input.respond(JSON.stringify({ value: "ek_1", expires_at: 1760000060 }))
            }
            if (req.url === "https://generativelanguage.googleapis.com/v1beta/auth_tokens") {
              expect(req.headers.get("x-goog-api-key")).toBe("gemini-key")
              expect(req.headers.get("authorization")).toBeNull()
              expect(JSON.parse(input.text)).toEqual({
                uses: 1,
                expireTime: "2025-10-09T09:23:20.000Z",
                newSessionExpireTime: "2025-10-09T08:54:20.000Z",
                bidiGenerateContentSetup: {
                  generationConfig: { responseModalities: ["AUDIO"] },
                  systemInstruction: { parts: [{ text: "Brief." }] },
                  model: "models/gemini-3.8-live",
                },
              })
              return input.respond(JSON.stringify({ name: "auth_tokens/ek_3" }))
            }
            expect(req.url).toBe("https://api.x.ai/v1/realtime/client_secrets")
            expect(req.headers.get("authorization")).toBe("Bearer xai-key")
            expect(JSON.parse(input.text)).toEqual({ expires_after: { seconds: 60 } })
            return input.respond(JSON.stringify({ value: "ek_2", expires_at: 1760000120 }))
          }),
        ),
      ),
    ),
  )

  it.effect("starts Gemini Live Interactions sessions over WebRTC and WebSocket", () => {
    const calls: string[] = []
    return Effect.gen(function* () {
      yield* TestClock.setTime(1760000000_000)
      const engine = Realtime.engines.find((item) => item.id === "gemini-live-interactions")!
      const session = {
        system_instruction: "Brief.",
        tools: [{ type: "function", name: "get_weather", parameters: { type: "object" } }],
        generation_config: { thinking_level: "low" },
      }

      expect(
        yield* Realtime.connect({
          engine,
          model: "gemini-live-duplex-1",
          apiKey: Secret.make("gemini-key"),
          session,
          transport: { type: "webrtc", sdp: "v=0\r\no=offer\r\n", dcid: 4 },
        }),
      ).toEqual({ type: "webrtc", sdp: "v=0\r\no=google-answer\r\n", interaction: "v1_rtc" })

      expect(
        yield* Realtime.connect({
          engine,
          model: "gemini-live-1",
          apiKey: Secret.make("gemini-key"),
          session,
          transport: { type: "websocket" },
        }),
      ).toEqual({
        type: "websocket",
        url: "wss://generativelanguage.googleapis.com/v1beta/interactions/live",
        token: "auth_tokens/abc",
        expiresAt: 1760001800,
        interaction: "v1_ws",
      })

      expect(
        yield* Realtime.connect({
          engine,
          model: "gemini-live-1",
          apiKey: Secret.make("gemini-proxy-key"),
          baseURL: "https://proxy.example.com/gemini/v1beta/",
          headers: { "x-route": "gemini" },
          auth: "direct",
          transport: { type: "websocket" },
        }),
      ).toEqual({
        type: "websocket",
        url: "wss://proxy.example.com/gemini/v1beta/interactions/live",
        token: "gemini-proxy-key",
        expiresAt: 1760003600,
        interaction: "v1_proxy",
      })

      expect(calls).toEqual([
        "POST https://generativelanguage.googleapis.com/v1beta/interactions",
        "POST https://generativelanguage.googleapis.com/v1beta/interactions/v1_rtc:webrtc",
        "POST https://generativelanguage.googleapis.com/v1beta/interactions",
        "POST https://generativelanguage.googleapis.com/v1beta/interactions/v1_ws/auth_tokens",
        "POST https://proxy.example.com/gemini/v1beta/interactions",
      ])
    }).pipe(
      Effect.provide(
        dynamicResponse((input) =>
          Effect.gen(function* () {
            const req = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
            calls.push(`${req.method} ${req.url}`)
            expect(req.headers.get("authorization")).toBeNull()
            const body = JSON.parse(input.text)
            if (req.url === "https://proxy.example.com/gemini/v1beta/interactions") {
              expect(req.headers.get("x-goog-api-key")).toBe("gemini-proxy-key")
              expect(req.headers.get("x-route")).toBe("gemini")
              expect(body).toEqual({ model: "gemini-live-1", store: false })
              return input.respond(JSON.stringify({ id: "v1_proxy" }))
            }
            expect(req.headers.get("x-goog-api-key")).toBe("gemini-key")
            if (req.url === "https://generativelanguage.googleapis.com/v1beta/interactions") {
              expect(body).toEqual({
                system_instruction: "Brief.",
                tools: [{ type: "function", name: "get_weather", parameters: { type: "object" } }],
                generation_config: { thinking_level: "low" },
                model: body.model,
                store: false,
              })
              return input.respond(JSON.stringify({ id: body.model === "gemini-live-duplex-1" ? "v1_rtc" : "v1_ws" }))
            }
            if (req.url === "https://generativelanguage.googleapis.com/v1beta/interactions/v1_rtc:webrtc") {
              expect(body).toEqual({ offer_sdp: "v=0\r\no=offer\r\n" })
              return input.respond(JSON.stringify({ answer_sdp: "v=0\r\no=google-answer\r\n" }))
            }
            expect(req.url).toBe("https://generativelanguage.googleapis.com/v1beta/interactions/v1_ws/auth_tokens")
            expect(body).toEqual({})
            return input.respond(JSON.stringify({ auth_token: "auth_tokens/abc", expires_at: "2025-10-09T09:23:20Z" }))
          }),
        ),
      ),
    )
  })

  it.effect("rejects unsupported transports before network I/O", () =>
    Effect.gen(function* () {
      const liveWs = yield* Realtime.connect({
        engine: Realtime.engines[0],
        model: "gpt-live-1",
        apiKey: Secret.make("k"),
        transport: { type: "websocket" },
      }).pipe(Effect.flip)
      const grokRtc = yield* Realtime.connect({
        engine: Realtime.engines[2],
        model: "grok-voice-3.0",
        apiKey: Secret.make("k"),
        transport: { type: "webrtc", sdp: "v=0" },
      }).pipe(Effect.flip)
      const geminiRtc = yield* Realtime.connect({
        engine: Realtime.engines[3],
        model: "gemini-3.8-live",
        apiKey: Secret.make("k"),
        transport: { type: "webrtc", sdp: "v=0" },
      }).pipe(Effect.flip)
      expect([liveWs.reason._tag, grokRtc.reason._tag, geminiRtc.reason._tag]).toEqual([
        "InvalidRequest",
        "InvalidRequest",
        "InvalidRequest",
      ])
    }).pipe(Effect.provide(dynamicResponse(() => Effect.die("unsupported transport reached the network")))),
  )

  it.effect("honors custom baseURL and headers across all engines", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(1760000000_000)

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[1],
          model: "vertex-gemini-live",
          apiKey: Secret.make("sk-litellm"),
          baseURL: "https://litellm.example.com/v1/",
          headers: { "x-tenant": "acme" },
          session: { type: "realtime", instructions: "Brief." },
          transport: { type: "websocket" },
        }),
      ).toEqual({
        type: "websocket",
        url: "wss://litellm.example.com/v1/realtime?model=vertex-gemini-live",
        token: "ek_litellm",
        expiresAt: 1760000060,
      })

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[1],
          model: "local-rtc",
          baseURL: "http://127.0.0.1:8000/v1/",
          headers: { "x-local": "1" },
          transport: { type: "webrtc", sdp: "v=0\r\no=offer\r\n" },
        }),
      ).toEqual({ type: "webrtc", sdp: "v=0\r\no=local-answer\r\n" })

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[2],
          model: "grok-proxy",
          apiKey: Secret.make("xai-proxy-key"),
          baseURL: "https://proxy.example.com/xai/v1",
          headers: { "x-route": "xai" },
          transport: { type: "websocket" },
        }),
      ).toEqual({
        type: "websocket",
        url: "wss://proxy.example.com/xai/v1/realtime?model=grok-proxy",
        token: "ek_xai_proxy",
        expiresAt: 1760000120,
      })

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[3],
          model: "gemini-3.8-live",
          apiKey: Secret.make("gemini-proxy-key"),
          baseURL: "https://proxy.example.com/gemini/v1beta/",
          headers: { "x-route": "gemini" },
          transport: { type: "websocket" },
        }),
      ).toEqual({
        type: "websocket",
        url: "wss://proxy.example.com/gemini/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained",
        token: "auth_tokens/ek_gemini_proxy",
        expiresAt: 1760000060,
      })
    }).pipe(
      Effect.provide(
        dynamicResponse((input) =>
          Effect.gen(function* () {
            const req = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
            if (req.url === "https://litellm.example.com/v1/realtime/client_secrets") {
              expect(req.headers.get("authorization")).toBe("Bearer sk-litellm")
              expect(req.headers.get("x-tenant")).toBe("acme")
              return input.respond(JSON.stringify({ value: "ek_litellm", expires_at: 1760000060 }))
            }
            if (req.url === "http://127.0.0.1:8000/v1/realtime/calls") {
              expect(req.headers.get("authorization")).toBeNull()
              expect(req.headers.get("x-local")).toBe("1")
              return input.respond("v=0\r\no=local-answer\r\n", { headers: { "content-type": "application/sdp" } })
            }
            if (req.url === "https://proxy.example.com/xai/v1/realtime/client_secrets") {
              expect(req.headers.get("authorization")).toBe("Bearer xai-proxy-key")
              expect(req.headers.get("x-route")).toBe("xai")
              return input.respond(JSON.stringify({ value: "ek_xai_proxy", expires_at: 1760000120 }))
            }
            expect(req.url).toBe("https://proxy.example.com/gemini/v1beta/auth_tokens")
            expect(req.headers.get("x-goog-api-key")).toBe("gemini-proxy-key")
            expect(req.headers.get("x-route")).toBe("gemini")
            return input.respond(JSON.stringify({ name: "auth_tokens/ek_gemini_proxy" }))
          }),
        ),
      ),
    ),
  )

  it.effect("supports keyless local and direct WebSocket auth without calling client_secrets", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(1760000000_000)

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[1],
          model: "mistralai/Voxtral-Mini-4B-Realtime-2602",
          baseURL: "http://127.0.0.1:8000/v1/",
          auth: "none",
          transport: { type: "websocket" },
        }),
      ).toEqual({
        type: "websocket",
        url: "ws://127.0.0.1:8000/v1/realtime?model=mistralai%2FVoxtral-Mini-4B-Realtime-2602",
        token: "",
        expiresAt: 1760003600,
      })

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[1],
          model: "vertex-gemini-live",
          apiKey: Secret.make("sk-scoped-virtual"),
          baseURL: "https://litellm.example.com/v1",
          auth: "direct",
          transport: { type: "websocket" },
        }),
      ).toEqual({
        type: "websocket",
        url: "wss://litellm.example.com/v1/realtime?model=vertex-gemini-live",
        token: "sk-scoped-virtual",
        expiresAt: 1760003600,
      })

      expect(
        yield* Realtime.connect({
          engine: Realtime.engines[3],
          model: "gemini-3.8-live",
          baseURL: "http://127.0.0.1:9000/v1beta",
          auth: "none",
          transport: { type: "websocket" },
        }),
      ).toEqual({
        type: "websocket",
        url: "ws://127.0.0.1:9000/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
        token: "",
        expiresAt: 1760003600,
      })

      const missingDirectKey = yield* Realtime.connect({
        engine: Realtime.engines[1],
        model: "vertex-gemini-live",
        baseURL: "https://litellm.example.com/v1",
        auth: "direct",
        transport: { type: "websocket" },
      }).pipe(Effect.flip)
      expect(missingDirectKey.reason._tag).toBe("InvalidRequest")
    }).pipe(Effect.provide(dynamicResponse(() => Effect.die("direct or keyless auth should not hit HTTP")))),
  )
})
