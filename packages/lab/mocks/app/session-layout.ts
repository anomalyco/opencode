import { useParams } from "@solidjs/router"
import { createMemo } from "solid-js"
import { useLayout } from "@/shell/state/layout"

// Pages render without the shell, so there are no tabs: the session layout is the routed session's, with the Lab's
// fixed panels.
export const useSessionLayout = () => {
  const layout = useLayout()
  const params = useParams()

  return {
    params,
    sessionKey: createMemo(() => params.id ?? ""),
    workspaceKey: createMemo(() => ""),
    tabKey: createMemo(() => undefined),
    tabs: createMemo(() => layout.tabs()),
    view: createMemo(() => layout.view()),
  }
}
