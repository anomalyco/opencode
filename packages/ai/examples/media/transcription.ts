import { fileURLToPath } from "node:url"
// #region docs
import { ai } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"
// #endregion
import { AI } from "@opencode/ai"

export async function main(fetch?: typeof globalThis.fetch) {
  const client = fetch ? AI.make({ fetch }) : ai
  {
    const ai = client
    // #region transcription
    const model = openai().transcription("gpt-4o-mini-transcribe")
    const audio = await ai.media.file(fileURLToPath(new URL("../assets/hello.mp3", import.meta.url)))

    const { text } = await ai.transcription.generate({ model, audio, language: "en" })

    // Text deltas as the model transcribes, then one finish with the whole transcript.
    let streamed = ""
    for await (const event of ai.transcription.stream({ model, audio, language: "en" }))
      if (event.type === "text-delta") streamed += event.text
    // #endregion
    return { text, streamed }
  }
}

export async function docsExample() {
  // #region docs
  const audio = await ai.media.file("./hello.mp3")
  const { text } = await ai.transcription.generate({
    model: openai().transcription("gpt-4o-mini-transcribe"),
    audio,
    language: "en",
  })
  console.log(text)
  // #endregion
}

if (import.meta.main) console.log(await main())
