# generate/text

## POST /api/experimental/generate/text (experimental)

Run one stateless model generation using the server's base configuration and return the assistant text. Uses the base configuration's default model when none is specified.

Body:
- `prompt: string`
- `model?: Model.Ref`

Returns: `GenerateTextResponse`

## Types

- `GenerateTextResponse`: `{ data: { text } }`
- `Model.Ref`: `{ id: string; providerID: string; variant?: string }`
