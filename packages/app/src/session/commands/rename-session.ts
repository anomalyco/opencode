import type { SessionInfo } from "@opencode/client/promise"
import { useQueryClient, type QueryClient } from "@tanstack/solid-query"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerConnection } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"

const SESSION_TITLE_CACHE_KEYS = ["home-sessions", "inbox-sessions", "inbox-archived-sessions"] as const

// Like the iOS app, a rename changes the title only. The server advanced time.updated, and the session moves
// when a list next reloads, so update the cached indexes instead of refetching them now.
export function patchSessionTitleCache(
  queryClient: QueryClient,
  conn: ServerConnection.Any,
  sessionID: string,
  title: string,
) {
  SESSION_TITLE_CACHE_KEYS.forEach((queryKey) => {
    queryClient.setQueryData<SessionInfo[]>([queryKey, conn], (current) =>
      current?.map((item) => (item.id === sessionID ? { ...item, title } : item)),
    )
  })
}

export function createSessionRenamer() {
  const global = useGlobal()

  const language = useLanguage()

  const queryClient = useQueryClient()

  return async (server: ServerConnection.Key, session: SessionInfo, title: string) => {
    const ctx = global.serverCtx(server)

    const conn = global.servers.list().find((item) => ServerConnection.key(item) === server)

    if (!ctx || !conn) throw new Error(language.t("common.requestFailed"))
    await ctx.sdk.api.session.update({ sessionID: session.id, title })
    ctx.data.session.remember({ ...(ctx.data.session.get(session.id) ?? session), title })
    patchSessionTitleCache(queryClient, conn, session.id, title)
  }
}
