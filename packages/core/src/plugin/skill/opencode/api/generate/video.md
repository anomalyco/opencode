# generate/video

## POST /api/experimental/generate/video (experimental)

Submit a video job to a video model using the server's base configuration and return its ID once the provider accepted it. The server polls the job and stores the finished videos as blobs; read the job with GET /api/experimental/generate/video/:id and the video with GET /api/experimental/blob/:blobID/content.

Body:
- `model: Model.Ref`
- `prompt: string`
- `start?: Generate.ImageFile`
- `end?: Generate.ImageFile`
- `references?: Generate.File[]`
- `duration?: number`
- `aspect?: Generate.VideoAspect`
- `resolution?: Generate.VideoResolution`
- `sound?: boolean`

Returns: `GenerateVideoCreateResponse`

## GET /api/experimental/generate/video/{id} (experimental)

Read a video job: running, completed with its videos' blobs, or error with a reason. Jobs survive a server restart, which resumes polling running ones. A job is not found 24 hours after it finished, or once none of its blobs remain.

Returns: `GenerateVideoGetResponse`

## Types

- `Blob.Audio`: `{ type: "audio"; id: string; sessionID?: string; mime: string; bytes: number; name?: string; metadata?: Record<string, unknown>; time: { created, updated }; durationMs?: number }`
- `Blob.File`: `{ type: "file"; id: string; sessionID?: string; mime: string; bytes: number; name?: string; metadata?: Record<string, unknown>; time: { created, updated } }`
- `Blob.Image`: `{ type: "image"; id: string; sessionID?: string; mime: string; bytes: number; name?: string; metadata?: Record<string, unknown>; time: { created, updated }; size?: Blob.Size }`
- `Blob.Info`: `Blob.Image | Blob.Video | Blob.Audio | Blob.File`
- `Blob.Size`: `{ width: number; height: number }` Display size in pixels, rotation applied, read from the bytes when stored
- `Blob.Video`: `{ type: "video"; id: string; sessionID?: string; mime: string; bytes: number; name?: string; metadata?: Record<string, unknown>; time: { created, updated }; size?: Blob.Size; durationMs?: number }`
- `Generate.File`: `{ data: string; mime: string; name?: string }`
- `Generate.ImageFile`: `{ data: string; mime: string; name?: string }`
- `Generate.VideoAspect`: `string | "auto"` Aspect ratio as width:height, or auto to follow the start image
- `Generate.VideoCompleted`: `{ id: string; status: "completed"; blobs: Blob.Info[] }`
- `Generate.VideoError`: `{ id: string; status: "error"; error: string; reason: "failed" | "cancelled" | "expired" | "unknown" }`
- `Generate.VideoJob`: `Generate.VideoRunning | Generate.VideoCompleted | Generate.VideoError`
- `Generate.VideoResolution`: `"480p" | "720p" | "1080p" | "4k" | string`
- `Generate.VideoRunning`: `{ id: string; status: "running" }`
- `GenerateVideoCreateResponse`: `{ data: Generate.VideoRunning }`
- `GenerateVideoGetResponse`: `{ data: Generate.VideoJob }`
- `Model.Ref`: `{ id: string; providerID: string; variant?: string }`
