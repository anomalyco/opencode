import {
  Backdrop,
  Close,
  Content,
  Counter,
  createHandle,
  Item,
  Media,
  Next,
  Portal,
  Previous,
  Root,
  Slide,
  Slides,
  Zoom,
} from "@ramka/react/lightbox"
import { createElement, useEffect } from "react"
import { createRoot } from "react-dom/client"

export type MediaLightboxItem = {
  readonly id: string
  readonly kind: "image" | "video"
  readonly src: string
  readonly name: string
  readonly width: number
  readonly height: number
}

export type MediaLightboxLabels = {
  readonly viewer: string
  readonly close: string
  readonly previous: string
  readonly next: string
}

const icon = (path: string) =>
  createElement(
    "svg",
    { viewBox: "0 0 24 24", fill: "none", stroke: "currentColor", strokeWidth: 2, "aria-hidden": true },
    createElement("path", { d: path, strokeLinecap: "round", strokeLinejoin: "round" }),
  )

/**
 * Opens ramka's lightbox over the page on the files of one gallery. ramka is a React library, so it runs in a React
 * root of its own that lives only while the lightbox is open.
 */
export function openMediaLightbox(items: readonly MediaLightboxItem[], start: string, labels: MediaLightboxLabels) {
  const host = document.body.appendChild(document.createElement("div"))
  host.dataset.component = "media-lightbox"
  const root = createRoot(host)
  const handle = createHandle()

  const close = (open: boolean) => {
    if (open) return
    root.unmount()
    host.remove()
  }

  const Lightbox = () => {
    // ramka opens with a synchronous flush, which React refuses inside an effect.
    useEffect(() => queueMicrotask(() => handle.open(start)), [])

    return createElement(
      Root,
      {
        handle,
        onOpenChangeComplete: close,
        // A video stops when its slide is left.
        onValueChange: (id: string) =>
          host.querySelectorAll("video").forEach((video) => {
            if (video.dataset.item !== id) video.pause()
          }),
      },
      createElement(
        Portal,
        { container: host },
        createElement(Backdrop, { className: "media-lightbox-backdrop" }),
        createElement(
          Content,
          { "aria-label": labels.viewer, className: "media-lightbox-content" },
          createElement(
            Slides,
            { "aria-label": labels.viewer, "aria-roledescription": "carousel", className: "media-lightbox-slides" },
            items.map((item, index) =>
              createElement(
                Slide,
                { key: item.id, className: "media-lightbox-slide" },
                createElement(
                  Item,
                  {
                    index,
                    itemId: item.id,
                    caption: item.name,
                    "aria-roledescription": "slide",
                    "aria-label": `${index + 1} / ${items.length}`,
                  },
                  item.kind === "video"
                    ? // A video is not zoomed, so it gets the sized box Zoom would otherwise give Media to fit in.
                      createElement(
                        "div",
                        { className: "media-lightbox-frame" },
                        createElement(
                          Media,
                          { width: item.width, height: item.height, className: "media-lightbox-media" },
                          createElement("video", {
                            src: item.src,
                            "data-item": item.id,
                            controls: true,
                            // The lightbox already fills the window.
                            controlsList: "nofullscreen",
                            autoPlay: item.id === start,
                            playsInline: true,
                            preload: "metadata",
                          }),
                        ),
                      )
                    : createElement(
                        Zoom,
                        null,
                        createElement(
                          Media,
                          { width: item.width, height: item.height, className: "media-lightbox-media" },
                          createElement("img", {
                            src: item.src,
                            alt: item.name,
                            width: item.width,
                            height: item.height,
                          }),
                        ),
                      ),
                ),
              ),
            ),
          ),
          createElement(Counter, { className: "media-lightbox-counter" }),
          createElement(
            Previous,
            { "aria-label": labels.previous, className: "media-lightbox-control media-lightbox-previous" },
            icon("m15 18-6-6 6-6"),
          ),
          createElement(
            Next,
            { "aria-label": labels.next, className: "media-lightbox-control media-lightbox-next" },
            icon("m9 18 6-6-6-6"),
          ),
          createElement(
            Close,
            { "aria-label": labels.close, className: "media-lightbox-control media-lightbox-close" },
            icon("M18 6 6 18M6 6l12 12"),
          ),
        ),
      ),
    )
  }

  root.render(createElement(Lightbox))
}
