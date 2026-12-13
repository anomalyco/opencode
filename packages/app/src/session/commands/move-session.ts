import type { SessionInfo } from "@opencode/client/promise"
import { QueryClientContext } from "@tanstack/solid-query"
import { useContext } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerConnection } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"
import { useDirectoryPicker } from "@/workspaces/selection/picker"
import { errorMessage } from "@/shell/layout/helpers"
import { showToast } from "@/shell/notifications/toast"

const SESSION_LIST_CACHE_KEYS = ["home-sessions", "inbox-sessions", "inbox-archived-sessions"] as const

/** A session is running between its last busy mark and the idle mark that follows it. */
export function isSessionRunning(session: { readonly time: { readonly busy?: number; readonly idle?: number } }) {
  const { busy, idle } = session.time

  if (busy === undefined) return false

  if (idle === undefined) return true

  return busy > idle
}

export function createSessionMover() {
  const global = useGlobal()

  const language = useLanguage()

  const pickDirectory = useDirectoryPicker()

  const queryClient = useContext(QueryClientContext)

  return (server: ServerConnection.Key, session: SessionInfo) => {
    const ctx = global.serverCtx(server)

    const conn = global.servers.list().find((item) => ServerConnection.key(item) === server)

    if (!ctx || !conn) {
      return showToast({
        variant: "error",
        title: language.t("session.location.moveFailed"),
        description: language.t("common.requestFailed"),
      })
    }

    pickDirectory({
      server: conn,
      title: language.t("session.location.choose"),
      onSelect: (result) => {
        const directory = Array.isArray(result) ? result[0] : result

        if (!directory || directory === session.location.directory) return

        void ctx.sdk.api.session
          .move({ sessionID: session.id, directory })
          .then(() => {
            // Read the moved session now, so the row and its open tab follow without waiting for the event.
            void ctx.data.session.sync(session.id).catch(() => undefined)
            const client = queryClient?.()

            if (!client) return

            SESSION_LIST_CACHE_KEYS.forEach((queryKey) =>
              void client.invalidateQueries({ queryKey: [queryKey, conn], exact: true }),
            )
          })
          .catch((cause) =>
            showToast({
              variant: "error",
              title: language.t("session.location.moveFailed"),
              description: errorMessage(cause, language.t("common.requestFailed")),
            }),
          )
      },
    })
  }
}
