import { AI, Api, Provider, Secret, StreamEvent } from "@opencode/ai"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region custom-api
  // A language API from one function, for a client or SDK the package doesn't speak natively. Its `fetch` goes
  // through the client: timeouts, TLS and middleware apply, and failed statuses come back like `fetch`'s. `apiKey` is
  // the request's own key, when it sets one; the function brings its own credential otherwise.
  const completions = Api.make({
    name: "plain-completions",
    kind: "language",
    async *stream(request, { fetch, apiKey }) {
      const response = await fetch("https://api.openai.com/v1/chat/completions", {
        method: "POST",
        headers: {
          "content-type": "application/json",
          authorization: `Bearer ${apiKey === undefined ? process.env.OPENAI_API_KEY : Secret.value(apiKey)}`,
        },
        body: JSON.stringify({
          model: request.model.id,
          messages: request.messages.map((message) => ({
            role: message.role,
            content: message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join(""),
          })),
        }),
      })
      // A failed Response thrown here is classified like a built-in API's.
      if (!response.ok) throw response
      const body = await response.json()
      yield StreamEvent.textDelta({ id: "text-0", text: body.choices[0].message.content })
      yield StreamEvent.finish({ reason: "stop" })
    },
  })

  const custom = Provider.make({ id: "custom", apis: { language: completions } })
  const answer = await ai.text({ model: custom().model("gpt-4.1-mini"), prompt: "Reply with the single word: custom." })
  // #endregion
  await ai.dispose()
  return answer
}

if (import.meta.main) console.log(await main())
