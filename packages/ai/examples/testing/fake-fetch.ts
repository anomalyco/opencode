import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

// The Promise API has no scripted test double: test it with a `fetch` that answers the provider's HTTP requests.
export async function main() {
  // #region fake-fetch
  const sent: Array<string> = []
  const fake = (async (input: RequestInfo | URL, init?: RequestInit) => {
    sent.push(String(await new Request(input, init).text()))
    const events = [
      { type: "response.output_text.delta", item_id: "msg_1", output_index: 0, content_index: 0, delta: "Hello!" },
      { type: "response.completed", response: { id: "resp_1", status: "completed", output: [], usage: null } },
    ]
    const body = events.map((event) => `data: ${JSON.stringify(event)}\n\n`).join("")
    return new Response(body, { headers: { "content-type": "text/event-stream" } })
  }) as typeof globalThis.fetch

  const ai = AI.make({ fetch: fake })
  const answer = await ai.text({ model: openai({ apiKey: "test" }).model("gpt-4.1-mini"), prompt: "Hi" })
  // #endregion
  await ai.dispose()
  return { answer, requests: sent.length }
}

if (import.meta.main) console.log(await main())
