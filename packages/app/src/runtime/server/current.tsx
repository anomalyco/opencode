import { Show, type JSX, type ParentProps } from "solid-js"
import { ServerConnection } from "./registry"
import { serverContext } from "./current-context"
import { useGlobal } from "./runtime"

export { useData, useServer } from "./current-context"

// Keyed by controller: while the server rejects our credentials the children unmount and `signedOut` shows instead,
// and they mount again with the controller its new credentials start.
export function ServerProvider(props: ParentProps<{ conn: ServerConnection.Any; signedOut?: JSX.Element }>) {
  const global = useGlobal()
  const key = ServerConnection.key(props.conn)

  return (
    <Show
      when={global.serverCtx(key)}
      keyed
      fallback={<Show when={global.serverSignedOut(key)}>{props.signedOut}</Show>}
    >
      {(ctx) => (
        <serverContext.provider conn={props.conn} ctx={ctx} health={(serverKey) => global.servers.health[serverKey]}>
          {props.children}
        </serverContext.provider>
      )}
    </Show>
  )
}
