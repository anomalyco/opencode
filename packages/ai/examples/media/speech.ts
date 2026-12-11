import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  const model = openai().speech("gpt-4o-mini-tts")
  // #region speech
  // The whole file.
  const response = await ai.speech.generate({
    model,
    text: "Hello from OpenCode.",
    voice: "coral",
    format: "mp3",
    instructions: "Warm and unhurried.",
  })
  response.audio // a Media.Asset; save it with ai.write(response.audio, "hello.mp3")

  // Chunks as they arrive, then one finish with the assembled clip.
  let received = 0
  for await (const event of ai.speech.stream({ model, text: "Hello from OpenCode.", voice: "coral", format: "pcm" }))
    if (event.type === "audio-delta") received += event.chunk.byteLength
  // #endregion
  await ai.dispose()
  return { mediaType: response.audio.mediaType, received }
}

if (import.meta.main) console.log(await main())
