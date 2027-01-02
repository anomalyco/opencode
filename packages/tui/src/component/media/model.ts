import { mediaHashFromUri, type LocationRef, type PromptAttachment, type SessionMessageInfo } from "@opencode/client"
import path from "node:path"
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

export const MEDIA_EXTENSIONS: Record<string, string> = {
  ".gif": "image/gif",
  ".jpeg": "image/jpeg",
  ".jpg": "image/jpeg",
  ".png": "image/png",
  ".webp": "image/webp",
  ".mp4": "video/mp4",
  ".mov": "video/quicktime",
  ".m4v": "video/x-m4v",
}

const PLAYABLE = Object.values(MEDIA_EXTENSIONS).filter((mime) => mime.startsWith("video/"))
// The extensions of PLAYABLE, as diff previews and prompt attachment labels also match them.
const PLAYABLE_EXTENSION = /\.(?:mp4|mov|m4v)/i

export function mediaMime(name: string, flavor = path): string | undefined {
  return MEDIA_EXTENSIONS[flavor.extname(name).toLowerCase()]
}

/** The kind from the mime type, or from the name's extension when the mime type is missing or generic. */
export function mediaKind(mime: string, name?: string): MediaItem["kind"] {
  const type = mime.toLowerCase()
  if (type.startsWith("image/")) return "image"
  if (type.startsWith("video/")) return "video"
  if (type && type !== "application/octet-stream") return "other"
  const sniffed = name && mediaMime(name)
  return sniffed ? mediaKind(sniffed) : "other"
}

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
 * finished image generation notices, and, given `mentioned`, the existing videos and local Markdown images a finished
 * reply's text names. `location` is the session's, for files on the server. On a remote server, a generated image saved
 * outside it, as in the server's temporary directory by default, is out of this terminal's reach and left out.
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
          const partIndex = texts.indexOf(part)
          const videos = mentionedVideos(part.text, location.directory, mentioned.home).flatMap(
            (video, index): MediaItem[] => {
              if (named.has(video.file)) return []
              named.add(video.file)
              if (!mentioned.exists(video.file, location)) return []
              const id = `${message.id}:text:${partIndex}:${index}`
              const name = pathFlavor(video.file).basename(video.file)
              return [{ id, kind: "video", mime: video.mime, uri: fileURL(video.file), name, location }]
            },
          )
          // Local Markdown images (`![alt](path)`) preview under the reply part that shows them, like mentioned videos.
          const images = mentionedImages(part.text, location.directory, mentioned.home).flatMap(
            (image, index): MediaItem[] => {
              if (named.has(image.file)) return []
              named.add(image.file)
              if (!mentioned.exists(image.file, location)) return []
              const id = `${message.id}:text:${partIndex}:image:${index}`
              const name = pathFlavor(image.file).basename(image.file)
              return [{ id, kind: "image", mime: image.mime, uri: fileURL(image.file), name, location }]
            },
          )
          return [...videos, ...images]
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
    if (metadata?.source !== "experimental_image_generate" || metadata.state !== "completed") return []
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

// A Markdown image's inline target, with an optional title, parens inside the target, or an angle-bracketed path.
const IMAGE =
  /(?<!\\)!\[[^[\]\r\n]*\]\(\s*(?:<([^<>\r\n]+)>|([^()\r\n]*(?:\([^()\r\n]*\)[^()\r\n]*)*?))(?:\s+(?:"[^"\r\n]*"|'[^'\r\n]*'|\([^()\r\n]*\)))?\s*\)/gu

// A span in backticks, quotes, or a link target may hold spaces; a link's label is skipped. A quote inside a word, as
// in "it's", opens no span. Groups 1-3 are quoted spans, 4 and 5 link targets.
const SPAN =
  /`([^`\n]+)`|(?<![\p{L}\p{N}_])"([^"\n]+)"(?![\p{L}\p{N}_])|(?<![\p{L}\p{N}_])'([^'\n]+)'(?![\p{L}\p{N}_])|\[[^[\]\n]*\]\((?:<([^<>\n]+)>|([^()\n]*(?:\([^()\n]*\)[^()\n]*)*))\)/u
// A word ends at whitespace or a delimiter, and parens wrap it unless they pair inside it, as in demo(1).mp4.
const WORD = /\(?((?:[^\s`"'()[\]<>]|\([^\s`"'()[\]<>]*\))+)\)?/gu
// No repeat runs past a delimiter it needs, so matching takes linear time. Group 6 is a word.
const MENTION = new RegExp(`${SPAN.source}|${WORD.source}`, "gu")

/**
 * The playable videos `text` names, deduplicated with the first mention first, as server paths in the path flavor of
 * `directory`: absolute paths, `file://` URLs, `~/` paths given `home`, and paths relative to `directory`.
 */
export function mentionedVideos(text: string, directory: string, home?: string) {
  const flavor = pathFlavor(directory)
  // Most replies name no video, and only the lines that do are tokenized.
  const files = text
    .split("\n")
    .filter((line) => PLAYABLE_EXTENSION.test(line))
    .flatMap(mentions)
    .flatMap((mention) => {
      const file = mentionPath(mention, flavor, home)
      return file ? [flavor.resolve(directory, file)] : []
    })
  // A UNC path, as in a session under `\\wsl.localhost`, has no file URL this terminal reads.
  return [...new Set(files)].flatMap((file) => {
    const mime = mediaMime(file, flavor)
    return mime && PLAYABLE.includes(mime) && !file.startsWith("\\\\") ? [{ file, mime }] : []
  })
}

/**
 * The local Markdown images (`![alt](path)`) `text` names, deduplicated with the first mention first, as server paths
 * in the path flavor of `directory`. Images inside fenced or inline code are examples, not previews, and are skipped.
 */
export function mentionedImages(text: string, directory: string, home?: string) {
  const flavor = pathFlavor(directory)
  const files = withoutMarkdownCode(text)
    .split("\n")
    .flatMap((line) => [...line.matchAll(IMAGE)])
    .flatMap((match) => {
      const raw =
        match[1] ??
        (match[2] ?? "")
          .trim()
          .replace(/\s+(?:"[^"\r\n]*"|'[^'\r\n]*'|\([^()\r\n]*\))$/, "")
          .trim()
      const target = /^file:/i.test(raw) ? raw : (decode(raw) ?? raw)
      const file = mentionPath(target, flavor, home)
      return file ? [flavor.resolve(directory, file)] : []
    })
  return [...new Set(files)].flatMap((file) => {
    const mime = mediaMime(file, flavor)
    return mime?.startsWith("image/") && !file.startsWith("\\\\") ? [{ file, mime }] : []
  })
}

// Prose with fenced code blocks and inline code spans blanked out, so images written as examples are not names.
function withoutMarkdownCode(text: string) {
  let fence: { char: string; length: number } | undefined
  return text
    .split("\n")
    .map((line) => {
      const marker = /^ {0,3}(`{3,}|~{3,})/.exec(line)
      if (fence) {
        if (
          marker &&
          marker[1]![0] === fence.char &&
          marker[1]!.length >= fence.length &&
          line.slice(marker[0].length).trim() === ""
        )
          fence = undefined
        return ""
      }
      if (marker) {
        fence = { char: marker[1]![0]!, length: marker[1]!.length }
        return ""
      }
      let visible = ""
      for (let index = 0; index < line.length; ) {
        if (line[index] !== "`") {
          visible += line[index++]
          continue
        }
        let length = 1
        while (line[index + length] === "`") length++
        let close = -1
        for (let at = index + length; at < line.length; ) {
          const next = line.indexOf("`", at)
          if (next === -1) break
          let closing = 1
          while (line[next + closing] === "`") closing++
          if (closing === length) {
            close = next
            break
          }
          at = next + closing
        }
        if (close === -1) {
          visible += line.slice(index, index + length)
          index += length
          continue
        }
        visible += " ".repeat(close + length - index)
        index = close + length
      }
      return visible
    })
    .join("\n")
}

/** The path module for a server's paths, which follow its own OS, judged from one of its absolute paths. */
export function pathFlavor(directory: string) {
  return /^(?:[a-z]:[\\/]|\\\\)/i.test(directory) ? path.win32 : path.posix
}

/** The `/`-separated path of a server file inside `directory`. On a POSIX server, a backslash is part of a name. */
export function locationPath(file: string, directory: string) {
  const flavor = pathFlavor(directory)
  const relative = flavor.relative(directory, file)
  if (!relative || relative === ".." || relative.startsWith(`..${flavor.sep}`) || flavor.isAbsolute(relative))
    return undefined
  return relative.replaceAll(flavor.sep, "/")
}

// The paths a line's link targets, words and spans may be. A span with spaces may also hold several, as in `ffmpeg -i
// in.mov out.mp4`, so its words count too, and only as words: nothing in a span is decoded or read as a link.
function mentions(line: string) {
  return [...line.matchAll(MENTION)].flatMap((match) => {
    // A link target is one URL: a title may follow it, and a path in it may be %-escaped. A file: URL is decoded once
    // it is parsed, and a URL of another scheme names no server file whether decoded or not.
    const target = (match[4] ?? match[5]?.replace(/\s"[^"\n]*"$/, ""))?.trim()
    if (target !== undefined) return [/^file:/i.test(target) ? target : (decode(target) ?? target)]
    const span = (match[1] ?? match[2] ?? match[3] ?? match[6]).trim()
    if (!/\s/.test(span)) return [word(span)]
    return [span, ...[...span.matchAll(WORD)].map((part) => word(part[1]))]
  })
}

// A word ends before a sentence's punctuation, may be wrapped in `*` emphasis, and names the value of a `key=value`
// flag such as `--output=out.mp4`. A lone `*` stays, so a glob is still one.
function word(text: string) {
  const bare = text.replace(/(?<![.,;:!?。、，．；：！？…])[.,;:!?。、，．；：！？…]+$/u, "")
  // Emphasis may open or close on another word. Closing `*`s go; opening ones too, unless a glob's `*/` or `*.` follows.
  return bare
    .replace(/(?<!\*)\*+$/, "")
    .replace(/^\*+(?=[^*/.\\])/, "")
    .replace(/^[\w-]+=/, "")
}

function mentionPath(mention: string, flavor: typeof path.posix, home?: string) {
  // A glob, or a URL's query, names no one file.
  const file = /[*?]/.test(mention) ? undefined : /^file:/i.test(mention) ? fileURLPath(mention) : mention
  // A UNC path or a protocol-relative URL names another host, which a check would contact.
  if (!file || /^[\\/]{2}/.test(file)) return undefined
  if (/^[a-z]:[\\/]/i.test(file)) return flavor === path.win32 ? file : undefined
  // Other schemes, such as http:, data:, and media:, name no server file.
  if (/^[a-z][a-z\d+.-]*:/i.test(file)) return undefined
  if (/^~[\\/]/.test(file)) return home && flavor.join(home, file.slice(2))
  return file
}

function fileURLPath(mention: string) {
  const url = URL.parse(mention)
  // A fragment, as in `README.md#.mp4`, is not part of the file's name.
  if (url?.protocol !== "file:" || url.hash || url.host) return undefined
  return decode(url.pathname)?.replace(/^\/(?=[a-z]:\/)/i, "")
}

// A malformed escape makes decodeURIComponent throw.
function decode(text: string) {
  try {
    return decodeURIComponent(text)
  } catch {
    return undefined
  }
}

// The `file://` URL of a POSIX or Windows server path. On a POSIX server, a backslash is part of a name.
function fileURL(file: string) {
  const url = new URL("file:///")
  url.pathname = file.replaceAll("%", "%25").replaceAll("\\", pathFlavor(file) === path.win32 ? "/" : "%5C")
  return url.href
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

function item(id: string, mime: string, uri: string, name?: string, source?: string): MediaItem[] {
  const kind = mediaKind(mime, name)
  return kind === "other" ? [] : [{ id, kind, mime, uri, name, source }]
}
