import { abort } from "@opencode/util/abort"
import { isLineRangeHash, isMachinePath, parsePathLineSuffix } from "@opencode/util/path"
import type { ReadMarkdownImage } from "../context/markdown"
import {
  INITIAL_MARKDOWN_IMAGES_STATE,
  selectMarkdownImageUrl,
  transitionMarkdownImages,
  type MarkdownImagesEffect,
  type MarkdownImagesEvent,
} from "./markdown-image-machine"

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

// Mermaid SVG skips the sanitizer: only https hrefs stay live, local paths load like Markdown images.
export function prepareSvgImages(root: Element) {
  root.querySelectorAll("image").forEach((image) => {
    const href = image.getAttribute("href") ?? ""

    if (/^https:\/\//i.test(href)) return
    image.removeAttribute("href")
    const path = localImagePath(href)

    if (path) image.setAttribute("data-local-image", path)
  })
}

export function createMarkdownImages(read: ReadMarkdownImage) {
  let state = INITIAL_MARKDOWN_IMAGES_STATE
  let root: HTMLElement | undefined
  const pending = new Map<number, { controller?: AbortController; timer: ReturnType<typeof setTimeout> }>()

  const images = (container: HTMLElement) =>
    Array.from(
      container.querySelectorAll<HTMLImageElement | SVGImageElement>("img[data-local-image], image[data-local-image]"),
    )

  const syncDom = (container: HTMLElement) =>
    images(container).forEach((image) => {
      const url = selectMarkdownImageUrl(state, image.dataset.localImage ?? "")
      const attribute = image instanceof SVGImageElement ? "href" : "src"

      if (url && image.getAttribute(attribute) !== url) image.setAttribute(attribute, url)
    })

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
    void read(effect.path, controller.signal)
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

  return {
    update(container: HTMLElement) {
      root = container
      const paths = new Set(images(container).flatMap((image) => image.dataset.localImage || []))
      dispatch({ type: "paths.synced", paths })
      // Newly inserted images of an already loaded path get their `src` before paint.
      syncDom(container)
    },
    dispose() {
      root = undefined
      dispatch({ type: "disposed" })
    },
  }
}
