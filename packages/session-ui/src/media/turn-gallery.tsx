import { createEffect, createMemo, onCleanup } from "solid-js"
import { createImagePreview } from "../components/image-preview"
import { createMarkdownImages } from "../components/markdown-image"
import { useMarkdown } from "../context/markdown"
import { mediaExperiment } from "./experiment"

/** The media a finished turn named, in one gallery under its last reply. */
export function TurnMediaGallery(props: { paths: readonly string[] }) {
  const markdown = useMarkdown()
  const preview = createImagePreview()
  let host: HTMLDivElement | undefined

  const images = createMemo(() => {
    const read = markdown?.readImage

    if (!read) return

    const images = createMarkdownImages(read, preview)
    onCleanup(() => images.dispose())

    return images
  })

  createEffect(() => {
    const current = images()

    if (!current || !host) return
    current.configure({
      placement: "none",
      limit: mediaExperiment.limit,
      gap: mediaExperiment.gap,
      loneHeight: mediaExperiment.loneHeight,
    })
    current.show(host, props.paths)
  })

  return <div ref={host} data-component="turn-media" data-media-host="" />
}
