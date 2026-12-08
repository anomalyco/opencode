import { useI18n } from "@opencode/ui/context/i18n"
import { createEffect, createMemo, onCleanup } from "solid-js"
import { createImagePreview } from "../components/image-preview"
import { createMarkdownImages } from "../components/markdown-image"
import { useMarkdown } from "../context/markdown"
import { mediaExperiment } from "./experiment"
import type { TurnMediaFiles } from "./turn-media"

/** The media a finished turn named, in one gallery under its last reply. */
export function TurnMediaGallery(props: { media: TurnMediaFiles }) {
  const markdown = useMarkdown()
  const i18n = useI18n()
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
      scope: `turn:${props.media.id}`,
      labels: {
        toggle: (files) => i18n.t("ui.markdownMedia.toggle", { files }),
        more: (count) => i18n.t("ui.markdownMedia.more", { count }),
      },
    })
    current.show(host, props.media.paths, props.media.folders)
  })

  return <div ref={host} data-component="turn-media" data-media-host="" />
}
