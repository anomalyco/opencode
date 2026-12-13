import { abort } from "@opencode/util/abort"
import { getFilename, isLineRangeHash, isMachinePath, parsePathLineSuffix } from "@opencode/util/path"
import type { ReadMarkdownImage } from "../context/markdown"
import { fileExtension, mediaKindFromPath } from "../pierre/media"
import { layoutMediaBento, mediaBentoFits } from "./media-bento"
import { inlineCodeKind } from "./markdown-inline-code-kind"
import {
  INITIAL_MARKDOWN_IMAGES_STATE,
  selectMarkdownImageUrl,
  transitionMarkdownImages,
  type MarkdownImagesEffect,
  type MarkdownImagesEvent,
} from "./markdown-image-machine"

const videoExtensions = new Set(["mp4", "m4v", "mov", "webm", "ogv"])

/** The element that shows a media file named in inline code, chosen by its extension. */
export function inlineMediaTag(path: string) {
  const kind = mediaKindFromPath(path)

  if (kind === "audio") return "audio"

  if (kind) return "img"

  if (videoExtensions.has(fileExtension(path))) return "video"
}

/**
 * The path a piece of inline code names when it reads as a media file, with forward slashes. `@shot.png` is a mention
 * and `-o.mp4` a flag, not paths.
 */
export function mediaMentionPath(code: string, kind = inlineCodeKind(code.trim())) {
  const text = code.trim()

  if (kind !== "path" || /^[@-]/.test(text) || !inlineMediaTag(text)) return

  return text.replace(/\\/g, "/")
}

/**
 * The folder a piece of inline code names: an absolute or home path that ends in a slash. Agents often give the folder
 * once and then only the names of the files in it.
 */
export function mediaFolderPath(code: string) {
  const text = code.trim().replace(/\\/g, "/")

  if (/\s/.test(text) || text.startsWith("//") || !absolutePath.test(text) || !text.endsWith("/")) return

  return text
}

const absolutePath = /^(\/|~\/|[A-Za-z]:\/)/

/**
 * Where each relative media file is looked for first: in the folder named last before it, given the inline code in
 * order with the media path each names.
 */
export function mediaFolders(codes: readonly { readonly text: string; readonly media?: string }[]) {
  const folders = new Map<string, string>()

  codes.reduce<string | undefined>((folder, code) => {
    if (!code.media) return mediaFolderPath(code.text) ?? folder

    if (folder && !absolutePath.test(code.media) && !folders.has(code.media))
      folders.set(code.media, folder + code.media)

    return folder
  }, undefined)

  return folders
}

const fencedCode = /^(`{3,}|~{3,})[^\n]*\n[\s\S]*?(?:^\1[^\n]*$|(?![\s\S]))/gm

// The inline code of a Markdown source, in order. Fenced code is not read.
const inlineCode = (markdown: string) =>
  Array.from(markdown.replace(fencedCode, "").matchAll(/`([^`\n]+)`/g), (span) => span[1] ?? "")

/** {@link mediaFolders} for a Markdown source. */
export function mediaMentionFolders(markdown: string) {
  return mediaFolders(inlineCode(markdown).map((text) => ({ text, media: mediaMentionPath(text) })))
}

/** The media files a Markdown source names in inline code, each once, in order. Fenced code is not read. */
export function mediaMentions(markdown: string) {
  return [...new Set(inlineCode(markdown).flatMap((text) => mediaMentionPath(text) ?? []))]
}

/**
 * Whether two paths name one file. Agents give a file absolute in one place and relative in another, so a path that
 * ends another at a folder boundary is the same file. A bare name only matches itself or a path ending in it.
 */
export function sameMediaFile(a: string, b: string) {
  const left = a.replace(/\\/g, "/").replace(/^\.\//, "")
  const right = b.replace(/\\/g, "/").replace(/^\.\//, "")

  return left === right || left.endsWith(`/${right}`) || right.endsWith(`/${left}`)
}

/** How the media a container names shows. `none` shows nothing for mentions. */
export type MarkdownMediaOptions = {
  /** Under the line that names each file, or all at the end of the container. */
  readonly placement: "line" | "end" | "none"
  /** The most files a gallery shows; the rest wait behind a "+N" on the last tile. */
  readonly limit: number
  /** The gap between tiles, in pixels. */
  readonly gap: number
  /** The tallest a lone file stands, in pixels. */
  readonly loneHeight: number
  /** Files shown elsewhere, which mentions leave out. */
  readonly skip?: readonly string[]
  /** What the container belongs to, such as a message part, so its folded galleries stay folded there and only there. */
  readonly scope?: string
  /** The language the labels are in; a new one relabels what shows. */
  readonly locale?: string
  readonly labels: {
    /** The button that folds a gallery, by the files it holds. */
    readonly toggle: (files: string) => string
    /** The "+N" button that shows a gallery's other files. */
    readonly more: (count: number) => string
  }
}

const NO_MEDIA: MarkdownMediaOptions = Object.freeze({
  placement: "none",
  limit: Infinity,
  gap: 4,
  loneHeight: 360,
  labels: { toggle: (files) => files, more: (count) => `+${count}` },
})

export function localImagePath(source: string) {
  // Marked percent-encodes image sources, so `C:\tmp\chart.png` arrives as `C:%5Ctmp%5Cchart.png`.
  const value = source.trim().replace(/\\|%5c/gi, "/")

  if (!value || /[\u0000-\u001f\u007f]/.test(value) || value.startsWith("//")) return

  if (/^file:/i.test(value)) {
    if (!URL.canParse(value)) return
    const url = new URL(value)

    if (url.hostname && url.hostname !== "localhost") return

    return decodePath(url.pathname.replace(/^\/([a-z]:\/)/i, "$1"))
  }

  // `gpu:/work/chart.png` names a file on a paired machine, not a URL scheme.
  if (isMachinePath(value)) return decodePath(value)

  if (/^[a-z][a-z\d+.-]*:/i.test(value) && !/^[a-z]:\//i.test(value)) return

  return decodePath(value)
}

/**
 * A link is local when it names a file on disk instead of a web resource. Fragment-only and
 * query-only hrefs stay in-page; mailto and other schemes stay external. Line-range fragments
 * such as `#L42` and `#L42-L58` stay attached so the file viewer can select the target lines.
 */
export function localLinkPath(href: string) {
  const value = href.trim()

  if (!value || value.startsWith("#") || value.startsWith("?")) return

  const hashIndex = value.indexOf("#")
  const hash = hashIndex === -1 ? "" : value.slice(hashIndex)
  const target = (value.split(/[?#]/, 1)[0] ?? "").replace(/\\|%5c/gi, "/")
  // `app.tsx:42` is a file and line, not a URL scheme. The `.` or `/` keeps `tel:5551234` external.
  const cited = parsePathLineSuffix(target)
  const line = cited.path !== target && /[./]/.test(cited.path) ? cited : undefined
  const base = localImagePath(line?.path ?? target)

  if (!base) return

  if (line?.selection) {
    const range = line.selection.end === line.selection.start ? "" : `-L${line.selection.end}`

    return `${base}#L${line.selection.start}${range}`
  }

  return `${base}${isLineRangeHash(hash) ? hash : ""}`
}

function decodePath(value: string) {
  try {
    const path = decodeURIComponent(value)

    if (/[\u0000-\u001f\u007f]/.test(path) || path.startsWith("//") || path.startsWith("\\\\")) return

    return path
  } catch {
    return
  }
}

function createEmbed(path: string, url: string, tag = inlineMediaTag(path) ?? "img") {
  const embed = document.createElement(tag)
  embed.dataset.markdownEmbed = path
  embed.setAttribute("src", url)

  if (tag === "img") {
    embed.setAttribute("alt", getFilename(path))

    return embed
  }

  embed.setAttribute("preload", "metadata")
  embed.setAttribute("aria-label", getFilename(path))

  if (tag === "audio") {
    embed.setAttribute("controls", "")

    return embed
  }

  // A video plays where it stands; an image opens the image preview, as any other image of a reply does.
  embed.setAttribute("playsinline", "")
  embed.setAttribute("controls", "")

  return embed
}

type Gallery = {
  readonly element: HTMLElement
  readonly bento: HTMLElement
  readonly resize?: ResizeObserver
  /** The button after the line's last mention that folds this gallery. */
  toggle?: HTMLButtonElement
  /** Its scope and every file its line names, read or not, so a fold outlives the reads and remounts. */
  key: string
}

// The line a mention sits on: its paragraph, list item or heading, or the table around its cell.
function lineOf(code: HTMLElement) {
  const table = code.closest("td, th")?.closest("table")

  if (table) return table.closest('[data-component="markdown-table"]') ?? table

  return code.closest("p, li, h1, h2, h3, h4, h5, h6, dt, dd") ?? code.closest("[data-markdown-block]")
}

// Under the line: after a paragraph or heading, inside a list item above any nested list, and last in a block or host.
function placeUnder(line: Element, element: HTMLElement) {
  if (!line.matches("li, [data-markdown-block], [data-media-host]")) {
    if (line.nextElementSibling !== element) line.after(element)

    return
  }

  const nested = line.matches("li")
    ? Array.from(line.children).find((child) => child !== element && child.matches("ul, ol"))
    : undefined

  if (element.parentElement !== line || element.nextElementSibling !== (nested ?? null))
    line.insertBefore(element, nested ?? null)
}

// The galleries the reader folded away, and those opened past their limit, by key. Both last while the app is open.
const folded = new Set<string>()

const expanded = new Set<string>()

let galleryCount = 0

/** A video or audio file may take this long to read, longer than an image. */
const MEDIA_READ_TIMEOUT_MS = 120_000

// Width over height of each file a reader has shown, so a gallery mounted again stands at its size before its files
// load. A reader reads one directory, so its paths name one file each.
const knownAspects = new WeakMap<ReadMarkdownImage, Map<string, number>>()

// The block a gallery at the end of a container goes in: the last one that is complete, so a gallery that streaming
// text follows is neither rebuilt nor moved down for each block that arrives.
function endBlock(container: HTMLElement) {
  const blocks = Array.from(container.children).filter((child) => child.hasAttribute("data-markdown-block"))

  return (
    blocks.findLast(
      (block) =>
        block.getAttribute("data-markdown-mode") !== "live" && block.getAttribute("data-markdown-complete") !== "false",
    ) ?? blocks.at(-1)
  )
}

/**
 * Reads the local images of a container and the media it names in inline code (`code[data-local-media]`). Once
 * `configure` gives a placement, the files that were read show in galleries: images and video in a bento, audio as
 * players under it. A path that names nothing changes nothing. `show` puts given files in a host element instead.
 * `embedded` runs after elements were added, so the host can give the images their preview.
 */
export function createMarkdownImages(read: ReadMarkdownImage, embedded?: (container: HTMLElement) => void) {
  let state = INITIAL_MARKDOWN_IMAGES_STATE
  let root: HTMLElement | undefined
  // The files `show` was given for the root, in place of the mentions in it, and where to look for them first.
  let given: readonly string[] | undefined
  let givenFolders: ReadonlyMap<string, string> | undefined
  let options = NO_MEDIA
  // The gallery under each line that names media.
  const galleries = new Map<Element, Gallery>()
  const pending = new Map<number, { controller?: AbortController; timer: ReturnType<typeof setTimeout> }>()
  // Width over height of each image and video, known once it has loaded. A file joins the bento when it has one.
  const aspects = knownAspects.get(read) ?? new Map<string, number>()
  knownAspects.set(read, aspects)
  // Files that were read but cannot be shown, such as a corrupt image or a video in a codec the browser lacks.
  const broken = new Set<string>()
  // Video files with no picture, such as a recording of sound alone, which play as audio.
  const voiced = new Set<string>()

  const isAudio = (path: string) => inlineMediaTag(path) === "audio" || voiced.has(path)

  // A Markdown image is only read as a picture: `![demo](out/demo.mp4)` keeps its alt text, as it did before video
  // and audio could be read.
  const images = (container: HTMLElement) =>
    Array.from(container.querySelectorAll<HTMLImageElement>("img[data-local-image]")).filter(
      (image) => (inlineMediaTag(image.dataset.localImage ?? "") ?? "img") === "img",
    )

  const mentions = (container: HTMLElement) =>
    Array.from(container.querySelectorAll<HTMLElement>("code[data-local-media]"))

  // Where a relative mention is looked for first: in the folder the container named last before it.
  const folders = new Map<string, string>()

  const syncFolders = (container: HTMLElement, given?: ReadonlyMap<string, string>) => {
    folders.clear()

    // Mentions are not read then, and a Markdown image is always read as written.
    if (options.placement === "none" && !given) return

    const found =
      given ??
      mediaFolders(
        Array.from(container.querySelectorAll<HTMLElement>("code"))
          .filter((code) => !code.closest("pre"))
          .map((code) => ({ text: code.textContent ?? "", media: code.dataset.localMedia })),
      )

    found.forEach((path, file) => folders.set(file, path))
  }

  const readNamed = async (path: string, signal: AbortSignal) => {
    const folder = folders.get(path)

    // A host's reader rejects for a missing file, so a file that is not in the folder is read as written.
    const found = folder ? await read(folder, signal).catch(() => undefined) : undefined

    return found ?? read(path, signal)
  }

  // Each file to show with the element its gallery belongs to: the host for given files, the line that names it, or
  // the container for the end. A file shown elsewhere is `skipped`: it counts towards its line's fold, not its gallery.
  const named = (container: HTMLElement) => {
    if (given) return given.map((path) => ({ line: container, path, code: undefined, skipped: false }))

    if (options.placement === "none") return []

    return mentions(container).map((code) => {
      const path = code.dataset.localMedia ?? ""
      const line = options.placement === "line" ? lineOf(code) : container

      return { line, path, code, skipped: !!options.skip?.some((file) => sameMediaFile(file, path)) }
    })
  }

  const layout = (gallery: Gallery) => {
    const sized = Array.from(gallery.bento.children).filter(
      (tile): tile is HTMLElement => tile instanceof HTMLElement && aspects.has(tile.dataset.markdownEmbed ?? ""),
    )

    // Files past the limit stay out of the bento until "+N" opens it; the image preview still steps through them.
    const limit = expanded.has(gallery.key) ? Infinity : options.limit
    const tiles = sized.slice(0, limit)

    sized.slice(limit).forEach((tile) => {
      tile.removeAttribute("data-placed")
      tile.style.removeProperty("width")
      tile.style.removeProperty("height")
    })

    const ratios = tiles.map((tile) => aspects.get(tile.dataset.markdownEmbed ?? "") ?? 1)

    const bento = layoutMediaBento(ratios, gallery.bento.clientWidth, {
      spacing: options.gap,
      loneMaxHeight: options.loneHeight,
    })

    gallery.bento.style.height = `${bento.height}px`
    gallery.bento.dataset.arrangement = bento.arrangement

    tiles.forEach((tile, index) => {
      const frame = bento.frames[index]

      if (!frame) return
      tile.style.insetInlineStart = `${frame.x}px`
      tile.style.top = `${frame.y}px`
      tile.style.width = `${frame.width}px`
      tile.style.height = `${frame.height}px`
      tile.style.objectFit = mediaBentoFits(frame, ratios[index]) ? "contain" : "cover"
      tile.toggleAttribute("data-placed", true)
    })

    // The last tile of a cut gallery says how many more there are, and opens the gallery to all of them.
    const hidden = sized.length - tiles.length
    const last = bento.frames.at(-1)
    const more = gallery.bento.querySelector<HTMLButtonElement>('[data-slot="markdown-gallery-more"]')

    if (hidden === 0 || !last) more?.remove()

    if (hidden > 0 && last) {
      const badge = more ?? document.createElement("button")
      badge.type = "button"
      badge.dataset.slot = "markdown-gallery-more"
      badge.setAttribute("aria-label", options.labels.more(hidden))
      badge.textContent = `+${hidden}`
      // The button goes once it has opened the gallery, so the first file it revealed takes the focus.
      const revealed = sized[tiles.length]
      badge.onclick = () => {
        expanded.add(gallery.key)
        layout(gallery)
        revealed?.focus({ preventScroll: true })
      }

      badge.style.insetInlineStart = `${last.x}px`
      badge.style.top = `${last.y}px`
      badge.style.width = `${last.width}px`
      badge.style.height = `${last.height}px`

      if (!more) gallery.bento.append(badge)
    }
  }

  const measure = (embed: HTMLElement) => {
    const path = embed.dataset.markdownEmbed ?? ""

    const size =
      embed instanceof HTMLVideoElement
        ? [embed.videoWidth, embed.videoHeight]
        : embed instanceof HTMLImageElement
          ? [embed.naturalWidth, embed.naturalHeight]
          : [0, 0]

    if (!embed.isConnected) return

    // A video with no picture plays as audio.
    if (embed instanceof HTMLVideoElement && !(size[0] > 0 && size[1] > 0)) {
      voiced.add(path)
      embed.remove()

      if (root) syncDom(root)

      return
    }

    if (!(size[0] > 0 && size[1] > 0)) return
    aspects.set(path, size[0] / size[1])

    if (root) syncDom(root)
  }

  // A file the browser cannot show leaves its gallery, so no empty tile or gap is left for it.
  const drop = (embed: HTMLElement) => {
    broken.add(embed.dataset.markdownEmbed ?? "")
    embed.remove()

    if (root) syncDom(root)
  }

  const createGallery = (): Gallery => {
    const element = document.createElement("div")
    element.dataset.markdownGallery = ""
    element.id = `markdown-gallery-${++galleryCount}`
    const bento = element.appendChild(document.createElement("div"))
    bento.dataset.slot = "markdown-gallery-bento"
    // Layout sets the bento's height, so the width is watched on a line of no height inside it rather than on the
    // bento, whose own observer would then report its own change.
    const width = bento.appendChild(document.createElement("div"))
    width.dataset.slot = "markdown-gallery-width"
    width.setAttribute("aria-hidden", "true")
    const gallery: Gallery = { element, bento, key: "" }

    if (typeof ResizeObserver === "undefined") return gallery
    const resize = new ResizeObserver(() => layout(gallery))
    resize.observe(width)

    return Object.assign(gallery, { resize })
  }

  const removeGallery = (line: Element) => {
    const gallery = galleries.get(line)
    gallery?.toggle?.remove()
    gallery?.resize?.disconnect()
    gallery?.element.remove()
    galleries.delete(line)
  }

  const syncGalleries = (container: HTMLElement) => {
    // A file shows once, under the line that names it first, and not again beside its own Markdown image. Agents
    // often give the absolute path and then the relative one, so a path that ends another names the same file.
    const seen = images(container).flatMap((image) => image.dataset.localImage || [])
    const lines = new Map<Element, string[]>()
    // Every file each line names, read or not, and its last mention, which the fold button follows.
    const mentioned = new Map<Element, string[]>()
    const anchors = new Map<Element, HTMLElement>()

    named(container).forEach(({ line, path, code, skipped }) => {
      if (!line || seen.some((other) => sameMediaFile(other, path))) return
      seen.push(path)
      mentioned.set(line, [...(mentioned.get(line) ?? []), path])

      if (skipped) return

      if (code) anchors.set(line, code)

      if (broken.has(path) || selectMarkdownImageUrl(state, path) === undefined) return
      lines.set(line, [...(lines.get(line) ?? []), path])
    })

    // A line that left, or whose gallery a re-render of its block dropped, starts again.
    Array.from(galleries).forEach(([line, gallery]) => {
      if (!lines.has(line) || !line.isConnected || !gallery.element.isConnected) removeGallery(line)
    })

    const added = Array.from(lines).flatMap(([line, paths]) => {
      const gallery = galleries.get(line) ?? createGallery()
      galleries.set(line, gallery)
      placeUnder(line === container && !given ? (endBlock(container) ?? container) : line, gallery.element)

      const embeds = () => Array.from(gallery.element.querySelectorAll<HTMLElement>("[data-markdown-embed]"))
      embeds().forEach((embed) => {
        if (!paths.includes(embed.dataset.markdownEmbed ?? "")) embed.remove()
      })

      const index = (embed: HTMLElement) => paths.indexOf(embed.dataset.markdownEmbed ?? "")

      const created = paths.flatMap((path) => {
        const url = selectMarkdownImageUrl(state, path)

        if (!url || embeds().some((embed) => embed.dataset.markdownEmbed === path)) return []
        const embed = createEmbed(path, url, voiced.has(path) ? "audio" : undefined)
        const parent = embed instanceof HTMLAudioElement ? gallery.element : gallery.bento
        // Files keep the order the line names them in, whichever was read first.
        const later = embeds().find((other) => other.parentElement === parent && index(other) > paths.indexOf(path))
        parent.insertBefore(embed, later ?? null)
        embed.addEventListener(embed instanceof HTMLVideoElement ? "loadedmetadata" : "load", () => measure(embed))
        embed.addEventListener("error", () => drop(embed))

        return [embed]
      })

      gallery.bento.hidden = gallery.bento.querySelector("[data-markdown-embed]") === null
      gallery.key = [options.scope ?? "", ...(mentioned.get(line) ?? paths)].join("\n")

      // Nothing shows until every file read has its shape, or is audio, so the gallery opens once and at its size.
      const ready = paths.every((path) => aspects.has(path) || isAudio(path))
      const open = ready && !folded.has(gallery.key)

      // As a chat app folds a link's preview: a caret after the path hides what shows under it, and brings it back.
      const anchor = ready ? anchors.get(line) : undefined
      const toggle = anchor ? (gallery.toggle ?? document.createElement("button")) : undefined

      if (!toggle) gallery.toggle?.remove()
      gallery.toggle = toggle

      if (toggle && anchor) {
        toggle.type = "button"
        toggle.dataset.slot = "markdown-gallery-toggle"
        toggle.setAttribute("aria-expanded", String(open))
        toggle.setAttribute("aria-controls", gallery.element.id)
        toggle.setAttribute("aria-label", options.labels.toggle(paths.map(getFilename).join(", ")))
        toggle.onclick = () => {
          if (!folded.delete(gallery.key)) folded.add(gallery.key)

          // What plays keeps playing out of sight, so folding stops it.
          if (folded.has(gallery.key))
            gallery.element.querySelectorAll<HTMLMediaElement>("video, audio").forEach((media) => media.pause())

          if (root) syncDom(root)
        }

        if (anchor.nextSibling !== toggle) anchor.after(toggle)
      }

      gallery.element.hidden = !open
      layout(gallery)

      return created
    })

    if (added.length > 0) embedded?.(container)
  }

  const syncDom = (container: HTMLElement) => {
    images(container).forEach((image) => {
      const url = selectMarkdownImageUrl(state, image.dataset.localImage ?? "")

      if (url && image.getAttribute("src") !== url) image.src = url
    })
    syncGalleries(container)
  }

  const dispatch = (event: MarkdownImagesEvent) => {
    const next = transitionMarkdownImages(state, event)
    const changed = next.state !== state
    state = next.state

    if (changed && root) syncDom(root)
    next.effects.forEach(run)
  }

  const run = (effect: MarkdownImagesEffect) => {
    if (effect.type === "revoke-url") return URL.revokeObjectURL(effect.url)

    if (effect.type === "cancel") {
      const item = pending.get(effect.attempt)
      pending.delete(effect.attempt)

      if (!item) return
      clearTimeout(item.timer)
      abort(item.controller)

      return
    }

    if (effect.type === "wait") {
      const retry = { type: "retry.due", path: effect.path, attempt: effect.attempt } as const
      pending.set(effect.attempt, { timer: setTimeout(() => dispatch(retry), effect.delayMs) })

      return
    }

    const controller = new AbortController()
    const result = { path: effect.path, attempt: effect.attempt }
    // A video or audio file that took this long is too big to read whole, so it isn't read again.
    const media = ["video", "audio"].includes(inlineMediaTag(effect.path) ?? "")

    const timer = setTimeout(
      () => dispatch({ type: media ? "read.empty" : "read.timed-out", ...result }),
      media ? MEDIA_READ_TIMEOUT_MS : effect.timeoutMs,
    )

    pending.set(effect.attempt, { controller, timer })
    void readNamed(effect.path, controller.signal)
      .then(async (blob) => {
        if (controller.signal.aborted) return

        if (!blob) return dispatch({ type: "read.empty", ...result })

        // SVG documents must not inherit the app origin if opened outside the image element.
        if (blob.type === "image/svg+xml") {
          const url = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(await blob.text())}`

          return dispatch({ type: "read.succeeded", ...result, url, revoke: false })
        }

        dispatch({ type: "read.succeeded", ...result, url: URL.createObjectURL(blob), revoke: true })
      })
      .catch(() => {
        if (controller.signal.aborted) return
        dispatch({ type: "read.failed", ...result })
      })
  }

  const sync = (container: HTMLElement, files?: readonly string[], fileFolders?: ReadonlyMap<string, string>) => {
    // Another container, or other given files, starts without the galleries of the last.
    if (root !== container || (given === undefined) !== (files === undefined))
      Array.from(galleries.keys()).forEach(removeGallery)
    root = container
    given = files
    givenFolders = fileFolders
    syncFolders(container, fileFolders)

    const paths = new Set([
      ...images(container).flatMap((image) => image.dataset.localImage || []),
      ...named(container).flatMap((entry) => (entry.skipped ? [] : entry.path)),
    ])

    dispatch({ type: "paths.synced", paths })
    // Newly inserted images of an already loaded path get their `src` before paint.
    syncDom(container)
  }

  return {
    update: (container: HTMLElement) => sync(container),
    /**
     * Shows these files in a gallery inside `host`, which is marked `data-media-host`. `folders` gives where a file
     * is looked for first, as the folders its reply named.
     */
    show: (host: HTMLElement, files: readonly string[], folders?: ReadonlyMap<string, string>) =>
      sync(host, files, folders),
    /** How mentions show from now on. */
    configure(next: MarkdownMediaOptions) {
      const changed =
        next.placement !== options.placement ||
        next.limit !== options.limit ||
        next.gap !== options.gap ||
        next.loneHeight !== options.loneHeight ||
        next.scope !== options.scope ||
        next.locale !== options.locale ||
        (next.skip ?? []).join("\n") !== (options.skip ?? []).join("\n")

      options = next

      if (changed && root) sync(root, given, givenFolders)
    },
    dispose() {
      root = undefined
      Array.from(galleries.keys()).forEach(removeGallery)
      dispatch({ type: "disposed" })
    },
  }
}
