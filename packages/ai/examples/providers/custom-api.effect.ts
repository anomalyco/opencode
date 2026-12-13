import { Effect, Schema, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { AI, ai, AIError, Api, Provider, StreamEvent } from "@opencode/ai/effect"

// #region custom-api
const Completion = Schema.Struct({
  choices: Schema.Array(Schema.Struct({ message: Schema.Struct({ content: Schema.String }) })),
})

// `stream` sends with the `HttpClient` in its context, which goes through the client. `apiKey` is the request's key,
// else the provider's key or its environment variable.
const completions = Api.make({
  name: "plain-completions",
  kind: "language",
  stream: (request, { apiKey }) =>
    HttpClient.execute(
      HttpClientRequest.post("https://api.openai.com/v1/chat/completions").pipe(
        HttpClientRequest.setHeader("authorization", `Bearer ${apiKey}`),
        HttpClientRequest.bodyJsonUnsafe({
          model: request.model.id,
          messages: request.messages.map((message) => ({
            role: message.role,
            content: message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join(""),
          })),
        }),
      ),
    ).pipe(
      Effect.flatMap(HttpClientResponse.schemaBodyJson(Completion)),
      Effect.map((body) =>
        Stream.make(
          StreamEvent.textDelta({ id: "text-0", text: body.choices[0].message.content }),
          StreamEvent.finish({ reason: "stop" }),
        ),
      ),
      // A body that doesn't decode is the provider's fault, not a transport failure.
      Effect.catchTag("SchemaError", (error) =>
        Effect.fail(new AIError({ reason: new AIError.InvalidOutput({ message: error.message }) })),
      ),
      Stream.unwrap,
    ),
})

const custom = Provider.make({ id: "custom", auth: Provider.apiKey("OPENAI_API_KEY"), apis: { language: completions } })

export const program = ai.text({ model: custom().model("gpt-4.1-mini"), prompt: "Reply with the single word: custom." })
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
