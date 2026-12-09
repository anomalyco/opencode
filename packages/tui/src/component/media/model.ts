import { mediaHashFromUri, type LocationRef, type PromptAttachment, type SessionMessageInfo } from "@opencode/client"
import {
  fileURL,
  locationPath,
  mediaKind,
  mediaMime,
  mentionedVideos,
  pathFlavor,
  PLAYABLE,
} from "@opencode/util/media"
import { deduplicateVisibleImages } from "../../prompt/attachment"
import { toolDisplayContent } from "../../util/tool-display"

export type MediaItem = Readonly<{
  /** Stable for the same message and position, so a clicked item can be found again in a recollected gallery. */
  id: string
  kind: "image" | "video" | "other"
  mime: string
  /** A `data:` URI, a `media:<hash>` ref, or a `file://` URL of a file on the server's machine. */
  uri: string
  name?: string
  /** An absolute path on this terminal's machine, such as a composer draft's file. Preferred when it exists. */
  path?: string
  /** The `file://` URL of the file on the server's machine that a sent attachment's `uri` holds a copy of. */
  source?: string
  /** The Location a `file://` uri lies in, so a remote server can still read it. */
  location?: LocationRef
}>

export { MEDIA_EXTENSIONS, locationPath, mediaKind, mediaMime, mentionedVideos, pathFlavor } from "@opencode/util/media"

/** Whether `<video>` can open the container: MP4, MOV, or M4V. The codec inside is only known once it opens. */
export function isPlayableVideo(item: Pick<MediaItem, "kind" | "mime" | "name" | "path">) {
  return (
    item.kind === "video" &&
    [item.mime.toLowerCase(), mediaMime(item.path ?? item.name ?? "")].some((mime) => mime && PLAYABLE.includes(mime))
  )
}

export type MentionedFiles = Readonly<{
  /** This machine's home directory, for `~/` paths, when the server runs here. */
  home?: string
  /** Whether a server file exists. Read while collecting, so it may be a reactive read that starts a check. */
  exists: (file: string, location: LocationRef) => boolean
}>

/**
 * Every image and video in a session, in transcript order: user attachments, tool file content, the images of
 * finished image generation notices, and, given `mentioned`, the existing videos a finished reply's text names.
 * `location` is the session's, for files on the server. On a remote server, a generated image saved outside it, as in
 * the server's temporary directory by default, is out of this terminal's reach and left out.
 */
export function collectSessionMedia(
  messages: readonly SessionMessageInfo[],
  location?: LocationRef,
  mentioned?: MentionedFiles,
  localServer = true,
): MediaItem[] {
  return messages.flatMap((message): MediaItem[] => {
    // Opted-in reads leave stored files as `media:` refs, a PromptAttachment variant the generated type omits.
    if (message.type === "user") {
      const files: readonly PromptAttachment[] = message.files ?? []
      return deduplicateVisibleImages(files).flatMap((file) =>
        item(
          `${message.id}:file:${files.indexOf(file)}`,
          file.mime,
          "uri" in file ? file.uri : `data:${file.mime};base64,${file.data}`,
          file.name,
          file.source?.type === "uri" && /^file:/i.test(file.source.uri) ? file.source.uri : undefined,
        ),
      )
    }
    if (message.type === "assistant") {
      const texts = message.content.filter((part) => part.type === "text")
      // A file the reply names again keeps its first tile.
      const named = new Set<string>()
      return message.content.flatMap((part): MediaItem[] => {
        if (part.type === "text") {
          // Text is read once the reply is finished, not while it streams.
          if (!location || !mentioned || message.time.completed === undefined) return []
          return mentionedVideos(part.text, location.directory, mentioned.home).flatMap((video, index): MediaItem[] => {
            if (named.has(video.file)) return []
            named.add(video.file)
            if (!mentioned.exists(video.file, location)) return []
            const id = `${message.id}:text:${texts.indexOf(part)}:${index}`
            const name = pathFlavor(video.file).basename(video.file)
            return [{ id, kind: "video", mime: video.mime, uri: fileURL(video.file), name, location }]
          })
        }
        if (part.type !== "tool") return []
        return toolDisplayContent(part.state).flatMap((content, index) =>
          // An emptied `data:` URI is a payload the store dropped while the transcript hid tool files.
          content.type === "file" &&
          ((content.uri.startsWith("data:") && !content.uri.endsWith(",")) || mediaHashFromUri(content.uri))
            ? item(`${message.id}:tool:${part.id}:${index}`, content.mime, content.uri, content.name ?? undefined)
            : [],
        )
      })
    }
    if (message.type !== "synthetic") return []
    const metadata = message.metadata
    // The tool was named `experimental_image_generate` before `generate_image`.
    if (metadata?.source !== "generate_image" && metadata?.source !== "experimental_image_generate") return []
    if (metadata.state !== "completed") return []
    // The metadata's path lacks the extension; the notice names the saved file, a POSIX or Windows server path.
    const file = /Saved image: (.+) \([^()\r\n]+\)\./.exec(message.text)?.[1]
    if (!file || !/^(?:\/|[a-z]:[\\/])/i.test(file)) return []
    if (!localServer && (!location || locationPath(file, location.directory) === undefined)) return []
    return [
      {
        id: `${message.id}:generated`,
        kind: "image",
        mime: mediaMime(file) ?? "image/png",
        uri: fileURL(file),
        name: pathFlavor(file).basename(file),
        location,
      },
    ]
  })
}

/**
 * The viewer's items: each file once, at its first appearance, as when a reply names the video the user attached.
 * `index` is where `item`'s file sits, or the last item without one.
 */
export function viewerMedia(items: readonly MediaItem[], item?: MediaItem) {
  const seen = new Map<string, number>()
  const unique = items.filter((entry) => {
    const key = mediaSource(entry)
    if (seen.has(key)) return false
    seen.set(key, seen.size)
    return true
  })
  return { items: unique, index: item ? (seen.get(mediaSource(item)) ?? 0) : unique.length - 1 }
}

const KIND_NAMES = { image: "Image", video: "Video", other: "File" }

/**
 * The name to show for `item`: its file name without the path a pasted file carries as its name, or its kind. A
 * backslash separates names only in a Windows path; elsewhere it is part of one.
 */
export function mediaName(item: Pick<MediaItem, "name" | "kind">) {
  return (item.name && pathFlavor(item.name).basename(item.name)) || KIND_NAMES[item.kind]
}

/**
 * The file `item` shows: its path on this machine, or a `file:` URL's path on the session's server, in that server's
 * flavor: a Windows server's drive or UNC path keeps its backslashes and host.
 */
export function mediaPath(item: Pick<MediaItem, "path" | "uri" | "source">) {
  if (item.path) return item.path
  const url = URL.parse(/^file:/i.test(item.uri) ? item.uri : (item.source ?? ""))
  if (url?.protocol !== "file:") return undefined
  const pathname = decode(url.pathname) ?? url.pathname
  if (url.host) return `\\\\${url.host}${pathname.replaceAll("/", "\\")}`
  if (/^\/[a-z]:\//i.test(pathname)) return pathname.slice(1).replaceAll("/", "\\")
  return pathname
}

/** `mediaPath` spelled one way for every spelling of the file: a Windows drive whatever its letter's case. */
export function mediaFileKey(item: Pick<MediaItem, "path" | "uri" | "source">) {
  return mediaPath(item)?.replace(/^[a-z]:/, (drive) => drive.toUpperCase())
}

// A file: URL, or the source a copy was read from, names a path on the session's server whatever Location or encoding it
// came with; other URIs, such as media: refs and data: URIs, name their content.
function mediaSource(item: MediaItem) {
  return mediaFileKey({ uri: item.uri, source: item.source }) ?? item.uri
}

// A malformed escape makes decodeURIComponent throw.
function decode(text: string) {
  try {
    return decodeURIComponent(text)
  } catch {
    return undefined
  }
}

function item(id: string, mime: string, uri: string, name?: string, source?: string): MediaItem[] {
  const kind = mediaKind(mime, name)
  return kind === "other" ? [] : [{ id, kind, mime, uri, name, source }]
}
