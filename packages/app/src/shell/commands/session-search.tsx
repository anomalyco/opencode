import { useDialog, useDialogLayer } from "@opencode/ui/context/dialog"
import { startTransition } from "solid-js"
import { useGlobal } from "@/runtime/server/runtime"
import { useLanguage } from "@/runtime/i18n/language"
import { useTabs } from "@/shell/tabs/tabs"
import { createAllServerSessionEntries, type CommandPaletteEntry } from "./palette"
import { CommandPaletteView } from "./dialog"

const RECENT_LIMIT = 10

export function DialogSessionSearch() {
  const dialog = useDialog()
  const layer = useDialogLayer()
  const global = useGlobal()
  const language = useLanguage()
  const tabs = useTabs()
  const sessions = createAllServerSessionEntries({ includeArchived: true, recentLimit: RECENT_LIMIT })

  const select = (item: CommandPaletteEntry | undefined) => {
    if (dialog.closing || !item?.sessionID || !item.server) return

    const { server, sessionID } = item
    const directory = item.project?.worktree ?? item.directory

    dialog.close(layer?.id)

    if (directory) global.serverCtx(server)?.projects.touch(directory)
    void startTransition(() => tabs.select(tabs.addSessionTab({ server, sessionId: sessionID })))
  }

  // Each server is its own source, so a slow or failing server never holds back or hides another's sessions.
  return (
    <CommandPaletteView
      placeholder={language.t("home.sessions.search.placeholder")}
      items={sessions.items}
      sources={sessions.sources}
      highlight={() => {}}
      select={select}
      close={() => dialog.close(layer?.id)}
      bare
      unhide={(entry) => {
        const server = entry.server
        const id = entry.sessionID

        if (!server || !id || !global.sessionPreferences.hidden(server, id)) return

        return () => {
          global.sessionPreferences.update("hidden", server, id, false)
          dialog.close(layer?.id)
        }
      }}
    />
  )
}
