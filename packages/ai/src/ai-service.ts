import { Context } from "effect"
import type { DecisionClient } from "./decision-client.js"
import type { EmbeddingClient } from "./embedding-client.js"
import type { ImageEvent, ImageRequest, ImageResponse } from "./image.js"
import type { MediaClient } from "./media-client.js"
import type { TextOperations } from "./route/client.js"
import type { SpeechEvent, SpeechRequest, SpeechResponse } from "./speech.js"
import type { TranscriptionEvent, TranscriptionRequest, TranscriptionResponse } from "./transcription.js"
import type { VideoEvent, VideoRequest, VideoResponse } from "./video.js"

/** Every operation: single-call operations (`stream`, `generate`, `compact`, `decide`, `embed`) at the top, media grouped by modality. */
export interface Interface extends TextOperations {
  readonly decide: DecisionClient.Interface["generate"]
  readonly embed: EmbeddingClient.Interface["generate"]
  readonly image: MediaClient.Interface<ImageRequest, ImageEvent, ImageResponse>
  readonly video: MediaClient.Interface<VideoRequest, VideoEvent, VideoResponse>
  readonly speech: MediaClient.Interface<SpeechRequest, SpeechEvent, SpeechResponse>
  readonly transcription: MediaClient.Interface<TranscriptionRequest, TranscriptionEvent, TranscriptionResponse>
}

export class AIService extends Context.Service<AIService, Interface>()("@opencode/ai") {}
