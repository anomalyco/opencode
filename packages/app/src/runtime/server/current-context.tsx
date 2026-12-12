import { createSimpleContext } from "@opencode/ui/context"
import { ServerConnection } from "./registry"
import type { ServerHealth } from "./health-machine"
import type { ServerCtx } from "./runtime"

export const serverContext = createSimpleContext({
  name: "Server",
  init: (props: {
    conn: ServerConnection.Any
    ctx: ServerCtx
    health: (key: ServerConnection.Key) => ServerHealth | undefined
  }) => {
    const conn = props.conn
    const key = ServerConnection.key(conn)

    return {
      conn,
      key,
      get isLocal() {
        return props.ctx.isLocal
      },
      ctx: props.ctx,
      get health() {
        return props.health(key)
      },
    }
  },
})

export const useServer = serverContext.use

export const useData = () => {
  const server = useServer()

  return server.ctx.data
}
