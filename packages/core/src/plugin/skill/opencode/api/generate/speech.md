# generate/speech

## POST /api/experimental/generate/speech (experimental)

Speak text with a speech model using the server's base configuration and stream the audio back as the provider makes it, with the format's media type, such as audio/mpeg for mp3. Stateless: nothing is stored.

Body:
- `model: Model.Ref`
- `text: string` Text to speak; expressive models read inline tags such as [laughs]
- `voice?: string`
- `format?: string`
- `speed?: number`
- `language?: string`
- `instructions?: string`

Returns: application/octet-stream

## Types

- `Model.Ref`: `{ id: string; providerID: string; variant?: string }`
