import { AI } from "@opencode/ai"
import { assemblyai, openai, xai } from "@opencode/ai/providers"

// Each media namespace has a `request` that normalizes input into the request its calls take, without sending it.
export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  const provider = openai()
  // #region requests
  const image = ai.image.request({ model: provider.image("gpt-image-2"), prompt: "A lighthouse", aspect: "16:9" })
  const speech = ai.speech.request({ model: provider.speech("gpt-4o-mini-tts"), text: "Hello", voice: "coral" })
  const transcription = ai.transcription.request({
    model: assemblyai().transcription("universal-3-5-pro"),
    audio: new Uint8Array([0xff, 0xfb, 0x90, 0x00]),
  })
  const video = ai.video.request({ model: xai().video("grok-imagine-video-1.5"), prompt: "A red balloon", duration: 2 })
  const embedding = ai.embedding.request({ model: provider.embedding("text-embedding-3-small"), values: ["hello"] })
  const decision = ai.decision.request({
    model: provider.decision("gpt-6-luna"),
    input: { ticket: "Refund please" },
    questions: [{ name: "refund", type: "predicate", instructions: "Is this a refund request?" }],
  })
  // Requests are plain data: keep them, edit them with a spread, and pass them to their namespace's `generate`.
  const wider = { ...image, aspect: "21:9" as const }
  // #endregion
  await ai.dispose()
  return [wider, speech, transcription, video, embedding, decision].map((request) => request.model.kind)
}

if (import.meta.main) console.log(await main())
