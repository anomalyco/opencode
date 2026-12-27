# session/generate

## POST /api/session/{sessionID}/generate

Generate transient text from the current session context without mutating session history. Its tokens and cost count toward the session's totals.

Body:
- `prompt: string`
- `experimental?: { model?: Model.Ref }`
- `files?: PromptInput.FileAttachment[]`
- `skills?: PromptInput.SkillAttachment[]`

Returns: `SessionGenerateResponse`

## Types

- `Model.Ref`: `{ id: string; providerID: string; variant?: string }`
- `Prompt.FileSource`: `{ type: "inline" } | { type: "uri"; uri: string }`
- `Prompt.Mention`: `{ start: number; end: number; text: string }`
- `PromptInput.FileAttachment`: `{ uri: string; source?: Prompt.FileSource; name?: string; description?: string; mention?: Prompt.Mention }`
- `PromptInput.SkillAttachment`: `{ id: string; mention?: Prompt.Mention }`
- `SessionGenerateResponse`: `{ data: { text, tokens, cost } }`
