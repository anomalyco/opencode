import { Effect } from "effect"
import {
  ai,
  AI,
  type ImageModel,
  type ImageJob,
  type NativeOptionsOf,
  type ImageOptions,
  type ImageRequest,
  type ImageResponse,
  type ImageStatus,
  Media,
} from "../src/effect.js"
import { Anthropic } from "../src/providers/anthropic.js"
import { Google } from "../src/providers/google.js"
import { GoogleVertex } from "../src/providers/google-vertex.js"
import { OpenAI } from "../src/providers/openai.js"
import { XAI } from "../src/providers/xai.js"
import { ZAI } from "../src/providers/zai.js"

type Requirements<T> = T extends Effect.Effect<infer _A, infer _E, infer R> ? R : never
type Success<T> = T extends Effect.Effect<infer A, infer _E, infer _R> ? A : never
type Equal<A, B> = [A, B] extends [B, A] ? true : false
type Assert<T extends true> = T

type GoogleLikeOptions = {
  readonly imageSize?: "1K" | "2K"
  readonly thinkingLevel?: "LOW" | "HIGH"
} & Record<string, unknown>

declare const google: ImageModel<GoogleLikeOptions>
// @ts-expect-error Extracted model options retain known provider fields.
const invalidGoogleOptions: NativeOptionsOf<typeof google> = { imageSize: "8K" }
void invalidGoogleOptions

ai.image.generate({
  model: google,
  prompt: "A lighthouse",
  images: [
    Media.bytes(Uint8Array.from([1, 2, 3]), "image/png"),
    Media.fromDataUrl("data:image/jpeg;base64,AQID"),
    Media.ref("google", "https://generativelanguage.googleapis.com/v1beta/files/example", "image/webp"),
  ],
  aspect: "16:9",
  resolution: "2K",
  native: { imageSize: "2K", thinkingLevel: "HIGH", futureOption: true },
})

const googleProvider = Google.google({ apiKey: "test" }).image("any-model-id", { api: "google-images" })
ai.image.generate({
  model: googleProvider,
  prompt: "A lighthouse",
  aspect: "16:9",
  resolution: "2K",
  native: {
    seed: 7,
    thinkingLevel: "HIGH",
    includeThoughts: true,
    futureOption: true,
  },
})
ai.image.generate({
  model: googleProvider,
  prompt: "A lighthouse",
  resolution: "8K",
  native: { thinkingLevel: "FUTURE" },
})
// @ts-expect-error Known Google string options retain their value kind.
ai.image.generate({ model: googleProvider, prompt: "A lighthouse", native: { thinkingLevel: 2 } })
// @ts-expect-error Known Google numeric options retain their value kind.
ai.image.generate({ model: googleProvider, prompt: "A lighthouse", native: { seed: "7" } })
// @ts-expect-error Resolution tiers are strings.
ai.image.generate({ model: googleProvider, prompt: "A lighthouse", resolution: 2 })
// @ts-expect-error Known Google boolean options retain their value kind.
ai.image.generate({ model: googleProvider, prompt: "A lighthouse", native: { includeThoughts: "yes" } })

const googleInteractionsImage = Google.google({ apiKey: "test" }).image("paper-volcano-eap", {
  api: "google-interactions-images",
})
ai.image.generate({
  model: googleInteractionsImage,
  prompt: "A lighthouse",
  aspect: "16:9",
  resolution: "4K",
  native: {
    mask: Media.bytes(Uint8Array.from([1]), "image/png"),
    previous_interaction_id: "v1_prev",
    store: true,
    response_format: { mime_type: "image/png", background: "transparent", delivery: "inline" },
    generation_config: { thinking_level: "high", image_config: { task: "upscale" } },
    future_option: true,
  },
})
ai.image.start({
  model: GoogleVertex.googleVertex({ accessToken: "t", project: "p" }).image("gemini-nano-banana-3", {
    api: "google-interactions-images",
  }),
  prompt: "A lighthouse",
  native: { response_format: { delivery: "uri", gcs_uri: "gs://bucket/out/" } },
})
// @ts-expect-error Known Google Interactions image boolean options retain their value kind.
ai.image.generate({ model: googleInteractionsImage, prompt: "A lighthouse", native: { store: "yes" } })
// @ts-expect-error Masks on Interactions images are media assets, not strings.
ai.image.generate({ model: googleInteractionsImage, prompt: "A lighthouse", native: { mask: "mask.png" } })

const openai = OpenAI.openai().image("gpt-image-2", { api: "openai-images" })
const futureOpenAIOptions: NativeOptionsOf<typeof openai> = { quality: "future-quality" }
void futureOpenAIOptions
ai.image.generate({
  model: openai,
  prompt: "A lighthouse",
  images: [Media.url("https://example.com/source.png"), Media.ref("openai", "file_123")],
  n: 2,
  native: {
    mask: Media.bytes(Uint8Array.from([1]), "image/png"),
    size: "2048x2048",
    outputFormat: "webp",
    quality: "hd",
    background: "transparent",
    future_option: true,
  },
})
ai.image.generate({
  model: openai,
  prompt: "A lighthouse",
  aspect: "16:9",
  resolution: "4K",
  native: { quality: "future-quality" },
})
ai.image.generate({ model: openai, prompt: "A lighthouse", native: { outputFormat: "future-format" } })
ai.image.generate({ model: openai, prompt: "A lighthouse", native: { native_future_option: true } })
// @ts-expect-error Known OpenAI string options retain their value kind.
ai.image.generate({ model: openai, prompt: "A lighthouse", native: { quality: 1 } })
// @ts-expect-error Known OpenAI numeric options retain their value kind.
ai.image.generate({ model: openai, prompt: "A lighthouse", native: { outputCompression: "80" } })
// @ts-expect-error Partial image counts are numeric.
ai.image.stream({ model: openai, prompt: "A lighthouse", native: { partialImages: "1" } })
OpenAI.imageGeneration({ action: "future-action", quality: "future-quality", size: "2048x2048" })
// @ts-expect-error Hosted image generation numeric options retain their value kind.
OpenAI.imageGeneration({ partialImages: "2" })
// @ts-expect-error Known Google-like options are inferred from the selected model.
ai.image.generate({ model: google, prompt: "A lighthouse", native: { imageSize: "8K" } })

// @ts-expect-error Language models cannot be used for image requests.
ai.image.generate({ model: Anthropic.anthropic({ apiKey: "test" }).model("claude-sonnet-4-5"), prompt: "A lighthouse" })

const xai = XAI.xai({ apiKey: "test" }).image("any-model-id", { api: "xai-images" })
ai.image.generate({
  model: xai,
  prompt: "A lighthouse",
  images: [Media.fromDataUrl("data:image/png;base64,AQID"), Media.ref("xai", "file_123")],
  n: 2,
  aspect: "16:9",
  resolution: "future-resolution",
  native: {
    responseFormat: "future-format",
    future_option: true,
  },
})
ai.image.generate({
  model: xai,
  prompt: "A lighthouse",
  native: { response_format: "b64_json", native_future_option: true },
})
// @ts-expect-error Common count is numeric.
ai.image.generate({ model: xai, prompt: "A lighthouse", n: "2" })
// @ts-expect-error Known xAI string options retain their value kind.
ai.image.generate({ model: xai, prompt: "A lighthouse", native: { responseFormat: 2 } })

const zai = ZAI.zai({ apiKey: "test" }).image("any-model-id", { api: "zai-images" })
ai.image.generate({
  model: zai,
  prompt: "A lighthouse",
  native: { quality: "future-quality", userID: "user-123", future_option: true },
})
ai.image.generate({ model: zai, prompt: "A lighthouse", native: { user_id: "raw-user" } })
// @ts-expect-error Known Z.ai string options retain their value kind.
ai.image.generate({ model: zai, prompt: "A lighthouse", native: { quality: 1 } })
// @ts-expect-error Known Z.ai user IDs retain their value kind.
ai.image.generate({ model: zai, prompt: "A lighthouse", native: { userID: 1 } })

declare const generic: ImageModel<ImageOptions>
const widenImage = <Options extends ImageOptions>(model: ImageModel<Options>): ImageModel => model
void widenImage
ai.image.generate({ model: generic, prompt: "A lighthouse", native: { arbitrary: true } })
const explicitAsset: Media.Asset = Media.url("https://example.com/image.png")
void explicitAsset

ai.image.generate({
  model: openai,
  prompt: "A lighthouse",
  images: [explicitAsset, new Uint8Array(), new ArrayBuffer(0), new URL("https://example.com/a.png"), "AQID"],
})
// @ts-expect-error Plain source objects must be lifted into `Media.Asset` first.
ai.image.generate({ model: openai, prompt: "A lighthouse", images: [{ type: "bytes", data: new Uint8Array() }] })
// @ts-expect-error Masks are media assets, not strings.
ai.image.generate({ model: openai, prompt: "A lighthouse", native: { mask: "https://example.com/mask.png" } })

const request = ai.image.request({
  model: google,
  prompt: "A lighthouse",
  native: { imageSize: "1K", futureOption: true },
})
const typedRequest: ImageRequest<ImageModel<GoogleLikeOptions>> = request
void typedRequest
const generated = AI.Service.use((client) => client.image.generate(request))
type GenerateRequirements = Assert<Equal<Requirements<typeof generated>, AI.Service>>
void (true satisfies GenerateRequirements)

type StartSuccess = Assert<Equal<Success<ReturnType<typeof ai.image.start>>, ImageJob>>
type StatusSuccess = Assert<Equal<Success<ReturnType<typeof ai.image.status>>, ImageStatus>>
type ResultSuccess = Assert<Equal<Success<ReturnType<typeof ai.image.result>>, ImageResponse>>
type CancelSuccess = Assert<Equal<Success<ReturnType<typeof ai.image.cancel>>, void>>
void (true satisfies StartSuccess)
void (true satisfies StatusSuccess)
void (true satisfies ResultSuccess)
void (true satisfies CancelSuccess)

// @ts-expect-error Image requests use `n`, not `count`.
ai.image.generate({ model: openai, prompt: "A lighthouse", count: 2 })
// @ts-expect-error Exact sizes are provider options, not common fields.
ai.image.generate({ model: openai, prompt: "A lighthouse", size: "1024x1024" })
// @ts-expect-error Aspect ratios are `${w}:${h}` strings.
ai.image.generate({ model: openai, prompt: "A lighthouse", aspect: "wide" })
// @ts-expect-error Image requests do not expose metadata.
ai.image.generate({ model: openai, prompt: "A lighthouse", metadata: { trace: true } })
// @ts-expect-error `options` was renamed to `native`.
ai.image.generate({ model: openai, prompt: "A lighthouse", options: { quality: "hd" } })
