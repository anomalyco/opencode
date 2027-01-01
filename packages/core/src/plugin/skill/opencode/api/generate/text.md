# generate/text

## POST /api/generate/text

Run one stateless model generation using the server's base configuration and return the result. Uses the base configuration's default model when none is specified.

Body:
- `prompt: string`
- `system?: string`
- `schema?: Record<string, unknown>`
- `model?: Model.Ref`

Returns: `GenerateTextResponse`

## Types

- `Generate.TextResult`: `{ text: string; output?: unknown; finish?: "stop" | "length" | "tool-calls" | "content-filter" | "error" | "unknown"; cost?: number; tokens?: TokenUsage.Info }`
- `GenerateTextResponse`: `{ data: Generate.TextResult }`
- `Model.Ref`: `{ id: string; providerID: string; variant?: string }`
- `TokenUsage.Info`: `{ input: number; output: number; reasoning: number; cache: { read, write } }`
