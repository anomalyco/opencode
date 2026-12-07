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
export function mediaMentionPath(code: string) {
  const text = code.trim()

  if (inlineCodeKind(text) !== "path" || /^[@-]/.test(text) || !inlineMediaTag(text)) return

  return text.replace(/\\/g, "/")
}

/**
 * The folder a piece of inline code names: an absolute or home path that ends in a slash. Agents often give the folder
 * once and then only the names of the files in it.
 */
export function mediaFolderPath(code: string) {
  const text = code.trim().replace(/\\/g, "/")

  if (/\s/.test(text) || !/^(\/|~\/|[A-Za-z]:\/)/.test(text) || !text.endsWith("/")) return

  return text
}

/** The media files a Markdown source names in inline code, each once, in order. Fenced code is not read. */
export function mediaMentions(markdown: string) {
  const spans = markdown
    .replace(/^(`{3,}|~{3,})[^\n]*\n[\s\S]*?(?:^\1[^\n]*$|(?![\s\S]))/gm, "")
    .matchAll(/`([^`\n]+)`/g)

  return [...new Set(Array.from(spans).flatMap((span) => mediaMentionPath(span[1]) ?? []))]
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
  /** What the button that folds a gallery says, by what it does. */
  readonly labels: { readonly show: string; readonly hide: string }
}

const NO_MEDIA: MarkdownMediaOptions = Object.freeze({
  placement: "none",
  limit: Infinity,
  gap: 4,
  loneHeight: 360,
  labels: { show: "", hide: "" },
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

function createEmbed(path: string, url: string) {
  const tag = inlineMediaTag(path) ?? "img"
  const embed = document.createElement(tag)
  embed.dataset.markdownEmbed = path
  embed.setAttribute("src", url)

  if (tag === "img") {
    embed.setAttribute("alt", getFilename(path))

    return embed
  }

  embed.setAttribute("preload", "metadata")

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

// The galleries the reader folded away, by the files they hold. They stay folded while the app is open.
const folded = new Set<string>()

/**
 * Reads the local images of a container and the media it names in inline code (`code[data-local-media]`). Once
 * `configure` gives a placement, the files that were read show in galleries: images and video in a bento, audio as
 * players under it. A path that names nothing changes nothing. `show` puts given files in a host element instead.
 * `embedded` runs after elements were added, so the host can give the images their preview.
 */
export function createMarkdownImages(read: ReadMarkdownImage, embedded?: (container: HTMLElement) => void) {
  let state = INITIAL_MARKDOWN_IMAGES_STATE
  let root: HTMLElement | undefined
  // The files `show` was given for the root, in place of the mentions in it.
  let given: readonly string[] | undefined
  let options = NO_MEDIA
  // The gallery under each line that names media.
  const galleries = new Map<Element, Gallery>()
  const pending = new Map<number, { controller?: AbortController; timer: ReturnType<typeof setTimeout> }>()
  // Width over height of each image and video, known once it has loaded. A file joins the bento when it has one.
  const aspects = new Map<string, number>()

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

  const syncFolders = (container: HTMLElement) => {
    folders.clear()

    // Mentions are not read then, and a Markdown image is always read as written.
    if (options.placement === "none") return
    Array.from(container.querySelectorAll<HTMLElement>("code")).reduce<string | undefined>((folder, code) => {
      if (code.closest("pre")) return folder

      const path = code.dataset.localMedia

      if (!path) return mediaFolderPath(code.textContent ?? "") ?? folder

      if (folder && !/^(\/|~\/|[A-Za-z]:\/)/.test(path) && !folders.has(path)) folders.set(path, folder + path)

      return folder
    }, undefined)
  }

  const readNamed = async (path: string, signal: AbortSignal) => {
    const folder = folders.get(path)

    // A host's reader rejects for a missing file, so a file that is not in the folder is read as written.
    const found = folder ? await read(folder, signal).catch(() => undefined) : undefined

    return found ?? read(path, signal)
  }

  // Each file to show with the element it goes under: the host for given files, else by the placement.
  const named = (container: HTMLElement): (readonly [Element | null, string, HTMLElement?])[] => {
    if (given) return given.map((path) => [container, path] as const)

    if (options.placement === "none") return []

    const last = Array.from(container.children).findLast((child) => child.hasAttribute("data-markdown-block"))

    return mentions(container)
      .filter((code) => !options.skip?.some((file) => sameMediaFile(file, code.dataset.localMedia ?? "")))
      .map(
        (code) =>
          [options.placement === "line" ? lineOf(code) : (last ?? null), code.dataset.localMedia ?? "", code] as const,
      )
  }

  const layout = (gallery: Gallery) => {
    const sized = Array.from(gallery.bento.children).filter(
      (tile): tile is HTMLElement => tile instanceof HTMLElement && aspects.has(tile.dataset.markdownEmbed ?? ""),
    )

    // Files past the limit stay out of the bento; the image preview still steps through the images among them.
    const tiles = sized.slice(0, options.limit)

    sized.slice(options.limit).forEach((tile) => {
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

    // The last tile of a cut gallery says how many more there are.
    const hidden = sized.length - tiles.length
    const last = bento.frames.at(-1)
    const more = gallery.bento.querySelector<HTMLElement>('[data-slot="markdown-gallery-more"]')

    if (hidden === 0 || !last) more?.remove()

    if (hidden > 0 && last) {
      const badge = more ?? document.createElement("span")
      badge.dataset.slot = "markdown-gallery-more"
      badge.setAttribute("aria-hidden", "true")
      badge.textContent = `+${hidden}`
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

    if (!(size[0] > 0 && size[1] > 0) || !embed.isConnected) return
    aspects.set(path, size[0] / size[1])
    galleries.forEach((gallery) => {
      if (gallery.element.contains(embed)) layout(gallery)
    })
  }

  const createGallery = (): Gallery => {
    const element = document.createElement("div")
    element.dataset.markdownGallery = ""
    const bento = element.appendChild(document.createElement("div"))
    bento.dataset.slot = "markdown-gallery-bento"
    const gallery = { element, bento }

    if (typeof ResizeObserver === "undefined") return gallery
    const resize = new ResizeObserver(() => layout(gallery))
    resize.observe(bento)

    return { ...gallery, resize }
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
    // The last mention of each line's files, which its fold button follows.
    const anchors = new Map<Element, HTMLElement>()

    named(container).forEach(([line, path, code]) => {
      if (!line || seen.some((other) => other === path || other.endsWith(`/${path}`) || path.endsWith(`/${other}`)))
        return
      seen.push(path)

      if (selectMarkdownImageUrl(state, path) === undefined) return
      lines.set(line, [...(lines.get(line) ?? []), path])

      if (code) anchors.set(line, code)
    })

    // A line that left, or whose gallery a re-render of its block dropped, starts again.
    Array.from(galleries).forEach(([line, gallery]) => {
      if (!lines.has(line) || !line.isConnected || !gallery.element.isConnected) removeGallery(line)
    })

    const added = Array.from(lines).flatMap(([line, paths]) => {
      const gallery = galleries.get(line) ?? createGallery()
      galleries.set(line, gallery)
      placeUnder(line, gallery.element)

      const embeds = () => Array.from(gallery.element.querySelectorAll<HTMLElement>("[data-markdown-embed]"))
      embeds().forEach((embed) => {
        if (!paths.includes(embed.dataset.markdownEmbed ?? "")) embed.remove()
      })

      const index = (embed: HTMLElement) => paths.indexOf(embed.dataset.markdownEmbed ?? "")

      const created = paths.flatMap((path) => {
        const url = selectMarkdownImageUrl(state, path)

        if (!url || embeds().some((embed) => embed.dataset.markdownEmbed === path)) return []
        const embed = createEmbed(path, url)
        const parent = embed instanceof HTMLAudioElement ? gallery.element : gallery.bento
        // Files keep the order the line names them in, whichever was read first.
        const later = embeds().find((other) => other.parentElement === parent && index(other) > paths.indexOf(path))
        parent.insertBefore(embed, later ?? null)
        embed.addEventListener(embed instanceof HTMLVideoElement ? "loadedmetadata" : "load", () => measure(embed))

        return [embed]
      })

      gallery.bento.hidden = gallery.bento.querySelector("[data-markdown-embed]") === null

      // As a chat app folds a link's preview: a caret after the path hides what shows under it, and brings it back.
      const key = paths.join("\n")
      const anchor = anchors.get(line)
      const toggle = anchor ? (gallery.toggle ?? document.createElement("button")) : undefined

      if (!toggle) gallery.toggle?.remove()
      gallery.toggle = toggle

      if (toggle && anchor) {
        toggle.type = "button"
        toggle.dataset.slot = "markdown-gallery-toggle"
        toggle.setAttribute("aria-expanded", String(!folded.has(key)))
        toggle.setAttribute("aria-label", folded.has(key) ? options.labels.show : options.labels.hide)
        toggle.onclick = () => {
          if (!folded.delete(key)) folded.add(key)

          if (root) syncDom(root)
        }

        if (anchor.nextSibling !== toggle) anchor.after(toggle)
      }

      gallery.element.hidden = folded.has(key)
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
    const timer = setTimeout(() => dispatch({ type: "read.timed-out", ...result }), effect.timeoutMs)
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

  const sync = (container: HTMLElement, files?: readonly string[]) => {
    // Another container, or other given files, starts without the galleries of the last.
    if (root !== container || (given === undefined) !== (files === undefined))
      Array.from(galleries.keys()).forEach(removeGallery)
    root = container
    given = files
    syncFolders(container)

    const paths = new Set([
      ...images(container).flatMap((image) => image.dataset.localImage || []),
      ...named(container).map(([, path]) => path),
    ])

    dispatch({ type: "paths.synced", paths })
    // Newly inserted images of an already loaded path get their `src` before paint.
    syncDom(container)
  }

  return {
    update: (container: HTMLElement) => sync(container),
    /** Shows these files in a gallery inside `host`, which is marked `data-media-host`. */
    show: (host: HTMLElement, files: readonly string[]) => sync(host, files),
    /** How mentions show from now on. */
    configure(next: MarkdownMediaOptions) {
      const changed =
        next.placement !== options.placement ||
        next.limit !== options.limit ||
        next.gap !== options.gap ||
        next.loneHeight !== options.loneHeight ||
        next.labels.show !== options.labels.show ||
        next.labels.hide !== options.labels.hide ||
        (next.skip ?? []).join("\n") !== (options.skip ?? []).join("\n")

      if (!changed) return

      options = next

      if (root) sync(root, given)
    },
    dispose() {
      root = undefined
      Array.from(galleries.keys()).forEach(removeGallery)
      dispatch({ type: "disposed" })
    },
  }
}
