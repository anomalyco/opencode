import { createResource } from "solid-js"
import { ServerConnection } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"

/** Reads the `web_server` feature flag from the first connected server. */
export function useWebServerEnabled() {
  const global = useGlobal()
  const primarySDK = () => {
    const conn = global.servers.list()[0]
    return conn ? global.serverCtx(ServerConnection.key(conn))?.sdk : undefined
  }
  const [flag] = createResource(primarySDK, async (sdk) =>
    sdk.api.experimental.flag
      .get()
      .then((result) => result.data.web_server === true)
      .catch(() => false),
  )
  return () => (flag.state === "ready" || flag.state === "refreshing") && flag.latest === true
}
