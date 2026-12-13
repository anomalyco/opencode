import { createMemoryHistory, MemoryRouter, type BaseRouterProps } from "@solidjs/router"
import { onCleanup } from "solid-js"
import { getLastActiveUrl, setLastActiveUrl } from "./route-storage"

export function DesktopMemoryRouter(
  props: BaseRouterProps & {
    windowID: string
    initialUrl?: string
    persist?: boolean
    onNavigate?: (cb: (url: string) => void) => () => void
  },
) {
  const history = createMemoryHistory()
  const initialUrl = props.initialUrl ?? getLastActiveUrl(props.windowID)

  if (initialUrl !== "/") history.set({ value: initialUrl, replace: true, scroll: false })

  if (props.persist !== false) onCleanup(history.listen((value) => setLastActiveUrl(props.windowID, value)))

  if (props.onNavigate) {
    onCleanup(props.onNavigate((url) => history.set({ value: url, replace: true, scroll: false })))
  }

  return <MemoryRouter {...props} history={history} />
}
