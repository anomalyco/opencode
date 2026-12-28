import { copyPath } from "~/component/site/icon-paths"
import { inlineKey } from "~/lib/direction"
import { copied } from "../copy"
import { $, $$, t } from "../dom"

/** Static-page island for `[data-component="install-box"]`: tab switching and click-to-copy. */
export default function installBox(root: HTMLElement) {
  const tabs = $$<HTMLButtonElement>('[role="tab"]', root)
  const panel = $('[role="tabpanel"]', root)
  const cmdText = $('[data-slot="cmd-text"]', root)
  const copyBtn = $<HTMLButtonElement>('[data-slot="copy"]', root)
  const live = $('[data-slot="sr-only"]', root)
  if (!tabs.length || !cmdText || !copyBtn) return

  let command =
    tabs.find((tab) => tab.getAttribute("aria-selected") === "true")?.dataset.command ?? tabs[0].dataset.command ?? ""

  const resetCopy = () => {
    // Bump `run` so any in-flight `copyWithFeedback` timer from the prior tab is ignored.
    copyBtn.dataset.run = String(Number(copyBtn.dataset.run ?? 0) + 1)
    delete copyBtn.dataset.state
    const icon = copyBtn.querySelector<SVGPathElement>("path")
    icon?.setAttribute("d", copyPath)
    icon?.removeAttribute("stroke-linecap")
    if (live) live.textContent = ""
  }

  const select = (tab: HTMLButtonElement) => {
    resetCopy()
    command = tab.dataset.command ?? ""
    cmdText.textContent = command
    copyBtn.dataset.funnelMethod = tab.dataset.method ?? ""
    copyBtn.setAttribute("aria-label", `${t("site.action.copy")} ${command}`)
    if (panel && tab.id) panel.setAttribute("aria-labelledby", tab.id)
    for (const item of tabs) {
      const active = item === tab
      item.setAttribute("aria-selected", String(active))
      item.tabIndex = active ? 0 : -1
    }
  }

  tabs.forEach((tab, index) => {
    tab.addEventListener("click", () => select(tab))
    tab.addEventListener("keydown", (event) => {
      const nextIndex = {
        ArrowLeft: (index - 1 + tabs.length) % tabs.length,
        ArrowRight: (index + 1) % tabs.length,
        Home: 0,
        End: tabs.length - 1,
      }[inlineKey(event)]
      if (nextIndex === undefined) return
      event.preventDefault()
      const next = tabs[nextIndex]
      select(next)
      next.focus()
    })
  })

  copyBtn.addEventListener("click", () => {
    void copied(copyBtn, () => navigator.clipboard.writeText(command), live)
  })
}
