# generate/transcription

## POST /api/experimental/generate/transcription (experimental)

Transcribe base64 audio, such as audio/wav, audio/mpeg or audio/webm, with a transcription model or an audio-capable chat model using the server's base configuration and return the text. Dedicated transcription models also accept timestamps; chat-based models do not. Optional images are accepted by audio-capable chat models that also support image input. Stateless: nothing is stored.

Body:
- `model: Model.Ref`
- `audio: Generate.File`
- `images?: Generate.ImageFile[]`
- `language?: string`
- `prompt?: string`
- `timestamps?: "segment" | "word"`

Returns: `GenerateTranscriptionResponse`

## Types

- `Generate.File`: `{ data: string; mime: string; name?: string }`
- `Generate.ImageFile`: `{ data: string; mime: string; name?: string }`
- `Generate.TranscriptionResult`: `{ text: string; language?: string; duration?: number; segments?: Generate.TranscriptionTiming[]; words?: Generate.TranscriptionTiming[]; cost?: number; tokens?: Generate.Usage; native?: Record<string, unknown> }`
- `Generate.TranscriptionTiming`: `{ text: string; startSeconds: number; endSeconds: number }`
- `Generate.Usage`: `{ input?: number; output?: number }` Token counts, when the provider reports them
- `GenerateTranscriptionResponse`: `{ data: Generate.TranscriptionResult }`
- `Model.Ref`: `{ id: string; providerID: string; variant?: string }`
