// #region docs
import { ai } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"
// #endregion
import { AI } from "@opencode/ai"

export async function main(fetch?: typeof globalThis.fetch) {
  const client = fetch ? AI.make({ fetch }) : ai
  {
    const ai = client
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
    response.audio // a Media.Asset; save it with ai.media.write(response.audio, "hello.mp3")

    // Chunks as they arrive, then one finish with the assembled clip.
    let received = 0
    for await (const event of ai.speech.stream({ model, text: "Hello from OpenCode.", voice: "coral", format: "pcm" }))
      if (event.type === "audio-delta") received += event.chunk.byteLength
    // #endregion
    return { mediaType: response.audio.mediaType, received }
  }
}

export async function docsExample() {
  // #region docs
  const { audio } = await ai.speech.generate({
    model: openai().speech("gpt-4o-mini-tts"),
    text: "Hello from OpenCode.",
    voice: "coral",
    format: "mp3",
  })
  await ai.media.write(audio, "hello.mp3")
  // #endregion
}

if (import.meta.main) console.log(await main())
