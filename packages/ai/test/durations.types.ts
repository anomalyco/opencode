import { Duration } from "effect"
import { ai, type VideoModel, WebSocket } from "../src/effect.js"
import { OpenAI } from "../src/providers/openai.js"
import { type LanguageModel, type RequestTimeout, WebSocket as PromiseWebSocket } from "../src/index.js"
import { PromiseAPI } from "./lib/promise-api.js"

// The Effect API takes any `Duration.Input` for a time option; the Promise API takes the same options in milliseconds.

declare const video: VideoModel
const model = OpenAI.openai({ apiKey: "test" }).model("gpt-4.1-mini", { api: "chat-completions" })

void ai.video.generate(
  { model: video, prompt: "A kitten" },
  { poll: { interval: Duration.seconds(5), timeout: 60_000 } },
)
void ai.video.generate({ model: video, prompt: "A kitten" }, { poll: { interval: "5 seconds" } })
void ai.request({ model, prompt: "Hello", http: { timeout: Duration.minutes(1) } })
void ai.request({ model, prompt: "Hello", http: { timeout: { headers: "30 seconds", chunk: 60_000, total: false } } })

void PromiseAPI.ai.video.generate({ model: video, prompt: "A kitten" }, { poll: { interval: 5_000, timeout: 60_000 } })
void PromiseAPI.ai.request({ model, prompt: "Hello", http: { timeout: { headers: 30_000 } } })
void PromiseAPI.ai.generate({ model, prompt: "Hello", http: { timeout: 60_000 } })
// @ts-expect-error The Promise API takes HTTP time limits in milliseconds.
void PromiseAPI.ai.generate({ model, prompt: "Hello", http: { timeout: Duration.minutes(1) } })
// @ts-expect-error The Promise API takes HTTP time limits in milliseconds.
void PromiseAPI.ai.request({ model, prompt: "Hello", http: { timeout: { headers: "30 seconds" } } })
void PromiseAPI.ai.video.generate({
  model: video,
  prompt: "A kitten",
  // @ts-expect-error The Promise API takes HTTP time limits in milliseconds.
  http: { timeout: { chunk: Duration.seconds(5) } },
})
// @ts-expect-error A Promise `RequestTimeout` is milliseconds.
export const promiseTimeout: RequestTimeout = { total: Duration.seconds(5) }
// @ts-expect-error The Promise API polls in milliseconds.
void PromiseAPI.ai.video.generate({ model: video, prompt: "A kitten" }, { poll: { interval: Duration.seconds(5) } })

// Models, APIs and providers are shared by both APIs, so their HTTP time limits are milliseconds.
void PromiseAPI.ai.generate({ model: { ...model, options: { http: { timeout: 60_000 } } }, prompt: "Hello" })
void PromiseAPI.ai.generate({
  // @ts-expect-error A model's HTTP time limits are milliseconds.
  model: { ...model, options: { http: { timeout: Duration.minutes(1) } } },
  prompt: "Hello",
})
// @ts-expect-error A model's HTTP time limits are milliseconds.
export const slowModel: LanguageModel = { ...model, options: { http: { timeout: { headers: "30 seconds" } } } }
// @ts-expect-error An API's HTTP time limits are milliseconds.
void model.api.with({ options: { http: { timeout: Duration.seconds(30) } } })
// @ts-expect-error Provider settings take no HTTP time limits.
void OpenAI.openai({ apiKey: "test", http: { timeout: Duration.seconds(30) } })

// WebSocket pools and sessions.
void WebSocket.pool({ connectTimeout: "15 seconds", rotateAfter: Duration.minutes(55), closeIdleAfter: "10 minutes" })
void WebSocket.layer({ connectTimeout: 15_000 })
void ai.generate({ model, prompt: "Hello" }, { webSocket: { session: "s", idleTimeout: Duration.minutes(30) } })
void PromiseWebSocket.pool({ connectTimeout: 15_000, rotateAfter: 3_300_000, closeIdleAfter: 600_000 })
void PromiseAPI.ai.generate({ model, prompt: "Hello" }, { webSocket: { session: "s", idleTimeout: 1_800_000 } })
// @ts-expect-error The Promise API takes WebSocket pool times in milliseconds.
void PromiseWebSocket.pool({ connectTimeout: "15 seconds" })
// @ts-expect-error The Promise API takes WebSocket pool times in milliseconds.
void PromiseWebSocket.pool({ rotateAfter: Duration.minutes(55) })
// @ts-expect-error The Promise API takes WebSocket pool times in milliseconds.
void PromiseWebSocket.pool({ closeIdleAfter: "10 minutes" })
void PromiseAPI.ai.generate(
  { model, prompt: "Hello" },
  // @ts-expect-error The Promise API takes a WebSocket session's idle timeout in milliseconds.
  { webSocket: { session: "s", idleTimeout: Duration.minutes(30) } },
)
