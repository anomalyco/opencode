import type { SessionInfo } from "@opencode/client/promise"
import { Menu } from "@opencode/ui/menu"
import { useLanguage } from "@/runtime/i18n/language"
import type { ServerConnection } from "@/runtime/server/registry"
import { createSessionMover, isSessionRunning } from "./move-session"

/** Moves a session to another project folder from its row menu. */
export function MoveSessionMenuItem(props: { server: ServerConnection.Key; session: SessionInfo }) {
  const language = useLanguage()

  const move = createSessionMover()

  return (
    <Menu.Item
      disabled={!!props.session.parentID || isSessionRunning(props.session)}
      onSelect={() => move(props.server, props.session)}
    >
      {language.t("session.move.menu")}
    </Menu.Item>
  )
}
