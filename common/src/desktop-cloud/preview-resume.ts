/**
 * The paused preview page's Resume (web `preview-auth.ts`) asks the signed-in
 * app showing it to wake the VM: this message from the panel's frame, or this
 * fragment on its address in the chat's cloud browser (`previewResumeTab`).
 */
export const PREVIEW_RESUME_MESSAGE = 'freebuff:preview-resume'
export const PREVIEW_RESUME_FRAGMENT = 'freebuff-resume'

export const isPreviewResumeMessage = (data: unknown) =>
  !!data &&
  typeof data === 'object' &&
  (data as { type?: unknown }).type === PREVIEW_RESUME_MESSAGE

/** The tab on the chat's own preview host that asked to resume, and its address without the fragment. */
export function previewResumeTab(
  tabs: readonly { id: string; url: string }[],
  host: string,
): { id: string; url: string } | null {
  for (const tab of tabs) {
    try {
      const url = new URL(tab.url)
      if (url.protocol !== 'https:' || url.host !== host) continue
      if (url.hash !== `#${PREVIEW_RESUME_FRAGMENT}`) continue
      url.hash = ''
      return { id: tab.id, url: url.href }
    } catch {
      /* not a URL: about:blank and the like */
    }
  }
  return null
}
