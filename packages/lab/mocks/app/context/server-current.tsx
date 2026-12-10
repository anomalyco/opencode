import { createContext, Show, useContext, type ParentProps } from "solid-js"
import { ServerConnection } from "@/runtime/server/registry"
import { useGlobal, type ServerCtx } from "@/runtime/server/runtime"

// Pages render without a connected server by default: no location has synced integrations or usage limits yet.
const fallbackData = {
  session: {
    get: () => undefined,
    list: () => [],
    form: {
      reply: async () => {},
      cancel: async () => {},
    },
  },
  location: {
    default: () => ({ directory: "/tmp/lab" }),
    syncInfo: async () => {},
    // No flags until a server reports them, so experimental UI stays off.
    flag: () => undefined,
    flags: {
      list: () => undefined,
      sync: async () => {},
    },
    agent: {
      list: () => undefined,
      sync: async () => {},
      invalidate: () => {},
    },
    provider: {
      list: () => undefined,
      sync: async () => {},
      invalidate: () => {},
    },
    model: {
      list: () => undefined,
      sync: async () => {},
      invalidate: () => {},
    },
    integration: {
      list: () => undefined,
      sync: async () => {},
      invalidate: () => {},
    },
    mcp: {
      server: {
        list: () => undefined,
        sync: async () => {},
      },
    },
    usage: {
      limits: () => undefined,
      sync: async () => {},
      invalidate: () => {},
      accounts: {
        list: () => undefined,
        sync: async () => {},
        invalidate: () => {},
      },
    },
  },
}

const fallbackHandoff = {
  get: () => undefined,
  held: () => false,
  forSession: () => ({ set() {}, hold() {}, settle() {}, clear() {} }),
}

type ActiveServerValue = {
  conn: ServerConnection.Any
  key: ServerConnection.Key
  isLocal: boolean
  ctx: ServerCtx
  readonly health: ReturnType<typeof useGlobal>["servers"]["health"][ServerConnection.Key]
}

const ServerContext = createContext<ActiveServerValue>()

export function useServer() {
  const active = useContext(ServerContext)

  if (active) return active

  return { ctx: { data: fallbackData, handoff: fallbackHandoff } }
}

export function useData() {
  return useServer().ctx.data
}

export function ServerProvider(props: ParentProps<{ conn?: ServerConnection.Any }>) {
  if (!props.conn) return props.children
  const conn = props.conn

  const global = useGlobal()

  const key = ServerConnection.key(conn)

  const ctx = () => global.serverCtx(key)

  return (
    <Show when={ctx()} keyed>
      {(resolved) => (
        <ServerContext.Provider
          value={{
            conn,
            key,
            isLocal: ServerConnection.local(conn),
            ctx: resolved,
            get health() {
              return global.servers.health[key]
            },
          }}
        >
          {props.children}
        </ServerContext.Provider>
      )}
    </Show>
  )
}
