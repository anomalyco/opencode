import type { useI18n } from "@opencode/ui/context/i18n"

/** What a gallery's buttons say, in the reader's language. */
export function mediaLabels(i18n: ReturnType<typeof useI18n>) {
  return {
    toggle: (files: string) => i18n.t("ui.markdownMedia.toggle", { files }),
    more: (count: number) => i18n.t("ui.markdownMedia.more", { count }),
  }
}
