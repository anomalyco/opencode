// #region docs
import { ai } from "@opencode/ai"
import { deepgram } from "@opencode/ai/providers"
// #endregion
import { AI } from "@opencode/ai"

export async function main(fetch?: typeof globalThis.fetch) {
  const client = fetch ? AI.make({ fetch }) : ai
  {
    const ai = client
    const model = deepgram().speech("aura-2-thalia-en")
    // #region speech
    // The whole file, MP3 unless `format` says otherwise.
    const response = await ai.speech.generate({
      model,
      text: "Hello from OpenCode.",
    })
    response.audio // a Media.Asset; save it with ai.media.write(response.audio, "hello.mp3")

    // Chunks as they arrive, then one finish with the assembled clip.
    let received = 0
    for await (const event of ai.speech.stream({ model, text: "Hello from OpenCode.", format: "pcm" }))
      if (event.type === "audio-delta") received += event.chunk.byteLength
    // #endregion
    return { mediaType: response.audio.mediaType, received }
  }
}

export async function docsExample() {
  // #region docs
  const { audio } = await ai.speech.generate({
    model: deepgram().speech("aura-2-thalia-en"),
    text: "Hello from OpenCode.",
  })
  await ai.media.write(audio, "hello.mp3")
  // #endregion
}

if (import.meta.main) console.log(await main())
