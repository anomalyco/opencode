import type { MediaLightboxItem } from "../components/media-lightbox"

type Translate = (key: "ui.imagePreview.alt" | "ui.common.close" | "ui.common.back" | "ui.common.next") => string

/** Opens ramka's lightbox on a gallery's files. ramka and React load only when a gallery is first opened. */
export function openMediaGallery(t: Translate, items: readonly MediaLightboxItem[], start: string) {
  void import("../components/media-lightbox").then((lightbox) =>
    lightbox.openMediaLightbox(items, start, {
      viewer: t("ui.imagePreview.alt"),
      close: t("ui.common.close"),
      previous: t("ui.common.back"),
      next: t("ui.common.next"),
    }),
  )
}
