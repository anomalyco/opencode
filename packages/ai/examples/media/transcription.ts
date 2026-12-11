import { fileURLToPath } from "node:url"
import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region transcription
  const model = openai().transcription("gpt-4o-mini-transcribe")
  const audio = await ai.file(fileURLToPath(new URL("../assets/hello.mp3", import.meta.url)))

  const { text } = await ai.transcription.generate({ model, audio, language: "en" })

  // Text deltas as the model transcribes, then one finish with the whole transcript.
  let streamed = ""
  for await (const event of ai.transcription.stream({ model, audio, language: "en" }))
    if (event.type === "text-delta") streamed += event.text
  // #endregion
  await ai.dispose()
  return { text, streamed }
}

if (import.meta.main) console.log(await main())
