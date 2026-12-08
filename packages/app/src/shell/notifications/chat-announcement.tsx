import { Portal } from "solid-js/web"
import { useGlobal } from "@/runtime/server/runtime"

// A direct child of the body marked as a live announcer: a modal dialog hides every other part of the page from
// assistive technology, but leaves this one, so status is still spoken while a dialog is open.
export function ChatAnnouncementRegion() {
  const global = useGlobal()

  return (
    <Portal ref={(container) => container.setAttribute("data-live-announcer", "true")}>
      <output data-slot="chat-announcement" class="sr-only">
        {global.notifications.announcement()}
      </output>
    </Portal>
  )
}
