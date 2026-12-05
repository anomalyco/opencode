# blob

## GET /api/experimental/blob (experimental)

List stored blobs newest first, one session's or every blob, or those whose mime type starts with a prefix. Use cursor.next or cursor.previous to move through the pages.

Parameters:
- `sessionID?: string` Only blobs made in this session.
- `mime?: string` Only blobs whose mime type starts with this, matched case-sensitively: video/ for every video, image/png for PNGs.
- `limit?: string` Maximum number of blobs to return. Defaults to 50.
- `cursor?: string` Opaque cursor from a previous page's cursor.next or cursor.previous. It carries that page's filter, so sessionID and mime are ignored.

Returns: `Blob.ListResponse`

## POST /api/experimental/blob (experimental)

Store the raw request body as a new blob. Its type is read from its first bytes, falling back to the request's content-type; an image's or video's size and a video's length are read from its headers.

Parameters:
- `name?: string` A display name, such as the file name.
- `sessionID?: string` The session the blob belongs with. A label only: deleting the session keeps the blob.

Returns: `{ data: Blob.Info }`

## GET /api/experimental/blob/{blobID} (experimental)

Read a stored blob's info. Its bytes are at /content.

Parameters:
- `blobID: string` A stored blob, such as a generated video or an uploaded image

Returns: `{ data: Blob.Info }`

## PATCH /api/experimental/blob/{blobID} (experimental)

Change a blob's name or metadata. Its bytes, and what was read from them, never change.

Parameters:
- `blobID: string` A stored blob, such as a generated video or an uploaded image

Body:
- `name?: string`
- `metadata?: Record<string, unknown>` Replaces the blob's metadata. At most 100 KB as JSON.

Returns: `{ data: Blob.Info }`

## DELETE /api/experimental/blob/{blobID} (experimental)

Delete a blob and its bytes. A blob a message or pending prompt still shows answers 409; it goes when the session no longer shows it.

Parameters:
- `blobID: string` A stored blob, such as a generated video or an uploaded image

Returns: nothing

## GET /api/experimental/blob/{blobID}/content (experimental)

Stream a stored blob's bytes, such as a generated video, with single byte Range, ETag and 304 Not Modified support.

Parameters:
- `blobID: string` A stored blob, such as a generated video or an uploaded image

Returns: application/octet-stream

## Types

- `Blob.Audio`: `{ type: "audio"; id: string; sessionID?: string; mime: string; bytes: number; name?: string; metadata?: Record<string, unknown>; time: { created, updated }; durationMs?: number }`
- `Blob.File`: `{ type: "file"; id: string; sessionID?: string; mime: string; bytes: number; name?: string; metadata?: Record<string, unknown>; time: { created, updated } }`
- `Blob.Image`: `{ type: "image"; id: string; sessionID?: string; mime: string; bytes: number; name?: string; metadata?: Record<string, unknown>; time: { created, updated }; size?: Blob.Size }`
- `Blob.Info`: `Blob.Image | Blob.Video | Blob.Audio | Blob.File`
- `Blob.ListResponse`: `{ data: Blob.Info[]; cursor: { previous, next } }`
- `Blob.Size`: `{ width: number; height: number }` Display size in pixels, rotation applied, read from the bytes when stored
- `Blob.Video`: `{ type: "video"; id: string; sessionID?: string; mime: string; bytes: number; name?: string; metadata?: Record<string, unknown>; time: { created, updated }; size?: Blob.Size; durationMs?: number }`
