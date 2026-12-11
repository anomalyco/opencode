import path from "node:path"
import { parseMachinePath } from "./path.js"

/**
 * The images, videos, audio files and documents that sessions show, and the files a reply names. Shared by the server's
 * session asset index and its clients, so they agree on what counts as an asset and which file a mention means. Text
 * files, as Markdown, plain text and code, are not assets.
 */
export type AssetType = "image" | "video" | "audio" | "document"

export const ASSET_EXTENSIONS: Record<string, string> = {
  ".avif": "image/avif",
  ".bmp": "image/bmp",
  ".gif": "image/gif",
  ".heic": "image/heic",
  ".heif": "image/heif",
  ".ico": "image/x-icon",
  ".jpeg": "image/jpeg",
  ".jpg": "image/jpeg",
  ".png": "image/png",
  ".svg": "image/svg+xml",
  ".tif": "image/tiff",
  ".tiff": "image/tiff",
  ".webp": "image/webp",
  ".avi": "video/x-msvideo",
  ".m4v": "video/mp4",
  ".mkv": "video/x-matroska",
  ".mov": "video/quicktime",
  ".mp4": "video/mp4",
  ".ogv": "video/ogg",
  ".webm": "video/webm",
  ".aac": "audio/aac",
  ".aif": "audio/aiff",
  ".aiff": "audio/aiff",
  ".caf": "audio/x-caf",
  ".flac": "audio/flac",
  ".m4a": "audio/mp4",
  ".mp3": "audio/mpeg",
  ".oga": "audio/ogg",
  ".ogg": "audio/ogg",
  ".opus": "audio/ogg",
  ".wav": "audio/wav",
  ".weba": "audio/webm",
  ".doc": "application/msword",
  ".docx": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  ".epub": "application/epub+zip",
  ".key": "application/vnd.apple.keynote",
  ".numbers": "application/vnd.apple.numbers",
  ".odp": "application/vnd.oasis.opendocument.presentation",
  ".ods": "application/vnd.oasis.opendocument.spreadsheet",
  ".odt": "application/vnd.oasis.opendocument.text",
  ".pages": "application/vnd.apple.pages",
  ".pdf": "application/pdf",
  ".ppt": "application/vnd.ms-powerpoint",
  ".pptx": "application/vnd.openxmlformats-officedocument.presentationml.presentation",
  ".rtf": "application/rtf",
  ".xls": "application/vnd.ms-excel",
  ".xlsx": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
  ".zip": "application/zip",
}

// The document types, and the other names some senders give them.
const DOCUMENT_MIMES: ReadonlySet<string> = new Set([
  ...Object.values(ASSET_EXTENSIONS).filter((mime) => mime.startsWith("application/")),
  "application/x-iwork-pages-sffpages",
  "application/x-iwork-numbers-sffnumbers",
  "application/x-iwork-keynote-sffkey",
  "application/x-iwork-keynote-sffkeynote",
  "application/x-zip-compressed",
  "text/rtf",
])

// A line is only tokenized when it holds one of these, so most reply lines cost one test.
const ASSET_EXTENSION = new RegExp(
  `\\.(?:${Object.keys(ASSET_EXTENSIONS)
    .map((extension) => extension.slice(1))
    .join("|")})(?![\\p{L}\\p{N}_])`,
  "iu",
)

export function assetMime(name: string, flavor = path): string | undefined {
  return ASSET_EXTENSIONS[flavor.extname(name).toLowerCase()]
}

/** The type from the mime type, or from the name's extension when the mime type is missing or generic. */
export function assetType(mime: string, name?: string): AssetType | undefined {
  // Parameters, as in `audio/ogg; codecs=opus`, don't change the type.
  const type = mime.split(";")[0]!.trim().toLowerCase()
  if (type.startsWith("image/")) return "image"
  if (type.startsWith("video/")) return "video"
  if (type.startsWith("audio/")) return "audio"
  if (DOCUMENT_MIMES.has(type)) return "document"
  if (type && type !== "application/octet-stream") return undefined
  const sniffed = name && assetMime(name)
  return sniffed ? assetType(sniffed) : undefined
}

/** One media file a reply names, with the server paths it may mean, most likely first. */
export interface Mention {
  /** The path as the reply wrote it. */
  readonly text: string
  readonly mime: string
  readonly candidates: ReadonlyArray<string>
}

/**
 * The media files each of `texts`, the text parts of one reply in order, names: one list per text, each file once in
 * it, first mention first. Each comes with the server paths, in the path flavor of `directory`, it may mean: as written
 * (absolute, `file://`, `~/` given `home`, or relative to `directory`), then the forms agents get wrong. A bare name
 * after an absolute folder that ends in a slash is looked for in that folder first, in the same text or a later one; an
 * absolute path may be rooted at the project (`/out/a.png`); and either may repeat the project's folder
 * (`project/out/a.png`, `/workspace/project/out/a.png`).
 */
export function mentionedAssets(texts: ReadonlyArray<string>, directory: string, home?: string): Mention[][] {
  return mentionedReplyAssets(texts, directory, home).map((mentions) =>
    mentions.flatMap((mention) =>
      mention.kind === "local"
        ? [{ text: mention.text, mime: mention.mime, candidates: mention.candidates }]
        : [],
    ),
  )
}

// The project-rooted and project-folder forms of a path, as the desktop's media lookup tries them. An absolute path
// already inside the project has none.
function stitched(file: string, directory: string, flavor: typeof path.posix) {
  const relative = flavor.relative(directory, file)
  if (flavor.isAbsolute(file) && !relative.startsWith("..") && !flavor.isAbsolute(relative)) return []
  const parts = file
    .replace(/^[a-z]:/i, "")
    .split(/[\\/]/)
    .filter((part) => part && part !== ".")
  const project = parts.slice(0, -1).lastIndexOf(flavor.basename(directory))
  return [
    ...(flavor.isAbsolute(file) ? [flavor.join(directory, ...parts)] : []),
    ...(project === -1 ? [] : [flavor.join(directory, ...parts.slice(project + 1))]),
  ]
}

/** One media file a reply names in another environment, as `linux:/work/a.png` or `win:C:\out\a.png`. */
export interface PrefixedMention {
  /** The mention as the reply wrote it. */
  readonly text: string
  readonly mime: string
  /** The environment the file lives in, as `linux`, `macbook-m5` or `win`. */
  readonly environment: string
  /** The path in that environment, rooted. */
  readonly path: string
}

/** A media file a reply names: one on the server (`local`) or in another environment (`prefixed`). */
export type ReplyMention = (Mention & { readonly kind: "local" }) | (PrefixedMention & { readonly kind: "prefixed" })

/**
 * The media files each of `texts` names, local and in other environments together, one list per text, each file
 * once in it, in the exact order the reply mentions them.
 */
export function mentionedReplyAssets(texts: ReadonlyArray<string>, directory: string, home?: string): ReplyMention[][] {
  const flavor = pathFlavor(directory)
  // The last absolute folder named, as in "saved to `~/renders/`: `a.png`, `b.png`".
  let folder: string | undefined
  return texts.map((text) => {
    const found = new Map<string, ReplyMention>()
    // Code blocks hold commands and output, not files the reply shows.
    for (const line of text.replace(FENCED_CODE, "").split("\n")) {
      for (const mention of mentions(line)) {
        const prefixed = prefixedMention(mention)
        if (prefixed) {
          const key = `prefixed:${prefixed.environment}:${prefixed.path}`
          if (found.has(key)) continue
          found.set(key, {
            kind: "prefixed",
            text: prefixed.text,
            mime: prefixed.mime,
            environment: prefixed.environment,
            path: prefixed.path,
          })
          continue
        }
        const file = mentionPath(mention, flavor, home)
        if (!file) continue
        const mime = assetMime(file, flavor)
        if (!mime) {
          if (flavor.isAbsolute(file) && /[\\/]$/.test(mention)) folder = file
          continue
        }
        const key = `local:${file}`
        if (found.has(key) || networkPath(file)) continue
        const candidates = [
          ...(folder && !flavor.isAbsolute(file) ? [flavor.join(folder, file)] : []),
          flavor.resolve(directory, file),
          ...stitched(file, directory, flavor),
        ]
        found.set(key, { kind: "local", text: mention, mime, candidates: [...new Set(candidates)] })
      }
    }
    return [...found.values()]
  })
}

/**
 * The media files each of `texts` names in another environment, one list per text, each file once in it, first
 * mention first. A mention is `environment:path`, as in `linux:/work/a.png`, `macbook-m5:~/renders/clip.mp4` or
 * `win:C:\Users\me\deck.pptx`. A URL's scheme, a network path, a relative path and a drive-relative one name no file.
 */
export function mentionedPrefixedAssets(texts: ReadonlyArray<string>): PrefixedMention[][] {
  return texts.map((text) => {
    const found = new Map<string, PrefixedMention>()
    // Code blocks hold commands and output, not files the reply shows.
    for (const line of text.replace(FENCED_CODE, "").split("\n")) {
      if (!ASSET_EXTENSION.test(line)) continue
      for (const mention of mentions(line)) {
        const prefixed = prefixedMention(mention)
        if (!prefixed) continue
        const key = `${prefixed.environment}:${prefixed.path}`
        if (found.has(key)) continue
        found.set(key, prefixed)
      }
    }
    return [...found.values()]
  })
}

// `environment:path`, when the environment is a machine's or workspace's name, or `local`, and the path is rooted.
function prefixedPath(mention: string) {
  // A glob, or a URL's query, names no one file; `@shot.png` is a mention of an attachment and `-o.mp4` a flag.
  if (/[*?]/.test(mention) || /^[@-]/.test(mention)) return undefined
  // A `file:` URL names a file on the server, not a machine called `file`.
  if (/^file:/i.test(mention)) return undefined
  if (mention.startsWith("local:")) {
    const rest = mention.slice("local:".length)
    if (!/^(?:\/|~(?:$|[\\/]))/.test(rest) || networkPath(rest)) return undefined
    return { environment: "local", path: rest }
  }
  const parsed = parseMachinePath(mention)
  if (!parsed) return undefined
  return { environment: parsed.machine, path: parsed.path }
}

function prefixedMention(mention: string): PrefixedMention | undefined {
  const prefixed = prefixedPath(mention)
  if (!prefixed) return undefined
  const mime = assetMime(prefixed.path, pathFlavor(prefixed.path))
  if (!mime) return undefined
  return { text: mention, mime, environment: prefixed.environment, path: prefixed.path }
}

const FENCED_CODE = /^(`{3,}|~{3,})[^\n]*\n[\s\S]*?(?:^\1[^\n]*$|(?![\s\S]))/gm

/** The path module for a server's paths, which follow its own OS, judged from one of its absolute paths. */
export function pathFlavor(directory: string) {
  return /^(?:[a-z]:[\\/]|\\\\)/i.test(directory) ? path.win32 : path.posix
}

// A span in backticks, quotes, or a link target may hold spaces; a link's label is skipped. A quote inside a word, as
// in "it's", opens no span. Groups 1-3 are quoted spans, 4 and 5 link targets.
const SPAN =
  /`([^`\n]+)`|(?<![\p{L}\p{N}_])"([^"\n]+)"(?![\p{L}\p{N}_])|(?<![\p{L}\p{N}_])'([^'\n]+)'(?![\p{L}\p{N}_])|\[[^[\]\n]*\]\((?:<([^<>\n]+)>|([^()\n]*(?:\([^()\n]*\)[^()\n]*)*))\)/u
// A word ends at whitespace or a delimiter, and parens wrap it unless they pair inside it, as in demo(1).mp4.
const WORD = /\(?((?:[^\s`"'()[\]<>]|\([^\s`"'()[\]<>]*\))+)\)?/gu
// No repeat runs past a delimiter it needs, so matching takes linear time. Group 6 is a word.
const MENTION = new RegExp(`${SPAN.source}|${WORD.source}`, "gu")

// The paths a line's link targets, words and spans may be. A span with spaces may also hold several, as in `ffmpeg -i
// in.mov out.mp4`, so its words count too, and only as words: nothing in a span is decoded or read as a link. A line
// with no media extension is only read for a folder.
function mentions(line: string) {
  if (!ASSET_EXTENSION.test(line) && !/[\\/]`/.test(line)) return []
  return [...line.matchAll(MENTION)].flatMap((match) => {
    // A link target is one URL: a title may follow it, and a path in it may be %-escaped. A file: URL is decoded once
    // it is parsed, and a URL of another scheme names no server file whether decoded or not.
    const target = (match[4] ?? match[5]?.replace(/\s"[^"\n]*"$/, ""))?.trim()
    if (target !== undefined) return [/^file:/i.test(target) ? target : (decode(target) ?? target)]
    const span = (match[1] ?? match[2] ?? match[3] ?? match[6]).trim()
    if (!/\s/.test(span)) return [match[1] !== undefined ? span : word(span)]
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
  // A glob, or a URL's query, names no one file; `@shot.png` is a mention of an attachment and `-o.mp4` a flag.
  const file =
    /[*?]/.test(mention) || /^[@-]/.test(mention) ? undefined : /^file:/i.test(mention) ? fileURLPath(mention) : mention
  if (!file || networkPath(file)) return undefined
  if (/^[a-z]:[\\/]/i.test(file)) return flavor === path.win32 ? file : undefined
  // Other schemes, such as http:, data:, and media:, name no server file. `gpu:/x.png` names a paired machine's.
  if (/^[a-z][a-z\d+.-]*:/i.test(file)) return undefined
  if (/^~[\\/]/.test(file)) return home && flavor.join(home, file.slice(2))
  return file
}

/** Whether a path is a UNC or device path or a protocol-relative URL: one that names another host, which a check would contact. */
export function networkPath(file: string) {
  return /^[\\/]{2}/.test(file)
}

/** The server path a `file://` URL names, or nothing for one with a host, a fragment or a malformed escape. */
export function fileURLPath(mention: string) {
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
