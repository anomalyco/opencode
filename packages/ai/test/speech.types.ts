import type { Stream } from "effect"
import type { Model } from "../src/model.js"
import { Speech, type SpeechEvent, type SpeechOptions } from "../src/speech.js"
import { ElevenLabs } from "../src/providers/elevenlabs.js"
import { OpenAI } from "../src/providers/openai.js"
import { XAI } from "../src/providers/xai.js"

type StreamItem<T> = T extends Stream.Stream<infer A, infer _E, infer _R> ? A : never
type Equal<A, B> = [A, B] extends [B, A] ? true : false
type Assert<T extends true> = T

const elevenlabs = ElevenLabs.elevenlabs({ apiKey: "test" }).speech("eleven_flash_v2_5", { api: "elevenlabs-speech" })
const widenSpeech = <Options extends SpeechOptions>(model: Model<"speech", Options>): Model<"speech"> => model
void widenSpeech

Speech.generate({
  model: elevenlabs,
  text: "Hello",
  voice: "JBFqnCBsd6RMkjVDRZzb",
  format: "future-format",
  native: { outputFormat: "future_format", voice_settings: { stability: 0.4 }, futureOption: true },
})
Speech.stream({
  model: OpenAI.openai({ apiKey: "test" }).speech("gpt-4o-mini-tts", { api: "openai-speech" }),
  text: "Hi",
  voice: { id: "v" },
})

// @ts-expect-error Known provider options are inferred from the selected model.
Speech.generate({ model: elevenlabs, text: "Hello", native: { voice_settings: { stability: "high" } } })
// @ts-expect-error Voices are provider-native strings or `{ id }` objects.
Speech.generate({ model: elevenlabs, text: "Hello", voice: { name: "George" } })
Speech.request({
  // @ts-expect-error Image models cannot be used for speech requests.
  model: OpenAI.openai({ apiKey: "test" }).image("gpt-image-2", { api: "openai-images" }),
  text: "Hello",
})
Speech.request({
  // @ts-expect-error Video models cannot be used for speech requests.
  model: XAI.xai({ apiKey: "test" }).video("grok-imagine-video-1.5", { api: "xai-video" }),
  text: "Hello",
})

const streamed = Speech.stream({ model: elevenlabs, text: "Hello" })
type StreamEvent = Assert<Equal<StreamItem<typeof streamed>, SpeechEvent>>
void (true satisfies StreamEvent)
