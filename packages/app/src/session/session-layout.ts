import { useParams } from "@solidjs/router"
import { createMemo } from "solid-js"
import { useLayout } from "@/shell/state/layout"
import { SessionRouteKey, SessionStateKey } from "@/runtime/server/scope"
import { useWorkspaceLocation } from "@/workspaces/location"
import { useServerSDK } from "@/runtime/server/client"
import { base64Encode } from "@opencode/util/encode"
import { ServerConnection } from "@/runtime/server/registry"
import { sessionRegionKey, tabKey, useTabs } from "@/shell/tabs/tabs"

const useSessionKey = () => {
  const params = useParams()
  const sdk = useWorkspaceLocation()
  const serverSDK = useServerSDK()
  const scope = createMemo(() => serverSDK.scope)
  const directory = createMemo(() => base64Encode(sdk().directory))
  const workspaceKey = createMemo(() => SessionStateKey.from(scope(), SessionRouteKey.fromRoute(directory())))
  const sessionKey = createMemo(() => SessionStateKey.from(scope(), SessionRouteKey.fromRoute(directory(), params.id)))

  return { params, sessionKey, workspaceKey }
}

export const useSessionLayout = () => {
  const layout = useLayout()
  const tabs = useTabs()
  const { params, sessionKey, workspaceKey } = useSessionKey()
  const serverSDK = useServerSDK()
  const location = useWorkspaceLocation()

  const currentTab = createMemo(() => {
    if (!params.id) return

    return tabs.sessionTab(ServerConnection.key(serverSDK.server), params.id)
  })

  const panelKey = createMemo(() => {
    const tab = currentTab()
    const sessionID = tab?.type === "session" ? tab.sessionId : params.id

    return SessionStateKey.from(
      serverSDK.scope,
      SessionRouteKey.fromRoute(base64Encode(location().directory), sessionID),
    )
  })

  // The Inbox layout opens sessions without a shell tab, so state uses the key the session's tab would have.
  const regionOwner = createMemo(() => {
    const tab = currentTab()

    if (tab) return tabKey(tab)

    return params.id ? sessionRegionKey(ServerConnection.key(serverSDK.server), params.id) : undefined
  })

  const regions = {
    sideOpened: () => tabs.region(regionOwner(), "side"),
    setSideOpened: (opened: boolean) => tabs.setRegion(regionOwner(), "side", opened),
    // The bottom pane shows whenever it holds tabs until the user hides it.
    bottomOpened: () => tabs.region(regionOwner(), "bottom", true),
    setBottomOpened: (opened: boolean) => tabs.setRegion(regionOwner(), "bottom", opened),
    sessionWidth: () => tabs.regionSize(regionOwner(), "sessionWidth"),
    setSessionWidth: (width: number) => tabs.setRegionSize(regionOwner(), "sessionWidth", width),
    bottomHeight: () => tabs.regionSize(regionOwner(), "bottomHeight"),
    setBottomHeight: (height: number) => tabs.setRegionSize(regionOwner(), "bottomHeight", height),
    splitRatio: () => tabs.regionSize(regionOwner(), "splitRatio"),
    setSplitRatio: (ratio: number) => tabs.setRegionSize(regionOwner(), "splitRatio", ratio),
  }

  return {
    params,
    sessionKey,
    workspaceKey,
    tabKey: createMemo(() => {
      const tab = currentTab()

      return tab && tabKey(tab)
    }),
    // A child session shows its root session's panels, so both keep one strip.
    tabs: createMemo(() => layout.tabs(panelKey)),
    view: createMemo(() => layout.view(sessionKey, regions)),
  }
}
