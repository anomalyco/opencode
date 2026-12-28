import { ai } from "../src/effect.js"
import { Anthropic } from "../src/providers/anthropic.js"
import { CloudflareAIGateway } from "../src/providers/cloudflare-ai-gateway.js"
import { ElevenLabs } from "../src/providers/elevenlabs.js"
import { Google } from "../src/providers/google.js"
import { Groq } from "../src/providers/groq.js"
import { OpenAI } from "../src/providers/openai.js"
import { OpenAICompatible } from "../src/providers/openai-compatible.js"
import { OpenCode } from "../src/providers/opencode.js"
import { OpenRouter } from "../src/providers/openrouter.js"
import { TypeSafeAI } from "../src/providers/typesafe-ai.js"
import { VercelAIGateway } from "../src/providers/vercel-ai-gateway.js"
import { XAI } from "../src/providers/xai.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { OpenAIDecisions } from "../src/protocols/openai-decisions.js"
import { OpenAIImages } from "../src/protocols/openai-images.js"
import { SystemOne } from "../src/protocols/system-one.js"
import { Provider } from "../src/provider.js"
import type { OpenAINativeOptionsInput } from "../src/providers/openai-options.js"
import type { NativeOptionsOf } from "../src/schema/index.js"

OpenAI.model("gpt-5")
OpenAI.openai().model("gpt-5", { api: "chat-completions" })
OpenAI.openai().image("gpt-image-1", { api: "openai-images" })
Anthropic.model("claude-sonnet-4-6")
Google.model("gemini-2.5-flash")
Groq.model("llama-3.3-70b-versatile")
OpenRouter.openrouter().decision("openai/gpt-5", { api: "system-one" })
XAI.model("grok-4")
OpenCode.opencode().decision("decision", { api: "system-one" })

// A bundled model takes the provider options of the API models.dev recommends for it; any other ID, the default API's.
type Same<A, B> = [A] extends [B] ? ([B] extends [A] ? true : false) : false
const claude = OpenCode.opencode().model("claude-opus-5-5")
const unknown = OpenCode.opencode().model("new-model")
const claudeDefined = OpenCode.opencode().model("claude-opus-5-5", { limits: { context: 200_000 } })
const claudePath = OpenCode.model("claude-opus-5-5", { apiKey: "key", custom: true })
const unknownPath = OpenCode.model("new-model", { apiKey: "key" })
true satisfies Same<NativeOptionsOf<typeof claude>, Anthropic.AnthropicNativeOptionsInput>
true satisfies Same<NativeOptionsOf<typeof unknown>, OpenAINativeOptionsInput>
true satisfies Same<NativeOptionsOf<typeof claudePath>, Anthropic.AnthropicNativeOptionsInput>
true satisfies Same<NativeOptionsOf<typeof unknownPath>, OpenAINativeOptionsInput>
// @ts-expect-error a definition picks its own API, here the default one.
true satisfies Same<NativeOptionsOf<typeof claudeDefined>, Anthropic.AnthropicNativeOptionsInput>

OpenAI.model("gpt-5", { apiKey: "key" })
Anthropic.model("claude-sonnet-4-6", { apiKey: "key" })

// @ts-expect-error OpenAI-compatible models still require a base URL.
OpenAICompatible.model("model")

const groqConfig: Groq.Settings = { apiKey: "key" }
const xaiConfig: XAI.Settings = { apiKey: "key" }
const gatewayConfig: VercelAIGateway.Settings = { apiKey: "key" }
const compatibleConfig: OpenAICompatible.Settings = { baseURL: "https://example.com/v1" }

Groq.groq(groqConfig)
XAI.xai(xaiConfig)
VercelAIGateway.vercelAIGateway(gatewayConfig)
OpenAICompatible.openaiCompatible(compatibleConfig)

const cfMessages = CloudflareAIGateway.cloudflareAIGateway({ accountId: "acc" }).model("claude-opus-5-5", {
  api: "messages",
})
true satisfies Same<NativeOptionsOf<typeof cfMessages>, Anthropic.AnthropicNativeOptionsInput>
ai.request({ model: cfMessages, prompt: "hi", native: { thinking: { type: "adaptive" } } })
// @ts-expect-error Cloudflare AI Gateway messages takes Anthropic options, not arbitrary thinking values.
ai.request({ model: cfMessages, prompt: "hi", native: { thinking: 123 } })

// Kind-scoped autocomplete: extract the literal suggestions (excluding `string & {}`) from the 1-arg overload.
type FirstArg<F> = F extends {
  (id: infer ID extends string): unknown
  (id: string, second: never): unknown
}
  ? ID
  : never
type Literals<T> = T extends string ? (string extends T ? never : T) : never
type Suggests<F, ID extends string> = ID extends Literals<FirstArg<F>> ? true : false

type OA = ReturnType<typeof OpenAI.openai>
true satisfies Suggests<OA["model"], "gpt-5.4">
false satisfies Suggests<OA["model"], "gpt-image-2">
true satisfies Suggests<OA["image"], "gpt-image-2">
false satisfies Suggests<OA["image"], "gpt-5.4">
true satisfies Suggests<OA["speech"], "tts-1">
false satisfies Suggests<OA["speech"], "whisper-1">
true satisfies Suggests<OA["transcription"], "whisper-1">
true satisfies Suggests<OA["embedding"], "text-embedding-3-small">
true satisfies Suggests<OA["model"], "gpt-6-luna">
true satisfies Suggests<OA["decision"], "gpt-6-luna">
false satisfies Suggests<OA["decision"], "gpt-5.4">
const luna = OpenAI.openai().model("gpt-6-luna")
true satisfies Same<NativeOptionsOf<typeof luna>, OpenAINativeOptionsInput>
const lunaDecision = OpenAI.openai().decision("gpt-6-luna")
true satisfies Same<NativeOptionsOf<typeof lunaDecision>, OpenAI.OpenAIDecisionOptions>

type OC = ReturnType<typeof OpenCode.opencode>
true satisfies Suggests<OC["model"], "claude-opus-5-5">
false satisfies Suggests<OC["model"], "seedream-5.5">
true satisfies Suggests<OC["model"], "gemini-nano-banana-2.1">
true satisfies Suggests<OC["model"], "gemini-nano-banana-3">
true satisfies "claude-opus-5-5" extends Literals<Parameters<typeof OpenCode.model>[0]> ? true : false
false satisfies "seedream-5.5" extends Literals<Parameters<typeof OpenCode.model>[0]> ? true : false
true satisfies Suggests<OC["image"], "seedream-5.5">
true satisfies Suggests<OC["image"], "gemini-nano-banana-3">
true satisfies Suggests<OC["image"], "minimax-h3-image">
false satisfies Suggests<OC["image"], "claude-opus-5-5">
false satisfies Suggests<OC["image"], "veo-3.1">
true satisfies Suggests<OC["video"], "veo-3.1">
true satisfies Suggests<OC["video"], "muse-video-2.0">
false satisfies Suggests<OC["video"], "seedream-5.5">
true satisfies Suggests<OC["decision"], "jev-1.14">
false satisfies Suggests<OC["decision"], "claude-opus-5-5">

type GG = ReturnType<typeof Google.google>
true satisfies Suggests<GG["model"], "gemini-2.5-flash">
false satisfies Suggests<GG["model"], "gemini-embedding-001">
true satisfies Suggests<GG["embedding"], "gemini-embedding-001">
type EL = ReturnType<typeof ElevenLabs.elevenlabs>
true satisfies Suggests<EL["speech"], "eleven_multilingual_v2">
false satisfies Suggests<EL["speech"], "scribe_v2">
true satisfies Suggests<EL["transcription"], "scribe_v2">
true satisfies Suggests<ReturnType<typeof TypeSafeAI.typesafeAI>["decision"], "jev-1.14.0">

// A model ID bundled under two different kinds is suggested in both and resolves each kind's API.
const multi = Provider.make({
  id: "multi",
  baseURL: "https://example.test/v1",
  apis: {
    language: OpenAIChat.api.with<OpenAINativeOptionsInput>({}),
    image: OpenAIImages.api,
    decision: [SystemOne.api, OpenAIDecisions.api.with<{ readonly tag?: string }>({})],
  },
  catalog: {
    "chat-completions": { shared: {} },
    "openai-decisions": { shared: {} },
    "openai-images": { pic: {} },
  },
})()
true satisfies Suggests<typeof multi.model, "shared">
true satisfies Suggests<typeof multi.decision, "shared">
false satisfies Suggests<typeof multi.image, "shared">
true satisfies Suggests<typeof multi.image, "pic">
false satisfies Suggests<typeof multi.model, "pic">
const multiDecision = multi.decision("shared")
true satisfies Same<NativeOptionsOf<typeof multiDecision>, { readonly tag?: string }>
